//! What Remote Config says about one published version of the template.

use serde::Deserialize;

const UPDATE_FORCED: &str = "FORCED_UPDATE";
const UPDATE_ROLLBACK: &str = "ROLLBACK";
const ORIGIN_UNSPECIFIED: &str = "REMOTE_CONFIG_UPDATE_ORIGIN_UNSPECIFIED";
const SERVICE_ACCOUNT_DOMAIN: &str = "gserviceaccount.com";
/// The project's first version ever.
const FIRST_VERSION: &str = "1";

/// One published version.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteConfigVersionInfo {
    pub number: String,
    /// When it was published, as Google sends it (RFC 3339, UTC).
    pub update_time: Option<String>,
    /// `None` when Google does not say (a legacy version).
    pub author: Option<RemoteConfigAuthor>,
    pub origin: Option<RemoteConfigOrigin>,
    /// Published without checking for someone else's changes.
    pub is_forced: bool,
    pub is_rollback: bool,
    /// The version a rollback went back to.
    pub rollback_source: Option<String>,
    /// The version's description.
    pub note: Option<String>,
    /// Published before version history existed.
    pub is_legacy: bool,
    /// The project's first version ever, not the oldest one kept.
    pub is_first: bool,
}

/// Who published a version.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteConfigAuthor {
    /// At least one of the two is there.
    Person {
        name: Option<String>,
        email: Option<String>,
    },
    ServiceAccount {
        email: String,
    },
}

/// Where a version was published from.
///
/// Append only: both bindings encode a variant by its position.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteConfigOrigin {
    Console,
    RestApi,
    AdminSdk,
    /// An origin added to the API later, as the API names it.
    Other {
        raw: String,
    },
}

/// Whether `version` was published before `other`: by number, or by date when
/// a number is not one.
#[uniffi::export]
pub fn is_remote_config_version_older(
    version: &RemoteConfigVersionInfo,
    other: &RemoteConfigVersionInfo,
) -> bool {
    match (version.number.parse::<i64>(), other.number.parse::<i64>()) {
        (Ok(mine), Ok(theirs)) => mine < theirs,
        // Google sends every date in UTC and in one format, so text order is
        // time order; a missing date comes first.
        _ => version.update_time < other.update_time,
    }
}

/// A version on the wire.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct VersionDto {
    version_number: Option<String>,
    update_origin: Option<String>,
    update_type: Option<String>,
    update_user: Option<UserDto>,
    update_time: Option<String>,
    description: Option<String>,
    rollback_source: Option<String>,
    is_legacy: Option<bool>,
}

#[derive(Deserialize)]
struct UserDto {
    email: Option<String>,
    name: Option<String>,
}

impl VersionDto {
    /// `None` without a version number: there is nothing to open.
    pub(super) fn into_info(self) -> Option<RemoteConfigVersionInfo> {
        fn non_blank(text: Option<String>) -> Option<String> {
            text.filter(|text| !text.trim().is_empty())
        }
        let number = non_blank(self.version_number)?;
        // An absent int64 may also be sent as "0".
        let rollback_source = non_blank(self.rollback_source).filter(|source| source != "0");
        let update_type = self.update_type.unwrap_or_default();
        let author = self
            .update_user
            .and_then(|user| author(non_blank(user.name), non_blank(user.email)));
        Some(RemoteConfigVersionInfo {
            is_first: number == FIRST_VERSION,
            number,
            update_time: non_blank(self.update_time),
            author,
            origin: non_blank(self.update_origin).and_then(origin),
            is_forced: update_type == UPDATE_FORCED,
            is_rollback: update_type == UPDATE_ROLLBACK || rollback_source.is_some(),
            rollback_source,
            note: non_blank(self.description),
            is_legacy: self.is_legacy == Some(true),
        })
    }
}

fn author(name: Option<String>, email: Option<String>) -> Option<RemoteConfigAuthor> {
    match (name, email) {
        (None, None) => None,
        (_, Some(email)) if email.to_lowercase().ends_with(SERVICE_ACCOUNT_DOMAIN) => {
            Some(RemoteConfigAuthor::ServiceAccount { email })
        }
        (name, email) => Some(RemoteConfigAuthor::Person { name, email }),
    }
}

fn origin(raw: String) -> Option<RemoteConfigOrigin> {
    match raw.as_str() {
        ORIGIN_UNSPECIFIED => None,
        "CONSOLE" => Some(RemoteConfigOrigin::Console),
        "REST_API" => Some(RemoteConfigOrigin::RestApi),
        "ADMIN_SDK_NODE" => Some(RemoteConfigOrigin::AdminSdk),
        _ => Some(RemoteConfigOrigin::Other { raw }),
    }
}

