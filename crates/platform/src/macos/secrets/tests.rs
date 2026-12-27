// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::collections::HashMap;
use std::ffi::{CString, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};

use arke_core::remote::RemoteUrl;
use arke_remote::creds::SecretError;
use objc2_core_foundation::CFRetained;
use objc2_security::{
    SecKeychain, errSecAuthFailed, errSecDataNotAvailable, errSecDecode, errSecIO,
    errSecInteractionNotAllowed, errSecInteractionRequired, errSecInvalidData,
    errSecInvalidKeychain, errSecMissingEntitlement, errSecNoAccessForItem,
    errSecNoDefaultKeychain, errSecNoStorageModule, errSecNoSuchKeychain, errSecNotAvailable,
    errSecParam, errSecReadOnly, errSecRestrictedAPI, errSecServiceNotAvailable, errSecSuccess,
    errSecUserCanceled,
};
use parking_lot::Mutex;

use super::{
    AddFailure, KeychainBackend, KeychainStore, UpdateFailure, classify_status, sec_add,
    sec_delete, sec_read, sec_update,
};

fn url(text: &str) -> RemoteUrl {
    RemoteUrl::parse_input(text).unwrap()
}

#[derive(Default)]
struct FakeState {
    items: HashMap<(String, String), Vec<u8>>,
    read_calls: usize,
    read_error: Option<SecretError>,
    add_error: Option<SecretError>,
    update_error: Option<SecretError>,
    delete_error: Option<SecretError>,
    drop_before_update: bool,
}

#[derive(Default)]
struct FakeBackend {
    state: Mutex<FakeState>,
}

impl KeychainBackend for FakeBackend {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, SecretError> {
        let mut state = self.state.lock();
        state.read_calls += 1;
        if let Some(err) = state.read_error {
            return Err(err);
        }
        Ok(state
            .items
            .get(&(service.to_owned(), account.to_owned()))
            .cloned())
    }

    fn add(
        &self,
        service: &str,
        account: &str,
        _label: &str,
        secret: &[u8],
    ) -> Result<(), AddFailure> {
        let mut state = self.state.lock();
        if let Some(err) = state.add_error {
            return Err(AddFailure::Error(err));
        }
        let key = (service.to_owned(), account.to_owned());
        if state.items.contains_key(&key) {
            return Err(AddFailure::Duplicate);
        }
        state.items.insert(key, secret.to_vec());
        drop(state);
        Ok(())
    }

    fn update(
        &self,
        service: &str,
        account: &str,
        _label: &str,
        secret: &[u8],
    ) -> Result<(), UpdateFailure> {
        let mut state = self.state.lock();
        if let Some(err) = state.update_error {
            return Err(UpdateFailure::Error(err));
        }
        let key = (service.to_owned(), account.to_owned());
        if state.drop_before_update {
            state.drop_before_update = false;
            state.items.remove(&key);
            return Err(UpdateFailure::NotFound);
        }
        if !state.items.contains_key(&key) {
            return Err(UpdateFailure::NotFound);
        }
        state.items.insert(key, secret.to_vec());
        drop(state);
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), SecretError> {
        let mut state = self.state.lock();
        if let Some(err) = state.delete_error {
            return Err(err);
        }
        state
            .items
            .remove(&(service.to_owned(), account.to_owned()));
        drop(state);
        Ok(())
    }
}

#[test]
fn status_codes_map_to_explicit_secret_errors() {
    for status in [errSecUserCanceled, errSecAuthFailed, errSecNoAccessForItem] {
        assert_eq!(classify_status(status), SecretError::Denied, "{status}");
    }
    for status in [
        errSecInteractionNotAllowed,
        errSecInteractionRequired,
        errSecDataNotAvailable,
    ] {
        assert_eq!(classify_status(status), SecretError::Locked, "{status}");
    }
    for status in [
        errSecNotAvailable,
        errSecNoSuchKeychain,
        errSecInvalidKeychain,
        errSecNoDefaultKeychain,
        errSecNoStorageModule,
        errSecMissingEntitlement,
        errSecRestrictedAPI,
        errSecServiceNotAvailable,
    ] {
        assert_eq!(
            classify_status(status),
            SecretError::Unavailable,
            "{status}"
        );
    }
    for status in [errSecDecode, errSecInvalidData] {
        assert_eq!(classify_status(status), SecretError::Malformed, "{status}");
    }
    for status in [errSecReadOnly, errSecIO, errSecParam] {
        assert_eq!(classify_status(status), SecretError::Failed, "{status}");
    }
}

