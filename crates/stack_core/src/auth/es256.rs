use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde::Serialize;
use tokio::sync::Mutex;

use super::token::{needs_refresh, unix_now, CachedToken};
use crate::error::StackError;
use crate::logging::{self, target};

/// App Store Connect requires `aud = "appstoreconnect-v1"`.
const AUDIENCE: &str = "appstoreconnect-v1";
/// Token lifetime. Apple rejects tokens expiring more than 20 minutes out, so we
/// stay safely under the cap (matches the Swift SDK's recommended 20-minute max).
const TTL_SECS: i64 = 1200;

/// The `sub` claim App Store Connect requires for an individual key.
const INDIVIDUAL_SUBJECT: &str = "user";

/// Which kind of App Store Connect API key an account holds. The two kinds sign
/// the same ES256 JWT (header `alg = ES256`, `typ = JWT`, `kid = <Key ID>`,
/// claims `iat`/`exp`/`aud`) and differ only in who the token claims to be:
///
/// - [`KeyScope::Team`]: a team key (Users and Access → Integrations → Team
///   Keys, created by an Admin). The token carries `iss = <Issuer ID>`.
/// - [`KeyScope::Individual`]: an individual key (Integrations → Individual
///   Keys, created by any user for themselves). Such a key has no issuer ID;
///   the token carries `sub = "user"` and no `iss`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyScope {
    /// A team key acting for the team identified by `issuer_id` (trimmed,
    /// never blank).
    Team { issuer_id: String },
    /// An individual key acting as the user who created it.
    Individual,
}

impl KeyScope {
    /// Picks the scope from the stored `issuerId` credential: a missing, empty
    /// or whitespace-only issuer ID means an individual key; anything else is a
    /// team key whose issuer is the trimmed value.
    pub(crate) fn from_issuer_id(issuer_id: Option<&str>) -> Self {
        match issuer_id.map(str::trim) {
            Some(issuer_id) if !issuer_id.is_empty() => Self::Team {
                issuer_id: issuer_id.to_owned(),
            },
            _ => Self::Individual,
        }
    }

    /// The key kind as written in logs (`team` / `individual`).
    fn label(&self) -> &'static str {
        match self {
            Self::Team { .. } => "team",
            Self::Individual => "individual",
        }
    }
}

/// App Store Connect JWT claims. Exactly one of `iss` (team key) and `sub`
/// (individual key) is present; the absent one is omitted from the payload,
/// never sent as `null`.
#[derive(Serialize)]
struct Claims<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sub: Option<&'static str>,
    iat: i64,
    exp: i64,
    aud: &'static str,
}

impl<'a> Claims<'a> {
    fn new(scope: &'a KeyScope, now: i64) -> Self {
        let (iss, sub) = match scope {
            KeyScope::Team { issuer_id } => (Some(issuer_id.as_str()), None),
            KeyScope::Individual => (None, Some(INDIVIDUAL_SUBJECT)),
        };
        Self {
            iss,
            sub,
            iat: now,
            exp: now + TTL_SECS,
            aud: AUDIENCE,
        }
    }
}

/// PKCS#8 PEM header line.
const PEM_BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
/// PKCS#8 PEM footer line.
const PEM_END: &str = "-----END PRIVATE KEY-----";
/// Standard PEM base64 line width.
const PEM_LINE_WIDTH: usize = 64;

/// Normalizes a `.p8` private key into a full PKCS#8 PEM that
/// [`EncodingKey::from_ec_pem`] accepts.
///
/// App Store Connect keys legitimately reach the core in two shapes:
/// 1. The full PEM the developer downloads (`-----BEGIN PRIVATE KEY-----` …).
/// 2. The bare base64 PKCS#8 body with PEM headers and newlines stripped — the
///    shape the legacy AppStoreConnect-Swift-SDK persists and the iOS host
///    forwards.
///
/// A full PEM is detected by the presence of `BEGIN` and returned untouched.
/// Otherwise every ASCII whitespace byte is removed and the remaining base64 is
/// re-wrapped at [`PEM_LINE_WIDTH`] chars between the standard header/footer.
/// No base64 decoding happens here; `from_ec_pem` performs validation and decode,
/// so non-base64 garbage still fails there (preserving the rejection contract).
fn normalize_p8_pem(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    if text.contains("BEGIN") {
        return raw.to_vec();
    }

    let body: String = text.split_whitespace().collect();

    let mut pem = String::with_capacity(body.len() + PEM_BEGIN.len() + PEM_END.len() + 8);
    pem.push_str(PEM_BEGIN);
    pem.push('\n');
    for chunk in body.as_bytes().chunks(PEM_LINE_WIDTH) {
        // SAFETY of from_utf8: `body` came from a UTF-8 `String` and base64 is
        // ASCII; chunking on a byte boundary of ASCII content stays valid UTF-8.
        // We use the checked variant anyway and fall back to skipping malformed
        // chunks so this never panics on adversarial input.
        if let Ok(line) = std::str::from_utf8(chunk) {
            pem.push_str(line);
            pem.push('\n');
        }
    }
    pem.push_str(PEM_END);
    pem.push('\n');

    pem.into_bytes()
}

