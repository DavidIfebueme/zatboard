use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::store::{Store, StoreError, User};

pub const INVITE_TTL_DAYS: u32 = 7;
pub const CHALLENGE_TTL_SECONDS: i64 = 10 * 60;
pub const SESSION_TTL_SECONDS: i64 = 30 * 24 * 60 * 60;

const INVITE_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const INVITE_LENGTH: usize = 10;
const INVITE_BITS: u32 = 50;
const SECONDS_PER_DAY: i64 = 24 * 60 * 60;

#[derive(Clone)]
pub struct Identity {
    store: Store,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub user_id: i64,
    pub challenge: [u8; 16],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub user_id: i64,
    pub token: [u8; 16],
}

impl Identity {
    pub fn new(store: Store) -> Self {
        Self { store }
    }

    pub fn issue_invite(
        &self,
        created_by: Option<i64>,
        ttl_days: u32,
        now: i64,
    ) -> Result<String, IdentityError> {
        let code = encode_invite(random_invite_value());
        let expires_at = now + i64::from(ttl_days) * SECONDS_PER_DAY;
        self.store
            .create_invite(hash_invite(&code), created_by, now, expires_at)?;
        Ok(code)
    }

    pub fn register(
        &self,
        reply_ua: String,
        display_name: String,
        invite: String,
        now: i64,
    ) -> Result<Registration, IdentityError> {
        validate_display_name(&display_name)?;
        if self.store.user_by_reply(&reply_ua)?.is_some() {
            return Err(IdentityError::AlreadyRegistered);
        }
        if self.store.user_by_name(&display_name)?.is_some() {
            return Err(IdentityError::DisplayNameTaken);
        }
        let code = normalize_invite(&invite)?;
        let user_id =
            match self
                .store
                .register_user(hash_invite(&code), &reply_ua, &display_name, now)
            {
                Ok(user_id) => user_id,
                Err(StoreError::InviteUnavailable) => return Err(IdentityError::InvalidInvite),
                Err(error) => return Err(error.into()),
            };
        self.issue_challenge(user_id, now)
    }

    pub fn authenticate(&self, challenge: [u8; 16], now: i64) -> Result<Session, IdentityError> {
        let user_id = self
            .store
            .consume_challenge(hash_bytes(&challenge), now)?
            .ok_or(IdentityError::InvalidChallenge)?;
        let user = self
            .store
            .user_by_id(user_id)?
            .ok_or(IdentityError::Unauthorized)?;
        if user.banned_at.is_some() {
            return Err(IdentityError::Unauthorized);
        }
        self.store.activate_user(user_id)?;
        let token = random_bytes::<16>();
        self.store
            .create_session(hash_bytes(&token), user_id, now, now + SESSION_TTL_SECONDS)?;
        Ok(Session { user_id, token })
    }

    pub fn auth_request(&self, reply_ua: String, now: i64) -> Result<Registration, IdentityError> {
        let user = self
            .store
            .user_by_reply(&reply_ua)?
            .ok_or(IdentityError::UnknownUser)?;
        if user.banned_at.is_some() {
            return Err(IdentityError::UnknownUser);
        }
        self.issue_challenge(user.id, now)
    }

    pub fn verify_token(&self, token: [u8; 16], now: i64) -> Result<User, IdentityError> {
        self.store
            .session_user(token_hash(token), now)?
            .ok_or(IdentityError::Unauthorized)
    }

    pub fn revoke(&self, token: [u8; 16], now: i64) -> Result<(), IdentityError> {
        self.store.revoke_session(token_hash(token), now)?;
        Ok(())
    }

    fn issue_challenge(&self, user_id: i64, now: i64) -> Result<Registration, IdentityError> {
        let challenge = random_bytes::<16>();
        self.store.create_challenge(
            hash_bytes(&challenge),
            user_id,
            now,
            now + CHALLENGE_TTL_SECONDS,
        )?;
        Ok(Registration { user_id, challenge })
    }
}

pub fn encode_invite(value: u64) -> String {
    let mut remaining = value & ((1u64 << INVITE_BITS) - 1);
    let mut code = String::with_capacity(INVITE_LENGTH);
    let mut symbols = [0u8; INVITE_LENGTH];
    for slot in symbols.iter_mut().rev() {
        *slot = INVITE_ALPHABET[(remaining & 0x1f) as usize];
        remaining >>= 5;
    }
    code.extend(symbols.iter().map(|&symbol| symbol as char));
    code
}

