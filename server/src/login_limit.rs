use crate::client_addr::ClientKey;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const CLIENT_BURST: f64 = 10.0;
const CLIENT_REFILL_PER_SECOND: f64 = 1.0 / 60.0;
const CLIENT_IDLE: Duration = Duration::from_secs(60 * 60);
const MAX_CLIENTS: usize = 8_192;

const PASSKEY_BURST: f64 = 20.0;
const PASSKEY_REFILL_PER_SECOND: f64 = 1.0 / 60.0;
const MAX_PASSKEY_CLIENTS: usize = 8_192;

const FREE_FAILURES: u32 = 5;
const BASE_DELAY_SECONDS: u64 = 5;
const MAX_DELAY: Duration = Duration::from_secs(300);
const RESET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_PRINCIPALS: usize = 8_192;
const SWEEP_EVERY: Duration = Duration::from_secs(60);

const CHANGE_BURST: f64 = 3.0;
const CHANGE_REFILL_PER_SECOND: f64 = 1.0 / 3_600.0;
const CHANGE_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_CHANGE_BUCKETS: usize = 4_096;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Principal {
    Host,
    /// A submitted nickname, normalized case-insensitively. Unknown names are
    /// tracked the same way as real ones so throttling cannot enumerate accounts.
    Name(String),
    /// A signed-in viewer changing their password.
    Viewer(String),
}

#[derive(Clone, Debug)]
struct Bucket {
    tokens: f64,
    updated: Instant,
    seen: Instant,
}

impl Bucket {
    fn full(now: Instant, burst: f64) -> Self {
        Self {
            tokens: burst,
            updated: now,
            seen: now,
        }
    }

    fn refill(&mut self, now: Instant, rate: f64, burst: f64) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f64();
        self.tokens = (self.tokens + elapsed * rate).min(burst);
        self.updated = now;
        self.seen = now;
    }

    fn take(&mut self, now: Instant, rate: f64, burst: f64) -> Option<Duration> {
        self.refill(now, rate, burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            None
        } else {
            Some(retry_after((1.0 - self.tokens) / rate))
        }
    }
}

#[derive(Clone, Debug)]
struct PrincipalState {
    failures: u32,
    not_before: Option<Instant>,
    seen: Instant,
}

impl PrincipalState {
    fn new(now: Instant) -> Self {
        Self {
            failures: 0,
            not_before: None,
            seen: now,
        }
    }

    fn retry(&self, now: Instant) -> Option<Duration> {
        if now.saturating_duration_since(self.seen) > RESET_AFTER {
            return None;
        }
        self.not_before
            .and_then(|not_before| not_before.checked_duration_since(now))
            .filter(|delay| !delay.is_zero())
    }

    /// Returns the newly imposed delay when this failure put the account into a
    /// blocked window. Denied requests never call this, so retrying during a
    /// block does not extend it.
    fn note_failure(&mut self, now: Instant) -> Option<Duration> {
        if now.saturating_duration_since(self.seen) > RESET_AFTER {
            self.failures = 0;
            self.not_before = None;
        }
        self.failures = self.failures.saturating_add(1).min(1_000);
        self.seen = now;
        if self.failures <= FREE_FAILURES {
            self.not_before = None;
            return None;
        }
        let step = self.failures - FREE_FAILURES - 1;
        let seconds = BASE_DELAY_SECONDS
            .saturating_mul(1_u64 << step.min(6))
            .min(MAX_DELAY.as_secs());
        let delay = Duration::from_secs(seconds);
        self.not_before = Some(now + delay);
        Some(delay)
    }
}

struct Inner {
    clients: HashMap<ClientKey, Bucket>,
    passkey_clients: HashMap<ClientKey, Bucket>,
    principals: HashMap<Principal, PrincipalState>,
    changes: HashMap<String, Bucket>,
    last_sweep: Instant,
}

impl Inner {
    fn new(now: Instant) -> Self {
        Self {
            clients: HashMap::new(),
            passkey_clients: HashMap::new(),
            principals: HashMap::new(),
            changes: HashMap::new(),
            last_sweep: now,
        }
    }

