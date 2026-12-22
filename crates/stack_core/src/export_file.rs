//! The exported surface for StackConnect's encrypted files: the `.scexport`
//! account file as a typed record, and the raw container for any payload the
//! host owns (the `.scbackup` full backup).
//!
//! Every function here is CPU work only (about 600,000 PBKDF2 rounds per call,
//! no I/O) and synchronous: the host calls it off its main thread. Nothing is
//! logged, and no error carries a decrypted value.

use std::collections::HashMap;

use serde_json::{Map, Value};

use crate::export_container::{self, ContainerError};

/// Provider discriminator of a Google Play account in a `.scexport` file.
const PROVIDER_GOOGLE_PLAY: &str = "googlePlay";

/// Why an encrypted StackConnect file could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum ExportFileError {
    /// Not a StackConnect file, truncated, or with an unusable header.
    #[error("invalid export file format: {detail}")]
    InvalidFormat { detail: String },

    /// A container version this core does not know (written by a newer app).
    #[error("unsupported export file version: {version}")]
    UnsupportedVersion { version: u8 },

    /// The password is wrong or the file is damaged: AES-GCM cannot tell them
    /// apart.
    #[error("invalid password or corrupted file")]
    InvalidPassword,

    /// The decrypted `.scexport` payload is not a JSON object.
    #[error("the export file does not hold a JSON object")]
    InvalidJson,

    /// A `.scexport` field is missing or invalid. `field` is its JSON name:
    /// `name`, `providerType`, `credentials` or `expirationDate`.
    #[error("missing or invalid field: {field}")]
    InvalidField { field: String },

    /// The cipher refused to encrypt (only for absurd input sizes).
    #[error("encryption failed")]
    EncryptionFailed,
}

impl ExportFileError {
    fn field(name: &str) -> Self {
        Self::InvalidField {
            field: name.to_string(),
        }
    }
}

impl From<ContainerError> for ExportFileError {
    fn from(error: ContainerError) -> Self {
        match error {
            ContainerError::InvalidFormat(detail) => Self::InvalidFormat {
                detail: detail.to_string(),
            },
            ContainerError::UnsupportedVersion(version) => Self::UnsupportedVersion { version },
            ContainerError::AuthFailure => Self::InvalidPassword,
            ContainerError::EncryptionFailed => Self::EncryptionFailed,
        }
    }
}

/// The content of a `.scexport` file: one account with its credentials.
///
/// Values are exactly those of the file, which every StackConnect app shares.
/// In particular `credentials` keeps the file's keys, **not** the
/// `credential_schema` ones: `issuerID` (empty for an individual key),
/// `privateKeyID` and `privateKey` for `apple`; `serviceAccountJSON` for
/// `googlePlay` and `firebase`. The core does not check them against the
/// provider.
///
/// Holds secrets: never log it. (The generated Kotlin data class prints every
/// field in `toString()`.)
#[derive(Clone, PartialEq, Eq, serde::Serialize, uniffi::Record)]
#[serde(rename_all = "camelCase")]
pub struct ScexportFile {
    /// Account id in the app that wrote the file. Importers make a new one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The export's name. Never empty.
    pub name: String,
    /// `apple`, `googlePlay`, `firebase`, or a value of a newer app.
    pub provider_type: String,
    /// ISO8601.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Raw role (`admin`, `developer`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// When the importing app must remove the account. Written only as
    /// `YYYY-MM-DDTHH:MM:SSZ`: the iOS importer ignores a date with a fraction,
    /// so such an account would never expire. Read back as it is in the file:
    /// the host decides what to do with a date it cannot parse.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration_date: Option<String>,
    /// Permissions by section (`apps`, `version`, `users`, `review`,
    /// `testFlight`, `analytics`, `provisioning`) as raw values (`view`,
    /// `edit`, `delete`, `add`). `None`: no permission.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<HashMap<String, Vec<String>>>,
    /// The apps the account may see. `None` or empty: all apps. An empty list
    /// is not written.
    #[serde(skip_serializing_if = "is_none_or_empty")]
    pub apps_bundles: Option<Vec<String>>,
    /// Play Console developer account id. Written only for `googlePlay` and
    /// when not empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub google_play_developer_id: Option<String>,
    /// Secrets, by the file's own keys (see the type's documentation).
    pub credentials: HashMap<String, String>,
}

