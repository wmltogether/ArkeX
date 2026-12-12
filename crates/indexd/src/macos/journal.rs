//! Bounded, process-local replay. Restarting or losing watch coverage invalidates old cursors.

use arke_core::journal::{Change, Cursor};
use std::collections::VecDeque;

pub(super) const KEPT: usize = 50_000;

pub(super) struct Log {
    epoch: u64,
    next: i64,
    records: VecDeque<(i64, Change)>,
    pub available: bool,
    pub invalidations: u64,
}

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
        self.records.push_back((self.next, change));
        self.next += 1;
        while self.records.len() > KEPT {
            self.records.pop_front();
        }
    }

    pub(super) fn since(&self, from: Cursor, root: &std::path::Path, limit: usize) -> Since {
        let first = self
            .records
            .front()
            .map_or(self.next, |(sequence, _)| *sequence);
        if !self.available || from.journal != self.epoch || from.usn < first || from.usn > self.next
        {
            return Since::Lost;
        }
        let mut next = from.usn;
        let changes = self
            .records
            .iter()
            .filter(|(sequence, _)| *sequence >= from.usn)
            .take(limit)
            .filter_map(|(sequence, change)| {
                next = sequence + 1;
                change.path.starts_with(root).then(|| change.clone())
            })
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
        let current = log.cursor();
        log.invalidate();
        assert!(matches!(
            log.since(current, std::path::Path::new("/home"), 10),
            Since::Lost
        ));
        log.available = true;
        assert_ne!(log.cursor().journal, current.journal);
    }
}
