//! `.scexport` account-export crypto, byte-for-byte compatible with the iOS
//! `AccountCrypto` implementation so export files are interchangeable between
//! the iOS app and the Flutter apps.
//!
//! The encryption lives in [`crate::export_container`]; this module adds the
//! JSON payload the Flutter binding reads and writes.

use std::collections::HashMap;

use crate::export_container::{self, ContainerError};

/// Failures that can occur encrypting or decrypting a `.scexport` payload.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum CryptoError {
    /// The bytes are too short, lack the `"SCEX"` magic, or are otherwise
    /// structurally invalid.
    #[error("invalid .scexport file format: {0}")]
    InvalidFormat(&'static str),

    /// The version byte is not one of the supported versions (v1/v2/v3).
    #[error("unsupported .scexport version: {0:#04x}")]
    UnsupportedVersion(u8),

    /// AES-GCM authentication failed — wrong password or corrupted file.
    #[error("decryption failed: invalid password or corrupted file")]
    DecryptAuthFailure,

    /// The decrypted bytes are not valid UTF-8 / valid JSON.
    #[error("invalid export JSON: {0}")]
    InvalidJson(String),

    /// A required field was missing or empty in the decrypted payload.
    #[error("missing required field: {0}")]
    MissingField(&'static str),
}

impl From<ContainerError> for CryptoError {
    fn from(error: ContainerError) -> Self {
        match error {
            ContainerError::InvalidFormat(detail) => Self::InvalidFormat(detail),
            ContainerError::UnsupportedVersion(version) => Self::UnsupportedVersion(version),
            ContainerError::AuthFailure => Self::DecryptAuthFailure,
            // Encryption only fails on absurd input sizes; surface as a JSON-ish
            // internal error rather than inventing a new variant.
            ContainerError::EncryptionFailed => Self::InvalidJson(error.to_string()),
        }
    }
}

/// The decrypted `.scexport` JSON payload.
///
/// `#[serde(rename_all = "camelCase")]` makes the Rust field names match the
/// exact JSON keys the iOS app writes (`providerType`, `createdAt`, …). The
/// credential map keys are the iOS keys verbatim (`issuerID`, `privateKeyID`,
/// `privateKey` for Apple; `serviceAccountJSON` for Firebase/Google Play) — the
/// FRB layer is responsible for remapping Apple keys to the App Store Connect
/// schema keys.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScexportPayload {
    /// Account id from the source app. Optional on read (older files always
    /// carry it); [`encrypt`] generates a fresh one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Human-readable account name. Required.
    pub name: String,
    /// Provider discriminator: `"apple"`, `"firebase"`, or `"googlePlay"`.
    /// Required.
    pub provider_type: String,
    /// ISO8601 creation timestamp. Optional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Optional account role (raw string, passed through unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Optional ISO8601 expiration timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiration_date: Option<String>,
    /// Optional permission rules, keyed by section → raw permission strings.
    /// Passed through unchanged; the core does not interpret them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<HashMap<String, Vec<String>>>,
    /// Optional per-app export scope: app bundle ids the file grants access to.
    /// Passed through unchanged; the core does not interpret it. Absent ⇒ None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps_bundles: Option<Vec<String>>,
    /// The provider credentials, keyed by the iOS credential keys. Required.
    pub credentials: HashMap<String, String>,
}

/// Decrypts a `.scexport` byte buffer with `password`, supporting v1/v2/v3.
///
/// # Errors
///
/// - [`CryptoError::InvalidFormat`] when the buffer is too short or lacks the
///   `"SCEX"` magic.
/// - [`CryptoError::UnsupportedVersion`] for an unknown version byte.
/// - [`CryptoError::DecryptAuthFailure`] when the password is wrong or the file
///   is corrupted (AES-GCM tag mismatch).
/// - [`CryptoError::InvalidJson`] when the decrypted bytes are not valid UTF-8
///   JSON.
/// - [`CryptoError::MissingField`] when `name`, `providerType`, or `credentials`
///   is missing/empty.
pub(crate) fn decrypt(bytes: &[u8], password: &str) -> Result<ScexportPayload, CryptoError> {
    let plaintext = export_container::open(bytes, password)?;

    let json = std::str::from_utf8(&plaintext)
        .map_err(|e| CryptoError::InvalidJson(format!("not valid UTF-8: {e}")))?;

    let payload: ScexportPayload =
        serde_json::from_str(json).map_err(|e| CryptoError::InvalidJson(e.to_string()))?;

    validate(&payload)?;
    Ok(payload)
}

/// Encrypts a payload into a v3 `.scexport` byte buffer with `password`.
///
/// Always writes the current v3 format (see [`export_container::seal`]).
///
/// # Errors
///
/// - [`CryptoError::MissingField`] when `name`, `providerType`, or
///   `credentials` is missing/empty.
/// - [`CryptoError::InvalidJson`] if the payload fails to serialize (should not
///   happen for well-formed inputs).
pub(crate) fn encrypt(payload: &ScexportPayload, password: &str) -> Result<Vec<u8>, CryptoError> {
    validate(payload)?;

    let json =
        serde_json::to_string(payload).map_err(|e| CryptoError::InvalidJson(e.to_string()))?;

    Ok(export_container::seal(json.as_bytes(), password)?)
}

