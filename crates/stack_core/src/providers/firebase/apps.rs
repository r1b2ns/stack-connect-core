//! The apps registered in a Firebase project: listing, creating, renaming,
//! removing, and their configuration files (Firebase Management API).

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::audit::AuditBinding;
use crate::providers::google::client::{GoogleClient, GoogleRequest};
use crate::providers::google::error::GoogleApiError;
use crate::providers::google::service::GoogleService;

const API_VERSION: &str = "v1beta1";
/// The documented maximum.
const PAGE_SIZE: &str = "100";
/// Shown for an app that has neither a name nor an identifier.
const NO_NAME: &str = "–";
/// File name of a web app's configuration, which Google sends as fields.
const WEB_CONFIG_FILENAME: &str = "firebase-config.json";
const IOS_CONFIG_FILENAME: &str = "GoogleService-Info.plist";
const ANDROID_CONFIG_FILENAME: &str = "google-services.json";

/// The platform of a Firebase app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, uniffi::Enum)]
pub enum FirebaseAppKind {
    Ios,
    Android,
    Web,
}

impl FirebaseAppKind {
    /// Listing order.
    const ALL: [Self; 3] = [Self::Ios, Self::Android, Self::Web];

    /// The collection the platform's apps live in; also the key of its list.
    fn collection(self) -> &'static str {
        match self {
            Self::Ios => "iosApps",
            Self::Android => "androidApps",
            Self::Web => "webApps",
        }
    }
}

/// An app registered in a Firebase project.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FirebasePlatformApp {
    /// The Firebase app id, e.g. `1:123456789012:android:0a1b2c3d`.
    pub app_id: String,
    pub kind: FirebaseAppKind,
    /// The nickname; the bundle id or package name when it has none.
    pub display_name: String,
    /// The bundle id (iOS) or package name (Android).
    pub identifier: Option<String>,
    /// iOS only, once set in the Firebase console.
    pub app_store_id: Option<String>,
}

/// The apps of a project, as far as they could be read.
#[derive(Debug, uniffi::Record)]
pub struct FirebaseAppsResult {
    /// iOS, then Android, then web apps, each by name.
    pub apps: Vec<FirebasePlatformApp>,
    /// The platforms that could not be read. When it names all three, nothing
    /// was read.
    pub failures: Vec<FirebaseAppsFailure>,
}

/// A platform whose apps could not be read.
#[derive(Debug, uniffi::Record)]
pub struct FirebaseAppsFailure {
    pub kind: FirebaseAppKind,
    pub error: GoogleApiError,
}

/// An app to register in a Firebase project. Blank optional fields are not
/// sent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NewFirebaseApp {
    Ios {
        bundle_id: String,
        display_name: Option<String>,
        app_store_id: Option<String>,
    },
    Android {
        package_name: String,
        display_name: Option<String>,
    },
    Web {
        display_name: Option<String>,
    },
}

/// The configuration file an app bundles to reach Firebase.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FirebaseAppConfigFile {
    /// e.g. `google-services.json`.
    pub filename: String,
    /// The file's text.
    pub contents: String,
}

/// Reads and changes the apps of a Firebase project. Reached via
/// [`crate::FirebaseProvider::apps`].
#[derive(uniffi::Object)]
pub struct FirebaseApps {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
}

