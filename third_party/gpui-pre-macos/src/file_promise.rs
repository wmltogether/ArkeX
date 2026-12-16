use std::cell::RefCell;
use std::ffi::{CStr, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use block2::{DynBlock, RcBlock};
use gpui::FilePromise;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DeclaredClass, define_class, msg_send};
use objc2_app_kit::{NSFilePromiseProvider, NSFilePromiseProviderDelegate};
use objc2_foundation::{
    NSError, NSFileCoordinator, NSFileCoordinatorWritingOptions, NSObject, NSObjectProtocol,
    NSOperationQueue, NSString, NSURL,
};

struct PromiseIvars {
    promise: FilePromise,
    queue: Retained<NSOperationQueue>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; immutable state is retained by userInfo.
    #[unsafe(super(NSObject))]
    #[ivars = PromiseIvars]
    struct PromiseDelegate;

    unsafe impl NSObjectProtocol for PromiseDelegate {}
    unsafe impl NSFilePromiseProviderDelegate for PromiseDelegate {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn filename(
            &self,
            _provider: &NSFilePromiseProvider,
            _kind: &NSString,
        ) -> Retained<NSString> {
            NSString::from_str(&self.ivars().promise.name)
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn queue(&self, _provider: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            self.ivars().queue.clone()
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write(
            &self,
            _provider: &NSFilePromiseProvider,
            url: &NSURL,
            completed: &DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let result = catch_unwind(AssertUnwindSafe(|| {
                coordinated_write(&self.ivars().promise, url)
            }))
            .unwrap_or_else(|_| Err(io::Error::other("File promise worker failed")));
            let error = result.err().map(|_| {
                // SAFETY: the immutable domain and absent userInfo satisfy NSError's contract.
                unsafe {
                    NSError::errorWithDomain_code_userInfo(
                        &NSString::from_str("org.gpui.file-promise"),
                        1,
                        None,
                    )
                }
            });
            completed.call((error.as_ref().map_or(std::ptr::null_mut(), |error| {
                Retained::as_ptr(error).cast_mut()
            }),));
        }
    }
);

fn coordinated_write(promise: &FilePromise, url: &NSURL) -> io::Result<()> {
    if !url.isFileURL() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let result = RefCell::new(None);
    let writer = RcBlock::new(|coordinated: std::ptr::NonNull<NSURL>| {
        // SAFETY: NSFileCoordinator supplies this URL for the duration of the synchronous accessor.
        let url = unsafe { coordinated.as_ref() };
        let path = url.fileSystemRepresentation();
        // SAFETY: Foundation returns a NUL-terminated filesystem representation owned by url.
        let bytes = unsafe { CStr::from_ptr(path.as_ptr()) }.to_bytes();
        let path = PathBuf::from(OsStr::from_bytes(bytes));
        *result.borrow_mut() = Some(promise.write_to(&path));
    });
    let coordinator = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    let mut error = None;
    coordinator.coordinateWritingItemAtURL_options_error_byAccessor(
        url,
        NSFileCoordinatorWritingOptions::empty(),
        Some(&mut error),
        &writer,
    );
    drop(writer);
    result
        .into_inner()
        .unwrap_or_else(|| Err(io::Error::other("File coordination failed")))
}

thread_local! {
    static WRITERS: Retained<NSOperationQueue> = {
        let queue = NSOperationQueue::new();
        queue.setMaxConcurrentOperationCount(4);
        queue
    };
}

pub(crate) fn provider(promise: &FilePromise) -> Retained<NSFilePromiseProvider> {
    let queue = WRITERS.with(Clone::clone);
    let allocated = PromiseDelegate::alloc().set_ivars(PromiseIvars {
        promise: promise.clone(),
        queue,
    });
    // SAFETY: superclass initialization preserves the declared Rust ivars.
    let delegate: Retained<PromiseDelegate> = unsafe { msg_send![super(allocated), init] };
    let kind = promised_content_type(promise);
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &kind,
        ProtocolObject::from_ref(&*delegate),
    );
    // SAFETY: userInfo retains this delegate for exactly the lifetime of the promise provider.
    unsafe { provider.setUserInfo(Some(&delegate)) };
    provider
}

fn promised_content_type(promise: &FilePromise) -> Retained<NSString> {
    if promise.is_directory {
        return NSString::from_str("public.folder");
    }
    let extension = std::path::Path::new(promise.name.as_ref())
        .extension()
        .and_then(|name| name.to_str());
    extension
        .and_then(|extension| {
            objc2_uniform_type_identifiers::UTType::typeWithFilenameExtension(&NSString::from_str(
                extension,
            ))
            .and_then(|kind| {
                objc2_uniform_type_identifiers::UTType::typeWithIdentifier(&NSString::from_str(
                    "public.data",
                ))
                .filter(|data| kind.conformsToType(data))
                .map(|_| kind.identifier())
            })
        })
        .unwrap_or_else(|| NSString::from_str("public.data"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::SystemTime;

    #[test]
    fn retained_delegate_coordinates_deferred_writes_and_reports_completion_errors() {
        objc2::rc::autoreleasepool(|_| {
            let root = std::env::temp_dir().join(format!(
                "gpui-file-promise-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&root).unwrap();
            struct Cleanup(PathBuf);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
            let _cleanup = Cleanup(root.clone());
            let writes = Arc::new(AtomicUsize::new(0));
            let recorded = Arc::clone(&writes);
            let promise = FilePromise::new(
                "mtp://fixture/photo.png".into(),
                "photo.png".into(),
                false,
                move |path| {
                    use std::io::Write as _;
                    recorded.fetch_add(1, Ordering::SeqCst);
                    std::fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(path)?
                        .write_all(b"promised copy")
                },
            );
            let provider = provider(&promise);
            drop(promise);
            assert_eq!(
                writes.load(Ordering::SeqCst),
                0,
                "offering the drag reads no file"
            );
            let delegate = provider.delegate().unwrap();
            let destination = NSURL::fileURLWithPath(&NSString::from_str(
                root.join("photo.png").to_str().unwrap(),
            ));
            let (tx, rx) = std::sync::mpsc::channel();
            let completed = RcBlock::new(move |error: *mut NSError| {
                tx.send(error.is_null()).unwrap();
            });
            delegate.filePromiseProvider_writePromiseToURL_completionHandler(
                &provider,
                &destination,
                &completed,
            );
            assert!(rx.try_recv().unwrap());
            assert_eq!(
                std::fs::read(root.join("photo.png")).unwrap(),
                b"promised copy"
            );
            delegate.filePromiseProvider_writePromiseToURL_completionHandler(
                &provider,
                &destination,
                &completed,
            );
            assert!(!rx.try_recv().unwrap());
            assert_eq!(
                std::fs::read(root.join("photo.png")).unwrap(),
                b"promised copy"
            );
            assert_eq!(writes.load(Ordering::SeqCst), 2);
        });
    }
}
