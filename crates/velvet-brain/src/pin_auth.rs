//! Brain-local PIN verification and short-lived, profile-scoped grants.
//! Hashing and checking are CPU-bound. Call them on a blocking worker.
use std::{
    collections::HashMap,
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow, ensure};
use ring::{digest, pbkdf2};
use subtle::ConstantTimeEq;
use tokio::time::Instant;
use velvet_db::profiles::StoredPin;
use velvet_proto::profiles::{EVERYONE, PinUnlockResponse, Profile};

pub const DEFAULT_PBKDF2_ITERATIONS: u32 = 310_000;
pub const UNLOCK_TTL_SECS: u64 = 15 * 60;
/// How long a browser without a TV may stay on a viewer whose PIN it entered.
const VIEWER_TTL_SECS: u64 = 12 * 60 * 60;
const ATTEMPTS: u8 = 5;
const DELAYS: [u64; 4] = [30, 60, 120, 300];

pub fn validate_pin_format(pin: &str) -> bool {
    (4..=6).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit())
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| anyhow!("system randomness unavailable"))?;
    Ok(bytes)
}

pub fn hash_pin(profile_id: &str, pin: &str) -> Result<StoredPin> {
    ensure!(validate_pin_format(pin), "PIN must be 4 to 6 ASCII digits");
    let salt = random::<16>()?;
    let mut hash = [0; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        NonZeroU32::new(DEFAULT_PBKDF2_ITERATIONS).unwrap(),
        &salt,
        pin.as_bytes(),
        &mut hash,
    );
    Ok(StoredPin {
        profile_id: profile_id.into(),
        salt: hex::encode(salt),
        hash: hex::encode(hash),
        pin_len: pin.len() as u8,
        iterations: DEFAULT_PBKDF2_ITERATIONS,
        updated_at: chrono::Utc::now().to_rfc3339(),
    })
}

/// Cryptographic primitive only. Interactive checks must use the manager.
pub fn verify_pin(stored: &StoredPin, pin: &str) -> bool {
    let Some(iterations) = NonZeroU32::new(stored.iterations) else {
        return false;
    };
    let mut salt = [0; 16];
    let mut hash = [0; 32];
    validate_pin_format(pin)
        && hex::decode_to_slice(&stored.salt, &mut salt).is_ok()
        && hex::decode_to_slice(&stored.hash, &mut hash).is_ok()
        && pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            iterations,
            &salt,
            pin.as_bytes(),
            &hash,
        )
        .is_ok()
        && pin.len() == usize::from(stored.pin_len)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinCheckFailure {
    Invalid { attempts_left: u8 },
    Locked { retry_after_secs: u64 },
}

#[derive(Default)]
struct Attempts {
    failures: u8,
    until: Option<Instant>,
}

impl Attempts {
    fn retry_in(&self, now: Instant) -> u64 {
        let Some(until) = self.until else { return 0 };
        let remaining = until.saturating_duration_since(now);
        remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
    }

    fn fail(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= ATTEMPTS {
            let step = usize::from(self.failures - ATTEMPTS).min(DELAYS.len() - 1);
            self.until = Some(now + Duration::from_secs(DELAYS[step]));
        }
    }
}

#[derive(Default)]
struct ProfileAttempts {
    profile: Attempts,
    clients: HashMap<String, Attempts>,
}

impl ProfileAttempts {
    fn check(
        &mut self,
        client_key: &str,
        verify: impl FnOnce() -> bool,
    ) -> Result<(), PinCheckFailure> {
        let now = Instant::now();
        let retry_after_secs = self
            .profile
            .retry_in(now)
            .max(self.clients.get(client_key).map_or(0, |c| c.retry_in(now)));
        if retry_after_secs > 0 {
            return Err(PinCheckFailure::Locked { retry_after_secs });
        }
        if verify() {
            // A parent succeeding on their phone must not refill another
            // client's remaining attempts.
            self.profile = Attempts::default();
            self.clients.remove(client_key);
            return Ok(());
        }
        let now = Instant::now();
        self.profile.fail(now);
        let client = self.clients.entry(client_key.into()).or_default();
        client.fail(now);
        let retry_after_secs = self.profile.retry_in(now).max(client.retry_in(now));
        if retry_after_secs > 0 {
            Err(PinCheckFailure::Locked { retry_after_secs })
        } else {
            Err(PinCheckFailure::Invalid {
                attempts_left: ATTEMPTS - self.profile.failures.max(client.failures),
            })
        }
    }
}

struct Grant {
    digest: [u8; 32],
    scope: String,
    expires: Instant,
}

/// Staying on a viewer is not permission to change that viewer's PIN, which is what the
/// plain profile scope grants.
fn viewer_scope(profile_id: &str) -> String {
    format!("viewing:{profile_id}")
}