impl FirebaseApps {
    pub(crate) fn new(client: Arc<GoogleClient>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { client, audit })
    }

    /// `projects/{project}/{collection}[/{rest…}]`.
    fn request(
        &self,
        method: Method,
        project_id: &str,
        kind: FirebaseAppKind,
        rest: &[&str],
    ) -> Result<GoogleRequest, GoogleApiError> {
        let mut segments = vec![API_VERSION, "projects", project_id, kind.collection()];
        segments.extend_from_slice(rest);
        self.client
            .request(GoogleService::FirebaseManagement, method, &segments)
    }

    /// Every app of one platform, removed ones excluded (the API's default).
    async fn list(
        &self,
        project_id: &str,
        kind: FirebaseAppKind,
    ) -> Result<Vec<FirebasePlatformApp>, GoogleApiError> {
        let request = self
            .request(Method::GET, project_id, kind, &[])?
            .query("pageSize", PAGE_SIZE);
        let apps = self
            .client
            .fetch_all(request, |page: AppsPage| (page.apps, page.next_page_token))
            .await?;
        Ok(apps
            .into_iter()
            .filter_map(|app| app.into_app(kind))
            .collect())
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl FirebaseApps {
    /// Every app of the project, the three platforms read at the same time
    /// and all their pages followed. A platform that fails is reported in
    /// `failures` and leaves the others in place, so the call itself does not
    /// fail: when all three failed, show the first failure.
    pub async fn fetch_apps(&self, project_id: String) -> FirebaseAppsResult {
        self.audit
            .run("firebase_apps.fetch_apps", async {
                let [ios, android, web] = FirebaseAppKind::ALL;
                let answers = tokio::join!(
                    self.list(&project_id, ios),
                    self.list(&project_id, android),
                    self.list(&project_id, web),
                );
                let mut result = FirebaseAppsResult {
                    apps: Vec::new(),
                    failures: Vec::new(),
                };
                for (kind, answer) in [(ios, answers.0), (android, answers.1), (web, answers.2)] {
                    match answer {
                        Ok(mut apps) => {
                            apps.sort_by_cached_key(|app| {
                                (app.display_name.to_lowercase(), app.app_id.clone())
                            });
                            result.apps.append(&mut apps);
                        }
                        Err(error) => result.failures.push(FirebaseAppsFailure { kind, error }),
                    }
                }
                result
            })
            .await
    }

    /// Registers an app. Google finishes the registration in the background,
    /// so it may take a moment to be listed.
    ///
    /// # Errors
    /// [`GoogleApiError::InvalidArgument`] for a blank identifier;
    /// `Refused` when Google refuses (e.g. `InvalidRequest` for a malformed
    /// one, `Conflict` for one already registered).
    pub async fn create_app(
        &self,
        project_id: String,
        app: NewFirebaseApp,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("firebase_apps.create_app", async {
                let (kind, body) = creation(app)?;
                let request = self
                    .request(Method::POST, &project_id, kind, &[])?
                    .json(body);
                self.client.send(&request).await.map(|_| ())
            })
            .await
    }

    /// Changes an app's nickname.
    ///
    /// # Errors
    /// `Refused` when Google refuses (`NotFound` for a removed app).
    pub async fn update_display_name(
        &self,
        project_id: String,
        kind: FirebaseAppKind,
        app_id: String,
        display_name: String,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("firebase_apps.update_display_name", async {
                let request = self
                    .request(Method::PATCH, &project_id, kind, &[&app_id])?
                    .query("updateMask", "displayName")
                    .json(json!({ "displayName": display_name }));
                self.client.send(&request).await.map(|_| ())
            })
            .await
    }

    /// Removes an app. It stays restorable in the Firebase console for 30
    /// days.
    ///
    /// # Errors
    /// As [`Self::update_display_name`].
    pub async fn remove_app(
        &self,
        project_id: String,
        kind: FirebaseAppKind,
        app_id: String,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("firebase_apps.remove_app", async {
                ensure_app_id(&app_id)?;
                let action = format!("{app_id}:remove");
                let request = self
                    .request(Method::POST, &project_id, kind, &[&action])?
                    .json(json!({ "immediate": false }));
                self.client.send(&request).await.map(|_| ())
            })
            .await
    }

    /// The app's configuration file: `GoogleService-Info.plist`,
    /// `google-services.json`, or for a web app its configuration as a JSON
    /// object.
    ///
    /// # Errors
    /// `Refused` when Google refuses; [`crate::StackError::Decode`] when the
    /// answer has no readable file.
    pub async fn fetch_config(
        &self,
        project_id: String,
        kind: FirebaseAppKind,
        app_id: String,
    ) -> Result<FirebaseAppConfigFile, GoogleApiError> {
        self.audit
            .run("firebase_apps.fetch_config", async {
                let request = self.request(Method::GET, &project_id, kind, &[&app_id, "config"])?;
                match kind {
                    FirebaseAppKind::Web => web_config(&self.client.fetch(&request).await?),
                    FirebaseAppKind::Ios => {
                        config_file(self.client.fetch(&request).await?, IOS_CONFIG_FILENAME)
                    }
                    FirebaseAppKind::Android => {
                        config_file(self.client.fetch(&request).await?, ANDROID_CONFIG_FILENAME)
                    }
                }
            })
            .await
    }
}

/// `:remove` is appended to the id, which would hide a blank one from the
/// client's own check.
fn ensure_app_id(app_id: &str) -> Result<(), GoogleApiError> {
    if app_id.trim().is_empty() {
        return Err(GoogleApiError::invalid_argument("the app id is empty"));
    }
    Ok(())
}

fn creation(app: NewFirebaseApp) -> Result<(FirebaseAppKind, Value), GoogleApiError> {
    fn required(key: &str, value: &str) -> Result<(String, Value), GoogleApiError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(GoogleApiError::invalid_argument(format!("{key} is empty")));
        }
        Ok((key.to_string(), value.into()))
    }
    fn optional(key: &str, value: Option<String>) -> Option<(String, Value)> {
        let value = value?;
        let value = value.trim();
        (!value.is_empty()).then(|| (key.to_string(), value.into()))
    }

    let mut body = Map::new();
    let kind = match app {
        NewFirebaseApp::Ios {
            bundle_id,
            display_name,
            app_store_id,
        } => {
            body.extend([required("bundleId", &bundle_id)?]);
            body.extend(optional("displayName", display_name));
            body.extend(optional("appStoreId", app_store_id));
            FirebaseAppKind::Ios
        }
        NewFirebaseApp::Android {
            package_name,
            display_name,
        } => {
            body.extend([required("packageName", &package_name)?]);
            body.extend(optional("displayName", display_name));
            FirebaseAppKind::Android
        }
        NewFirebaseApp::Web { display_name } => {
            body.extend(optional("displayName", display_name));
            FirebaseAppKind::Web
        }
    };
    Ok((kind, body.into()))
}

