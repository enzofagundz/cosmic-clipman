// SPDX-License-Identifier: Apache-2.0

//! UI-side thumbnail bookkeeping, independent from iced.
//!
//! Decides which current image rows still need a thumbnail and whether a
//! finished job may populate the cache. Cache entries are always restricted to
//! the current item ID and content hash. Pending jobs stay counted until their
//! result is delivered, including jobs for deleted or replaced rows.

use std::collections::{HashMap, HashSet};

use crate::domain::{Item, current_image_hash};
use crate::image_work::QUEUE_CAPACITY;

#[derive(Debug, Default)]
pub struct Thumbnails {
    ready: HashMap<i64, String>,
    pending: HashSet<(i64, String)>,
    failed: HashMap<i64, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loaded {
    /// Result matches a current item and should be cached.
    Accept,
    /// Result failed for a current item; keep it failed and report the error.
    Failed,
    /// Item was deleted or its hash changed; discard the result.
    Stale,
}

impl Thumbnails {
    /// Drop cached and failed entries that no longer match history. Pending
    /// jobs stay counted until their result is delivered so admission remains
    /// bounded while a removed or replaced item is in transit.
    pub fn retain_current(&mut self, items: &[Item]) {
        self.ready
            .retain(|id, hash| current_image_hash(items, *id) == Some(hash.as_str()));
        self.failed
            .retain(|id, hash| current_image_hash(items, *id) == Some(hash.as_str()));
    }

    /// Current image item IDs that need a thumbnail job started, in list order,
    /// limited to the executor's active slot plus queued slots minus jobs still
    /// awaiting delivery.
    pub fn candidates(&self, items: &[Item]) -> Vec<i64> {
        items
            .iter()
            .filter(|item| {
                item.image.as_ref().is_some_and(|image| {
                    let hash = image.hash.as_str();
                    self.ready.get(&item.id).map(String::as_str) != Some(hash)
                        && !self.pending.contains(&(item.id, hash.to_owned()))
                        && self.failed.get(&item.id).map(String::as_str) != Some(hash)
                })
            })
            .map(|item| item.id)
            .take((QUEUE_CAPACITY + 1).saturating_sub(self.pending.len()))
            .collect()
    }

    pub fn mark_pending(&mut self, id: i64, hash: &str) {
        self.pending.insert((id, hash.to_owned()));
    }

    pub fn is_ready(&self, id: i64, hash: &str) -> bool {
        self.ready.get(&id).map(String::as_str) == Some(hash)
    }

    pub fn is_ready_id(&self, id: i64) -> bool {
        self.ready.contains_key(&id)
    }

    /// Cache a validated image's thumbnail directly when it is still current.
    pub fn mark_ready(&mut self, items: &[Item], id: i64, hash: &str) -> bool {
        if current_image_hash(items, id) != Some(hash) {
            return false;
        }
        self.pending.remove(&(id, hash.to_owned()));
        if self.failed.get(&id).map(String::as_str) == Some(hash) {
            self.failed.remove(&id);
        }
        self.ready.insert(id, hash.to_owned());
        true
    }

