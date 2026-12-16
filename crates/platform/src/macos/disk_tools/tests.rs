//! Exercises only a disk image created by this test, never an existing user disk.
use super::*;
use objc2_foundation::NSArray;

struct Image(String);
impl Image {
    fn detach(&mut self) {
        let result = Command::new("/usr/bin/hdiutil")
            .args(["detach", &self.0])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        assert!(
            result.is_ok_and(|status| status.success()),
            "owned disk image must detach normally"
        );
        self.0.clear();
    }
}
impl Drop for Image {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let _ = Command::new("/usr/bin/hdiutil")
                .args(["detach", &self.0])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}
fn attachment(bytes: &[u8]) -> String {
    autoreleasepool(|_| {
        let data = NSData::with_bytes(bytes);
        // SAFETY: No format pointer is written; Foundation validates the immutable plist.
        let result = unsafe {
            NSPropertyListSerialization::propertyListWithData_options_format_error(
                &data,
                NSPropertyListMutabilityOptions::Immutable,
                std::ptr::null_mut(),
            )
        }
        .unwrap();
        let dict = result.downcast::<NSDictionary>().unwrap();
        let entities = dict
            .objectForKey(&NSString::from_str("system-entities"))
            .unwrap()
            .downcast::<NSArray>()
            .unwrap();
        let first = entities
            .firstObject()
            .unwrap()
            .downcast::<NSDictionary>()
            .unwrap();
        first
            .objectForKey(&NSString::from_str("dev-entry"))
            .unwrap()
            .downcast::<NSString>()
            .unwrap()
            .to_string()
    })
}

#[test]
#[ignore = "requires hdiutil to attach an owned temporary APFS disk image"]
fn owned_disk_image_mount_check_repair_and_remount() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join(".arkex-native-disk-fixture"),
        b"ArkeX owned native disk fixture v1",
    )
    .unwrap();
    if let Some(manifest) = std::env::var_os("ARKEX_TEST_DISK_MANIFEST") {
        std::fs::write(manifest, temp.path().as_os_str().as_encoded_bytes()).unwrap();
    }
    let image = temp.path().join("owned.dmg");
    let mount = temp.path().join("mount");
    std::fs::create_dir(&mount).unwrap();
    let created = Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-size",
            "64m",
            "-fs",
            "APFS",
            "-volname",
            "ArkeXOwnedFixture",
        ])
        .arg(&image)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(created.success());
    let attached = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-plist", "-nobrowse", "-mountpoint"])
        .arg(&mount)
        .arg(&image)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(attached.status.success());
    let mut image = Image(attachment(&attached.stdout));
    let mounted = volume(&mount).unwrap().unwrap();
    assert!(mounted.actions.contains(&Action::Unmount));
    assert!(!mounted.actions.contains(&Action::Repair));
    let checked = perform(&mounted, Action::Check).unwrap();
    assert_eq!(checked.identity, mounted.identity);
    let unmounted = perform(&checked, Action::Unmount).unwrap();
    assert!(unmounted.mount_point.is_none());
    assert!(unmounted.actions.contains(&Action::Mount));
    assert!(unmounted.actions.contains(&Action::Repair));
    let repaired = perform(&unmounted, Action::Repair).unwrap();
    let remounted = perform(&repaired, Action::Mount).unwrap();
    assert!(remounted.mount_point.as_ref().unwrap().is_dir());
    let mut stale = remounted;
    stale.identity = "replacement-fixture".into();
    assert!(matches!(
        perform(&stale, Action::Unmount),
        Err(Error::Changed)
    ));
    assert!(volume(temp.path()).unwrap().is_none());
    image.detach();
}
