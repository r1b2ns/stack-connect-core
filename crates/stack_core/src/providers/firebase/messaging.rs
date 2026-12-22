//! Firebase Cloud Messaging: sending a notification (HTTP v1 API) and the
//! aggregated delivery data of an Android app (FCM Data API).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::audit::AuditBinding;
use crate::providers::google::client::{next_token, GoogleClient};
use crate::providers::google::error::GoogleApiError;
use crate::providers::google::service::GoogleService;

const SEND_VERSION: &str = "v1";
const DATA_VERSION: &str = "v1beta1";
const DELIVERY_PAGE_SIZE: &str = "30";

/// A notification to send. Blank parts are not sent.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CloudMessage {
    pub target: CloudMessageTarget,
    pub title: Option<String>,
    pub body: Option<String>,
    /// An `https` image shown with the notification.
    pub image_url: Option<String>,
    /// Extra values delivered to the app.
    pub data: HashMap<String, String>,
    /// Groups the message in the delivery reports.
    pub analytics_label: Option<String>,
}

/// Who receives a message.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CloudMessageTarget {
    /// One app instance, by its registration token.
    Token { token: String },
    /// Every app instance subscribed to the topic, without `/topics/`.
    Topic { topic: String },
    /// e.g. `'news' in topics && 'android' in topics`.
    Condition { condition: String },
}

/// One page of an app's delivery data.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CloudMessageDeliveryPage {
    /// Newest first.
    pub days: Vec<CloudMessageDeliveryDay>,
    /// `None` on the last page.
    pub next_page_token: Option<String>,
}

/// What became of the messages of one day and analytics label. The shares
/// are percentages (0 to 100) of the accepted messages; Google leaves out the
/// ones it has too little data for.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CloudMessageDeliveryDay {
    pub app_id: String,
    /// `yyyy-MM-dd`, in Pacific time.
    pub date: Option<String>,
    pub analytics_label: Option<String>,
    pub accepted: i64,
    pub delivered_percent: Option<f64>,
    pub pending_percent: Option<f64>,
    /// Replaced by a newer message with the same collapse key.
    pub collapsed_percent: Option<f64>,
    /// The three reasons below together; 0 without any.
    pub dropped_percent: f64,
    pub dropped_too_many_pending_percent: Option<f64>,
    pub dropped_device_inactive_percent: Option<f64>,
    pub dropped_app_force_stopped_percent: Option<f64>,
    /// Of the delivered messages, the share delivered right away, and why the
    /// others were late.
    pub delivered_no_delay_percent: Option<f64>,
    pub delayed_device_offline_percent: Option<f64>,
    pub delayed_device_doze_percent: Option<f64>,
    pub delayed_message_throttled_percent: Option<f64>,
}

/// The topic a "User Segment" campaign sends to for an app: its bundle id or
/// package name with every character a topic does not allow replaced by `_`.
/// The app must subscribe its instances to it.
#[uniffi::export]
pub fn cloud_message_topic(app_identifier: &str) -> String {
    app_identifier
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '%') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Sends notifications and reads their delivery data. Reached via
/// [`crate::FirebaseProvider::messaging`].
#[derive(uniffi::Object)]
pub struct CloudMessaging {
    client: Arc<GoogleClient>,
    audit: AuditBinding,
}