    /// Resolve a finished job. Only a current item ID and hash may touch the
    /// cache or failure state; stale results are released and ignored.
    pub fn finish(&mut self, items: &[Item], id: i64, hash: &str, ok: bool) -> Loaded {
        self.pending.remove(&(id, hash.to_owned()));
        if current_image_hash(items, id) != Some(hash) {
            if self.ready.get(&id).map(String::as_str) == Some(hash) {
                self.ready.remove(&id);
            }
            if self.failed.get(&id).map(String::as_str) == Some(hash) {
                self.failed.remove(&id);
            }
            return Loaded::Stale;
        }
        if ok {
            self.failed.remove(&id);
            self.ready.insert(id, hash.to_owned());
            Loaded::Accept
        } else {
            self.ready.remove(&id);
            self.failed.insert(id, hash.to_owned());
            Loaded::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ImageInfo;

    fn image_item(id: i64, hash: &str) -> Item {
        Item {
            id,
            text: String::new(),
            image: Some(ImageInfo {
                hash: hash.to_owned(),
                mime: "image/png".into(),
                width: 1,
                height: 1,
                byte_len: 1,
            }),
            pinned: false,
            sensitive: false,
            created_at: 0.0,
            accessed_at: 0.0,
        }
    }

    #[test]
    fn candidates_only_include_current_unresolved_images() {
        let first = "a".repeat(64);
        let second = "b".repeat(64);
        let mut text_item = image_item(2, &first);
        text_item.image = None;
        text_item.text = "text".into();
        let items = vec![image_item(1, &first), text_item, image_item(3, &second)];
        let mut thumbnails = Thumbnails::default();
        assert_eq!(thumbnails.candidates(&items), vec![1, 3]);
        thumbnails.mark_pending(1, &first);
        assert_eq!(thumbnails.candidates(&items), vec![3]);
        assert_eq!(thumbnails.finish(&items, 1, &first, true), Loaded::Accept);
        assert_eq!(thumbnails.candidates(&items), vec![3]);
        assert_eq!(thumbnails.finish(&items, 3, &second, false), Loaded::Failed);
        assert!(thumbnails.candidates(&items).is_empty());
        assert!(thumbnails.is_ready(1, &first));
        assert!(!thumbnails.is_ready(1, &second));
    }

    #[test]
    fn stale_results_cannot_repopulate_or_erase_newer_state() {
        let old = "a".repeat(64);
        let new = "c".repeat(64);
        let mut thumbnails = Thumbnails::default();
        let old_items = vec![image_item(1, &old)];
        thumbnails.mark_pending(1, &old);
        let newer_items = vec![image_item(1, &new)];
        thumbnails.retain_current(&newer_items);
        assert_eq!(thumbnails.candidates(&newer_items), vec![1]);
        assert_eq!(
            thumbnails.finish(&newer_items, 1, &old, true),
            Loaded::Stale
        );
        assert!(!thumbnails.is_ready(1, &old));
        assert_eq!(thumbnails.finish(&old_items, 1, &old, true), Loaded::Accept);
        assert_eq!(
            thumbnails.finish(&newer_items, 1, &old, true),
            Loaded::Stale
        );
        assert!(!thumbnails.is_ready(1, &old));
    }

    #[test]
    fn direct_cache_accepts_only_the_current_item_and_hash() {
        let first = "a".repeat(64);
        let second = "b".repeat(64);
        let items = vec![image_item(1, &first)];
        let mut thumbnails = Thumbnails::default();
        assert!(!thumbnails.mark_ready(&items, 1, &second));
        assert!(!thumbnails.is_ready_id(1));
        assert!(thumbnails.mark_ready(&items, 1, &first));
        assert!(thumbnails.is_ready(1, &first));
        assert!(thumbnails.candidates(&items).is_empty());
    }

    #[test]
    fn candidates_are_limited_to_executor_capacity() {
        let items = (0..5)
            .map(|index| image_item(index + 1, &format!("{index:064}")))
            .collect::<Vec<_>>();
        let mut thumbnails = Thumbnails::default();
        let first = thumbnails.candidates(&items);
        assert_eq!(first, (1..=(QUEUE_CAPACITY + 1) as i64).collect::<Vec<_>>());
        for id in &first {
            thumbnails.mark_pending(*id, &format!("{:064}", id - 1));
        }
        assert!(thumbnails.candidates(&items).is_empty());
    }

    #[test]
    fn pending_jobs_in_transit_stay_counted_until_result_delivery() {
        let hashes = (0..5)
            .map(|index| format!("{index:064}"))
            .collect::<Vec<_>>();
        let items = (0..5)
            .map(|index| image_item(index + 1, &hashes[index as usize]))
            .collect::<Vec<_>>();
        let mut thumbnails = Thumbnails::default();
        let first = thumbnails.candidates(&items);
        assert_eq!(first.len(), QUEUE_CAPACITY + 1);
        for id in &first {
            thumbnails.mark_pending(*id, &hashes[(id - 1) as usize]);
        }

        let mut remaining = items
            .iter()
            .filter(|item| item.id != 1)
            .cloned()
            .collect::<Vec<_>>();
        thumbnails.retain_current(&remaining);
        assert!(thumbnails.candidates(&remaining).is_empty());

        let replacement = "f".repeat(64);
        remaining
            .iter_mut()
            .find(|item| item.id == 2)
            .unwrap()
            .image
            .as_mut()
            .unwrap()
            .hash = replacement.clone();
        thumbnails.retain_current(&remaining);
        assert!(thumbnails.candidates(&remaining).is_empty());

        assert_eq!(
            thumbnails.finish(&remaining, 1, &hashes[0], true),
            Loaded::Stale
        );
        assert!(!thumbnails.is_ready(1, &hashes[0]));
        assert_eq!(thumbnails.candidates(&remaining), vec![2]);

        assert_eq!(
            thumbnails.finish(&remaining, 2, &hashes[1], true),
            Loaded::Stale
        );
        assert!(!thumbnails.is_ready(2, &hashes[1]));
        assert_eq!(thumbnails.candidates(&remaining), vec![2, 4]);
    }

    #[test]
    fn pending_jobs_for_both_hashes_of_a_replaced_item_count_until_delivery() {
        let old = "a".repeat(64);
        let new = "b".repeat(64);
        let items = vec![image_item(1, &new), image_item(2, "c".repeat(64).as_str())];
        let mut thumbnails = Thumbnails::default();
        thumbnails.mark_pending(1, &old);
        thumbnails.mark_pending(1, &new);
        assert_eq!(thumbnails.finish(&items, 1, &old, true), Loaded::Stale);
        assert_eq!(thumbnails.finish(&items, 1, &new, true), Loaded::Accept);
        assert!(thumbnails.is_ready(1, &new));
        assert!(!thumbnails.is_ready(1, &old));
    }

    #[test]
    fn retain_current_drops_deleted_and_replaced_entries() {
        let first = "a".repeat(64);
        let second = "b".repeat(64);
        let items = vec![image_item(1, &first), image_item(2, &second)];
        let mut thumbnails = Thumbnails::default();
        assert_eq!(thumbnails.finish(&items, 1, &first, true), Loaded::Accept);
        assert_eq!(thumbnails.finish(&items, 2, &second, false), Loaded::Failed);
        let items = vec![image_item(1, &second)];
        thumbnails.retain_current(&items);
        assert!(!thumbnails.is_ready(1, &first));
        assert_eq!(thumbnails.candidates(&items), vec![1]);
    }
}
