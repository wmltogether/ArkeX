//! Bounded, process-local replay. Restarting or losing watch coverage invalidates old cursors.

use arke_core::journal::{Change, Cursor};
use std::collections::VecDeque;

pub(super) const KEPT: usize = 50_000;

pub(super) struct Log {
    epoch: u64,
    next: i64,
    records: VecDeque<Change>,
    pub available: bool,
    pub invalidations: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Since {
    Lost,
    Changes(Vec<Change>, Cursor),
}

impl Log {
    pub(super) fn new() -> Self {
        // SAFETY: arc4random has no preconditions and is provided by the system on macOS.
        let high = unsafe { libc::arc4random() };
        // SAFETY: as above; two calls provide a process epoch without any state file.
        let low = unsafe { libc::arc4random() };
        Self {
            epoch: (u64::from(high) << 32) | u64::from(low),
            next: 1,
            records: VecDeque::new(),
            available: false,
            invalidations: 0,
        }
    }

    pub(super) fn cursor(&self) -> Cursor {
        Cursor {
            journal: self.epoch,
            usn: self.next,
        }
    }

    pub(super) fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.next = 1;
        self.records.clear();
        self.available = false;
        self.invalidations = self.invalidations.wrapping_add(1);
    }

    pub(super) fn push(&mut self, change: Change) {
        if !self.available {
            return;
        }
        if self.next == i64::MAX {
            self.invalidate();
            return;
        }
        self.records.push_back(change);
        self.next += 1;
        while self.records.len() > KEPT {
            self.records.pop_front();
        }
    }

    #[expect(
        clippy::cast_possible_wrap,
        reason = "the replay queue and each batch are bounded by KEPT"
    )]
    pub(super) fn since(&self, from: Cursor, root: &std::path::Path, limit: usize) -> Since {
        let first = self.next - self.records.len() as i64;
        if !self.available || from.journal != self.epoch || from.usn < first || from.usn > self.next
        {
            return Since::Lost;
        }
        let start = (from.usn - first) as usize;
        let taken = (self.records.len() - start).min(limit);
        let next = from.usn + taken as i64;
        let changes = self
            .records
            .range(start..start + taken)
            .filter(|change| change.path.starts_with(root))
            .cloned()
            .collect();
        Since::Changes(
            changes,
            Cursor {
                journal: self.epoch,
                usn: next,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eviction_and_coverage_loss_invalidate_old_positions() {
        let mut log = Log::new();
        log.available = true;
        let cursor = log.cursor();
        for _ in 0..=KEPT {
            log.push(Change {
                path: "/home/file".into(),
                moved_in: true,
            });
        }
        assert!(matches!(
            log.since(cursor, std::path::Path::new("/home"), 10),
            Since::Lost
        ));
        let oldest = Cursor {
            usn: cursor.usn + 1,
            ..cursor
        };
        assert!(matches!(
            log.since(oldest, std::path::Path::new("/home"), 1),
            Since::Changes(changes, next) if changes.len() == 1 && next.usn == oldest.usn + 1
        ));
        let current = log.cursor();
        log.invalidate();
        assert!(matches!(
            log.since(current, std::path::Path::new("/home"), 10),
            Since::Lost
        ));
        log.available = true;
        assert_ne!(log.cursor().journal, current.journal);
    }

    #[test]
    #[expect(clippy::panic, reason = "invalid test cursors must stop the test")]
    fn queries_keep_cursor_windows_independent_of_root_filtering() {
        let mut log = Log::new();
        log.available = true;
        let start = log.cursor();
        let root = std::path::Path::new("/home");
        assert_eq!(log.since(start, root, 1), Since::Changes(Vec::new(), start));
        for path in ["/other/file", "/home/a", "/home/b"] {
            log.push(Change {
                path: path.into(),
                moved_in: false,
            });
        }
        let Since::Changes(changes, next) = log.since(start, root, 1) else {
            panic!("valid cursor")
        };
        assert!(changes.is_empty());
        assert_eq!(next.usn, start.usn + 1);
        let Since::Changes(changes, end) = log.since(next, root, 10) else {
            panic!("valid cursor")
        };
        assert_eq!(
            changes.iter().map(|c| c.path.as_path()).collect::<Vec<_>>(),
            [root.join("a"), root.join("b")]
        );
        assert_eq!(end, log.cursor());
        assert_eq!(log.since(end, root, 1), Since::Changes(Vec::new(), end));
        assert_eq!(log.since(start, root, 0), Since::Changes(Vec::new(), start));
        assert_eq!(
            log.since(
                Cursor {
                    usn: end.usn + 1,
                    ..end
                },
                root,
                1
            ),
            Since::Lost
        );
        assert_eq!(
            log.since(
                Cursor {
                    journal: end.journal.wrapping_add(1),
                    ..end
                },
                root,
                1
            ),
            Since::Lost
        );
    }

    #[test]
    fn unavailable_and_exhausted_logs_do_not_accept_changes() {
        let mut log = Log::new();
        let initial = log.cursor();
        log.push(Change {
            path: "/home/file".into(),
            moved_in: false,
        });
        assert_eq!(log.cursor(), initial);
        log.available = true;
        log.next = i64::MAX;
        let last = log.cursor();
        log.push(Change {
            path: "/home/file".into(),
            moved_in: false,
        });
        assert!(!log.available);
        assert!(log.records.is_empty());
        assert_ne!(log.cursor().journal, last.journal);
        assert_eq!(log.cursor().usn, 1);
    }
}