impl CloudMessaging {
    pub(crate) fn new(client: Arc<GoogleClient>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { client, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CloudMessaging {
    /// Sends `message` and returns the name Google gave it
    /// (`projects/…/messages/…`). It is delivered to real devices and cannot
    /// be taken back.
    ///
    /// # Errors
    /// [`GoogleApiError::InvalidArgument`] for a blank target. `Refused` when
    /// Google refuses (`NotFound` for an unregistered token). After a
    /// `ServerError` or a network failure the message may have been sent.
    pub async fn send(
        &self,
        project_id: String,
        message: CloudMessage,
    ) -> Result<String, GoogleApiError> {
        self.audit
            .run("cloud_messaging.send", async {
                let request = self
                    .client
                    .request(
                        GoogleService::Messaging,
                        Method::POST,
                        &[SEND_VERSION, "projects", &project_id, "messages:send"],
                    )?
                    .json(send_body(&message)?);
                let sent: SentDto = self.client.fetch(&request).await?;
                Ok(sent.name.unwrap_or_default())
            })
            .await
    }

    /// One page (30 entries) of the delivery data of an Android app, by its
    /// Firebase app id. Google publishes it with a delay of days, and only
    /// for apps with enough messages.
    ///
    /// # Errors
    /// `Refused` when Google refuses: `ApiDisabled` when the FCM Data API is
    /// off in the project, with the page that enables it.
    pub async fn fetch_delivery_data(
        &self,
        project_id: String,
        android_app_id: String,
        page_token: Option<String>,
    ) -> Result<CloudMessageDeliveryPage, GoogleApiError> {
        self.audit
            .run("cloud_messaging.fetch_delivery_data", async {
                let request = self
                    .client
                    .request(
                        GoogleService::MessagingData,
                        Method::GET,
                        &[
                            DATA_VERSION,
                            "projects",
                            &project_id,
                            "androidApps",
                            &android_app_id,
                            "deliveryData",
                        ],
                    )?
                    .query("pageSize", DELIVERY_PAGE_SIZE)
                    .query_opt("pageToken", page_token.as_deref());
                let page: DeliveryPageDto = self.client.fetch(&request).await?;
                let mut days: Vec<CloudMessageDeliveryDay> = page
                    .android_delivery_data
                    .into_iter()
                    .map(|entry| entry.into_day(&android_app_id))
                    .collect();
                days.sort_by(|a, b| b.date.cmp(&a.date));
                Ok(CloudMessageDeliveryPage {
                    days,
                    next_page_token: next_token(page.next_page_token),
                })
            })
            .await
    }
}

fn send_body(message: &CloudMessage) -> Result<Value, GoogleApiError> {
    let non_blank = |text: &Option<String>| -> Option<Value> {
        text.as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(Value::from)
    };
    let (key, target) = match &message.target {
        CloudMessageTarget::Token { token } => ("token", token),
        CloudMessageTarget::Topic { topic } => ("topic", topic),
        CloudMessageTarget::Condition { condition } => ("condition", condition),
    };
    let target = target.trim();
    if target.is_empty() {
        return Err(GoogleApiError::invalid_argument(format!(
            "the message has no {key} to send to"
        )));
    }

    let mut body = Map::new();
    body.insert(key.to_string(), target.into());
    let notification: Map<String, Value> = [
        ("title", &message.title),
        ("body", &message.body),
        ("image", &message.image_url),
    ]
    .into_iter()
    .filter_map(|(key, text)| Some((key.to_string(), non_blank(text)?)))
    .collect();
    if !notification.is_empty() {
        body.insert("notification".to_string(), notification.into());
    }
    if !message.data.is_empty() {
        let data: BTreeMap<&String, &String> = message.data.iter().collect();
        body.insert("data".to_string(), json!(data));
    }
    if let Some(label) = non_blank(&message.analytics_label) {
        body.insert(
            "fcm_options".to_string(),
            json!({ "analytics_label": label }),
        );
    }
    Ok(json!({ "message": body }))
}

#[derive(Deserialize)]
struct SentDto {
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryPageDto {
    #[serde(default)]
    android_delivery_data: Vec<DeliveryDto>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryDto {
    app_id: Option<String>,
    date: Option<DateDto>,
    analytics_label: Option<String>,
    #[serde(default)]
    data: DeliveryDataDto,
}

#[derive(Deserialize)]
struct DateDto {
    year: Option<u16>,
    month: Option<u8>,
    day: Option<u8>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DeliveryDataDto {
    /// An int64, sent as text.
    count_messages_accepted: Option<String>,
    #[serde(default)]
    message_outcome_percents: OutcomeDto,
    #[serde(default)]
    delivery_performance_percents: PerformanceDto,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct OutcomeDto {
    delivered: Option<f64>,
    pending: Option<f64>,
    collapsed: Option<f64>,
    dropped_too_many_pending_messages: Option<f64>,
    dropped_device_inactive: Option<f64>,
    dropped_app_force_stopped: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PerformanceDto {
    delivered_no_delay: Option<f64>,
    delayed_device_offline: Option<f64>,
    delayed_device_doze: Option<f64>,
    delayed_message_throttled: Option<f64>,
}

impl DeliveryDto {
    fn into_day(self, app_id: &str) -> CloudMessageDeliveryDay {
        let outcome = self.data.message_outcome_percents;
        let performance = self.data.delivery_performance_percents;
        CloudMessageDeliveryDay {
            app_id: self.app_id.unwrap_or_else(|| app_id.to_string()),
            date: self.date.and_then(|date| {
                Some(format!(
                    "{:04}-{:02}-{:02}",
                    date.year?, date.month?, date.day?
                ))
            }),
            analytics_label: self.analytics_label.filter(|label| !label.is_empty()),
            accepted: self
                .data
                .count_messages_accepted
                .and_then(|count| count.parse().ok())
                .unwrap_or(0),
            delivered_percent: outcome.delivered,
            pending_percent: outcome.pending,
            collapsed_percent: outcome.collapsed,
            dropped_percent: [
                outcome.dropped_too_many_pending_messages,
                outcome.dropped_device_inactive,
                outcome.dropped_app_force_stopped,
            ]
            .into_iter()
            .flatten()
            .sum(),
            dropped_too_many_pending_percent: outcome.dropped_too_many_pending_messages,
            dropped_device_inactive_percent: outcome.dropped_device_inactive,
            dropped_app_force_stopped_percent: outcome.dropped_app_force_stopped,
            delivered_no_delay_percent: performance.delivered_no_delay,
            delayed_device_offline_percent: performance.delayed_device_offline,
            delayed_device_doze_percent: performance.delayed_device_doze,
            delayed_message_throttled_percent: performance.delayed_message_throttled,
        }
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::providers::google::error::GoogleRefusalReason;
    use crate::providers::google::test_support::{bodies_sent_to, host_client, shared, PROJECT};

    const SEND: &str = "/v1/projects/aurora-notes-demo/messages:send";
    const APP: &str = "1:123456789012:android:0a1b2c3d";

    fn messaging(server: &MockServer) -> Arc<CloudMessaging> {
        CloudMessaging::new(shared(host_client(&server.uri())), AuditBinding::default())
    }

    fn message(target: CloudMessageTarget) -> CloudMessage {
        CloudMessage {
            target,
            title: None,
            body: None,
            image_url: None,
            data: HashMap::new(),
            analytics_label: None,
        }
    }

    #[tokio::test]
    async fn a_message_is_sent_with_only_the_parts_it_has() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(SEND))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"name": "projects/aurora-notes-demo/messages/1"})),
            )
            .expect(3)
            .mount(&server)
            .await;
        let messaging = messaging(&server);
        let full = CloudMessage {
            target: CloudMessageTarget::Topic {
                topic: "news".into(),
            },
            title: Some("Hi".into()),
            body: Some("There".into()),
            image_url: Some("https://example.com/a.png".into()),
            data: HashMap::from([("screen".into(), "home".into())]),
            analytics_label: Some("launch".into()),
        };
        let blank = CloudMessage {
            title: Some(" ".into()),
            image_url: Some(String::new()),
            analytics_label: Some(String::new()),
            ..message(CloudMessageTarget::Token {
                token: " device ".into(),
            })
        };
        let condition = message(CloudMessageTarget::Condition {
            condition: "'news' in topics".into(),
        });
        let name = messaging.send(PROJECT.into(), full).await.unwrap();
        assert_eq!(name, "projects/aurora-notes-demo/messages/1");
        messaging.send(PROJECT.into(), blank).await.unwrap();
        messaging.send(PROJECT.into(), condition).await.unwrap();
        assert_eq!(
            bodies_sent_to(&server, SEND).await,
            [
                json!({"message": {
                    "topic": "news",
                    "notification": {"title": "Hi", "body": "There", "image": "https://example.com/a.png"},
                    "data": {"screen": "home"},
                    "fcm_options": {"analytics_label": "launch"}
                }}),
                json!({"message": {"token": "device"}}),
                json!({"message": {"condition": "'news' in topics"}}),
            ]
        );
    }

    #[tokio::test]
    async fn a_message_without_a_target_is_not_sent() {
        let server = MockServer::start().await;
        let blank = message(CloudMessageTarget::Topic { topic: " ".into() });
        assert!(matches!(
            messaging(&server).send(PROJECT.into(), blank).await,
            Err(GoogleApiError::InvalidArgument { .. })
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delivery_data_is_mapped_newest_first() {
        let server = MockServer::start().await;
        Mock::given(path(format!(
            "/v1beta1/projects/{PROJECT}/androidApps/{APP}/deliveryData"
        )))
        .and(query_param("pageSize", "30"))
        .and(query_param("pageToken", "p2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "androidDeliveryData": [
                {"date": {"year": 2026, "month": 5, "day": 4}},
                {"appId": APP, "date": {"year": 2026, "month": 12, "day": 1},
                 "analyticsLabel": "launch",
                 "data": {
                    "countMessagesAccepted": "15000",
                    "messageOutcomePercents": {"delivered": 71.5, "pending": 15, "collapsed": 2,
                        "droppedDeviceInactive": 5.25, "droppedAppForceStopped": 1},
                    "deliveryPerformancePercents": {"deliveredNoDelay": 80, "delayedDeviceDoze": 3}
                 }},
                {"analyticsLabel": "", "data": {"countMessagesAccepted": "x"}}
            ],
            "nextPageToken": "p3"
        })))
        .expect(1)
        .mount(&server)
        .await;

        let page = messaging(&server)
            .fetch_delivery_data(PROJECT.into(), APP.into(), Some("p2".into()))
            .await
            .unwrap();

        assert_eq!(page.next_page_token.as_deref(), Some("p3"));
        let dates: Vec<Option<&str>> = page.days.iter().map(|d| d.date.as_deref()).collect();
        assert_eq!(dates, [Some("2026-12-01"), Some("2026-05-04"), None]);
        let day = &page.days[0];
        assert_eq!(day.accepted, 15_000);
        assert_eq!(day.analytics_label.as_deref(), Some("launch"));
        assert_eq!(day.delivered_percent, Some(71.5));
        assert_eq!(day.dropped_percent, 6.25);
        assert_eq!(day.dropped_too_many_pending_percent, None);
        assert_eq!(day.delivered_no_delay_percent, Some(80.0));
        assert_eq!(day.delayed_device_doze_percent, Some(3.0));
        let empty = &page.days[2];
        assert_eq!(
            (empty.app_id.as_str(), empty.accepted, empty.dropped_percent),
            (APP, 0, 0.0)
        );
        assert_eq!(empty.analytics_label, None);
    }

    #[tokio::test]
    async fn a_disabled_data_api_says_where_to_enable_it() {
        let server = MockServer::start().await;
        let url = "https://console.developers.google.com/apis/api/fcmdata.googleapis.com";
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error": {
                "details": [{"reason": "SERVICE_DISABLED", "metadata": {"activationUrl": url}}]
            }})))
            .mount(&server)
            .await;
        let error = messaging(&server)
            .fetch_delivery_data(PROJECT.into(), APP.into(), None)
            .await
            .err()
            .unwrap();
        let GoogleApiError::Refused { refusal } = error else {
            panic!("{error}");
        };
        assert_eq!(refusal.reason, GoogleRefusalReason::ApiDisabled);
        assert_eq!(refusal.activation_url.as_deref(), Some(url));
        assert_eq!(
            refusal.required_scope,
            "https://www.googleapis.com/auth/cloud-platform"
        );
    }

    #[test]
    fn a_topic_name_has_only_the_characters_fcm_allows() {
        assert_eq!(
            cloud_message_topic("com.example.app-1~%_x"),
            "com.example.app-1~%_x"
        );
        assert_eq!(
            cloud_message_topic("com.example/app é"),
            "com.example_app__"
        );
    }
}
