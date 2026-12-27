// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use crate::platform::search_service::Version;
use arke_core::fake::FakeFs;
use gpui::TestAppContext;
use std::path::Path;
use std::time::{Duration, Instant};

struct Fixture {
    fs: Arc<FakeFs>,
    global: Entity<GlobalSearch>,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let fs = FakeFs::new();
        fs.insert_dir("/fixture", Vec::new());
        fs.hang("/fixture");
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |settings, cx| {
                settings.update(|settings| settings.global_search = true, cx);
            });
        });
        let global = cx.update(|cx| {
            GlobalSearch::init(
                Arc::clone(&fs) as Arc<dyn Fs>,
                Arc::new(crate::platform::SystemShell),
                Roots::Fixed(vec![PathBuf::from("/fixture")]),
                None,
                cx,
            )
        });
        let fixture = Self { fs, global };
        fixture.wait(cx, |global| {
            global.service.is_some() && global.status.scanning.is_some()
        });
        fixture.global.update(cx, |global, _| {
            let generation = global.service_registration.begin_probe().unwrap();
            global.service_registration.complete(
                generation,
                Ok(Info {
                    state: State::Enabled,
                    version: Version::Bundled,
                }),
            );
            global
                .service_registration
                .observe_journal(true, Some(false));
        });
        fixture
    }

    fn wait(&self, cx: &mut TestAppContext, ready: impl Fn(&GlobalSearch) -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            if self.global.read_with(cx, |global, _| ready(global)) {
                return;
            }
            assert!(
                Instant::now() < until,
                "the asynchronous index did not reach the expected state"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn service(&self, cx: &TestAppContext) -> Arc<IndexSet> {
        self.global
            .read_with(cx, |global, _| global.service.clone().unwrap())
    }

    fn observe(&self, cx: &mut TestAppContext) -> flume::Sender<bool> {
        let (sender, receiver) = flume::unbounded();
        self.global.update(cx, |global, cx| {
            global.watch_journal_ready_events(receiver, cx);
        });
        sender
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.fs.release(Path::new("/fixture"));
    }
}

#[gpui::test]
fn a_bundled_journal_that_becomes_ready_replaces_a_still_scanning_source_once(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let original = fixture.service(cx);
    let probes = fixture.observe(cx);
    for ready in [false, false] {
        probes.send(ready).unwrap();
        cx.run_until_parked();
        assert!(Arc::ptr_eq(&original, &fixture.service(cx)));
    }
    probes.send(true).unwrap();
    fixture.wait(cx, |global| {
        global
            .service
            .as_ref()
            .is_some_and(|service| !Arc::ptr_eq(&original, service))
    });
    let switched = fixture.service(cx);
    fixture.wait(cx, |global| global.status.scanning.is_some());
    assert!(!fixture.global.read_with(cx, |global, _| global.status.live));
    let probes = fixture.observe(cx);
    for ready in [true, true] {
        probes.send(ready).unwrap();
        cx.run_until_parked();
        assert!(Arc::ptr_eq(&switched, &fixture.service(cx)));
    }
}

#[gpui::test]
fn a_late_ready_event_cannot_interrupt_a_newer_setup(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx);
    let original = fixture.service(cx);
    let probes = fixture.observe(cx);
    fixture.global.update(cx, |global, _| {
        global.service_registration.begin_setup().unwrap();
    });
    probes.send(true).unwrap();
    cx.run_until_parked();
    assert!(Arc::ptr_eq(&original, &fixture.service(cx)));
    assert!(
        fixture
            .global
            .read_with(cx, |global, _| global.service_busy())
    );
}

#[gpui::test]
fn an_index_without_an_authoritative_startup_sample_adopts_a_ready_journal(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx);
    let original = fixture.service(cx);
    fixture
        .global
        .update(cx, |global, _| global.service_registration.reset_journal());
    let probes = fixture.observe(cx);
    probes.send(true).unwrap();
    fixture.wait(cx, |global| {
        global
            .service
            .as_ref()
            .is_some_and(|service| !Arc::ptr_eq(&original, service))
    });
}
