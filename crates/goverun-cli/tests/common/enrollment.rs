use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha1::Sha1;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;
pub fn enrollment(email: &str) -> Value {
    json!({"email":email,"password":Uuid::new_v4().to_string()})
}

pub fn authenticate_enrollment(data: &mut Value) {
    let mut seed = [0u8; 20];
    getrandom::fill(&mut seed).unwrap();
    data["seed"] = hex::encode(seed).into();
    data["code"] = code(&seed, 0).into();
}

pub fn code(seed: &[u8], ahead: u64) -> String {
    let step = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 30
        + ahead;
    let mut mac = Hmac::<Sha1>::new_from_slice(seed).unwrap();
    mac.update(&step.to_be_bytes());
    let bytes = mac.finalize().into_bytes();
    let offset = (bytes[19] & 15) as usize;
    let digits = (u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) & 0x7fffffff)
        % 1_000_000;
    format!("{digits:06}")
}