fn token_digest(token: &str) -> [u8; 32] {
    digest::digest(&digest::SHA256, token.as_bytes())
        .as_ref()
        .try_into()
        .unwrap()
}

#[derive(Default)]
pub struct PinAuthManager {
    attempts: Mutex<HashMap<String, Arc<Mutex<ProfileAttempts>>>>,
    grants: Mutex<Vec<Grant>>,
}

impl PinAuthManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Serialize verification with failure accounting for just this profile.
    /// The first wrong guess after a cooldown escalates until a successful check.
    pub fn check_pin(
        &self,
        stored: &StoredPin,
        client_key: &str,
        pin: &str,
    ) -> Result<(), PinCheckFailure> {
        let attempts = self
            .attempts
            .lock()
            .unwrap()
            .entry(stored.profile_id.clone())
            .or_default()
            .clone();
        attempts
            .lock()
            .unwrap()
            .check(client_key, || verify_pin(stored, pin))
    }

    pub fn issue_unlock_token(&self, scope_profile_id: &str) -> Result<PinUnlockResponse> {
        ensure!(!scope_profile_id.is_empty(), "missing unlock scope");
        Ok(PinUnlockResponse {
            token: self.grant(scope_profile_id.into(), UNLOCK_TTL_SECS)?,
            expires_in_secs: UNLOCK_TTL_SECS,
            scope_profile_id: scope_profile_id.into(),
        })
    }

    pub(crate) fn issue_viewer_token(&self, profile_id: &str) -> Result<String> {
        self.grant(viewer_scope(profile_id), VIEWER_TTL_SECS)
    }

    pub(crate) fn validate_viewer_token(&self, token: &str, profile_id: &str) -> bool {
        self.validate_unlock_token(token, &viewer_scope(profile_id))
    }

    fn grant(&self, scope: String, ttl_secs: u64) -> Result<String> {
        let token = hex::encode(random::<32>()?);
        let mut grants = self.grants.lock().unwrap();
        let now = Instant::now();
        grants.retain(|g| g.expires > now);
        grants.push(Grant {
            digest: token_digest(&token),
            scope,
            expires: now + Duration::from_secs(ttl_secs),
        });
        Ok(token)
    }

    pub fn validate_unlock_token(&self, token: &str, required_scope: &str) -> bool {
        if token.len() != 64 {
            return false;
        }
        let digest = token_digest(token);
        let mut grants = self.grants.lock().unwrap();
        let now = Instant::now();
        grants.retain(|g| g.expires > now);
        // Always compare every digest. Neither the matching index nor an
        // initial matching byte prefix can end the search early.
        let mut valid = subtle::Choice::from(0);
        for g in grants.iter() {
            valid |=
                g.digest.ct_eq(&digest) & subtle::Choice::from(u8::from(g.scope == required_scope));
        }
        valid.into()
    }

    pub fn revoke_unlock_token(&self, token: &str) {
        let digest = token_digest(token);
        self.grants
            .lock()
            .unwrap()
            .retain(|g| !bool::from(g.digest.ct_eq(&digest)));
    }

    pub fn revoke_for_profile(&self, profile_id: &str) {
        let viewing = viewer_scope(profile_id);
        self.grants
            .lock()
            .unwrap()
            .retain(|g| g.scope != profile_id && g.scope != viewing);
    }

    pub fn revoke_all(&self) {
        self.grants.lock().unwrap().clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinRequirement {
    pub profile_id: String,
    pub pin_length: u8,
}

pub fn profile_transition_pin_requirement(
    from: &Profile,
    to: &Profile,
    guardian_pin_len: Option<u8>,
) -> Option<PinRequirement> {
    if from.id == to.id {
        return None;
    }
    if to.pin_required {
        // Missing display metadata must never skip verification.
        return Some(PinRequirement {
            profile_id: to.id.clone(),
            pin_length: to.pin_length.unwrap_or(4),
        });
    }
    if from.is_restricted() {
        return guardian_pin_len.map(|pin_length| PinRequirement {
            profile_id: EVERYONE.into(),
            pin_length,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use PinCheckFailure::*;

    #[test]
    fn pbkdf2_round_trip_and_private_debug() {
        for valid in ["0000", "01234", "123456"] {
            assert!(validate_pin_format(valid));
        }
        for invalid in [
            "",
            "123",
            "1234567",
            "1 23",
            "123a",
            "１２３４",
            "11é",
            "1234\n",
        ] {
            assert!(!validate_pin_format(invalid));
            assert!(hash_pin("p", invalid).is_err());
        }
        let mut stored = hash_pin("p", "01234").unwrap();
        assert_eq!(
            (
                stored.iterations,
                stored.pin_len,
                stored.salt.len(),
                stored.hash.len()
            ),
            (310_000, 5, 32, 64)
        );
        assert_ne!(stored.salt, hash_pin("p", "01234").unwrap().salt);
        assert!(verify_pin(&stored, "01234"));
        assert!(!verify_pin(&stored, "01235"));
        let debug = format!("{stored:?}");
        assert!(!debug.contains(&stored.salt) && !debug.contains(&stored.hash));
        assert_eq!(debug.matches("[REDACTED]").count(), 2);
        stored.iterations = 1;
        assert!(!verify_pin(&stored, "01234"));
        stored.iterations = 0;
        assert!(!verify_pin(&stored, "01234"));
    }

    #[tokio::test(start_paused = true)]
    async fn lockout_is_profile_wide_escalates_and_resets() {
        let mut state = ProfileAttempts::default();
        for attempts_left in (1..=4).rev() {
            assert_eq!(
                state.check(&attempts_left.to_string(), || false),
                Err(Invalid { attempts_left })
            );
        }
        for retry_after_secs in [30, 60, 120, 300, 300] {
            assert_eq!(
                state.check("tv", || false),
                Err(Locked { retry_after_secs })
            );
            tokio::time::advance(Duration::from_millis(retry_after_secs * 1000 - 1)).await;
            assert_eq!(
                state.check("phone", || panic!("locked verification")),
                Err(Locked {
                    retry_after_secs: 1
                })
            );
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        assert!(state.check("tv", || true).is_ok());
        assert_eq!(
            state.check("tv", || false),
            Err(Invalid { attempts_left: 4 })
        );
    }

    #[test]
    fn another_clients_success_does_not_refill_attempts() {
        let mut state = ProfileAttempts::default();
        for _ in 0..4 {
            assert!(state.check("tv", || false).is_err());
        }
        assert!(state.check("phone", || true).is_ok());
        assert_eq!(
            state.check("tv", || false),
            Err(Locked {
                retry_after_secs: 30
            })
        );
        assert!(state.check("phone", || true).is_ok());
        assert!(matches!(state.check("tv", || true), Err(Locked { .. })));
    }

    #[test]
    fn independent_profiles_and_clients() {
        let manager = PinAuthManager::new();
        let mut stored = hash_pin("p", "1234").unwrap();
        for _ in 0..4 {
            assert!(manager.check_pin(&stored, "tv", "").is_err());
        }
        assert_eq!(
            manager.check_pin(&stored, "tv", ""),
            Err(Locked {
                retry_after_secs: 30
            })
        );
        assert!(matches!(
            manager.check_pin(&stored, "elsewhere", "1234"),
            Err(Locked { .. })
        ));
        stored.profile_id = "another".into();
        assert_eq!(manager.check_pin(&stored, "tv", "1234"), Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn tokens_have_exact_scope_expiry_and_revocation() {
        let manager = PinAuthManager::new();
        let a = manager.issue_unlock_token("a").unwrap();
        let b = manager.issue_unlock_token("b").unwrap();
        assert_eq!(a.token.len(), 64);
        assert_eq!(a.expires_in_secs, 900);
        assert!(!manager.validate_unlock_token(&a.token, "b"));
        assert!(!manager.validate_unlock_token(&b.token, "a"));
        assert!(manager.validate_unlock_token(&a.token, "a"));
        manager.revoke_unlock_token(&a.token);
        assert!(!manager.validate_unlock_token(&a.token, "a"));
        let a = manager.issue_unlock_token("a").unwrap();
        manager.revoke_for_profile("a");
        assert!(!manager.validate_unlock_token(&a.token, "a"));
        tokio::time::advance(Duration::from_secs(899)).await;
        assert!(manager.validate_unlock_token(&b.token, "b"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!manager.validate_unlock_token(&b.token, "b"));
        let a = manager.issue_unlock_token("a").unwrap();
        manager.revoke_all();
        assert!(!manager.validate_unlock_token(&a.token, "a"));
    }

    #[test]
    fn transition_matrix() {
        for restricted in [false, true] {
            for protected in [false, true] {
                for guardian in [None, Some(6)] {
                    for same in [false, true] {
                        let from = Profile {
                            is_kids: restricted,
                            ..Profile::everyone()
                        };
                        let to = Profile {
                            id: if same {
                                from.id.clone()
                            } else {
                                "child".into()
                            },
                            is_kids: true,
                            pin_required: protected,
                            pin_length: protected.then_some(4),
                            ..Profile::everyone()
                        };
                        let requirement = profile_transition_pin_requirement(&from, &to, guardian);
                        let expected = match (same, protected, restricted, guardian) {
                            (true, _, _, _) => None,
                            (_, true, _, _) => Some(("child", 4)),
                            (_, _, true, Some(len)) => Some((EVERYONE, len)),
                            _ => None,
                        };
                        assert_eq!(
                            requirement
                                .as_ref()
                                .map(|p| (p.profile_id.as_str(), p.pin_length)),
                            expected
                        );
                    }
                }
            }
        }
    }
}
