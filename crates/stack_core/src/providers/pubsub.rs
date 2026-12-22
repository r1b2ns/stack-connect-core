//! Google Cloud Pub/Sub, for Google Play revenue alerts: the topic Play
//! Console publishes Real-time developer notifications to, Google Play's
//! permission to publish to it, and the push subscription that forwards them.
//!
//! A push endpoint authenticates with a secret in its query, so no log,
//! audit entry or error ever carries one.

use std::sync::Arc;

use reqwest::Method;
use serde_json::{json, Map, Value};

use super::google::client::{GoogleClient, GoogleRequest};
use super::google::error::{GoogleApiError, GoogleRefusalReason};
use super::google::service::GoogleService;
use crate::audit::{AuditBinding, AuditTarget};
use crate::logging::{self, target};

const API_VERSION: &str = "v1";
const PUBLISHER_ROLE: &str = "roles/pubsub.publisher";
/// Google Play's own account, which publishes the notifications.
const PLAY_PUBLISHER: &str =
    "serviceAccount:google-play-developer-notifications@system.gserviceaccount.com";
/// A policy changed between reading and writing it is read once more.
const POLICY_ATTEMPTS: u32 = 2;
const REDACTED_ENDPOINT: &str = "[push endpoint]";

/// Sets up and removes the Pub/Sub side of Google Play revenue alerts in the
/// account's own Google Cloud project. Built by
/// [`crate::connect_google_pubsub`].
///
/// Every step can be repeated: what already exists is reused.
#[derive(uniffi::Object)]
pub struct GooglePubSub {
    client: GoogleClient,
    audit: AuditBinding,
}

impl GooglePubSub {
    pub(crate) fn new(client: GoogleClient, audit: Option<AuditTarget>) -> Arc<Self> {
        Arc::new(Self {
            client,
            audit: AuditBinding::new(audit),
        })
    }

