//! api key generation, parsing, hashing, and constant time comparison.
//!
//! format: `dodo_sk_<8 char prefix>_<32 char secret>`. see design.md §5 for
//! the rationale behind sha256 over a slow kdf.

use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};

const BRAND: &str = "dodo_sk_";
const PREFIX_BYTES: usize = 5; // 5 random bytes -> 8 base32 chars
const SECRET_BYTES: usize = 20; // 20 random bytes -> 32 base32 chars (~160 bits entropy)

#[derive(Debug, Clone)]
pub struct GeneratedKey {
    /// full key string returned to the caller exactly once.
    pub full: String,
    /// public prefix, stored in db and used for index lookup.
    pub prefix: String,
    /// sha256 of the secret portion. 32 bytes.
    pub secret_hash: [u8; 32],
}

#[derive(Debug, thiserror::Error)]
pub enum KeyParseError {
    #[error("missing brand prefix")]
    MissingBrand,
    #[error("malformed key shape")]
    Malformed,
}

pub fn generate() -> GeneratedKey {
    let mut prefix_bytes = [0u8; PREFIX_BYTES];
    let mut secret_bytes = [0u8; SECRET_BYTES];
    OsRng.fill_bytes(&mut prefix_bytes);
    OsRng.fill_bytes(&mut secret_bytes);

    let alphabet = base32::Alphabet::Rfc4648Lower { padding: false };
    let prefix = base32::encode(alphabet, &prefix_bytes);
    let secret = base32::encode(alphabet, &secret_bytes);

    let full = format!("{BRAND}{prefix}_{secret}");
    let secret_hash: [u8; 32] = Sha256::digest(secret.as_bytes()).into();

    GeneratedKey { full, prefix, secret_hash }
}

pub fn parse(input: &str) -> Result<(String, String), KeyParseError> {
    let body = input.strip_prefix(BRAND).ok_or(KeyParseError::MissingBrand)?;
    let (prefix, secret) = body.split_once('_').ok_or(KeyParseError::Malformed)?;
    if prefix.is_empty() || secret.is_empty() {
        return Err(KeyParseError::Malformed);
    }
    Ok((prefix.to_owned(), secret.to_owned()))
}

pub fn hash_secret(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// constant time byte slice equality. returns false immediately on length
/// mismatch (length is not secret here).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_produces_brand_prefixed_key_that_parses() {
        let key = generate();
        assert!(key.full.starts_with(BRAND));
        let (prefix, secret) = parse(&key.full).unwrap();
        assert_eq!(prefix, key.prefix);
        assert_eq!(hash_secret(&secret), key.secret_hash);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse("nope").is_err());
        assert!(parse("dodo_sk_").is_err());
        assert!(parse("dodo_sk_abc").is_err());
        assert!(parse("dodo_sk__abc").is_err());
    }

    #[test]
    fn ct_eq_works() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
    }
}