pub fn normalize_invite(code: &str) -> Result<String, IdentityError> {
    let mut normalized = String::with_capacity(INVITE_LENGTH);
    for character in code.chars() {
        if character == '-' {
            continue;
        }
        let upper = character.to_ascii_uppercase();
        let mapped = match upper {
            'I' | 'L' => '1',
            'O' => '0',
            other => other,
        };
        if !mapped.is_ascii() || !INVITE_ALPHABET.contains(&(mapped as u8)) {
            return Err(IdentityError::InvalidInvite);
        }
        normalized.push(mapped);
    }
    if normalized.len() != INVITE_LENGTH {
        return Err(IdentityError::InvalidInvite);
    }
    Ok(normalized)
}

pub fn hash_invite(code: &str) -> [u8; 32] {
    hash_bytes(code.as_bytes())
}

pub fn validate_display_name(name: &str) -> Result<(), IdentityError> {
    if !(3..=32).contains(&name.len()) {
        return Err(IdentityError::InvalidName);
    }
    if !name.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
    }) {
        return Err(IdentityError::InvalidName);
    }
    Ok(())
}

pub fn token_hash(token: [u8; 16]) -> [u8; 32] {
    hash_bytes(&token)
}

fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

fn random_invite_value() -> u64 {
    u64::from_be_bytes(random_bytes::<8>()) & ((1u64 << INVITE_BITS) - 1)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("invalid invite code")]
    InvalidInvite,
    #[error("invalid display name")]
    InvalidName,
    #[error("reply address is already registered")]
    AlreadyRegistered,
    #[error("display name is already in use")]
    DisplayNameTaken,
    #[error("unknown reply address")]
    UnknownUser,
    #[error("invalid or expired challenge")]
    InvalidChallenge,
    #[error("invalid or expired session")]
    Unauthorized,
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn identity() -> (tempfile::TempDir, Identity) {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("zatboard.db")).unwrap();
        (dir, Identity::new(store))
    }

    fn register(identity: &Identity, code: &str, name: &str, now: i64) -> Registration {
        identity
            .register(format!("u1{name}"), name.to_string(), code.to_string(), now)
            .unwrap()
    }

    #[test]
    fn encodes_invite_codes_in_crockford_base32() {
        for (value, code) in [
            (0, "0000000000"),
            (1, "0000000001"),
            (31, "000000000Z"),
            (1 << 45, "1000000000"),
            (u64::MAX, "ZZZZZZZZZZ"),
        ] {
            assert_eq!(encode_invite(value), code);
        }
    }

    #[test]
    fn normalizes_typed_invite_codes() {
        for (typed, code) in [
            ("ABCDEFGHJK", "ABCDEFGHJK"),
            ("abcdefghjk", "ABCDEFGHJK"),
            ("abcd-efgh-jk", "ABCDEFGHJK"),
            ("il0o123456", "1100123456"),
        ] {
            assert_eq!(normalize_invite(typed).unwrap(), code);
        }
        for invalid in ["", "ABCDEFGHJ", "ABCDEFGHJKL", "ABCDEFGHJU", "ABCDEFGHJ!"] {
            assert!(matches!(
                normalize_invite(invalid),
                Err(IdentityError::InvalidInvite)
            ));
        }
    }

    #[test]
    fn registers_authenticates_and_verifies() {
        let (_dir, identity) = identity();
        let invite = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        let registration = register(&identity, &invite, "alice", 1_000);
        let session = identity
            .authenticate(registration.challenge, 1_001)
            .unwrap();
        let user = identity.verify_token(session.token, 1_002).unwrap();
        assert_eq!(user.id, registration.user_id);
        assert_eq!(user.display_name, "alice");
        assert_eq!(user.status, "active");

        let relogin = identity.auth_request("u1alice".to_string(), 2_000).unwrap();
        let fresh = identity.authenticate(relogin.challenge, 2_001).unwrap();
        assert_eq!(
            identity.verify_token(fresh.token, 2_002).unwrap().id,
            user.id
        );
        assert_eq!(
            identity.verify_token(session.token, 2_002).unwrap().id,
            user.id
        );
    }

    #[test]
    fn refuses_invalid_and_used_invites() {
        let (_dir, identity) = identity();
        assert!(matches!(
            identity.register(
                "u1mallory".to_string(),
                "mallory".to_string(),
                "not-an-invite".to_string(),
                1_000
            ),
            Err(IdentityError::InvalidInvite)
        ));

        let invite = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        register(&identity, &invite, "alice", 1_000);
        assert!(matches!(
            identity.register("u1bob".to_string(), "bob".to_string(), invite, 1_001),
            Err(IdentityError::InvalidInvite)
        ));
    }

    #[test]
    fn refuses_wrong_and_expired_challenges() {
        let (_dir, identity) = identity();
        let invite = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        let registration = register(&identity, &invite, "alice", 1_000);

        let mut wrong = registration.challenge;
        wrong[0] ^= 0xFF;
        assert!(matches!(
            identity.authenticate(wrong, 1_001),
            Err(IdentityError::InvalidChallenge)
        ));
        identity
            .authenticate(registration.challenge, 1_002)
            .unwrap();
        assert!(matches!(
            identity.authenticate(registration.challenge, 1_003),
            Err(IdentityError::InvalidChallenge)
        ));

        let invite = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        let expired = register(&identity, &invite, "bob", 1_000);
        assert!(matches!(
            identity.authenticate(expired.challenge, 1_000 + CHALLENGE_TTL_SECONDS),
            Err(IdentityError::InvalidChallenge)
        ));
    }

    #[test]
    fn refuses_expired_and_revoked_tokens() {
        let (_dir, identity) = identity();
        let invite = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        let registration = register(&identity, &invite, "alice", 1_000);
        let session = identity
            .authenticate(registration.challenge, 1_001)
            .unwrap();
        assert!(matches!(
            identity.verify_token(session.token, 1_001 + SESSION_TTL_SECONDS),
            Err(IdentityError::Unauthorized)
        ));

        let relogin = identity.auth_request("u1alice".to_string(), 2_000).unwrap();
        let fresh = identity.authenticate(relogin.challenge, 2_001).unwrap();
        identity.revoke(fresh.token, 2_002).unwrap();
        assert!(matches!(
            identity.verify_token(fresh.token, 2_003),
            Err(IdentityError::Unauthorized)
        ));
    }

    #[test]
    fn refuses_challenges_and_sessions_for_banned_users() {
        let (_dir, identity) = identity();
        let invite = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        let registration = register(&identity, &invite, "alice", 1_000);
        identity
            .store
            .set_banned(registration.user_id, true, 1_100)
            .unwrap();

        assert!(matches!(
            identity.auth_request("u1alice".to_string(), 1_200),
            Err(IdentityError::UnknownUser)
        ));
        assert!(matches!(
            identity.authenticate(registration.challenge, 1_201),
            Err(IdentityError::Unauthorized)
        ));

        identity
            .store
            .set_banned(registration.user_id, false, 1_300)
            .unwrap();
        let relogin = identity.auth_request("u1alice".to_string(), 1_400).unwrap();
        let session = identity.authenticate(relogin.challenge, 1_401).unwrap();
        assert!(identity.verify_token(session.token, 1_402).is_ok());
    }

    #[test]
    fn refuses_duplicate_display_names_and_unknown_reply_addresses() {
        let (_dir, identity) = identity();
        let first = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        register(&identity, &first, "alice", 1_000);

        let second = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        assert!(matches!(
            identity.register("u1other".to_string(), "alice".to_string(), second, 1_001),
            Err(IdentityError::DisplayNameTaken)
        ));

        assert!(matches!(
            identity.auth_request("u1missing".to_string(), 1_002),
            Err(IdentityError::UnknownUser)
        ));
    }

    #[test]
    fn refuses_a_second_registration_for_the_same_reply_address() {
        let (_dir, identity) = identity();
        let first = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        register(&identity, &first, "alice", 1_000);
        let second = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        assert!(matches!(
            identity.register("u1alice".to_string(), "other".to_string(), second, 1_001),
            Err(IdentityError::AlreadyRegistered)
        ));
    }

    #[test]
    fn failed_registration_keeps_the_invite_redeemable() {
        let (_dir, identity) = identity();
        let first = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        register(&identity, &first, "alice", 1_000);
        let second = identity.issue_invite(None, INVITE_TTL_DAYS, 1_000).unwrap();
        assert!(matches!(
            identity.register(
                "u1alice".to_string(),
                "other".to_string(),
                second.clone(),
                1_001
            ),
            Err(IdentityError::AlreadyRegistered)
        ));
        assert!(identity
            .register("u1other".to_string(), "other".to_string(), second, 1_002)
            .is_ok());
    }

    #[test]
    fn validates_display_names() {
        for (name, valid) in [
            ("ab", false),
            ("alice", true),
            ("Alice", false),
            ("alice smith", false),
            ("alice_1", true),
            ("alice-1", true),
            ("a1234567890123456789012345678901", true),
            ("a12345678901234567890123456789012", false),
        ] {
            assert_eq!(validate_display_name(name).is_ok(), valid, "{name}");
        }
    }
}
