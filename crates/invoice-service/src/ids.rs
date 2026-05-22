//! prefixed resource ids for the api edge.
//!
//! database stores plain uuids; api responses present them as
//! `<prefix>_<uuid_simple>` so callers see ids like `cus_018f...`. parsing
//! strips the prefix and decodes the uuid.

use uuid::Uuid;

pub const CUSTOMER: &str = "cus";
pub const INVOICE: &str = "inv";
pub const LINE_ITEM: &str = "li";
pub const PAYMENT_ATTEMPT: &str = "pa";
pub const API_KEY: &str = "ak";
pub const WEBHOOK_ENDPOINT: &str = "we";
pub const WEBHOOK_DELIVERY: &str = "wd";
pub const WEBHOOK_EVENT: &str = "evt";
pub const BUSINESS: &str = "biz";

pub fn encode(prefix: &str, uuid: Uuid) -> String {
    format!("{prefix}_{}", uuid.simple())
}

pub fn parse(prefix: &str, input: &str) -> Option<Uuid> {
    let body = input.strip_prefix(prefix)?.strip_prefix('_')?;
    Uuid::parse_str(body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let id = Uuid::now_v7();
        let s = encode(CUSTOMER, id);
        assert!(s.starts_with("cus_"));
        assert_eq!(parse(CUSTOMER, &s), Some(id));
    }

    #[test]
    fn parse_rejects_wrong_prefix() {
        let id = Uuid::now_v7();
        let s = encode(CUSTOMER, id);
        assert_eq!(parse(INVOICE, &s), None);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert_eq!(parse(CUSTOMER, "cus"), None);
        assert_eq!(parse(CUSTOMER, "cus_"), None);
        assert_eq!(parse(CUSTOMER, "cus_not-a-uuid"), None);
    }
}
