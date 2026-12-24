use super::{ApiError, denied};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use sha1::Sha1;
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::{Semaphore, SemaphorePermit};

// Wait before opening a SQL transaction. Bound both the waiting room and
// Argon2 memory, including blocking jobs that outlive a disconnected caller.
pub(super) type Slot = Arc<SemaphorePermit<'static>>;

pub(super) async fn slot() -> Result<Slot, ApiError> {
    static WAITING: Semaphore = Semaphore::const_new(256);
    static HASHING: Semaphore = Semaphore::const_new(4);
    let busy = || ApiError::Unavailable("Authentication busy".into());
    let _waiting = WAITING.try_acquire().map_err(|_| busy())?;
    let permit = tokio::time::timeout(Duration::from_secs(15), HASHING.acquire())
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())?;
    Ok(Arc::new(permit))
}

pub fn validate(password: &str) -> Result<(), ApiError> {
    if password.len() > 512 {
        return Err(ApiError::BadRequest(
            "Password is too long. Try a shorter one.".into(),
        ));
    }
    if password.chars().count() < 8 {
        return Err(ApiError::BadRequest("Use at least 8 characters.".into()));
    }
    Ok(())
}

pub(super) async fn hash(password: String, slot: Slot) -> Result<String, ApiError> {
    validate(&password)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        Argon2::default()
            .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
            .map(|phc| phc.to_string())
            .map_err(|_| ApiError::NotReady)
    })
    .await
    .map_err(|_| ApiError::NotReady)?
}

pub(super) async fn matches(
    password: String,
    stored: String,
    slot: Slot,
) -> Result<bool, ApiError> {
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        let hash = PasswordHash::new(&stored).map_err(|_| ApiError::NotReady)?;
        Ok(Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok())
    })
    .await
    .map_err(|_| ApiError::NotReady)?
}

// RFC 6238, compatible with the six-digit, 30-second authenticator default.
fn code(key: &[u8], step: i64) -> String {
    let mut mac = Hmac::<Sha1>::new_from_slice(key).expect("HMAC supports arbitrary keys");
    mac.update(&step.to_be_bytes());
    let bytes = mac.finalize().into_bytes();
    let i = (bytes[19] & 15) as usize;
    let n = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) & 0x7fff_ffff;
    format!("{:06}", n % 1_000_000)
}

pub fn verify(seed: &str, otp: &str, previous: i64) -> Result<i64, ApiError> {
    let key = hex::decode(seed).map_err(|_| denied())?;
    if key.len() != 20 || otp.len() != 6 {
        return Err(denied());
    }
    let now = chrono::Utc::now().timestamp() / 30;
    for step in [now, now - 1, now + 1] {
        if step > previous && bool::from(code(&key, step).as_bytes().ct_eq(otp.as_bytes())) {
            return Ok(step);
        }
    }
    Err(denied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_length_counts_characters_and_caps_bytes() {
        assert!(validate(&"🦀".repeat(7)).is_err());
        assert!(validate(&"🦀".repeat(8)).is_ok());
        assert!(validate(&"é".repeat(256)).is_ok());
        assert!(validate(&("é".repeat(256) + "x")).is_err());
    }

    #[test]
    fn rfc6238_vectors_and_replay() {
        let key = b"12345678901234567890";
        assert_eq!(code(key, 59 / 30), "287082");
        assert_eq!(code(key, 1111111109 / 30), "081804");
        assert_eq!(code(key, 2000000000 / 30), "279037");
        let step = chrono::Utc::now().timestamp() / 30;
        let otp = code(key, step);
        assert!(verify(&hex::encode(key), &otp, step - 1).is_ok());
        assert!(verify(&hex::encode(key), &otp, step).is_err());
    }
}