    /// `projects/{project}/{collection}/{id}[:{verb}]`.
    fn request(
        &self,
        method: Method,
        project_id: &str,
        collection: &str,
        id: &str,
        verb: Option<&str>,
    ) -> Result<GoogleRequest, GoogleApiError> {
        // The verb is appended to the id, which would hide a blank one.
        if id.trim().is_empty() {
            return Err(GoogleApiError::invalid_argument(format!(
                "the id in {collection} is empty"
            )));
        }
        let resource = match verb {
            Some(verb) => format!("{id}:{verb}"),
            None => id.to_string(),
        };
        self.client.request(
            GoogleService::PubSub,
            method,
            &[API_VERSION, "projects", project_id, collection, &resource],
        )
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl GooglePubSub {
    /// Creates the topic. `false` when it was already there.
    ///
    /// # Errors
    /// `Refused`: `PermissionDenied` when the service account lacks the
    /// Pub/Sub Admin role in the project, `ApiDisabled` when the Pub/Sub API
    /// is off there.
    pub async fn create_topic(
        &self,
        project_id: String,
        topic_id: String,
    ) -> Result<bool, GoogleApiError> {
        self.audit
            .run("pubsub.create_topic", async {
                let request = self
                    .request(Method::PUT, &project_id, "topics", &topic_id, None)?
                    .json(json!({}));
                match self.client.send(&request).await {
                    Ok(_) => Ok(true),
                    Err(err) if is_conflict(&err) => {
                        logging::info(target::PUBSUB, || "topic already there: reused".into());
                        Ok(false)
                    }
                    Err(err) => Err(err),
                }
            })
            .await
    }

    /// Lets Google Play publish to the topic. The rest of the topic's policy
    /// is kept, and nothing is written when the permission is already there.
    ///
    /// # Errors
    /// `Refused`: `OrganizationPolicy` when the organization only allows its
    /// own accounts ("Domain restricted sharing"), `Conflict` when the policy
    /// keeps changing meanwhile; otherwise as [`Self::create_topic`].
    pub async fn grant_play_publisher(
        &self,
        project_id: String,
        topic_id: String,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("pubsub.grant_play_publisher", async {
                let read = self.request(
                    Method::GET,
                    &project_id,
                    "topics",
                    &topic_id,
                    Some("getIamPolicy"),
                )?;
                let write = self.request(
                    Method::POST,
                    &project_id,
                    "topics",
                    &topic_id,
                    Some("setIamPolicy"),
                )?;
                let mut attempt = 1;
                loop {
                    let policy: Map<String, Value> = self.client.fetch(&read).await?;
                    let Some(policy) = with_publisher(policy)? else {
                        logging::info(target::PUBSUB, || "publisher already granted".into());
                        return Ok(());
                    };
                    let write = write.clone().json(json!({ "policy": policy }));
                    match self.client.send(&write).await {
                        Ok(_) => return Ok(()),
                        // Someone changed the policy meanwhile.
                        Err(err) if is_conflict(&err) && attempt < POLICY_ATTEMPTS => attempt += 1,
                        Err(err) => return Err(err),
                    }
                }
            })
            .await
    }

    /// Creates the subscription that pushes the topic's messages to
    /// `push_endpoint`, or points an existing one at it. It never expires and
    /// keeps undelivered messages for 7 days.
    ///
    /// `push_endpoint` may carry a secret: it is masked in the debug trace,
    /// the audit and every error.
    ///
    /// # Errors
    /// [`GoogleApiError::InvalidArgument`] for an endpoint that is not
    /// `https`; otherwise as [`Self::create_topic`].
    pub async fn upsert_push_subscription(
        &self,
        project_id: String,
        subscription_id: String,
        topic_id: String,
        push_endpoint: String,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("pubsub.upsert_push_subscription", async {
                if !push_endpoint.starts_with("https://") {
                    return Err(GoogleApiError::invalid_argument(
                        "the push endpoint is not an https URL",
                    ));
                }
                let create = self
                    .request(
                        Method::PUT,
                        &project_id,
                        "subscriptions",
                        &subscription_id,
                        None,
                    )?
                    .json(subscription(&project_id, &topic_id, &push_endpoint));
                let result = match self.client.send(&create).await {
                    Err(err) if is_conflict(&err) => {
                        let update = self
                            .request(
                                Method::POST,
                                &project_id,
                                "subscriptions",
                                &subscription_id,
                                Some("modifyPushConfig"),
                            )?
                            .json(json!({ "pushConfig": { "pushEndpoint": push_endpoint } }));
                        self.client.send(&update).await
                    }
                    result => result,
                };
                result
                    .map(|_| ())
                    .map_err(|err| without_endpoint(err, &push_endpoint))
            })
            .await
    }

    /// Deletes the subscription. One that is already gone counts as deleted.
    ///
    /// # Errors
    /// As [`Self::create_topic`].
    pub async fn delete_subscription(
        &self,
        project_id: String,
        subscription_id: String,
    ) -> Result<(), GoogleApiError> {
        self.audit
            .run("pubsub.delete_subscription", async {
                let request = self.request(
                    Method::DELETE,
                    &project_id,
                    "subscriptions",
                    &subscription_id,
                    None,
                )?;
                match self.client.send(&request).await {
                    Err(err) if err.refusal_reason() == Some(GoogleRefusalReason::NotFound) => {
                        Ok(())
                    }
                    result => result.map(|_| ()),
                }
            })
            .await
    }
}

fn is_conflict(err: &GoogleApiError) -> bool {
    err.refusal_reason() == Some(GoogleRefusalReason::Conflict)
}

/// Google quotes a rejected endpoint. The transport already masked its
/// token; this masks where it points too.
fn without_endpoint(err: GoogleApiError, endpoint: &str) -> GoogleApiError {
    let GoogleApiError::Refused { mut refusal } = err else {
        return err;
    };
    let base = endpoint.split(['?', '#']).next().unwrap_or(endpoint);
    refusal.message = refusal
        .message
        .replace(endpoint, REDACTED_ENDPOINT)
        .replace(base, REDACTED_ENDPOINT);
    GoogleApiError::Refused { refusal }
}

/// 30 s to acknowledge, 7 days of retention, 10 s to 600 s between retries,
/// and an empty expiration policy: the default would delete the subscription
/// after 31 days without a sale.
fn subscription(project_id: &str, topic_id: &str, push_endpoint: &str) -> Value {
    json!({
        "topic": format!("projects/{project_id}/topics/{topic_id}"),
        "pushConfig": { "pushEndpoint": push_endpoint },
        "ackDeadlineSeconds": 30,
        "messageRetentionDuration": "604800s",
        "retryPolicy": { "minimumBackoff": "10s", "maximumBackoff": "600s" },
        "expirationPolicy": {},
    })
}

/// `policy` with Google Play in the unconditional publisher binding, or
/// `None` when it is already there. Everything else is kept as read, the
/// etag included: it is what makes a concurrent change a conflict.
///
/// # Errors
/// [`crate::StackError::Decode`] when the policy is not one: writing it back
/// could drop someone's access.
fn with_publisher(
    mut policy: Map<String, Value>,
) -> Result<Option<Map<String, Value>>, GoogleApiError> {
    let unreadable = || GoogleApiError::decode("the topic's access policy has an unknown shape");
    let bindings = policy
        .entry("bindings")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(unreadable)?;
    let publisher = bindings.iter_mut().find(|binding| {
        binding.get("role").and_then(Value::as_str) == Some(PUBLISHER_ROLE)
            && binding.get("condition").is_none()
    });
    match publisher {
        Some(binding) => {
            let members = binding
                .as_object_mut()
                .ok_or_else(unreadable)?
                .entry("members")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(unreadable)?;
            if members.iter().any(|member| member == PLAY_PUBLISHER) {
                return Ok(None);
            }
            members.push(PLAY_PUBLISHER.into());
        }
        None => bindings.push(json!({ "role": PUBLISHER_ROLE, "members": [PLAY_PUBLISHER] })),
    }
    Ok(Some(policy))
}

#[cfg(test)]
mod tests {
    //! The iOS app's `GooglePubSubClientTests`.

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::audit::testing::RecordingSink;
    use crate::audit::NetworkAuditProvider;
    use crate::error::StackError;
    use crate::providers::google::test_support::{
        bodies_sent_to, mount_token, service_account_client, PROJECT,
    };

    const TOPIC: &str = "/v1/projects/aurora-notes-demo/topics/play-rtdn";
    const SUBSCRIPTION: &str = "/v1/projects/aurora-notes-demo/subscriptions/play-rtdn-1";
    const ENDPOINT: &str = "https://push.example.test/hooks/1?token=s3cr3t";

    async fn server() -> MockServer {
        let server = MockServer::start().await;
        mount_token(&server, 1).await;
        server
    }

    fn pubsub(server: &MockServer) -> Arc<GooglePubSub> {
        GooglePubSub::new(service_account_client(server), None)
    }

    async fn answer(server: &MockServer, verb: &str, at: &str, answer: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(at))
            .respond_with(answer)
            .expect(1)
            .mount(server)
            .await;
    }

    fn ok() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({}))
    }

    async fn upsert(pubsub: &GooglePubSub) -> Result<(), GoogleApiError> {
        pubsub
            .upsert_push_subscription(
                PROJECT.into(),
                "play-rtdn-1".into(),
                "play-rtdn".into(),
                ENDPOINT.into(),
            )
            .await
    }

    #[tokio::test]
    async fn a_topic_is_created_or_reused() {
        for (status, created) in [(200, true), (409, false)] {
            let server = server().await;
            answer(&server, "PUT", TOPIC, ResponseTemplate::new(status)).await;
            let result = pubsub(&server)
                .create_topic(PROJECT.into(), "play-rtdn".into())
                .await;
            assert_eq!(result.unwrap(), created);
            assert_eq!(bodies_sent_to(&server, TOPIC).await, [json!({})]);
        }
    }

    #[tokio::test]
    async fn google_play_is_added_and_the_rest_of_the_policy_kept() {
        let server = server().await;
        let policy = json!({
            "version": 3, "etag": "abc",
            "bindings": [
                {"role": PUBLISHER_ROLE, "members": ["user:a@example.com"], "condition": {"title": "t"}},
                {"role": PUBLISHER_ROLE, "members": ["user:b@example.com"]},
                {"role": "roles/viewer", "members": ["user:c@example.com"]}
            ],
            "auditConfigs": [{"service": "x"}]
        });
        let get = format!("{TOPIC}:getIamPolicy");
        let set = format!("{TOPIC}:setIamPolicy");
        answer(
            &server,
            "GET",
            &get,
            ResponseTemplate::new(200).set_body_json(&policy),
        )
        .await;
        answer(&server, "POST", &set, ok()).await;
        pubsub(&server)
            .grant_play_publisher(PROJECT.into(), "play-rtdn".into())
            .await
            .unwrap();

        let mut expected = policy;
        expected["bindings"][1]["members"]
            .as_array_mut()
            .unwrap()
            .push(PLAY_PUBLISHER.into());
        assert_eq!(
            bodies_sent_to(&server, &set).await,
            [json!({ "policy": expected })]
        );
        let requests = server.received_requests().await.unwrap();
        let read = requests.iter().find(|r| r.url.path() == get).unwrap();
        assert!(read.body.is_empty() && !read.headers.contains_key("content-type"));
    }

    #[tokio::test]
    async fn a_permission_already_there_writes_nothing() {
        let server = server().await;
        answer(
            &server,
            "GET",
            &format!("{TOPIC}:getIamPolicy"),
            ResponseTemplate::new(200).set_body_json(json!({"bindings": [
                {"role": PUBLISHER_ROLE, "members": [PLAY_PUBLISHER]}
            ]})),
        )
        .await;
        pubsub(&server)
            .grant_play_publisher(PROJECT.into(), "play-rtdn".into())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_policy_changed_meanwhile_is_read_once_more() {
        for (conflicts, succeeds) in [(1, true), (2, false)] {
            let server = server().await;
            Mock::given(method("GET"))
                .and(path(format!("{TOPIC}:getIamPolicy")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"etag": "e"})))
                .expect(2)
                .mount(&server)
                .await;
            let set = format!("{TOPIC}:setIamPolicy");
            Mock::given(path(set.clone()))
                .respond_with(ResponseTemplate::new(409))
                .up_to_n_times(conflicts)
                .mount(&server)
                .await;
            Mock::given(path(set.clone()))
                .respond_with(ok())
                .mount(&server)
                .await;
            let result = pubsub(&server)
                .grant_play_publisher(PROJECT.into(), "play-rtdn".into())
                .await;
            assert_eq!(result.is_ok(), succeeds);
            assert_eq!(
                bodies_sent_to(&server, &set).await,
                vec![
                    json!({"policy": {"etag": "e", "bindings": [
                        {"role": PUBLISHER_ROLE, "members": [PLAY_PUBLISHER]}
                    ]}});
                    2
                ]
            );
        }
    }

    #[test]
    fn a_policy_of_another_shape_is_never_written_back() {
        for policy in [
            json!({"bindings": "x"}),
            json!({"bindings": [{"role": PUBLISHER_ROLE, "members": "x"}]}),
        ] {
            let Value::Object(policy) = policy else {
                panic!("not an object");
            };
            assert!(with_publisher(policy).is_err());
        }
    }

    #[tokio::test]
    async fn a_subscription_is_created() {
        let server = server().await;
        answer(&server, "PUT", SUBSCRIPTION, ok()).await;
        upsert(&pubsub(&server)).await.unwrap();
        assert_eq!(
            bodies_sent_to(&server, SUBSCRIPTION).await,
            [json!({
                "topic": "projects/aurora-notes-demo/topics/play-rtdn",
                "pushConfig": {"pushEndpoint": ENDPOINT},
                "ackDeadlineSeconds": 30,
                "messageRetentionDuration": "604800s",
                "retryPolicy": {"minimumBackoff": "10s", "maximumBackoff": "600s"},
                "expirationPolicy": {}
            })]
        );
    }

    #[tokio::test]
    async fn an_existing_subscription_is_pointed_at_the_endpoint() {
        let server = server().await;
        let modify = format!("{SUBSCRIPTION}:modifyPushConfig");
        answer(&server, "PUT", SUBSCRIPTION, ResponseTemplate::new(409)).await;
        answer(&server, "POST", &modify, ok()).await;
        upsert(&pubsub(&server)).await.unwrap();
        assert_eq!(
            bodies_sent_to(&server, &modify).await,
            [json!({"pushConfig": {"pushEndpoint": ENDPOINT}})]
        );
    }

    #[tokio::test]
    async fn a_rejected_endpoint_is_in_no_error_and_no_audit_entry() {
        let server = server().await;
        answer(
            &server,
            "PUT",
            SUBSCRIPTION,
            ResponseTemplate::new(400).set_body_json(json!({"error": {
                "status": "INVALID_ARGUMENT",
                "message": format!("Invalid push endpoint given (endpoint={ENDPOINT}).")
            }})),
        )
        .await;
        let sink = RecordingSink::new(true);
        let target = sink
            .target(Some("acct-1"), NetworkAuditProvider::Other)
            .redacting_credentials();
        let pubsub = GooglePubSub::new(service_account_client(&server), Some(target));

        let error = upsert(&pubsub).await.err().unwrap();

        assert_eq!(
            error.refusal_reason(),
            Some(GoogleRefusalReason::InvalidRequest)
        );
        let error = error.to_string();
        assert!(!error.contains("push.example.test"), "{error}");
        let entries = format!("{:?}", sink.entries());
        assert!(!entries.contains("s3cr3t") && !error.contains("s3cr3t"));
    }

    #[tokio::test]
    async fn a_subscription_already_gone_is_deleted() {
        for status in [200, 404] {
            let server = server().await;
            answer(
                &server,
                "DELETE",
                SUBSCRIPTION,
                ResponseTemplate::new(status),
            )
            .await;
            pubsub(&server)
                .delete_subscription(PROJECT.into(), "play-rtdn-1".into())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn refusals_say_what_to_fix() {
        for (status, body, expected) in [
            (
                403,
                json!({"error": {"status": "PERMISSION_DENIED"}}),
                GoogleRefusalReason::PermissionDenied,
            ),
            (
                403,
                json!({"error": {"details": [{"reason": "SERVICE_DISABLED"}]}}),
                GoogleRefusalReason::ApiDisabled,
            ),
            (
                403,
                json!({"error": {"message": "Pub/Sub API has not been used in project 1"}}),
                GoogleRefusalReason::ApiDisabled,
            ),
            (
                400,
                json!({"error": {"status": "FAILED_PRECONDITION"}}),
                GoogleRefusalReason::OrganizationPolicy,
            ),
            (
                400,
                json!({"error": {"message": "constraints/iam.allowedPolicyMemberDomains"}}),
                GoogleRefusalReason::OrganizationPolicy,
            ),
            (429, json!({}), GoogleRefusalReason::RateLimited),
            (503, json!({}), GoogleRefusalReason::ServerError),
        ] {
            let server = server().await;
            answer(
                &server,
                "PUT",
                TOPIC,
                ResponseTemplate::new(status).set_body_json(body),
            )
            .await;
            let error = pubsub(&server)
                .create_topic(PROJECT.into(), "play-rtdn".into())
                .await
                .err()
                .unwrap();
            assert_eq!(error.refusal_reason(), Some(expected), "{status}");
        }
    }

    #[tokio::test]
    async fn a_refused_key_sends_nothing_to_pubsub() {
        let server = MockServer::start().await;
        Mock::given(path("/token"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        assert!(matches!(
            pubsub(&server)
                .create_topic(PROJECT.into(), "play-rtdn".into())
                .await,
            Err(GoogleApiError::Core {
                error: StackError::Auth { .. }
            })
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unusable_arguments_send_nothing() {
        let server = MockServer::start().await;
        let pubsub = pubsub(&server);
        let error = pubsub
            .upsert_push_subscription(
                PROJECT.into(),
                "s".into(),
                "t".into(),
                "http://push.example.test/?token=s3cr3t".into(),
            )
            .await
            .err()
            .unwrap();
        assert!(matches!(error, GoogleApiError::InvalidArgument { .. }));
        assert!(!error.to_string().contains("s3cr3t"));
        assert!(matches!(
            pubsub
                .grant_play_publisher(PROJECT.into(), " ".into())
                .await,
            Err(GoogleApiError::InvalidArgument { .. })
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