/// Names the account but keeps the credentials out.
impl std::fmt::Debug for ScexportFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScexportFile")
            .field("name", &self.name)
            .field("provider_type", &self.provider_type)
            .finish_non_exhaustive()
    }
}

/// Decrypts a `.scexport` file (container versions 1, 2 and 3).
///
/// Accepts and reads the same files as the iOS importer: `name`,
/// `providerType` and `credentials` (all strings) are required; an optional
/// field of the wrong type counts as missing, and non-string items of
/// `appsBundles` are skipped. An unknown `providerType` is returned as is.
///
/// Slow by design (key derivation): call it off the main thread.
///
/// # Errors
/// See [`ExportFileError`]. Required fields are checked in the order `name`,
/// `providerType`, `credentials`.
#[uniffi::export]
pub fn decrypt_scexport(file: Vec<u8>, password: String) -> Result<ScexportFile, ExportFileError> {
    let plaintext = export_container::open(&file, &password)?;
    match serde_json::from_slice(&plaintext) {
        Ok(Value::Object(payload)) => read_payload(&payload),
        _ => Err(ExportFileError::InvalidJson),
    }
}

/// Encrypts an account into a `.scexport` file every StackConnect app can
/// import. Always writes the current container version with fresh random salt
/// and nonce.
///
/// Slow by design (key derivation): call it off the main thread.
///
/// # Errors
/// [`ExportFileError::InvalidField`] for an empty `name`, `providerType` or
/// `credentials`, or an `expirationDate` that is not a valid
/// `YYYY-MM-DDTHH:MM:SSZ` date.
#[uniffi::export]
pub fn encrypt_scexport(
    mut account: ScexportFile,
    password: String,
) -> Result<Vec<u8>, ExportFileError> {
    if account.name.is_empty() {
        return Err(ExportFileError::field("name"));
    }
    if account.provider_type.is_empty() {
        return Err(ExportFileError::field("providerType"));
    }
    if account.credentials.is_empty() {
        return Err(ExportFileError::field("credentials"));
    }
    if let Some(date) = &account.expiration_date {
        if !is_whole_second_utc(date) {
            return Err(ExportFileError::field("expirationDate"));
        }
    }
    let is_google_play = account.provider_type == PROVIDER_GOOGLE_PLAY;
    account.google_play_developer_id = account
        .google_play_developer_id
        .filter(|id| is_google_play && !id.is_empty());

    // A record of strings always serializes.
    let json = serde_json::to_vec_pretty(&account).map_err(|_| ExportFileError::InvalidJson)?;
    Ok(export_container::seal(&json, &password)?)
}

/// Decrypts the container of any StackConnect file and returns its plaintext
/// untouched: for a `.scbackup`, the UTF-8 JSON of the full backup.
///
/// A backup written without a password is sealed with the empty string: try
/// `""` first and ask for a password only after
/// [`ExportFileError::InvalidPassword`]. The result holds credentials: never
/// log it.
///
/// Slow by design (key derivation): call it off the main thread.
///
/// # Errors
/// [`ExportFileError::InvalidFormat`], [`ExportFileError::UnsupportedVersion`]
/// or [`ExportFileError::InvalidPassword`].
#[uniffi::export]
pub fn open_export_container(file: Vec<u8>, password: String) -> Result<Vec<u8>, ExportFileError> {
    Ok(export_container::open(&file, &password)?)
}

