//! Credential pool for managing multiple API keys.
//!
//! Supports round-robin key selection with rate-limit-aware skipping.
//! When a key is rate-limited, it is temporarily skipped in favor of
//! available keys.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a key sits out after HTTP 429 without a numeric `Retry-After`;
/// the same TTL `hermes-intelligence` gives a 429-exhausted key.
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(3600);
/// Upper bound on a parsed `Retry-After` header so an oversized server value
/// cannot overflow `Instant` or bench a key indefinitely.
const MAX_RETRY_AFTER_SECS: u64 = 24 * 60 * 60;

/// Skip `key` in `pool` after an HTTP 429, for `Retry-After` seconds (capped)
/// when the server gives them.
pub(crate) fn mark_if_rate_limited(
    pool: Option<&CredentialPool>,
    key: &str,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) {
    if let Some(pool) = pool.filter(|_| status == reqwest::StatusCode::TOO_MANY_REQUESTS) {
        let cooldown = headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(RATE_LIMIT_COOLDOWN, |secs| {
                Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS))
            });
        pool.mark_rate_limited(key, cooldown);
    }
}

/// Manages multiple API keys with round-robin selection and rate-limit tracking.
#[derive(Debug)]
pub struct CredentialPool {
    inner: Mutex<PoolInner>,
}

#[derive(Debug)]
struct PoolInner {
    keys: Vec<KeyEntry>,
    /// Index of the next key to try (round-robin).
    next_index: usize,
    /// Keys temporarily removed from rotation due to persistent failures.
    failed_keys: Vec<FailedKey>,
}

#[derive(Debug, Clone)]
struct FailedKey {
    key: String,
    failed_at: Instant,
    cooldown: Duration,
}

#[derive(Debug, Clone)]
struct KeyEntry {
    /// The API key.
    key: String,
    /// If rate-limited, when the limit expires.
    rate_limited_until: Option<Instant>,
    /// Number of times this key has been used.
    use_count: u64,
}

impl CredentialPool {
    /// Create a new credential pool with the given API keys.
    pub fn new(keys: Vec<String>) -> Self {
        let entries = keys
            .into_iter()
            .map(|key| KeyEntry {
                key,
                rate_limited_until: None,
                use_count: 0,
            })
            .collect();

        Self {
            inner: Mutex::new(PoolInner {
                keys: entries,
                next_index: 0,
                failed_keys: Vec::new(),
            }),
        }
    }

    /// Create a pool with a single key.
    pub fn single(key: impl Into<String>) -> Self {
        Self::new(vec![key.into()])
    }

    /// Get the best available API key.
    ///
    /// Uses round-robin selection, skipping rate-limited keys.
    /// If all keys are rate-limited, returns the one that will be
    /// available soonest.
    pub fn get_key(&self) -> String {
        let mut inner = match self.inner.lock() {
            Ok(i) => i,
            Err(e) => {
                let guard = e.into_inner();
                return guard
                    .keys
                    .first()
                    .map(|k| k.key.clone())
                    .unwrap_or_default();
            }
        };

        // Auto-recover failed keys whose cooldown has elapsed.
        Self::recover_failed_inner(&mut inner);

        if inner.keys.is_empty() {
            return String::new();
        }

        let now = Instant::now();
        let len = inner.keys.len();
        let start = inner.next_index % len;

        // Try to find a non-rate-limited key starting from next_index
        for offset in 0..len {
            let idx = (start + offset) % len;
            let entry = &inner.keys[idx];
            if entry.rate_limited_until.is_none_or(|until| until <= now) {
                inner.next_index = (idx + 1) % len;
                inner.keys[idx].use_count += 1;
                inner.keys[idx].rate_limited_until = None; // Clear expired limit
                return inner.keys[idx].key.clone();
            }
        }

        // All keys are rate-limited — pick the one expiring soonest
        let best_idx = inner
            .keys
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.rate_limited_until.unwrap_or(now))
            .map(|(idx, _)| idx)
            .unwrap_or(0);