/// Rejects payloads missing the fields the iOS importer treats as required.
fn validate(payload: &ScexportPayload) -> Result<(), CryptoError> {
    if payload.name.is_empty() {
        return Err(CryptoError::MissingField("name"));
    }
    if payload.provider_type.is_empty() {
        return Err(CryptoError::MissingField("providerType"));
    }
    if payload.credentials.is_empty() {
        return Err(CryptoError::MissingField("credentials"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid Apple payload for tests.
    fn apple_payload() -> ScexportPayload {
        let mut credentials = HashMap::new();
        credentials.insert("issuerID".to_string(), "issuer-123".to_string());
        credentials.insert("privateKeyID".to_string(), "key-abc".to_string());
        credentials.insert("privateKey".to_string(), "-----PEM-----".to_string());
        ScexportPayload {
            id: Some("acct-1".to_string()),
            name: "My Team".to_string(),
            provider_type: "apple".to_string(),
            created_at: Some("2024-01-01T00:00:00Z".to_string()),
            role: Some("ADMIN".to_string()),
            expiration_date: None,
            rules: None,
            apps_bundles: None,
            credentials,
        }
    }

    #[test]
    fn round_trip_v3_returns_same_payload() {
        let payload = apple_payload();
        let bytes = encrypt(&payload, "correct horse battery staple").unwrap();
        let decoded = decrypt(&bytes, "correct horse battery staple").unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn round_trip_preserves_apps_bundles_scope() {
        let mut payload = apple_payload();
        payload.apps_bundles = Some(vec!["com.a".to_string(), "com.b".to_string()]);

        let bytes = encrypt(&payload, "pw").unwrap();
        let decoded = decrypt(&bytes, "pw").unwrap();

        assert_eq!(
            decoded.apps_bundles,
            Some(vec!["com.a".to_string(), "com.b".to_string()])
        );
        assert_eq!(decoded, payload);
    }

    /// Backward compatibility: a payload/JSON without the `appsBundles` key must
    /// decode with `apps_bundles == None`, and serializing a `None` scope must
    /// OMIT the key entirely (older iOS builds never wrote it).
    #[test]
    fn apps_bundles_absent_decodes_to_none_and_is_omitted_when_none() {
        // Serialize omits the key when None.
        let payload = apple_payload();
        assert_eq!(payload.apps_bundles, None);
        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            !json.contains("appsBundles"),
            "None scope must be omitted from JSON, got: {json}"
        );

        // Deserialize a JSON that never mentions the key -> None.
        let legacy_json = r#"{
            "name": "My Team",
            "providerType": "apple",
            "credentials": { "issuerID": "issuer-123" }
        }"#;
        let decoded: ScexportPayload = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(decoded.apps_bundles, None);
    }

    /// iOS key compatibility: the scope MUST serialize to the exact JSON key
    /// `"appsBundles"` (camelCase) — never `apps_bundles` — so the file the core
    /// writes is read by the iOS `AccountCrypto` and vice versa.
    #[test]
    fn apps_bundles_serializes_with_ios_camelcase_key() {
        let mut payload = apple_payload();
        payload.apps_bundles = Some(vec!["com.a".to_string()]);

        let json = serde_json::to_string(&payload).unwrap();
        assert!(
            json.contains("\"appsBundles\""),
            "expected iOS-compatible key \"appsBundles\", got: {json}"
        );
        assert!(
            !json.contains("apps_bundles"),
            "snake_case key must never appear, got: {json}"
        );

        // And it round-trips back from that exact key.
        let decoded: ScexportPayload = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.apps_bundles, Some(vec!["com.a".to_string()]));
    }

    #[test]
    fn wrong_password_is_auth_failure() {
        let bytes = encrypt(&apple_payload(), "right-password").unwrap();
        let err = decrypt(&bytes, "wrong-password").unwrap_err();
        assert_eq!(err, CryptoError::DecryptAuthFailure);
    }

    #[test]
    fn bad_magic_is_invalid_format() {
        let mut bytes = encrypt(&apple_payload(), "pw").unwrap();
        bytes[0] = b'X'; // corrupt the magic
        let err = decrypt(&bytes, "pw").unwrap_err();
        assert!(matches!(err, CryptoError::InvalidFormat(_)));
    }

    #[test]
    fn missing_name_is_missing_field() {
        let mut payload = apple_payload();
        payload.name = String::new();
        let err = encrypt(&payload, "pw").unwrap_err();
        assert_eq!(err, CryptoError::MissingField("name"));
    }

    #[test]
    fn missing_provider_type_is_missing_field() {
        let mut payload = apple_payload();
        payload.provider_type = String::new();
        let err = encrypt(&payload, "pw").unwrap_err();
        assert_eq!(err, CryptoError::MissingField("providerType"));
    }

    #[test]
    fn missing_credentials_is_missing_field() {
        let mut payload = apple_payload();
        payload.credentials.clear();
        let err = encrypt(&payload, "pw").unwrap_err();
        assert_eq!(err, CryptoError::MissingField("credentials"));
    }
}
