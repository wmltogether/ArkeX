// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native search visibility and selective exact-query candidates.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use nucleo::chars;

use super::{
    Index, Matching, NameHit, NameMatches, WORK, Work, entry_score, pool_entry, scan_pool,
};

#[derive(Default)]
pub(super) struct SystemMetadata {
    paths: crate::entry::macos::SystemPaths,
    nodes: HashMap<u32, bool>,
}

impl SystemMetadata {
    pub(super) fn clear(&mut self) {
        self.paths.clear();
        self.nodes.clear();
    }

    pub(super) fn hidden(
        &mut self,
        index: &Index,
        mut id: u32,
        moved: Option<&crate::index::Delta>,
    ) -> bool {
        if let Some(delta) = moved {
            let mut gid = if index.base.is_some() {
                delta.global(id)
            } else {
                id
            };
            while let Some(look) = delta.look_now(gid) {
                let parent = delta.parent_of(gid);
                let root = parent == crate::index::NO_PARENT;
                if (root || crate::entry::macos::is_system_component(look.name))
                    && *self
                        .nodes
                        .entry(gid)
                        .or_insert_with(|| self.paths.contains(&delta.path_of(gid)))
                {
                    return true;
                }
                if root {
                    break;
                }
                gid = parent;
            }
            return false;
        }
        while let Some(node) = index.nodes.get(id as usize) {
            let root = node.parent() == crate::index::NO_PARENT;
            if (root || crate::entry::macos::is_system_component(index.name(node)))
                && *self
                    .nodes
                    .entry(id)
                    .or_insert_with(|| self.paths.contains(&index.path_of(id)))
            {
                return true;
            }
            if root {
                break;
            }
            id = node.parent();
        }
        false
    }
}

const RADIX: usize = 36;
const GRAMS: usize = RADIX * RADIX * RADIX;
const MISSING: u32 = u32::MAX;
const DENSE: u32 = u32::MAX - 1;

#[derive(Debug)]
pub(in crate::index) struct Trigrams {
    ids: Box<[u32]>,
    unicode: HashMap<u32, u32>,
    postings: Vec<Postings>,
}

#[derive(Debug, Default)]
struct Postings {
    deltas: Vec<u8>,
    last_slot: u32,
    len: u32,
}

impl Postings {
    fn push(&mut self, offset: u32) {
        // Name pool offsets are four-byte aligned.
        let slot = offset / 4;
        if self.len > 0 && slot == self.last_slot {
            return;
        }
        let mut delta = slot - self.last_slot;
        while delta >= 128 {
            self.deltas.push((delta as u8 & 127) | 128);
            delta >>= 7;
        }
        self.deltas.push(delta as u8);
        self.last_slot = slot;
        self.len += 1;
    }

    #[expect(
        clippy::expect_used,
        reason = "posting deltas are encoded entirely by push"
    )]
    fn offsets(&self) -> impl Iterator<Item = u32> + '_ {
        let mut bytes = self.deltas.iter().copied();
        let mut slot = 0;
        std::iter::from_fn(move || {
            let mut byte = bytes.next()?;
            let mut delta = u32::from(byte & 127);
            let mut shift = 7;
            while byte & 128 != 0 {
                byte = bytes.next().expect("complete posting delta");
                delta |= u32::from(byte & 127) << shift;
                shift += 7;
            }
            slot += delta;
            Some(slot * 4)
        })
    }
}

fn grams(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.as_bytes()
        .windows(3)
        .filter(|bytes| {
            bytes
                .iter()
                .all(|b| !b.is_ascii() || b.is_ascii_alphanumeric())
        })
        .map(|bytes| {
            u32::from(bytes[0].to_ascii_lowercase()) << 16
                | u32::from(bytes[1].to_ascii_lowercase()) << 8
                | u32::from(bytes[2].to_ascii_lowercase())
        })
}