#[cfg(test)]
pub(super) mod testing {
    use super::*;

    pub(crate) fn version(number: &str) -> RemoteConfigVersionInfo {
        VersionDto {
            version_number: Some(number.to_string()),
            ..VersionDto::default()
        }
        .into_info()
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::testing::version;
    use super::*;

    fn read(body: Value) -> Option<RemoteConfigVersionInfo> {
        serde_json::from_value::<VersionDto>(body)
            .unwrap()
            .into_info()
    }

    #[test]
    fn a_full_version_is_mapped() {
        let info = read(json!({
            "versionNumber": "42", "updateTime": "2026-05-04T10:20:30.123Z",
            "updateOrigin": "CONSOLE", "updateType": "INCREMENTAL_UPDATE",
            "updateUser": {"name": "Ana Silva", "email": "ana@example.com", "imageUrl": "x"},
            "description": "Winter sale"
        }))
        .unwrap();
        assert_eq!(info.number, "42");
        assert_eq!(
            info.update_time.as_deref(),
            Some("2026-05-04T10:20:30.123Z")
        );
        assert_eq!(info.origin, Some(RemoteConfigOrigin::Console));
        assert_eq!(
            info.author,
            Some(RemoteConfigAuthor::Person {
                name: Some("Ana Silva".into()),
                email: Some("ana@example.com".into())
            })
        );
        assert_eq!(info.note.as_deref(), Some("Winter sale"));
        assert!(!info.is_forced && !info.is_rollback && !info.is_legacy && !info.is_first);
    }

    #[test]
    fn blank_fields_are_absent_and_a_version_needs_a_number() {
        let info = read(json!({
            "versionNumber": "1", "description": " \n", "updateTime": "",
            "updateUser": {"name": "", "email": " "}, "rollbackSource": "0",
            "updateOrigin": ORIGIN_UNSPECIFIED, "isLegacy": true
        }))
        .unwrap();
        assert_eq!(info, {
            let mut expected = version("1");
            expected.is_legacy = true;
            expected
        });
        assert!(info.is_first);
        assert_eq!(read(json!({"updateTime": "2026-05-04T10:20:30Z"})), None);
        assert_eq!(read(json!({"versionNumber": " "})), None);
    }

    #[test]
    fn kinds_of_updates_origins_and_authors() {
        let forced = read(json!({"versionNumber": "5", "updateType": "FORCED_UPDATE"})).unwrap();
        assert!(forced.is_forced);
        let rollback = read(json!({"versionNumber": "6", "updateType": "ROLLBACK"})).unwrap();
        assert!(rollback.is_rollback && rollback.rollback_source.is_none());
        let source = read(json!({"versionNumber": "7", "rollbackSource": "3"})).unwrap();
        assert!(source.is_rollback);
        assert_eq!(source.rollback_source.as_deref(), Some("3"));

        for (raw, expected) in [
            ("REST_API", RemoteConfigOrigin::RestApi),
            ("ADMIN_SDK_NODE", RemoteConfigOrigin::AdminSdk),
            (
                "TERRAFORM",
                RemoteConfigOrigin::Other {
                    raw: "TERRAFORM".into(),
                },
            ),
        ] {
            assert_eq!(origin(raw.into()), Some(expected));
        }
        assert_eq!(
            author(
                Some("bot".into()),
                Some("ci@demo.iam.GServiceAccount.com".into())
            ),
            Some(RemoteConfigAuthor::ServiceAccount {
                email: "ci@demo.iam.GServiceAccount.com".into()
            })
        );
        assert_eq!(
            author(Some("Ana".into()), None),
            Some(RemoteConfigAuthor::Person {
                name: Some("Ana".into()),
                email: None
            })
        );
    }

    #[test]
    fn versions_are_ordered_by_number_not_by_text() {
        assert!(is_remote_config_version_older(
            &version("9"),
            &version("10")
        ));
        assert!(!is_remote_config_version_older(
            &version("10"),
            &version("9")
        ));
        assert!(!is_remote_config_version_older(
            &version("9"),
            &version("9")
        ));

        let dated = |number: &str, time: Option<&str>| RemoteConfigVersionInfo {
            update_time: time.map(str::to_string),
            ..version(number)
        };
        let early = dated("x", Some("2026-01-01T00:00:00Z"));
        let late = dated("2", Some("2026-02-01T00:00:00Z"));
        assert!(is_remote_config_version_older(&early, &late));
        assert!(is_remote_config_version_older(&dated("x", None), &early));
    }
}
