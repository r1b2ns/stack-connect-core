//! The last answers of the feeds a host asks clients to poll politely.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use reqwest::header::HeaderValue;

/// Answers kept at most; past it the oldest one goes.
const MAX_ENTRIES: usize = 32;

#[derive(Debug, Clone)]
pub(crate) struct PolledAnswer {
    pub(crate) etag: Option<HeaderValue>,
    pub(crate) body: Vec<u8>,
    /// How long the host asks to wait before the next read.
    pub(crate) interval_secs: Option<i64>,
    pub(crate) fetched_at_ms: i64,
}

impl PolledAnswer {
    /// Whether the host's interval has not passed yet at `now_ms`.
    pub(crate) fn is_fresh(&self, now_ms: i64) -> bool {
        self.interval_secs.is_some_and(|seconds| {
            now_ms.saturating_sub(self.fetched_at_ms) < seconds.saturating_mul(1_000)
        })
    }
}

/// In memory, one per account: keyed by URL alone, since every entry was read
/// with the same token.
#[derive(Default)]
pub(crate) struct PollingCache(Mutex<HashMap<String, PolledAnswer>>);

impl PollingCache {
    pub(crate) fn get(&self, url: &str) -> Option<PolledAnswer> {
        self.lock().get(url).cloned()
    }

    pub(crate) fn put(&self, url: String, answer: PolledAnswer) {
        let mut entries = self.lock();
        if entries.len() >= MAX_ENTRIES && !entries.contains_key(&url) {
            let oldest = entries
                .iter()
                .min_by_key(|(_, answer)| answer.fetched_at_ms)
                .map(|(url, _)| url.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }
        entries.insert(url, answer);
    }

    pub(crate) fn clear(&self) {
        self.lock().clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, PolledAnswer>> {
        // The map is whole after every operation: a panic elsewhere while it
        // was locked cannot have left it half written.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(fetched_at_ms: i64) -> PolledAnswer {
        PolledAnswer {
            etag: None,
            body: Vec::new(),
            interval_secs: Some(60),
            fetched_at_ms,
        }
    }

    #[test]
    fn an_answer_is_fresh_until_its_interval_has_passed() {
        assert!(answer(1_000).is_fresh(60_999));
        assert!(!answer(1_000).is_fresh(61_000));
        let without_interval = PolledAnswer {
            interval_secs: None,
            ..answer(1_000)
        };
        assert!(!without_interval.is_fresh(1_000));
    }

    #[test]
    fn the_oldest_answer_goes_first() {
        let cache = PollingCache::default();
        for index in 0..=MAX_ENTRIES {
            cache.put(index.to_string(), answer(i64::try_from(index).unwrap()));
        }
        assert!(cache.get("0").is_none());
        assert!(cache.get("1").is_some());
        assert_eq!(cache.lock().len(), MAX_ENTRIES);
        cache.clear();
        assert!(cache.get("1").is_none());
    }
}