    fn sweep(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_sweep) < SWEEP_EVERY {
            return;
        }
        self.last_sweep = now;
        self.clients
            .retain(|_, bucket| now.saturating_duration_since(bucket.seen) < CLIENT_IDLE);
        self.passkey_clients
            .retain(|_, bucket| now.saturating_duration_since(bucket.seen) < CLIENT_IDLE);
        self.changes
            .retain(|_, bucket| now.saturating_duration_since(bucket.seen) < CHANGE_IDLE);
        self.principals
            .retain(|_, state| now.saturating_duration_since(state.seen) <= RESET_AFTER);
    }

    fn evict_client(&mut self) {
        let victim = self
            .clients
            .iter()
            .min_by_key(|(_, bucket)| bucket.seen)
            .map(|(key, _)| *key);
        if let Some(key) = victim {
            self.clients.remove(&key);
        }
    }

    fn evict_passkey_client(&mut self) {
        let victim = self
            .passkey_clients
            .iter()
            .min_by_key(|(_, bucket)| bucket.seen)
            .map(|(key, _)| *key);
        if let Some(key) = victim {
            self.passkey_clients.remove(&key);
        }
    }

    fn evict_change(&mut self) {
        let victim = self
            .changes
            .iter()
            .min_by_key(|(_, bucket)| bucket.seen)
            .map(|(key, _)| key.clone());
        if let Some(key) = victim {
            self.changes.remove(&key);
        }
    }

    fn evict_principal(&mut self) {
        let victim = self
            .principals
            .iter()
            .min_by_key(|(key, state)| {
                (
                    matches!(key, Principal::Host | Principal::Viewer(_)),
                    state.seen,
                )
            })
            .map(|(key, _)| key.clone());
        if let Some(key) = victim {
            self.principals.remove(&key);
        }
    }
}

/// In-memory sign-in limiter. There is deliberately no persistence: a restart
/// clears a soft lockout, while failed guesses are still bounded between
/// restarts.
pub(crate) struct LoginLimiter {
    inner: Mutex<Inner>,
}

impl Default for LoginLimiter {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::new(Instant::now())),
        }
    }
}

impl LoginLimiter {
    pub(crate) fn check_principal(&self, principal: &Principal, now: Instant) -> Option<Duration> {
        let mut inner = self.inner.lock().expect("login limiter lock poisoned");
        inner.sweep(now);
        inner
            .principals
            .get(principal)
            .and_then(|state| state.retry(now))
    }

    /// Consumes one client attempt. This is deliberately done before the KDF so
    /// a simultaneous burst cannot all pass a read-only check.
    pub(crate) fn take_client(&self, client: ClientKey, now: Instant) -> Option<Duration> {
        let mut inner = self.inner.lock().expect("login limiter lock poisoned");
        inner.sweep(now);
        if !inner.clients.contains_key(&client) && inner.clients.len() >= MAX_CLIENTS {
            inner.evict_client();
        }
        let bucket = inner
            .clients
            .entry(client)
            .or_insert_with(|| Bucket::full(now, CLIENT_BURST));
        bucket.take(now, CLIENT_REFILL_PER_SECOND, CLIENT_BURST)
    }

    /// Limits passkey challenge/response traffic separately from password
    /// attempts. Passkey verification is cheap, but challenge state must stay
    /// bounded.
    pub(crate) fn take_passkey(&self, client: ClientKey, now: Instant) -> Option<Duration> {
        let mut inner = self.inner.lock().expect("login limiter lock poisoned");
        inner.sweep(now);
        if !inner.passkey_clients.contains_key(&client)
            && inner.passkey_clients.len() >= MAX_PASSKEY_CLIENTS
        {
            inner.evict_passkey_client();
        }
        let bucket = inner
            .passkey_clients
            .entry(client)
            .or_insert_with(|| Bucket::full(now, PASSKEY_BURST));
        bucket.take(now, PASSKEY_REFILL_PER_SECOND, PASSKEY_BURST)
    }

    /// Limits password changes separately: each one verifies the old password
    /// and hashes the new one, so repeated changes are a CPU cost even when the
    /// current password is already known.
    pub(crate) fn take_password_change(&self, viewer: &str, now: Instant) -> Option<Duration> {
        let mut inner = self.inner.lock().expect("login limiter lock poisoned");
        inner.sweep(now);
        if !inner.changes.contains_key(viewer) && inner.changes.len() >= MAX_CHANGE_BUCKETS {
            inner.evict_change();
        }
        let bucket = inner
            .changes
            .entry(viewer.to_owned())
            .or_insert_with(|| Bucket::full(now, CHANGE_BURST));
        bucket.take(now, CHANGE_REFILL_PER_SECOND, CHANGE_BURST)
    }

    pub(crate) fn finish(&self, principal: Principal, failed: bool, now: Instant) {
        let label = match &principal {
            Principal::Host => "host",
            Principal::Name(_) | Principal::Viewer(_) => "viewer",
        };
        let blocked_for = {
            let mut inner = self.inner.lock().expect("login limiter lock poisoned");
            inner.sweep(now);
            if failed {
                if !inner.principals.contains_key(&principal)
                    && inner.principals.len() >= MAX_PRINCIPALS
                {
                    inner.evict_principal();
                }
                let state = inner
                    .principals
                    .entry(principal)
                    .or_insert_with(|| PrincipalState::new(now));
                let first_block = state.failures == FREE_FAILURES;
                let delay = state.note_failure(now);
                first_block.then_some(delay).flatten()
            } else {
                inner.principals.remove(&principal);
                None
            }
        };
        if let Some(delay) = blocked_for {
            eprintln!(
                "sign-in: {label} account throttled for {}s after repeated failures",
                delay.as_secs().max(1)
            );
        }
    }
}