fn config_file(
    config: ConfigDto,
    default_name: &str,
) -> Result<FirebaseAppConfigFile, GoogleApiError> {
    let contents = config
        .config_file_contents
        .and_then(|encoded| STANDARD.decode(encoded.trim()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|contents| !contents.is_empty())
        .ok_or_else(|| GoogleApiError::decode("the answer has no readable configuration file"))?;
    Ok(FirebaseAppConfigFile {
        filename: config
            .config_filename
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| default_name.to_string()),
        contents,
    })
}

/// A web app's configuration as the object `initializeApp` takes, in the
/// order the Firebase console shows it.
fn web_config(config: &Map<String, Value>) -> Result<FirebaseAppConfigFile, GoogleApiError> {
    const FIELDS: [&str; 8] = [
        "apiKey",
        "authDomain",
        "databaseURL",
        "projectId",
        "storageBucket",
        "messagingSenderId",
        "appId",
        "measurementId",
    ];
    let lines: Vec<String> = FIELDS
        .iter()
        .filter_map(|field| {
            let value = config.get(*field)?;
            // `Value`'s own text: quoted and escaped.
            value.is_string().then(|| format!("  \"{field}\": {value}"))
        })
        .collect();
    if lines.is_empty() {
        return Err(GoogleApiError::decode("the answer has no configuration"));
    }
    Ok(FirebaseAppConfigFile {
        filename: WEB_CONFIG_FILENAME.to_string(),
        contents: format!("{{\n{}\n}}", lines.join(",\n")),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppsPage {
    #[serde(default)]
    apps: Vec<AppDto>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppDto {
    app_id: Option<String>,
    display_name: Option<String>,
    bundle_id: Option<String>,
    package_name: Option<String>,
    app_store_id: Option<String>,
}

impl AppDto {
    /// `None` without an app id: nothing can be done with it.
    fn into_app(self, kind: FirebaseAppKind) -> Option<FirebasePlatformApp> {
        let non_blank = |text: Option<String>| text.filter(|text| !text.trim().is_empty());
        let identifier = non_blank(self.bundle_id).or(non_blank(self.package_name));
        Some(FirebasePlatformApp {
            app_id: non_blank(self.app_id)?,
            kind,
            display_name: non_blank(self.display_name)
                .or_else(|| identifier.clone())
                .unwrap_or_else(|| NO_NAME.to_string()),
            identifier,
            app_store_id: non_blank(self.app_store_id),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigDto {
    config_filename: Option<String>,
    config_file_contents: Option<String>,
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::error::StackError;
    use crate::providers::google::error::GoogleRefusalReason;
    use crate::providers::google::test_support::{bodies_sent_to, host_client, shared, PROJECT};

    const ANDROID_APP: &str = "1:123456789012:android:0a1b2c3d";

    fn apps(server: &MockServer) -> Arc<FirebaseApps> {
        FirebaseApps::new(shared(host_client(&server.uri())), AuditBinding::default())
    }

    fn collection(name: &str) -> String {
        format!("/v1beta1/projects/{PROJECT}/{name}")
    }

    async fn answer(server: &MockServer, at: String, body: Value) {
        Mock::given(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn the_three_platforms_are_listed_in_order_with_every_page() {
        let server = MockServer::start().await;
        Mock::given(path(collection("iosApps")))
            .and(query_param("pageToken", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apps": [{"appId": "1:1:ios:a", "displayName": "aurora",
                          "bundleId": "com.example.aurora", "appStoreId": "999"}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path(collection("iosApps")))
            .and(query_param("pageSize", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "apps": [{"appId": "1:1:ios:b", "displayName": "Boreal"},
                         {"displayName": "No id"}],
                "nextPageToken": "2"
            })))
            .with_priority(10)
            .mount(&server)
            .await;
        answer(
            &server,
            collection("androidApps"),
            json!({"apps": [{"appId": ANDROID_APP, "packageName": "com.example.aurora"}]}),
        )
        .await;
        answer(
            &server,
            collection("webApps"),
            json!({"apps": [{"appId": "1:1:web:c"}]}),
        )
        .await;

        let result = apps(&server).fetch_apps(PROJECT.into()).await;

        assert!(result.failures.is_empty());
        let listed: Vec<(FirebaseAppKind, &str)> = result
            .apps
            .iter()
            .map(|app| (app.kind, app.display_name.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                (FirebaseAppKind::Ios, "aurora"),
                (FirebaseAppKind::Ios, "Boreal"),
                (FirebaseAppKind::Android, "com.example.aurora"),
                (FirebaseAppKind::Web, "–"),
            ]
        );
        assert_eq!(result.apps[0].app_store_id.as_deref(), Some("999"));
        assert_eq!(
            result.apps[0].identifier.as_deref(),
            Some("com.example.aurora")
        );
    }

    #[tokio::test]
    async fn a_platform_that_fails_leaves_the_others() {
        let server = MockServer::start().await;
        answer(
            &server,
            collection("iosApps"),
            json!({"apps": [{"appId": "1:1:ios:a", "displayName": "Aurora"}]}),
        )
        .await;
        answer(&server, collection("webApps"), json!({})).await;
        Mock::given(path(collection("androidApps")))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let result = apps(&server).fetch_apps(PROJECT.into()).await;

        assert_eq!(result.apps.len(), 1);
        assert_eq!(result.failures.len(), 1);
        assert_eq!(result.failures[0].kind, FirebaseAppKind::Android);
        assert_eq!(
            result.failures[0].error.refusal_reason(),
            Some(GoogleRefusalReason::ServerError)
        );
    }

    #[tokio::test]
    async fn creating_sends_only_the_fields_that_are_set() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "operations/1"})))
            .mount(&server)
            .await;
        let apps = apps(&server);
        for app in [
            NewFirebaseApp::Ios {
                bundle_id: " com.example.aurora ".into(),
                display_name: Some("Aurora".into()),
                app_store_id: Some("999".into()),
            },
            NewFirebaseApp::Android {
                package_name: "com.example.aurora".into(),
                display_name: Some("  ".into()),
            },
            NewFirebaseApp::Web { display_name: None },
        ] {
            apps.create_app(PROJECT.into(), app).await.unwrap();
        }
        assert_eq!(
            bodies_sent_to(&server, &collection("iosApps")).await,
            [
                json!({"bundleId": "com.example.aurora", "displayName": "Aurora", "appStoreId": "999"})
            ]
        );
        assert_eq!(
            bodies_sent_to(&server, &collection("androidApps")).await,
            [json!({"packageName": "com.example.aurora"})]
        );
        assert_eq!(
            bodies_sent_to(&server, &collection("webApps")).await,
            [json!({})]
        );
    }

    #[tokio::test]
    async fn a_blank_identifier_is_refused_without_a_request() {
        let server = MockServer::start().await;
        let apps = apps(&server);
        let blank = NewFirebaseApp::Android {
            package_name: " ".into(),
            display_name: None,
        };
        assert!(matches!(
            apps.create_app(PROJECT.into(), blank).await,
            Err(GoogleApiError::InvalidArgument { .. })
        ));
        assert!(matches!(
            apps.remove_app(PROJECT.into(), FirebaseAppKind::Web, " ".into())
                .await,
            Err(GoogleApiError::InvalidArgument { .. })
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn renaming_and_removing_address_the_app() {
        let server = MockServer::start().await;
        let app = collection(&format!("androidApps/{ANDROID_APP}"));
        Mock::given(method("PATCH"))
            .and(path(app.clone()))
            .and(query_param("updateMask", "displayName"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("{app}:remove")))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let apps = apps(&server);
        apps.update_display_name(
            PROJECT.into(),
            FirebaseAppKind::Android,
            ANDROID_APP.into(),
            "Aurora 2".into(),
        )
        .await
        .unwrap();
        apps.remove_app(PROJECT.into(), FirebaseAppKind::Android, ANDROID_APP.into())
            .await
            .unwrap();
        assert_eq!(
            bodies_sent_to(&server, &app).await,
            [json!({"displayName": "Aurora 2"})]
        );
        assert_eq!(
            bodies_sent_to(&server, &format!("{app}:remove")).await,
            [json!({"immediate": false})]
        );
    }

    #[tokio::test]
    async fn configuration_files_are_decoded() {
        let server = MockServer::start().await;
        let config = |name: &str| collection(&format!("{name}/config"));
        answer(
            &server,
            config("iosApps/a"),
            json!({"configFileContents": STANDARD.encode("<plist/>")}),
        )
        .await;
        answer(
            &server,
            config("androidApps/b"),
            json!({"configFilename": "custom.json", "configFileContents": STANDARD.encode("{}")}),
        )
        .await;
        answer(&server, config("androidApps/empty"), json!({})).await;
        answer(
            &server,
            config("webApps/c"),
            json!({"appId": "c", "apiKey": "fictional \"key\"", "projectId": PROJECT}),
        )
        .await;
        answer(&server, config("webApps/empty"), json!({})).await;
        let apps = apps(&server);
        let fetch = |kind, id: &str| apps.fetch_config(PROJECT.into(), kind, id.into());

        let ios = fetch(FirebaseAppKind::Ios, "a").await.unwrap();
        assert_eq!(
            (ios.filename.as_str(), ios.contents.as_str()),
            ("GoogleService-Info.plist", "<plist/>")
        );
        let android = fetch(FirebaseAppKind::Android, "b").await.unwrap();
        assert_eq!(android.filename, "custom.json");
        let web = fetch(FirebaseAppKind::Web, "c").await.unwrap();
        assert_eq!(web.filename, "firebase-config.json");
        assert_eq!(
            web.contents,
            "{\n  \"apiKey\": \"fictional \\\"key\\\"\",\n  \
             \"projectId\": \"aurora-notes-demo\",\n  \"appId\": \"c\"\n}"
        );
        for (kind, id) in [
            (FirebaseAppKind::Android, "empty"),
            (FirebaseAppKind::Web, "empty"),
        ] {
            assert!(matches!(
                fetch(kind, id).await,
                Err(GoogleApiError::Core {
                    error: StackError::Decode { .. }
                })
            ));
        }
    }
}