/// Signs an ES256 App Store Connect JWT for a team or individual key (see
/// [`KeyScope`]).
///
/// `now` is the Unix time in seconds, injected so golden tests are deterministic.
/// `private_key_p8` is the developer's `.p8` from App Store Connect. Both a full
/// PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`) and a bare base64 PKCS#8 body (no
/// headers/newlines) are accepted; see [`normalize_p8_pem`].
///
/// # Errors
/// [`StackError::Auth`] if the key is not a valid P-256 PKCS#8 key or signing fails.
pub(crate) fn sign_token(
    scope: &KeyScope,
    key_id: &str,
    private_key_p8: &[u8],
    now: i64,
) -> Result<String, StackError> {
    let claims = Claims::new(scope, now);

    let mut header = Header::new(Algorithm::ES256);
    header.typ = Some("JWT".to_string());
    header.kid = Some(key_id.to_string());

    let key = EncodingKey::from_ec_pem(&normalize_p8_pem(private_key_p8))
        .map_err(|e| StackError::auth(format!("invalid .p8 private key: {e}")))?;

    encode(&header, &claims, &key).map_err(|e| StackError::auth(format!("JWT signing failed: {e}")))
}

/// Mints and caches App Store Connect JWTs (team or individual key, see
/// [`KeyScope`]) until shortly before they expire. Cloning the key once keeps
/// the credentials inside the core; the cache is guarded by a
/// `tokio::sync::Mutex` so concurrent requests share one token.
pub(crate) struct AppStoreAuthenticator {
    scope: KeyScope,
    key_id: String,
    private_key_p8: Vec<u8>,
    cache: Mutex<Option<CachedToken>>,
}

impl AppStoreAuthenticator {
    pub(crate) fn new(scope: KeyScope, key_id: String, private_key_p8: Vec<u8>) -> Self {
        Self {
            scope,
            key_id,
            private_key_p8,
            cache: Mutex::new(None),
        }
    }

    /// Returns a valid bearer token, signing a fresh one only when the cache is
    /// empty or within [`REFRESH_MARGIN_SECS`](super::token::REFRESH_MARGIN_SECS)
    /// of expiry.
    pub(crate) async fn bearer_token(&self) -> Result<String, StackError> {
        let now = unix_now();
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.as_ref() {
            if !needs_refresh(cached.expires_at, now) {
                return Ok(cached.token.clone());
            }
        }

        let kind = self.scope.label();
        let token = sign_token(&self.scope, &self.key_id, &self.private_key_p8, now).inspect_err(
            |err| {
                logging::warn(target::AUTH, || {
                    format!("App Store Connect: signing the {kind} JWT failed: {err}")
                });
            },
        )?;
        logging::debug(target::AUTH, || {
            format!("App Store Connect: signed a new {kind} JWT, valid for {TTL_SECS} s")
        });
        *cache = Some(CachedToken {
            token: token.clone(),
            expires_at: now + TTL_SECS,
        });
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{decode, decode_header, DecodingKey, Validation};

    const PRIVATE_P8: &[u8] = include_bytes!("../../tests/fixtures/test_ec_private.p8");
    const PUBLIC_PEM: &[u8] = include_bytes!("../../tests/fixtures/test_ec_public.pem");

    /// The JWT payload exactly as signed (base64url-decoded, not re-serialized),
    /// so golden tests see the real field set and order.
    fn raw_payload(jwt: &str) -> String {
        use base64::Engine as _;
        let payload = jwt.split('.').nth(1).unwrap();
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload)
            .unwrap();
        String::from_utf8(json).unwrap()
    }

    fn team(issuer_id: &str) -> KeyScope {
        KeyScope::from_issuer_id(Some(issuer_id))
    }