        inner.next_index = (best_idx + 1) % len;
        inner.keys[best_idx].use_count += 1;
        inner.keys[best_idx].key.clone()
    }

    /// Get the highest-priority (earliest-configured) available API key.
    ///
    /// Unlike round-robin [`Self::get_key`], this always checks from index 0
    /// first so a preferred pooled account is automatically reclaimed as soon
    /// as its quota cooldown elapses.
    pub fn get_preferred_key(&self) -> String {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::recover_failed_inner(&mut inner);
        if inner.keys.is_empty() {
            return String::new();
        }
        let now = Instant::now();
        for entry in &mut inner.keys {
            if entry.rate_limited_until.is_none_or(|until| until <= now) {
                entry.use_count += 1;
                entry.rate_limited_until = None;
                return entry.key.clone();
            }
        }
        let best_idx = inner
            .keys
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.rate_limited_until.unwrap_or(now))
            .map(|(idx, _)| idx)
            .unwrap_or(0);
        inner.keys[best_idx].use_count += 1;
        inner.keys[best_idx].key.clone()
    }

    /// Mark a key as rate-limited for the given duration.
    pub fn mark_rate_limited(&self, key: &str, duration: Duration) {
        if let Ok(mut inner) = self.inner.lock() {
            let now = Instant::now();
            let until = now
                .checked_add(duration)
                .unwrap_or(now + RATE_LIMIT_COOLDOWN);
            for entry in &mut inner.keys {
                if entry.key == key {
                    entry.rate_limited_until =
                        Some(entry.rate_limited_until.map_or(until, |cur| cur.max(until)));
                    break;
                }
            }
        }
    }

    /// Clear the rate-limit status for a specific key.
    pub fn clear_rate_limit(&self, key: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            for entry in &mut inner.keys {
                if entry.key == key {
                    entry.rate_limited_until = None;
                    break;
                }
            }
        }
    }

    /// Get the number of keys in the pool.
    pub fn len(&self) -> usize {
        self.inner.lock().map(|i| i.keys.len()).unwrap_or(0)
    }

    /// Return true when at least one active key is not currently rate-limited.
    pub fn has_available(&self) -> bool {
        let mut inner = match self.inner.lock() {
            Ok(i) => i,
            Err(e) => e.into_inner(),
        };
        Self::recover_failed_inner(&mut inner);
        let now = Instant::now();
        inner
            .keys
            .iter()
            .any(|entry| entry.rate_limited_until.is_none_or(|until| until <= now))
    }

    /// Check if the pool is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Get usage counts for all keys (for diagnostics).
    pub fn usage_counts(&self) -> Vec<(String, u64)> {
        self.inner
            .lock()
            .map(|i| {
                i.keys
                    .iter()
                    .map(|e| (e.key.clone(), e.use_count))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Temporarily remove a key from rotation due to a persistent failure
    /// (e.g. auth error, revoked key). The key will be automatically
    /// re-added after `cooldown` elapses.
    pub fn mark_failed(&self, key: &str, cooldown: Duration) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pos) = inner.keys.iter().position(|e| e.key == key) {
                let removed = inner.keys.remove(pos);
                if inner.next_index > 0 && inner.next_index > pos {
                    inner.next_index -= 1;
                }
                if !inner.keys.is_empty() {
                    inner.next_index %= inner.keys.len();
                } else {
                    inner.next_index = 0;
                }
                inner.failed_keys.push(FailedKey {
                    key: removed.key,
                    failed_at: Instant::now(),
                    cooldown,
                });
                let cooldown_secs = cooldown.as_secs();
                let remaining = inner.keys.len();
                tracing::warn!(
                    "Credential marked as failed, will recover after {cooldown_secs}s ({remaining} active keys remaining)"
                );
            }
        }
    }

    /// Re-add all failed keys whose cooldown has elapsed back into rotation.
    /// Returns the number of keys recovered.
    pub fn recover_failed(&self) -> usize {
        if let Ok(mut inner) = self.inner.lock() {
            Self::recover_failed_inner(&mut inner)
        } else {
            0
        }
    }

    fn recover_failed_inner(inner: &mut PoolInner) -> usize {
        let now = Instant::now();
        let mut recovered = 0;

        inner.failed_keys.retain(|fk| {
            if now.duration_since(fk.failed_at) >= fk.cooldown {
                inner.keys.push(KeyEntry {
                    key: fk.key.clone(),
                    rate_limited_until: None,
                    use_count: 0,
                });
                tracing::info!("Recovered previously failed credential back into pool");
                recovered += 1;
                false
            } else {
                true
            }
        });

        recovered
    }

    /// Get the number of currently failed (cooling-down) keys.
    pub fn failed_count(&self) -> usize {
        self.inner.lock().map(|i| i.failed_keys.len()).unwrap_or(0)
    }
}

