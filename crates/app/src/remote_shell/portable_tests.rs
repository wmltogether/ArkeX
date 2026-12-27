// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use arke_remote::mtp::{Access, Device, Object, Portable, WriteFailure};
use std::io::Write;

struct FileDevice {
    root: PathBuf,
    fail_upload: bool,
    uncertain_rename: bool,
    typed_unsupported: bool,
}

impl FileDevice {
    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path.trim_start_matches('/'))
    }
}

impl Portable for FileDevice {
    fn devices(&self) -> Result<Vec<Device>, RemoteError> {
        Ok(Vec::new())
    }
    fn list(&self, key: &str, path: &str) -> Result<Vec<Object>, RemoteError> {
        std::fs::read_dir(self.path(path))?
            .map(|entry| {
                let entry = entry?;
                self.stat(
                    key,
                    &format!("{path}/{}", entry.file_name().to_str().unwrap()),
                )
            })
            .collect()
    }
    fn stat(&self, _: &str, path: &str) -> Result<Object, RemoteError> {
        let path = self.path(path);
        let meta = std::fs::metadata(&path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                RemoteError::NotFound
            } else {
                error.into()
            }
        })?;
        Ok(Object {
            name: path.file_name().unwrap().to_str().unwrap().into(),
            is_folder: meta.is_dir(),
            size: meta.len(),
            modified: meta.modified().ok(),
        })
    }
    fn read(
        &self,
        _: &str,
        path: &str,
        out: &mut dyn Write,
        _: u64,
        sink: &dyn TransferSink,
    ) -> Result<u64, RemoteError> {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        Ok(std::io::copy(
            &mut std::fs::File::open(self.path(path))?,
            out,
        )?)
    }
    fn write(
        &self,
        _: &str,
        path: &str,
        input: &mut dyn std::io::Read,
        file_info: arke_remote::mtp::NewFile,
        sink: &dyn TransferSink,
    ) -> Result<u64, WriteFailure> {
        if self.fail_upload || sink.cancelled() {
            return Err(WriteFailure::before(RemoteError::Cancelled));
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path(path))
            .map_err(|error| WriteFailure::before(error.into()))?;
        let copied =
            std::io::copy(input, &mut file).map_err(|error| WriteFailure::after(error.into()))?;
        assert_eq!(copied, file_info.len);
        Ok(copied)
    }
    fn access(&self, _: &str, _: &str) -> Result<Access, RemoteError> {
        Ok(Access::ALL)
    }
    fn create_folder(&self, _: &str, path: &str) -> Result<(), RemoteError> {
        Ok(std::fs::create_dir(self.path(path))?)
    }
    fn delete(&self, _: &str, path: &str) -> Result<(), RemoteError> {
        Ok(std::fs::remove_file(self.path(path))?)
    }
    fn move_into(&self, _: &str, _: &str, _: &str) -> Result<(), RemoteError> {
        if self.uncertain_rename {
            Err(RemoteError::Lost)
        } else {
            Err(RemoteError::Unsupported)
        }
    }
    fn rename(&self, _: &str, _: &str, _: &str) -> Result<(), RemoteError> {
        if self.uncertain_rename {
            Err(RemoteError::Lost)
        } else if self.typed_unsupported {
            Err(RemoteError::Unsupported)
        } else {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
        }
    }
}

#[test]
fn keep_both_move_falls_back_only_after_an_unsupported_rename() {
    for (fail_upload, uncertain_rename, typed_unsupported) in [
        (false, false, false),
        (false, false, true),
        (true, false, false),
        (false, true, false),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("device");
        std::fs::create_dir_all(root.join("Internal/source")).unwrap();
        std::fs::create_dir(root.join("Internal/dest")).unwrap();
        let original = root.join("Internal/source/report.txt");
        std::fs::write(&original, b"original").unwrap();
        std::fs::write(root.join("Internal/dest/report.txt"), b"existing").unwrap();
        let remotes = test_remotes_with(
            Arc::new(FileDevice {
                root: root.clone(),
                fail_upload,
                uncertain_rename,
                typed_unsupported,
            }),
            fixture.path().join("cache"),
        );
        let shell = RemoteShell::new(Arc::new(crate::tests::FakeShell::default()), remotes);
        let source = PathBuf::from("mtp://fixture/Internal/source/report.txt");
        let dest = PathBuf::from("mtp://fixture/Internal/dest");
        let mut op = SettledOp::unchecked(FileOp::Move {
            sources: vec![source.clone()],
            dest: dest.clone(),
        });
        op.items = vec![Placed {
            source,
            folder: dest,
            landing: Landing::Renamed("report (2).txt".into()),
        }];
        let result = shell.transfer(&op, None, &Arc::new(OpProgress::default()));
        let target = root.join("Internal/dest/report (2).txt");
        if fail_upload || uncertain_rename {
            assert!(result.is_err());
            assert_eq!(std::fs::read(original).unwrap(), b"original");
            assert!(!target.exists());
        } else {
            result.unwrap();
            assert!(!original.exists());
            assert_eq!(std::fs::read(target).unwrap(), b"original");
        }
        assert_eq!(
            std::fs::read(root.join("Internal/dest/report.txt")).unwrap(),
            b"existing"
        );
    }
}

#[test]
fn camera_and_iphone_read_only_capabilities_refuse_changes_before_work_begins() {
    use arke_core::remote::Scheme;
    use arke_remote::testing_mtp::{FakeDevices, Node};
    for scheme in [Scheme::Ptp, Scheme::Afc] {
        let cache = tempfile::tempdir().unwrap();
        let devices = Arc::new(FakeDevices::default());
        devices.plug_with_scheme(
            scheme,
            "owned",
            "Owned device",
            Node::folder([("DCIM", Node::folder([]))]),
        );
        devices.set_access("owned", Access::default());
        let remotes =
            test_remotes_with(Arc::<FakeDevices>::clone(&devices), cache.path().to_owned());
        let source = PathBuf::from(format!("{}://owned/DCIM/photo.jpg", scheme.as_str()));
        let folder = PathBuf::from(format!("{}://owned/DCIM", scheme.as_str()));
        for op in [
            FileOp::Copy {
                sources: vec![cache.path().join("file")],
                dest: folder,
            },
            FileOp::Move {
                sources: vec![source.clone()],
                dest: cache.path().to_owned(),
            },
            FileOp::Rename {
                path: source,
                new_name: "renamed.jpg".into(),
            },
        ] {
            assert!(matches!(
                phone::refused(&remotes, &op),
                Some(ShellError::Remote(RemoteError::ReadOnly))
            ));
        }
        assert!(devices.journal().is_empty());
    }
}
