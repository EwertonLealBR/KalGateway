//! An exact-match response cache for KalGateway.
//!
//! A request is cached under the caller scope, the endpoint, the model and the
//! request body, so only a byte-for-byte equivalent call hits. Entries live in
//! the gateway process: one gateway caches for itself, and several gateways
//! each keep their own cache.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use kalgateway_crypto::sha256_hex;
use serde_json::Value;

/// A cached upstream answer.
#[derive(Debug, Clone)]
pub struct Entry {
    pub status: u16,
    pub content_type: String,
    pub body: Bytes,
    expires_at: Instant,
    inserted_at: Instant,
}

/// How long answers are kept, and how many of them.
#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub ttl: Duration,
    pub max_entries: usize,
}

/// The in-process cache.
#[derive(Default)]
pub struct Cache {
    entries: Mutex<HashMap<String, Entry>>,
}

impl Cache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The key for a call. Two bodies that parse to the same JSON share a key
    /// even if the client wrote the fields in a different order.
    pub fn key(scope: &str, endpoint: &str, model: &str, body: &Value) -> String {
        let canonical = serde_json::to_string(body).unwrap_or_default();
        // Each part is length-prefixed, so no two different calls can produce
        // the same material by sliding a boundary between two parts.
        let mut material = String::new();
        for part in [scope, endpoint, model, canonical.as_str()] {
            material.push_str(&part.len().to_string());
            material.push(':');
            material.push_str(part);
        }
        sha256_hex(&material)
    }

    /// The entry for a key, if it is still fresh. An expired entry is dropped.
    pub fn get(&self, key: &str, now: Instant) -> Option<Entry> {
        let mut entries = self.entries.lock().expect("cache lock");
        match entries.get(key) {
            Some(entry) if entry.expires_at > now => Some(entry.clone()),
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    /// Store an answer. When the cache is full the oldest entry is dropped.
    pub fn insert(
        &self,
        key: String,
        status: u16,
        content_type: String,
        body: Bytes,
        retention: Retention,
        now: Instant,
    ) {
        let mut entries = self.entries.lock().expect("cache lock");
        entries.retain(|_, entry| entry.expires_at > now);
        let replacing = entries.contains_key(&key);
        if !replacing && entries.len() >= retention.max_entries {
            if let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.inserted_at)
                .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(
            key,
            Entry {
                status,
                content_type,
                body,
                expires_at: now + retention.ttl,
                inserted_at: now,
            },
        );
    }

    pub fn len(&self) -> usize {
        self.entries.lock().expect("cache lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use bytes::Bytes;
    use serde_json::json;

    use super::{Cache, Retention};

    fn store(cache: &Cache, key: &str, body: &str, now: Instant) {
        cache.insert(
            key.to_string(),
            200,
            "application/json".to_string(),
            Bytes::from(body.to_string()),
            Retention {
                ttl: Duration::from_secs(60),
                max_entries: 10,
            },
            now,
        );
    }

    #[test]
    fn field_order_does_not_change_the_key() {
        let first = json!({ "model": "alpha", "messages": [{ "role": "user", "content": "hi" }] });
        let second = json!({ "messages": [{ "content": "hi", "role": "user" }], "model": "alpha" });
        assert_eq!(
            Cache::key("caller-1", "chat_completions", "alpha", &first),
            Cache::key("caller-1", "chat_completions", "alpha", &second)
        );
    }

    #[test]
    fn scope_endpoint_model_and_body_all_matter() {
        let body = json!({ "model": "alpha" });
        let base = Cache::key("caller-1", "chat_completions", "alpha", &body);
        assert_ne!(
            base,
            Cache::key("caller-2", "chat_completions", "alpha", &body)
        );
        assert_ne!(base, Cache::key("caller-1", "completions", "alpha", &body));
        assert_ne!(
            base,
            Cache::key("caller-1", "chat_completions", "beta", &body)
        );
        assert_ne!(
            base,
            Cache::key(
                "caller-1",
                "chat_completions",
                "alpha",
                &json!({ "model": "alpha", "temperature": 0.5 })
            )
        );
    }

    #[test]
    fn an_entry_is_served_until_it_expires() {
        let cache = Cache::new();
        let now = Instant::now();
        store(&cache, "k", "answer", now);

        let hit = cache.get("k", now).expect("hit");
        assert_eq!(hit.body, Bytes::from_static(b"answer"));
        assert_eq!(hit.status, 200);

        let later = now + Duration::from_secs(61);
        assert!(cache.get("k", later).is_none());
        assert!(cache.is_empty(), "the expired entry is dropped");
    }

    #[test]
    fn a_full_cache_drops_its_oldest_entry() {
        let cache = Cache::new();
        let now = Instant::now();
        for (index, key) in ["a", "b", "c"].iter().enumerate() {
            let at = now + Duration::from_millis(index as u64);
            cache.insert(
                key.to_string(),
                200,
                "application/json".to_string(),
                Bytes::from_static(b"x"),
                Retention {
                    ttl: Duration::from_secs(60),
                    max_entries: 2,
                },
                at,
            );
        }
        assert_eq!(cache.len(), 2);
        assert!(cache.get("a", now).is_none(), "the oldest went first");
        assert!(cache.get("b", now).is_some());
        assert!(cache.get("c", now).is_some());
    }

    #[test]
    fn expired_entries_make_room_before_anything_is_evicted() {
        let cache = Cache::new();
        let now = Instant::now();
        store(&cache, "old", "answer", now);
        let later = now + Duration::from_secs(61);
        cache.insert(
            "new".to_string(),
            200,
            "application/json".to_string(),
            Bytes::from_static(b"fresh"),
            Retention {
                ttl: Duration::from_secs(60),
                max_entries: 1,
            },
            later,
        );
        assert!(cache.get("old", later).is_none());
        assert!(cache.get("new", later).is_some());
    }
}