/// The OAuth token that replaced a provider's configured key after a
/// refresh, shared by every clone of the provider. A provider with a
/// credential pool leaves rotation to the pool and refuses replacement.
#[derive(Debug, Clone, Default)]
pub struct ReplacedKey(Arc<Mutex<Option<String>>>);

impl ReplacedKey {
    /// The key to send: the pool's when there is one, else the replacement,
    /// else `configured`.
    pub fn effective(&self, pool: Option<&CredentialPool>, configured: &str) -> String {
        match pool {
            Some(pool) => pool.get_key(),
            None => self
                .0
                .lock()
                .ok()
                .and_then(|replaced| replaced.clone())
                .unwrap_or_else(|| configured.to_string()),
        }
    }

    /// The key a request without a pool sends; none with a pool.
    pub fn active(&self, pool: Option<&CredentialPool>, configured: &str) -> Option<String> {
        pool.is_none().then(|| self.effective(None, configured))
    }

    /// Makes every clone send `credential`, unless a pool owns rotation.
    pub fn replace(&self, pool: Option<&CredentialPool>, credential: &str) -> bool {
        if pool.is_some() {
            return false;
        }
        let Ok(mut replaced) = self.0.lock() else {
            return false;
        };
        *replaced = Some(credential.to_string());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_key_reaches_clones_and_leaves_pools_alone() {
        let key = ReplacedKey::default();
        let clone = key.clone();
        assert_eq!(key.active(None, "old-token").as_deref(), Some("old-token"));
        assert!(key.replace(None, "new-token"));
        assert_eq!(clone.effective(None, "old-token"), "new-token");

        let pool = CredentialPool::single("pool-key");
        let pooled = ReplacedKey::default();
        assert_eq!(pooled.active(Some(&pool), "old-token"), None);
        assert!(!pooled.replace(Some(&pool), "new-token"));
        assert_eq!(pooled.effective(Some(&pool), "old-token"), "pool-key");
    }

    #[test]
    fn a_429_benches_the_key_and_other_statuses_do_not() {
        use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};
        use reqwest::StatusCode;

        let pool = CredentialPool::new(vec!["key-a".into(), "key-b".into()]);
        let mut retry_now = HeaderMap::new();
        retry_now.insert(RETRY_AFTER, HeaderValue::from_static("0"));
        mark_if_rate_limited(
            Some(&pool),
            "key-a",
            StatusCode::TOO_MANY_REQUESTS,
            &retry_now,
        );
        mark_if_rate_limited(
            Some(&pool),
            "key-b",
            StatusCode::INTERNAL_SERVER_ERROR,
            &HeaderMap::new(),
        );
        // Full round-robin proves neither key is benched (Retry-After: 0 and HTTP 500).
        assert_eq!(pool.get_key(), "key-a");
        assert_eq!(pool.get_key(), "key-b");
        assert_eq!(
            pool.get_key(),
            "key-a",
            "Retry-After: 0 frees the key across rotation"
        );

        mark_if_rate_limited(
            Some(&pool),
            "key-b",
            StatusCode::TOO_MANY_REQUESTS,
            &HeaderMap::new(),
        );
        assert_eq!(pool.get_key(), "key-a");
        assert_eq!(
            pool.get_key(),
            "key-a",
            "key-b sits out the default cooldown"
        );

        let mut retry_positive = HeaderMap::new();
        retry_positive.insert(RETRY_AFTER, HeaderValue::from_static("60"));
        mark_if_rate_limited(
            Some(&pool),
            "key-a",
            StatusCode::TOO_MANY_REQUESTS,
            &retry_positive,
        );
        assert!(!pool.has_available(), "positive Retry-After benches key-a");

        // Oversized Retry-After and Duration::MAX must cap/fallback without panicking or poisoning.
        let mut retry_huge = HeaderMap::new();
        retry_huge.insert(
            RETRY_AFTER,
            HeaderValue::from_static("18446744073709551615"),
        );
        mark_if_rate_limited(
            Some(&pool),
            "key-a",
            StatusCode::TOO_MANY_REQUESTS,
            &retry_huge,
        );
        pool.mark_rate_limited("key-b", Duration::MAX);
        assert_eq!(pool.len(), 2, "pool mutex must remain unpoisoned");

        // A shorter concurrent 429 cooldown must not shorten an existing longer cooldown.
        mark_if_rate_limited(
            Some(&pool),
            "key-a",
            StatusCode::TOO_MANY_REQUESTS,
            &retry_now,
        );
        assert!(
            !pool.has_available(),
            "shorter cooldown must not overwrite existing longer cooldown"
        );
    }