    /// Strips the BEGIN/END lines and all newlines from a PEM, yielding the bare
    /// base64 body the legacy iOS host forwards.
    fn strip_pem_headers(pem: &[u8]) -> Vec<u8> {
        String::from_utf8_lossy(pem)
            .lines()
            .filter(|line| !line.contains("BEGIN") && !line.contains("END"))
            .collect::<String>()
            .into_bytes()
    }

    /// Verifies a JWT's ES256 signature against the fixture public key, asserts
    /// the header and the claims every App Store Connect token shares
    /// (`aud`, `iat`, `exp`), and returns the full decoded payload so callers
    /// can assert which identity claims are present.
    fn decode_verified(jwt: &str, now: i64) -> serde_json::Map<String, serde_json::Value> {
        let header = decode_header(jwt).unwrap();
        assert_eq!(header.alg, Algorithm::ES256);
        assert_eq!(header.typ.as_deref(), Some("JWT"));
        assert_eq!(header.kid.as_deref(), Some("KEYID4567"));

        let key = DecodingKey::from_ec_pem(PUBLIC_PEM).unwrap();
        let mut validation = Validation::new(Algorithm::ES256);
        validation.validate_exp = false; // fixed `now` is in the past
        validation.set_audience(&[AUDIENCE]);

        let claims = decode::<serde_json::Map<String, serde_json::Value>>(jwt, &key, &validation)
            .unwrap()
            .claims;
        assert_eq!(claims["aud"], AUDIENCE);
        assert_eq!(claims["iat"], now);
        assert_eq!(claims["exp"], now + TTL_SECS);
        // Apple's hard cap: a token may live at most 20 minutes.
        let lifetime = claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap();
        assert!(lifetime > 0 && lifetime <= 20 * 60, "lifetime {lifetime} s");
        claims
    }

    /// Asserts a verified team token for issuer `issuer-123`: `iss` set, no `sub`.
    fn assert_valid_team_token(jwt: &str, now: i64) {
        let claims = decode_verified(jwt, now);
        assert_eq!(claims["iss"], "issuer-123");
        assert!(!claims.contains_key("sub"), "{claims:?}");
        assert_eq!(claims.len(), 4, "{claims:?}");
    }

    /// Asserts a verified individual token: `sub = "user"` and no `iss` at all
    /// (absent, not `null`).
    fn assert_valid_individual_token(jwt: &str, now: i64) {
        let claims = decode_verified(jwt, now);
        assert_eq!(claims["sub"], "user");
        assert!(!claims.contains_key("iss"), "{claims:?}");
        assert_eq!(claims.len(), 4, "{claims:?}");
    }

    #[test]
    fn signs_verifiable_es256_team_token() {
        let now = 1_700_000_000;
        let jwt = sign_token(&team("issuer-123"), "KEYID4567", PRIVATE_P8, now).unwrap();
        assert_valid_team_token(&jwt, now);
    }

    #[test]
    fn signs_verifiable_es256_individual_token() {
        let now = 1_700_000_000;
        let jwt = sign_token(&KeyScope::Individual, "KEYID4567", PRIVATE_P8, now).unwrap();
        assert_valid_individual_token(&jwt, now);
    }

    #[test]
    fn individual_token_payload_is_exactly_sub_iat_exp_aud() {
        // Golden check on the raw payload JSON: field set and order, no `iss`
        // key and no `null`s, independent of any JWT library's decoding.
        let now = 1_700_000_000;
        let jwt = sign_token(&KeyScope::Individual, "KEYID4567", PRIVATE_P8, now).unwrap();
        assert_eq!(
            raw_payload(&jwt),
            r#"{"sub":"user","iat":1700000000,"exp":1700001200,"aud":"appstoreconnect-v1"}"#
        );
    }

    #[test]
    fn team_token_payload_is_exactly_iss_iat_exp_aud() {
        let now = 1_700_000_000;
        let jwt = sign_token(&team("issuer-123"), "KEYID4567", PRIVATE_P8, now).unwrap();
        assert_eq!(
            raw_payload(&jwt),
            r#"{"iss":"issuer-123","iat":1700000000,"exp":1700001200,"aud":"appstoreconnect-v1"}"#
        );
    }

    #[test]
    fn blank_or_missing_issuer_id_selects_an_individual_key() {
        for blank in [None, Some(""), Some(" "), Some(" \n\t \r\n")] {
            assert_eq!(
                KeyScope::from_issuer_id(blank),
                KeyScope::Individual,
                "{blank:?}"
            );
        }
    }