#[test]
fn fake_store_round_trips_updates_forgets_and_handles_empty_and_unicode() {
    let store = KeychainStore::new("com.arkex.app.test.fake", FakeBackend::default());
    let home = url("sftp://bob@NAS.local/home");
    let other_path = url("sftp://bob@nas.local/docs");
    let other_user = url("sftp://alice@nas.local/home");
    let other_port = url("sftp://bob@nas.local:2222/home");
    let other_scheme = url("https://bob@nas.local:22/home");
    let anon = url("https://nas.local/public");

    assert_eq!(store.load_secret(&home), Ok(None));
    assert_eq!(store.load_secret(&anon), Ok(None));
    assert_eq!(
        store.save_secret(&anon, "ignored"),
        Err(SecretError::Failed)
    );
    assert_eq!(store.forget_secret(&anon), Ok(()));

    store.save_secret(&home, "first-pässword-密碼-🔑").unwrap();
    assert_eq!(
        store.load_secret(&other_path),
        Ok(Some("first-pässword-密碼-🔑".to_owned()))
    );
    assert_eq!(store.load_secret(&other_user), Ok(None));
    assert_eq!(store.load_secret(&other_port), Ok(None));
    assert_eq!(store.load_secret(&other_scheme), Ok(None));

    // Existing entry updates in place and supports empty secrets.
    store.save_secret(&home, "").unwrap();
    assert_eq!(store.load_secret(&home), Ok(Some(String::new())));

    // Concurrent delete between add and update retries add once.
    store.backend.state.lock().drop_before_update = true;
    store.save_secret(&home, "recreated").unwrap();
    assert_eq!(store.load_secret(&home), Ok(Some("recreated".to_owned())));

    // Forget removes the entry and stays idempotent when missing.
    store.forget_secret(&home).unwrap();
    assert_eq!(store.load_secret(&home), Ok(None));
    store.forget_secret(&home).unwrap();
}

#[test]
fn fake_store_handles_malformed_utf8_and_suppresses_repeated_prompts() {
    let store = KeychainStore::new("com.arkex.app.test.errors", FakeBackend::default());
    let server = url("sftp://bob@nas.local/home");
    let peer = url("sftp://alice@nas.local/home");

    // Non-UTF-8 bytes report Malformed explicitly.
    store.backend.state.lock().items.insert(
        (
            "com.arkex.app.test.errors".to_owned(),
            arke_remote::creds::target_name(&server),
        ),
        vec![0xff, 0xfe, 0x80],
    );
    assert_eq!(store.load_secret(&server), Err(SecretError::Malformed));

    // Denied load suppresses repeated automatic prompts for that account only.
    store.backend.state.lock().read_calls = 0;
    store.backend.state.lock().read_error = Some(SecretError::Denied);
    assert_eq!(store.load_secret(&server), Err(SecretError::Denied));
    assert_eq!(store.load_secret(&server), Err(SecretError::Denied));
    assert_eq!(store.backend.state.lock().read_calls, 1);

    // Another account still queries normally.
    store.backend.state.lock().read_error = None;
    assert_eq!(store.load_secret(&peer), Ok(None));
    assert_eq!(store.backend.state.lock().read_calls, 2);

    // Explicit save clears the prior suppression for that account.
    store.save_secret(&server, "updated").unwrap();
    assert_eq!(store.load_secret(&server), Ok(Some("updated".to_owned())));
    assert_eq!(store.backend.state.lock().read_calls, 3);

    // Locked load suppresses retries until explicit forget clears it.
    store.backend.state.lock().read_error = Some(SecretError::Locked);
    assert_eq!(store.load_secret(&server), Err(SecretError::Locked));
    assert_eq!(store.load_secret(&server), Err(SecretError::Locked));
    assert_eq!(store.backend.state.lock().read_calls, 4);
    store.forget_secret(&server).unwrap();
    store.backend.state.lock().read_error = None;
    assert_eq!(store.load_secret(&server), Ok(None));
    assert_eq!(store.backend.state.lock().read_calls, 5);

    // Save/delete persistence errors propagate explicitly.
    store.backend.state.lock().add_error = Some(SecretError::Unavailable);
    assert_eq!(
        store.save_secret(&server, "pw"),
        Err(SecretError::Unavailable)
    );
    store.backend.state.lock().add_error = None;
    store.backend.state.lock().delete_error = Some(SecretError::Failed);
    assert_eq!(store.forget_secret(&server), Err(SecretError::Failed));
}