/// Encrypts `plaintext` into the container every StackConnect app opens: for a
/// `.scbackup`, the UTF-8 JSON of the full backup. An empty `password` means
/// "no password": any StackConnect app can open the file.
///
/// Slow by design (key derivation): call it off the main thread.
///
/// # Errors
/// [`ExportFileError::EncryptionFailed`] when the cipher refuses the input.
#[uniffi::export]
pub fn seal_export_container(
    plaintext: Vec<u8>,
    password: String,
) -> Result<Vec<u8>, ExportFileError> {
    Ok(export_container::seal(&plaintext, &password)?)
}

/// Reads a payload the way the iOS `AccountImporter` does.
fn read_payload(payload: &Map<String, Value>) -> Result<ScexportFile, ExportFileError> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str).map(str::to_string);
    let required = |key: &str| {
        text(key)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ExportFileError::field(key))
    };

    // Struct fields evaluate in this order, which decides the error reported.
    Ok(ScexportFile {
        name: required("name")?,
        provider_type: required("providerType")?,
        credentials: payload
            .get("credentials")
            .and_then(|value| object_of(value, |item| item.as_str().map(str::to_string)))
            .ok_or_else(|| ExportFileError::field("credentials"))?,
        id: text("id"),
        created_at: text("createdAt"),
        role: text("role"),
        expiration_date: text("expirationDate"),
        rules: payload
            .get("rules")
            .and_then(|value| object_of(value, strings_only)),
        apps_bundles: payload
            .get("appsBundles")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            }),
        google_play_developer_id: text("googlePlayDeveloperId"),
    })
}

/// The object with every value read by `read`; `None` when `value` is not an
/// object or one of its values cannot be read.
fn object_of<T>(value: &Value, read: impl Fn(&Value) -> Option<T>) -> Option<HashMap<String, T>> {
    value
        .as_object()?
        .iter()
        .map(|(key, item)| Some((key.clone(), read(item)?)))
        .collect()
}

/// The array when every item is a string.
fn strings_only(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|item| item.as_str().map(str::to_string))
        .collect()
}

fn is_none_or_empty(list: &Option<Vec<String>>) -> bool {
    list.as_ref().is_none_or(Vec::is_empty)
}

/// Whether `date` is a real `YYYY-MM-DDTHH:MM:SSZ` instant.
fn is_whole_second_utc(date: &str) -> bool {
    let shape_matches = date.len() == 20
        && date
            .bytes()
            .zip(b"0000-00-00T00:00:00Z")
            .all(|(byte, pattern)| {
                if *pattern == b'0' {
                    byte.is_ascii_digit()
                } else {
                    byte == *pattern
                }
            });
    let number = |range: std::ops::Range<usize>| -> u32 {
        date.get(range)
            .and_then(|digits| digits.parse().ok())
            .unwrap_or(u32::MAX)
    };
    shape_matches
        && (1..=days_in_month(number(0..4), number(5..7))).contains(&number(8..10))
        && number(11..13) < 24
        && number(14..16) < 60
        && number(17..19) < 60
}