fn retry_after(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> ClientKey {
        ClientKey::V4([192, 0, 2, 1])
    }

    #[test]
    fn client_burst_is_strict_and_refills() {
        let now = Instant::now();
        let limiter = LoginLimiter::default();
        for _ in 0..10 {
            assert!(limiter.take_client(client(), now).is_none());
        }
        let retry = limiter.take_client(client(), now).expect("burst exhausted");
        assert!(retry >= Duration::from_secs(59), "{retry:?}");

        assert!(
            limiter
                .take_client(client(), now + Duration::from_secs(59))
                .is_some()
        );
        assert!(
            limiter
                .take_client(client(), now + Duration::from_secs(61))
                .is_none()
        );
    }

    #[test]
    fn failures_get_progressive_delays_that_do_not_extend_when_retried() {
        let now = Instant::now();
        let limiter = LoginLimiter::default();
        let principal = Principal::Name("alice".into());

        for _ in 0..5 {
            limiter.finish(principal.clone(), true, now);
        }
        assert!(limiter.check_principal(&principal, now).is_none());

        limiter.finish(principal.clone(), true, now);
        let retry = limiter
            .check_principal(&principal, now)
            .expect("sixth failure blocks");
        assert_eq!(retry, Duration::from_secs(5));

        // Refreshing during the block must not push the deadline out.
        for _ in 0..5 {
            assert!(limiter.check_principal(&principal, now).is_some());
        }
        assert!(
            limiter
                .check_principal(&principal, now + Duration::from_secs(5))
                .is_none()
        );

        limiter.finish(principal.clone(), true, now + Duration::from_secs(5));
        let retry = limiter
            .check_principal(&principal, now + Duration::from_secs(5))
            .expect("seventh failure blocks longer");
        assert_eq!(retry, Duration::from_secs(10));

        for _ in 0..20 {
            limiter.finish(principal.clone(), true, now + Duration::from_secs(5));
        }
        let retry = limiter
            .check_principal(&principal, now + Duration::from_secs(5))
            .expect("capped block");
        assert_eq!(retry, MAX_DELAY);
    }

    #[test]
    fn success_clears_the_principal_but_not_the_client_budget() {
        let now = Instant::now();
        let limiter = LoginLimiter::default();
        let principal = Principal::Host;
        for _ in 0..6 {
            limiter.finish(principal.clone(), true, now);
        }
        assert!(limiter.check_principal(&principal, now).is_some());

        limiter.finish(principal.clone(), false, now);
        assert!(limiter.check_principal(&principal, now).is_none());

        for _ in 0..10 {
            assert!(limiter.take_client(client(), now).is_none());
        }
        limiter.finish(principal, false, now);
        assert!(
            limiter.take_client(client(), now).is_some(),
            "a successful login must not refund the client budget"
        );
    }

    #[test]
    fn stale_principal_failures_are_forgotten() {
        let now = Instant::now();
        let limiter = LoginLimiter::default();
        let principal = Principal::Name("bob".into());
        for _ in 0..6 {
            limiter.finish(principal.clone(), true, now);
        }
        let later = now + RESET_AFTER + Duration::from_secs(1);
        assert!(limiter.check_principal(&principal, later).is_none());

        limiter.finish(principal.clone(), true, later);
        assert!(
            limiter.check_principal(&principal, later).is_none(),
            "a stale entry starts over instead of imposing the old delay"
        );
    }

    #[test]
    fn passkey_challenges_have_their_own_budget() {
        let now = Instant::now();
        let limiter = LoginLimiter::default();
        for _ in 0..20 {
            assert!(limiter.take_passkey(client(), now).is_none());
        }
        assert!(limiter.take_passkey(client(), now).is_some());
        assert!(
            limiter.take_client(client(), now).is_none(),
            "passkey traffic must not consume the password attempt budget"
        );
    }

    #[test]
    fn password_changes_have_a_small_separate_budget() {
        let now = Instant::now();
        let limiter = LoginLimiter::default();
        for _ in 0..3 {
            assert!(limiter.take_password_change("viewer-id", now).is_none());
        }
        let retry = limiter
            .take_password_change("viewer-id", now)
            .expect("change budget exhausted");
        assert!(retry >= Duration::from_secs(3_599), "{retry:?}");
        assert!(
            limiter
                .take_password_change("viewer-id", now + Duration::from_secs(3_601))
                .is_none()
        );
        assert!(limiter.take_password_change("other-viewer", now).is_none());
    }
}