struct OwnedKeychain {
    keychain: CFRetained<SecKeychain>,
    _dir: tempfile::TempDir,
}

// SAFETY: `SecKeychainRef` is thread-safe in macOS Security.framework, and every call in tests
// serializes through the owning `parking_lot::Mutex`.
unsafe impl Send for OwnedKeychain {}

impl Drop for OwnedKeychain {
    fn drop(&mut self) {
        #[expect(
            deprecated,
            reason = "SecKeychainDelete cleans up the test's isolated disposable keychain file"
        )]
        // SAFETY: `self.keychain` is a valid SecKeychainRef created solely for this test.
        let _ = unsafe { SecKeychain::delete(Some(&self.keychain)) };
    }
}

struct IsolatedKeychain {
    inner: Mutex<OwnedKeychain>,
}

impl IsolatedKeychain {
    fn create() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("arke-keychain-test-")
            .tempdir()
            .unwrap();
        let path = dir.path().join("isolated.keychain-db");
        let c_path = CString::new(path.to_str().unwrap()).unwrap();
        let password = b"arke-isolated-fixture-key";
        let mut raw: *mut SecKeychain = null_mut();
        #[expect(
            deprecated,
            reason = "SecKeychainCreate makes a disposable file keychain without altering user keychains"
        )]
        // SAFETY: `c_path`, `password`, and `raw` are valid pointers for `SecKeychainCreate`.
        let status = unsafe {
            SecKeychain::create(
                NonNull::new(c_path.as_ptr().cast_mut()).unwrap(),
                u32::try_from(password.len()).unwrap(),
                password.as_ptr().cast::<c_void>(),
                false,
                None,
                NonNull::from(&mut raw),
            )
        };
        assert_eq!(
            status, errSecSuccess,
            "SecKeychainCreate failed with OSStatus {status}"
        );
        // SAFETY: `SecKeychainCreate` succeeded and returned an owned +1 retained SecKeychainRef.
        let keychain = unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) };
        Self {
            inner: Mutex::new(OwnedKeychain {
                keychain,
                _dir: dir,
            }),
        }
    }
}

impl KeychainBackend for IsolatedKeychain {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, SecretError> {
        let guard = self.inner.lock();
        sec_read(service, account, Some(&guard.keychain))
    }

    fn add(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), AddFailure> {
        let guard = self.inner.lock();
        sec_add(service, account, label, secret, Some(&guard.keychain))
    }

    fn update(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), UpdateFailure> {
        let guard = self.inner.lock();
        sec_update(service, account, label, secret, Some(&guard.keychain))
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), SecretError> {
        let guard = self.inner.lock();
        sec_delete(service, account, Some(&guard.keychain))
    }
}