fn ascii_gram(key: u32) -> Option<usize> {
    let mut gram = 0;
    for byte in [(key >> 16) as u8, (key >> 8) as u8, key as u8] {
        let digit = match byte {
            b @ b'a'..=b'z' => usize::from(b - b'a'),
            b @ b'0'..=b'9' => usize::from(b - b'0') + 26,
            _ => return None,
        };
        gram = gram * RADIX + digit;
    }
    Some(gram)
}

impl Trigrams {
    #[expect(
        clippy::expect_used,
        clippy::unwrap_in_result,
        reason = "Index validates name pool boundaries before queries"
    )]
    fn build(pool: &str, names: usize, cancelled: &dyn Fn() -> bool) -> Option<Self> {
        let mut result = Self {
            ids: vec![MISSING; GRAMS].into_boxed_slice(),
            unicode: HashMap::new(),
            postings: Vec::new(),
        };
        let mut at = 0;
        let mut text = String::new();
        while at < pool.len() {
            if cancelled() {
                return None;
            }
            let entry = pool_entry(pool, at).expect("validated name pool");
            let offset = u32::try_from(at).expect("name offsets fit in index nodes");
            for spelling in std::iter::once(entry.name).chain(entry.spelled.texts()) {
                result.index_text(spelling, offset, names / 8, &mut text);
            }
            at = entry.next;
        }
        for list in &mut result.postings {
            list.deltas.shrink_to_fit();
        }
        result.postings.shrink_to_fit();
        result.unicode.shrink_to_fit();
        (!cancelled()).then_some(result)
    }

    fn index_text(&mut self, text: &str, offset: u32, limit: usize, buffer: &mut String) {
        if text.is_ascii() {
            self.index_grams(text, offset, limit);
            return;
        }
        buffer.clear();
        buffer.extend(chars::graphemes(text).map(chars::to_lower_case));
        self.index_grams(buffer, offset, limit);
        // Smart normalization may be disabled by accented input; keep both matcher forms.
        if chars::graphemes(text).any(|c| chars::normalize(c) != c) {
            buffer.clear();
            buffer
                .extend(chars::graphemes(text).map(|c| chars::to_lower_case(chars::normalize(c))));
            self.index_grams(buffer, offset, limit);
        }
    }

    fn index_grams(&mut self, text: &str, offset: u32, limit: usize) {
        for key in grams(text) {
            let id = match ascii_gram(key) {
                Some(gram) => &mut self.ids[gram],
                None => self.unicode.entry(key).or_insert(MISSING),
            };
            if *id == DENSE {
                continue;
            }
            if *id == MISSING {
                *id = self.postings.len() as u32;
                self.postings.push(Postings::default());
            }
            let list = &mut self.postings[*id as usize];
            list.push(offset);
            if list.len as usize > limit {
                list.deltas = Vec::new();
                *id = DENSE;
            }
        }
    }

    fn candidates(&self, literal: &str, cancelled: &dyn Fn() -> bool) -> Option<Vec<u32>> {
        let empty = Postings::default();
        let smallest = grams(literal)
            .filter_map(|key| {
                let id = ascii_gram(key).map_or_else(
                    || self.unicode.get(&key).copied().unwrap_or(MISSING),
                    |gram| self.ids[gram],
                );
                match id {
                    DENSE => None,
                    MISSING => Some(&empty),
                    id => Some(&self.postings[id as usize]),
                }
            })
            .min_by_key(|list| list.len)?;
        if cancelled() {
            return None;
        }
        let mut offsets = Vec::with_capacity(smallest.len as usize);
        for (i, offset) in smallest.offsets().enumerate() {
            if i.is_multiple_of(1024) && cancelled() {
                return None;
            }
            offsets.push(offset);
        }
        Some(offsets)
    }

    pub(in crate::index) fn heap_bytes(&self) -> usize {
        size_of_val(&*self.ids)
            + self.postings.capacity() * size_of::<Postings>()
            + self
                .postings
                .iter()
                .map(|list| list.deltas.capacity())
                .sum::<usize>()
            + self.unicode.capacity() * (size_of::<(u32, u32)>() + 1)
    }
}

