//! HMAC-SHA256 signing helpers for webhook events.

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

fn build_base(event: &str, ts: i64, stream: Option<&str>) -> String {
    format!("{}{}{}", event, ts, stream.unwrap_or(""))
}

/// Create a `sha256=<hex>` signature for a webhook event.
pub fn sign(secret: &str, event: &str, ts: i64, stream: Option<&str>) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts keys of any size for SHA-256");
    mac.update(build_base(event, ts, stream).as_bytes());
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Verify a `sha256=<hex>` signature using constant-time comparison.
#[allow(dead_code)]
pub fn verify(secret: &str, event: &str, ts: i64, stream: Option<&str>, signature: &str) -> bool {
    let Some(provided_hex) = signature.strip_prefix("sha256=") else {
        return false;
    };

    let Ok(provided_bytes) = hex::decode(provided_hex) else {
        return false;
    };

    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(build_base(event, ts, stream).as_bytes());

    mac.verify_slice(&provided_bytes).is_ok()
}

#[cfg(test)]
mod tests {
    use super::{sign, verify};

    #[test]
    fn sign_and_verify_round_trip() {
        let sig = sign("secret", "stream.publish", 123, Some("live/main"));
        assert!(verify(
            "secret",
            "stream.publish",
            123,
            Some("live/main"),
            &sig
        ));
    }

    #[test]
    fn verify_rejects_bad_prefix() {
        assert!(!verify(
            "secret",
            "stream.publish",
            123,
            Some("live/main"),
            "md5=deadbeef"
        ));
    }

    #[test]
    fn verify_rejects_modified_signature() {
        let sig = sign("secret", "stream.publish", 123, Some("live/main"));
        let tampered = format!("{}00", sig);
        assert!(!verify(
            "secret",
            "stream.publish",
            123,
            Some("live/main"),
            &tampered
        ));
    }
}