fn fixture_service(tag: &str) -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    format!(
        "com.arkex.app.test.{tag}.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

#[test]
fn native_isolated_keychain_round_trips_updates_isolates_and_forgets() {
    let service = fixture_service("roundtrip");
    let store = KeychainStore::new(service, IsolatedKeychain::create());
    let sftp_home = url("sftp://bob@NAS.local/home");
    let sftp_other_path = url("sftp://bob@nas.local/projects");
    let sftp_other_user = url("sftp://alice@nas.local/home");
    let sftp_other_port = url("sftp://bob@nas.local:2222/home");
    let dav_same_host = url("https://bob@nas.local/dav");

    assert_eq!(store.load_secret(&sftp_home), Ok(None));

    // Add + read + path/host-case sharing + isolation across user/port/protocol.
    store
        .save_secret(&sftp_home, "first-pässword-密碼-🔑")
        .unwrap();
    store.save_secret(&dav_same_host, "dav-secret").unwrap();
    assert_eq!(
        store.load_secret(&sftp_other_path),
        Ok(Some("first-pässword-密碼-🔑".to_owned()))
    );
    assert_eq!(store.load_secret(&sftp_other_user), Ok(None));
    assert_eq!(store.load_secret(&sftp_other_port), Ok(None));
    assert_eq!(
        store.load_secret(&dav_same_host),
        Ok(Some("dav-secret".to_owned()))
    );

    // Update existing item in place: non-empty -> empty -> non-empty -> replacement.
    store.save_secret(&sftp_home, "").unwrap();
    assert_eq!(store.load_secret(&sftp_home), Ok(Some(String::new())));
    store.save_secret(&sftp_home, "passphrase-2").unwrap();
    assert_eq!(
        store.load_secret(&sftp_home),
        Ok(Some("passphrase-2".to_owned()))
    );
    store.save_secret(&sftp_home, "passphrase-3").unwrap();
    assert_eq!(
        store.load_secret(&sftp_home),
        Ok(Some("passphrase-3".to_owned()))
    );

    // Brand-new empty secret and transition from empty to non-empty.
    let new_empty = url("sftp://carol@nas.local/home");
    store.save_secret(&new_empty, "").unwrap();
    assert_eq!(store.load_secret(&new_empty), Ok(Some(String::new())));
    store.save_secret(&new_empty, "filled-after-empty").unwrap();
    assert_eq!(
        store.load_secret(&new_empty),
        Ok(Some("filled-after-empty".to_owned()))
    );
    store.forget_secret(&new_empty).unwrap();
    assert_eq!(store.load_secret(&new_empty), Ok(None));

    // Forget removes only the target entry and is idempotent on missing entries.
    store.forget_secret(&sftp_home).unwrap();
    assert_eq!(store.load_secret(&sftp_home), Ok(None));
    store.forget_secret(&sftp_home).unwrap();
    assert_eq!(
        store.load_secret(&dav_same_host),
        Ok(Some("dav-secret".to_owned()))
    );
}

#[test]
fn native_isolated_keychain_handles_malformed_utf8_bytes() {
    let service = fixture_service("malformed");
    let store = KeychainStore::new(service.clone(), IsolatedKeychain::create());
    let target = url("sftp://bob@nas.local/home");
    let account = arke_remote::creds::target_name(&target);
    store
        .backend
        .add(&service, &account, &account, &[0xff, 0xfe, 0x00, 0x80])
        .unwrap();
    assert_eq!(store.load_secret(&target), Err(SecretError::Malformed));
}

struct BlockingGate {
    target_account: String,
    result: SecretError,
    entered: flume::Sender<()>,
    release: flume::Receiver<()>,
}

struct BlockingBackend {
    items: Mutex<HashMap<(String, String), Vec<u8>>>,
    reads: Mutex<HashMap<String, usize>>,
    gate: Mutex<Option<BlockingGate>>,
}

impl BlockingBackend {
    fn new(
        target_account: String,
        result: SecretError,
    ) -> (Self, flume::Receiver<()>, flume::Sender<()>) {
        let (entered_tx, entered_rx) = flume::bounded(1);
        let (release_tx, release_rx) = flume::bounded(1);
        let backend = Self {
            items: Mutex::new(HashMap::new()),
            reads: Mutex::new(HashMap::new()),
            gate: Mutex::new(Some(BlockingGate {
                target_account,
                result,
                entered: entered_tx,
                release: release_rx,
            })),
        };
        (backend, entered_rx, release_tx)
    }

    fn read_count(&self, account: &str) -> usize {
        self.reads.lock().get(account).copied().unwrap_or(0)
    }
}

impl KeychainBackend for BlockingBackend {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, SecretError> {
        *self.reads.lock().entry(account.to_owned()).or_insert(0) += 1;
        let gate = {
            let mut slot = self.gate.lock();
            if slot.as_ref().is_some_and(|g| g.target_account == account) {
                slot.take()
            } else {
                None
            }
        };
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.recv();
            return Err(gate.result);
        }
        Ok(self
            .items
            .lock()
            .get(&(service.to_owned(), account.to_owned()))
            .cloned())
    }

    fn add(
        &self,
        service: &str,
        account: &str,
        _label: &str,
        secret: &[u8],
    ) -> Result<(), AddFailure> {
        let mut items = self.items.lock();
        let key = (service.to_owned(), account.to_owned());
        if items.contains_key(&key) {
            return Err(AddFailure::Duplicate);
        }
        items.insert(key, secret.to_vec());
        drop(items);
        Ok(())
    }

    fn update(
        &self,
        service: &str,
        account: &str,
        _label: &str,
        secret: &[u8],
    ) -> Result<(), UpdateFailure> {
        let mut items = self.items.lock();
        let key = (service.to_owned(), account.to_owned());
        if !items.contains_key(&key) {
            return Err(UpdateFailure::NotFound);
        }
        items.insert(key, secret.to_vec());
        drop(items);
        Ok(())
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), SecretError> {
        self.items
            .lock()
            .remove(&(service.to_owned(), account.to_owned()));
        Ok(())
    }
}