    #[test]
    fn test_single_key() {
        let pool = CredentialPool::single("sk-test-123");
        assert_eq!(pool.get_key(), "sk-test-123");
        assert_eq!(pool.get_key(), "sk-test-123");
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn test_round_robin() {
        let pool = CredentialPool::new(vec![
            "key-a".to_string(),
            "key-b".to_string(),
            "key-c".to_string(),
        ]);

        let k1 = pool.get_key();
        let k2 = pool.get_key();
        let k3 = pool.get_key();
        let k4 = pool.get_key();

        assert_eq!(k1, "key-a");
        assert_eq!(k2, "key-b");
        assert_eq!(k3, "key-c");
        assert_eq!(k4, "key-a"); // wraps around
    }

    #[test]
    fn test_skip_rate_limited() {
        let pool = CredentialPool::new(vec![
            "key-a".to_string(),
            "key-b".to_string(),
            "key-c".to_string(),
        ]);

        assert!(pool.has_available());

        // Rate-limit key-a
        pool.mark_rate_limited("key-a", Duration::from_secs(60));
        assert!(pool.has_available());

        let k1 = pool.get_key();
        assert_ne!(k1, "key-a");
        // Should get key-b (skipping key-a)
        assert_eq!(k1, "key-b");

        let k2 = pool.get_key();
        assert_eq!(k2, "key-c");

        let k3 = pool.get_key();
        // key-a is still rate-limited, skip to key-b
        assert_eq!(k3, "key-b");
    }

    #[test]
    fn test_all_rate_limited_picks_soonest() {
        let pool = CredentialPool::new(vec!["key-a".to_string(), "key-b".to_string()]);

        pool.mark_rate_limited("key-a", Duration::from_secs(60));
        pool.mark_rate_limited("key-b", Duration::from_secs(10));
        assert!(!pool.has_available());

        // Should pick key-b since it expires sooner
        let key = pool.get_key();
        assert_eq!(key, "key-b");
    }

    #[test]
    fn test_clear_rate_limit() {
        let pool = CredentialPool::new(vec!["key-a".to_string(), "key-b".to_string()]);

        pool.mark_rate_limited("key-a", Duration::from_secs(60));
        pool.clear_rate_limit("key-a");

        // key-a should be available again
        let key = pool.get_key();
        assert_eq!(key, "key-a");
    }

    #[test]
    fn test_usage_counts() {
        let pool = CredentialPool::new(vec!["key-a".to_string(), "key-b".to_string()]);

        pool.get_key(); // key-a
        pool.get_key(); // key-b
        pool.get_key(); // key-a

        let counts = pool.usage_counts();
        assert_eq!(counts.len(), 2);
        let a_count = counts.iter().find(|(k, _)| k == "key-a").unwrap().1;
        let b_count = counts.iter().find(|(k, _)| k == "key-b").unwrap().1;
        assert_eq!(a_count, 2);
        assert_eq!(b_count, 1);
    }

    #[test]
    fn failed_keys_cool_down_without_skipping_the_next_key() {
        let pool = CredentialPool::new(vec![
            "first-fixture".into(),
            "second-fixture".into(),
            "third-fixture".into(),
        ]);
        assert_eq!(pool.get_key(), "first-fixture");
        let log_dir = tempfile::tempdir().expect("temporary log directory");
        let log_path = log_dir.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_target(false)
            .with_writer(Mutex::new(
                std::fs::File::create(&log_path).expect("create log"),
            ))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            pool.mark_failed("first-fixture", Duration::from_secs(3600));
        });
        let warnings = std::fs::read_to_string(log_path).expect("read log");
        assert!(warnings.contains("will recover after 3600s (2 active keys remaining)"));
        assert!(!warnings.contains("first-fixture"));
        pool.mark_failed("first-fixture", Duration::ZERO);
        assert_eq!(pool.failed_count(), 1);
        assert_eq!(pool.recover_failed(), 0);
        assert_eq!(pool.get_key(), "second-fixture");

