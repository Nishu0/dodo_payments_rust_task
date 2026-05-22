//! hmac sha256 webhook signing.
//!
//! header on every delivery:
//!
//!   Dodo-Signature: t=<unix ts>,v1=<hex hmac sha256(secret, "t.body")>
//!
//! the body is signed byte for byte; we control the serialisation so no
//! canonicalisation is needed.

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub fn sign(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("hmac accepts any length key");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    hex::encode(bytes)
}

pub fn header_value(timestamp: i64, signature_hex: &str) -> String {
    format!("t={timestamp},v1={signature_hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_is_deterministic_for_same_inputs() {
        let s1 = sign(b"secret", 1716_000_000, b"{\"hello\":\"world\"}");
        let s2 = sign(b"secret", 1716_000_000, b"{\"hello\":\"world\"}");
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 64); // 32 bytes hex
    }

    #[test]
    fn signing_changes_with_each_input() {
        let s = sign(b"secret", 1716_000_000, b"body");
        let s_other_secret = sign(b"other", 1716_000_000, b"body");
        let s_other_ts = sign(b"secret", 1716_000_001, b"body");
        let s_other_body = sign(b"secret", 1716_000_000, b"body!");
        assert_ne!(s, s_other_secret);
        assert_ne!(s, s_other_ts);
        assert_ne!(s, s_other_body);
    }

    #[test]
    fn header_value_format() {
        assert_eq!(
            header_value(1716_000_000, "deadbeef"),
            "t=1716000000,v1=deadbeef"
        );
    }
}