/// Days of a Gregorian month; 0 for a month that does not exist.
fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::export_container::testing::{unhex, IOS_PASSWORD, IOS_SCEXPORT, PAYLOAD_JSON};

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn play_account() -> ScexportFile {
        ScexportFile {
            id: Some("acct-1".into()),
            name: "Example Studio".into(),
            provider_type: "googlePlay".into(),
            created_at: Some("2026-01-02T03:04:05Z".into()),
            role: Some("unspecified".into()),
            expiration_date: Some("2028-02-29T23:59:59Z".into()),
            rules: Some(HashMap::from([("apps".into(), strings(&["view", "edit"]))])),
            apps_bundles: Some(strings(&["com.example.alpha"])),
            google_play_developer_id: Some("1234567890".into()),
            credentials: HashMap::from([("serviceAccountJSON".into(), "{}".into())]),
        }
    }

    fn read(payload: Value) -> Result<ScexportFile, ExportFileError> {
        read_payload(payload.as_object().unwrap())
    }

    /// The JSON an export writes.
    fn written(account: ScexportFile) -> Value {
        let file = encrypt_scexport(account, "pw".into()).unwrap();
        serde_json::from_slice(&open_export_container(file, "pw".into()).unwrap()).unwrap()
    }

    #[test]
    fn reads_every_field_of_a_file_written_by_ios() {
        let file = decrypt_scexport(unhex(IOS_SCEXPORT), IOS_PASSWORD.into()).unwrap();
        let expected = ScexportFile {
            id: Some("11111111-2222-3333-4444-555555555555".into()),
            name: "Equipe Fictícia".into(),
            provider_type: "apple".into(),
            created_at: Some("2026-01-02T03:04:05Z".into()),
            role: Some("developer".into()),
            expiration_date: Some("2027-12-31T23:59:59Z".into()),
            rules: Some(HashMap::from([
                ("analytics".into(), vec![]),
                ("apps".into(), strings(&["view", "edit"])),
            ])),
            apps_bundles: Some(strings(&["com.example.alpha", "com.example.beta"])),
            google_play_developer_id: None,
            credentials: HashMap::from([
                (
                    "issuerID".into(),
                    "00000000-0000-0000-0000-000000000000".into(),
                ),
                ("privateKeyID".into(), "FAKEKEY001".into()),
                (
                    "privateKey".into(),
                    "-----BEGIN PRIVATE KEY-----\nFICTIONAL/KEY\n-----END PRIVATE KEY-----".into(),
                ),
            ]),
        };
        assert!(file == expected);
    }

    #[test]
    fn round_trips_every_field() {
        let file = encrypt_scexport(play_account(), "pässwörd".into()).unwrap();
        assert!(decrypt_scexport(file, "pässwörd".into()).unwrap() == play_account());
    }

    #[test]
    fn writes_the_json_keys_ios_reads() {
        assert_eq!(
            written(play_account()),
            json!({
                "id": "acct-1",
                "name": "Example Studio",
                "providerType": "googlePlay",
                "createdAt": "2026-01-02T03:04:05Z",
                "role": "unspecified",
                "expirationDate": "2028-02-29T23:59:59Z",
                "rules": { "apps": ["view", "edit"] },
                "appsBundles": ["com.example.alpha"],
                "googlePlayDeveloperId": "1234567890",
                "credentials": { "serviceAccountJSON": "{}" },
            })
        );
    }

    #[test]
    fn omits_what_ios_omits() {
        let bare = ScexportFile {
            id: None,
            created_at: None,
            role: None,
            expiration_date: None,
            rules: None,
            apps_bundles: Some(vec![]),
            google_play_developer_id: Some(String::new()),
            ..play_account()
        };
        let expected = |provider: &str| {
            json!({
                "name": "Example Studio",
                "providerType": provider,
                "credentials": { "serviceAccountJSON": "{}" },
            })
        };
        assert_eq!(written(bare.clone()), expected("googlePlay"));

        let firebase = ScexportFile {
            provider_type: "firebase".into(),
            google_play_developer_id: Some("1234567890".into()),
            ..bare
        };
        assert_eq!(written(firebase), expected("firebase"));
    }

    #[test]
    fn refuses_to_write_an_account_no_app_could_import() {
        let refused = |change: fn(&mut ScexportFile)| {
            let mut account = play_account();
            change(&mut account);
            encrypt_scexport(account, "pw".into()).unwrap_err()
        };
        let field = ExportFileError::field;
        assert_eq!(refused(|a| a.name.clear()), field("name"));
        assert_eq!(refused(|a| a.provider_type.clear()), field("providerType"));
        assert_eq!(refused(|a| a.credentials.clear()), field("credentials"));
        assert_eq!(
            refused(|a| a.expiration_date = Some("2027-12-31T23:59:59.123Z".into())),
            field("expirationDate")
        );
    }

    #[test]
    fn only_whole_second_utc_dates_are_written() {
        for date in [
            "2027-12-31T23:59:59Z",
            "2000-02-29T00:00:00Z",
            "2028-02-29T12:30:00Z",
        ] {
            assert!(is_whole_second_utc(date), "{date}");
        }
        for date in [
            "",
            "2027-12-31",
            "2027-12-31T23:59:59.000Z",
            "2027-12-31T23:59:59",
            "2027-12-31T23:59:59+00:00",
            "2027-12-31 23:59:59Z",
            "2027-00-10T00:00:00Z",
            "2027-13-10T00:00:00Z",
            "2027-04-31T00:00:00Z",
            "2027-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2027-12-00T00:00:00Z",
            "2027-12-31T24:00:00Z",
            "2027-12-31T23:60:00Z",
            "2027-12-31T23:59:60Z",
            "2027-12-31T23:5é:5Z",
        ] {
            assert!(!is_whole_second_utc(date), "{date}");
        }
    }

    #[test]
    fn required_fields_are_checked_in_order() {
        let field = ExportFileError::field;
        assert_eq!(read(json!({})).unwrap_err(), field("name"));
        assert_eq!(read(json!({ "name": "" })).unwrap_err(), field("name"));
        assert_eq!(
            read(json!({ "name": "A", "providerType": 1 })).unwrap_err(),
            field("providerType")
        );
        for credentials in [json!(null), json!([]), json!({ "a": "b", "n": 1 })] {
            let payload =
                json!({ "name": "A", "providerType": "apple", "credentials": credentials });
            assert_eq!(read(payload).unwrap_err(), field("credentials"));
        }
    }

    #[test]
    fn optional_fields_of_the_wrong_type_count_as_missing() {
        let file = read(json!({
            "name": "A",
            "providerType": "fromTheFuture",
            "credentials": {},
            "id": 1,
            "createdAt": null,
            "role": [],
            "expirationDate": 5,
            "rules": { "apps": ["view"], "users": "view" },
            "appsBundles": ["com.example.alpha", 7],
            "googlePlayDeveloperId": 123,
            "projects": [],
        }))
        .unwrap();
        let expected = ScexportFile {
            id: None,
            name: "A".into(),
            provider_type: "fromTheFuture".into(),
            created_at: None,
            role: None,
            expiration_date: None,
            rules: None,
            apps_bundles: Some(strings(&["com.example.alpha"])),
            google_play_developer_id: None,
            credentials: HashMap::new(),
        };
        assert!(file == expected);
    }

    #[test]
    fn a_payload_that_is_not_a_json_object_is_invalid_json() {
        for plaintext in [&b"[]"[..], b"not json", b"", &[0xFF, 0xFE]] {
            let file = seal_export_container(plaintext.to_vec(), "pw".into()).unwrap();
            assert_eq!(
                decrypt_scexport(file, "pw".into()).unwrap_err(),
                ExportFileError::InvalidJson
            );
        }
    }

    #[test]
    fn container_errors_keep_their_meaning() {
        let mut file = unhex(IOS_SCEXPORT);
        assert_eq!(
            open_export_container(file.clone(), "wrong".into()).unwrap_err(),
            ExportFileError::InvalidPassword
        );
        file[4] = 9;
        assert_eq!(
            open_export_container(file, String::new()).unwrap_err(),
            ExportFileError::UnsupportedVersion { version: 9 }
        );
        assert!(matches!(
            open_export_container(b"PK\x03\x04".to_vec(), String::new()).unwrap_err(),
            ExportFileError::InvalidFormat { .. }
        ));
    }

    #[test]
    fn the_raw_container_opens_an_ios_file_unchanged() {
        let plaintext = open_export_container(unhex(IOS_SCEXPORT), IOS_PASSWORD.into()).unwrap();
        assert_eq!(plaintext, PAYLOAD_JSON.as_bytes());
    }

    #[test]
    fn debug_output_has_no_secret() {
        let debug = format!("{:?}", play_account());
        assert!(debug.contains("Example Studio"));
        assert!(!debug.contains("serviceAccountJSON"), "{debug}");
    }
}