        pool.mark_failed("second-fixture", Duration::ZERO);
        assert_eq!(pool.failed_count(), 2);
        assert_eq!(pool.recover_failed(), 1);
        assert_eq!(pool.failed_count(), 1);
        assert_eq!(pool.get_key(), "third-fixture");
        assert_eq!(pool.get_key(), "second-fixture");
    }

    #[test]
    fn acquiring_a_key_recovers_an_empty_pool_after_cooldown() {
        let pool = CredentialPool::single("retry-fixture");
        pool.mark_failed("retry-fixture", Duration::ZERO);
        assert!(pool.is_empty());
        assert_eq!(pool.failed_count(), 1);

        assert_eq!(pool.get_key(), "retry-fixture");
        assert_eq!(pool.failed_count(), 0);
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn poisoned_pool_uses_its_first_key_and_skips_recovery() {
        let pool = CredentialPool::single("fallback-fixture");
        pool.mark_rate_limited("fallback-fixture", Duration::from_secs(3600));
        pool.clear_rate_limit("absent-fixture");
        let result = std::panic::catch_unwind(|| {
            let _guard = pool.inner.lock().expect("pool lock");
            panic!("poison the fixture pool lock");
        });
        assert!(result.is_err());

        pool.mark_rate_limited("fallback-fixture", Duration::ZERO);
        pool.clear_rate_limit("fallback-fixture");
        pool.mark_failed("fallback-fixture", Duration::from_secs(3600));
        assert!(!pool.has_available());
        assert_eq!(pool.get_key(), "fallback-fixture");
        assert_eq!(pool.recover_failed(), 0);
    }

    #[test]
    fn poisoned_replacement_keeps_the_configured_key() {
        let replacement = ReplacedKey::default();
        let result = std::panic::catch_unwind(|| {
            let _guard = replacement.0.lock().expect("replacement lock");
            panic!("poison the fixture replacement lock");
        });
        assert!(result.is_err());

        assert!(!replacement.replace(None, "updated-fixture"));
        assert_eq!(
            replacement.effective(None, "configured-fixture"),
            "configured-fixture"
        );
    }

    #[test]
    fn test_empty_pool() {
        let pool = CredentialPool::new(vec![]);
        assert!(pool.is_empty());
        assert_eq!(pool.get_key(), "");
        assert_eq!(pool.get_preferred_key(), "");
    }

    #[test]
    fn preferred_key_falls_back_during_cooldown_and_reclaims_when_elapsed() {
        let pool = CredentialPool::new(vec!["primary".into(), "backup".into()]);
        assert_eq!(pool.get_preferred_key(), "primary");
        assert_eq!(pool.get_preferred_key(), "primary");
        assert_eq!(pool.inner.lock().unwrap().keys[0].use_count, 2);

        pool.mark_rate_limited("primary", Duration::from_secs(60));
        assert_eq!(pool.get_preferred_key(), "backup");
        assert_eq!(pool.inner.lock().unwrap().keys[1].use_count, 1);

        // All keys rate-limited -> picks soonest expiring and increments use_count.
        pool.mark_rate_limited("backup", Duration::from_secs(120));
        assert_eq!(pool.get_preferred_key(), "primary");
        assert_eq!(pool.inner.lock().unwrap().keys[0].use_count, 3);

        // Once primary cooldown expires, get_preferred_key immediately reclaims primary.
        pool.clear_rate_limit("primary");
        assert_eq!(pool.get_preferred_key(), "primary");
        assert_eq!(pool.inner.lock().unwrap().keys[0].use_count, 4);
    }
}