    #[test]
    fn issuer_id_selects_a_team_key_with_the_trimmed_issuer() {
        for raw in ["issuer-123", "  issuer-123\n", "\tissuer-123 "] {
            assert_eq!(
                KeyScope::from_issuer_id(Some(raw)),
                KeyScope::Team {
                    issuer_id: "issuer-123".to_string()
                },
                "{raw:?}"
            );
        }
    }

    #[test]
    fn signs_verifiable_token_from_headerless_base64_key() {
        let now = 1_700_000_000;
        let headerless = strip_pem_headers(PRIVATE_P8);
        // Sanity: the derived input really is bare base64, no PEM armor.
        let as_text = String::from_utf8_lossy(&headerless);
        assert!(!as_text.contains("BEGIN"));
        assert!(!as_text.contains('\n'));

        let jwt = sign_token(&team("issuer-123"), "KEYID4567", &headerless, now).unwrap();
        assert_valid_team_token(&jwt, now);

        let jwt = sign_token(&KeyScope::Individual, "KEYID4567", &headerless, now).unwrap();
        assert_valid_individual_token(&jwt, now);
    }

    #[test]
    fn normalize_passes_full_pem_through_unchanged() {
        // A full PEM must round-trip untouched and stay usable.
        let normalized = normalize_p8_pem(PRIVATE_P8);
        assert_eq!(normalized, PRIVATE_P8.to_vec());
        EncodingKey::from_ec_pem(&normalized).expect("full PEM must remain a valid encoding key");
    }

    #[test]
    fn normalize_rebuilds_pem_from_headerless_base64() {
        let normalized = normalize_p8_pem(&strip_pem_headers(PRIVATE_P8));
        let text = String::from_utf8_lossy(&normalized);
        assert!(text.starts_with(PEM_BEGIN));
        assert!(text.trim_end().ends_with(PEM_END));
        // Re-wrapped body lines never exceed the standard PEM width.
        for line in text.lines().filter(|l| !l.contains("PRIVATE KEY")) {
            assert!(line.len() <= PEM_LINE_WIDTH);
        }
        EncodingKey::from_ec_pem(&normalized).expect("rebuilt PEM must be a valid encoding key");
    }

    #[test]
    fn rejects_non_ec_key() {
        for scope in [team("iss"), KeyScope::Individual] {
            let err = sign_token(&scope, "kid", b"not a pem", 0).unwrap_err();
            assert!(matches!(err, StackError::Auth { .. }), "{scope:?}");
        }
    }

    #[tokio::test]
    async fn caches_token_across_calls() {
        let auth = AppStoreAuthenticator::new(team("issuer"), "kid".into(), PRIVATE_P8.to_vec());
        let first = auth.bearer_token().await.unwrap();
        let second = auth.bearer_token().await.unwrap();
        // Same `now` second → identical signed token served from cache.
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn host_log_notes_each_signed_token_without_the_token() {
        for (scope, kind) in [
            (team("issuer"), "team"),
            (KeyScope::Individual, "individual"),
        ] {
            let logs = crate::logging::testing::capture_logs();
            let auth = AppStoreAuthenticator::new(scope, "KEYID".to_string(), PRIVATE_P8.to_vec());
            let token = auth.bearer_token().await.unwrap();
            auth.bearer_token().await.unwrap();

            assert_eq!(
                logs.messages(crate::logging::LogLevel::Debug, "auth"),
                [format!(
                    "App Store Connect: signed a new {kind} JWT, valid for {TTL_SECS} s"
                )]
            );
            assert!(!logs.all_text().contains(&token));
        }
    }

    #[tokio::test]
    async fn individual_authenticator_serves_a_cached_individual_token() {
        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("   ")),
            "KEYID4567".into(),
            PRIVATE_P8.to_vec(),
        );
        let first = auth.bearer_token().await.unwrap();
        assert_eq!(first, auth.bearer_token().await.unwrap());

        let claims = decode_verified(&first, unverified_iat(&first));
        assert_eq!(claims["sub"], "user");
        assert!(!claims.contains_key("iss"));
    }

    /// Reads `iat` from a token without verifying it, so a test minting with the
    /// real clock can feed it back into [`decode_verified`].
    fn unverified_iat(jwt: &str) -> i64 {
        let value: serde_json::Value = serde_json::from_str(&raw_payload(jwt)).unwrap();
        value["iat"].as_i64().unwrap()
    }
}