impl Index {
    fn name_candidates(&self, cancelled: &dyn Fn() -> bool) -> Option<&Trigrams> {
        if let Some(trigrams) = self.trigrams.get() {
            Some(trigrams)
        } else {
            let built = Trigrams::build(&self.names, self.name_count, cancelled)?;
            Some(self.trigrams.get_or_init(|| built))
        }
    }

    pub(crate) fn prepare_name_candidates(&self, cancel: &AtomicBool) -> bool {
        let cancelled = || cancel.load(Ordering::Relaxed);
        !cancelled() && self.name_candidates(&cancelled).is_some() && !cancelled()
    }
}

#[expect(
    clippy::expect_used,
    reason = "posting offsets refer to the validated immutable name pool"
)]
pub(super) fn match_names(
    index: &Index,
    matching: &Matching<'_>,
    threads: usize,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<NameMatches> {
    // Delta item indexes stay small and grow as changes arrive; keep trigram caches on immutable
    // main indexes only.
    if index.base.is_some() {
        return None;
    }
    let literal = matching.exact_literal?;
    if literal.len() < 3
        || !literal
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || (!c.is_ascii() && !c.is_whitespace()))
        || cancelled()
    {
        return None;
    }
    let trigrams = index.name_candidates(cancelled)?;
    let folded;
    let literal = if literal.is_ascii() {
        literal
    } else {
        folded = chars::graphemes(literal)
            .map(chars::to_lower_case)
            .collect::<String>();
        &folded
    };
    let offsets = trigrams.candidates(literal, cancelled)?;
    let pattern = matching.pattern?;
    let bits: Vec<_> = (0..(index.names.len() / 4 + 1).div_ceil(64))
        .map(|_| AtomicU64::new(0))
        .collect();
    let chunks: Vec<_> = offsets.chunks(1024).collect();
    let next = AtomicUsize::new(0);
    let found = parking_lot::Mutex::new(Vec::new());
    let worker = || {
        WORK.with_borrow_mut(|slot| {
            let work = slot.get_or_insert_with(Work::new);
            let mut mine = Vec::new();
            loop {
                let k = next.fetch_add(1, Ordering::Relaxed);
                let Some(chunk) = chunks.get(k).filter(|_| !cancelled()) else {
                    break;
                };
                let mut hits = Vec::new();
                for &offset in *chunk {
                    let entry =
                        pool_entry(&index.names, offset as usize).expect("indexed name offset");
                    if let Some(score) = entry_score(matching.needle, pattern, &entry, work) {
                        let slot = (offset / 4) as usize;
                        bits[slot / 64].fetch_or(1 << (slot % 64), Ordering::Relaxed);
                        hits.push(NameHit {
                            score,
                            len: entry.name.len() as u16,
                            excluded: false,
                        });
                    }
                }
                mine.push((k, hits));
            }
            found.lock().extend(mine);
        });
    };
    let threads = threads.clamp(1, chunks.len().max(1));
    match scan_pool().filter(|_| threads > 1) {
        Some(pool) => pool.scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|_| worker());
            }
        }),
        None => worker(),
    }
    let mut found = found.into_inner();
    found.sort_unstable_by_key(|(k, _)| *k);
    (!cancelled())
        .then(|| NameMatches::new(bits.into_iter().map(AtomicU64::into_inner).collect(), found))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_construction_does_not_publish_partial_postings() {
        let mut index = Index::default();
        for i in 0..1000 {
            index.push(crate::index::NO_PARENT, &format!("name-{i}"), 0, 0, 0);
        }
        let calls = std::cell::Cell::new(0);
        assert!(
            Trigrams::build(&index.names, index.name_count, &|| {
                calls.set(calls.get() + 1);
                calls.get() > 100
            })
            .is_none()
        );
        let postings = Trigrams::build(&index.names, index.name_count, &|| false).unwrap();
        assert!(postings.candidates("name", &|| false).is_none());
        assert_eq!(postings.candidates("missing", &|| false), Some(Vec::new()));
    }
}