#[test]
fn blocking_old_denied_read_cannot_suppress_after_explicit_save() {
    let target = url("sftp://bob@nas.local/home");
    let account = arke_remote::creds::target_name(&target);
    let (backend, entered, release) = BlockingBackend::new(account, SecretError::Denied);
    let store = std::sync::Arc::new(KeychainStore::new("com.arkex.app.test.r1.save", backend));

    let reader_store = std::sync::Arc::clone(&store);
    let reader_url = target.clone();
    let reader = std::thread::spawn(move || reader_store.load_secret(&reader_url));
    entered.recv().unwrap();

    // Explicit save completes while the older lookup is still blocked in backend I/O.
    store.save_secret(&target, "fresh-secret").unwrap();
    release.send(()).unwrap();
    assert_eq!(reader.join().unwrap(), Err(SecretError::Denied));

    // The late Denied from the stale read must not suppress loading the new credential.
    assert_eq!(
        store.load_secret(&target),
        Ok(Some("fresh-secret".to_owned()))
    );
}

#[test]
fn concurrent_initial_denied_reads_prompt_once_and_keep_other_accounts_independent() {
    let target = url("sftp://bob@nas.local/home");
    let other = url("sftp://alice@nas.local/home");
    let account = arke_remote::creds::target_name(&target);
    let (backend, entered, release) = BlockingBackend::new(account.clone(), SecretError::Denied);
    let store = std::sync::Arc::new(KeychainStore::new(
        "com.arkex.app.test.r1.singleflight",
        backend,
    ));

    let s1 = std::sync::Arc::clone(&store);
    let u1 = target.clone();
    let t1 = std::thread::spawn(move || s1.load_secret(&u1));
    entered.recv().unwrap();

    let (t2_ready_tx, t2_ready_rx) = flume::bounded(1);
    let s2 = std::sync::Arc::clone(&store);
    let u2 = target;
    let t2 = std::thread::spawn(move || {
        let _ = t2_ready_tx.send(());
        s2.load_secret(&u2)
    });
    t2_ready_rx.recv().unwrap();

    // Unrelated account remains unblocked while `target` is in flight.
    store.save_secret(&other, "alice-pw").unwrap();
    assert_eq!(store.load_secret(&other), Ok(Some("alice-pw".to_owned())));

    release.send(()).unwrap();
    assert_eq!(t1.join().unwrap(), Err(SecretError::Denied));
    assert_eq!(t2.join().unwrap(), Err(SecretError::Denied));
    assert_eq!(store.backend.read_count(&account), 1);
}

#[test]
fn blocking_old_locked_read_cannot_suppress_after_forget_and_retry() {
    let target = url("sftp://bob@nas.local/home");
    let account = arke_remote::creds::target_name(&target);
    let (backend, entered, release) = BlockingBackend::new(account.clone(), SecretError::Locked);
    let store = std::sync::Arc::new(KeychainStore::new("com.arkex.app.test.r1.forget", backend));

    let reader_store = std::sync::Arc::clone(&store);
    let reader_url = target.clone();
    let reader = std::thread::spawn(move || reader_store.load_secret(&reader_url));
    entered.recv().unwrap();

    store.forget_secret(&target).unwrap();
    release.send(()).unwrap();
    assert_eq!(reader.join().unwrap(), Err(SecretError::Locked));

    // Next load must query backend cleanly rather than staying suppressed.
    assert_eq!(store.load_secret(&target), Ok(None));
    assert_eq!(store.backend.read_count(&account), 2);
}
