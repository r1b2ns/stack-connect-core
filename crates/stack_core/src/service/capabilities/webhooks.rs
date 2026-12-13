use std::sync::Arc;

use async_trait::async_trait;

use crate::audit::{AuditBinding, AuditTarget};
use crate::domain::server_notifications::{
    AppServerNotificationUrls, AppServerNotificationUrlsUpdate,
};
use crate::domain::webhooks::{
    BuildUploadInfo, WebhookCreate, WebhookDeliveryInfo, WebhookInfo, WebhookUpdate,
};
use crate::error::StackError;

/// Internal, non-exported contract for the Webhooks capability. Kept off the
/// FFI for the same reason as [`crate::service::provider::ProviderImpl`]:
/// UniFFI cannot export an async *trait* cleanly, so the public surface is the
/// concrete [`Webhooks`] object below, which delegates here.
///
/// `Send + Sync` so a `Box<dyn WebhooksImpl>` can live inside an
/// `Arc<Webhooks>` shared across the tokio runtime.
#[async_trait]
pub(crate) trait WebhooksImpl: Send + Sync {
    /// Every webhook of `app_id`.
    async fn fetch_webhooks(&self, app_id: String) -> Result<Vec<WebhookInfo>, StackError>;

    /// One webhook.
    async fn fetch_webhook(&self, webhook_id: String) -> Result<WebhookInfo, StackError>;

    /// Creates a webhook.
    async fn create_webhook(&self, create: WebhookCreate) -> Result<WebhookInfo, StackError>;

    /// Changes the attributes `update` sets.
    async fn update_webhook(
        &self,
        webhook_id: String,
        update: WebhookUpdate,
    ) -> Result<WebhookInfo, StackError>;

    /// Deletes a webhook.
    async fn delete_webhook(&self, webhook_id: String) -> Result<(), StackError>;

    /// Sends a test event; returns the ping's id.
    async fn ping_webhook(&self, webhook_id: String) -> Result<String, StackError>;

    /// The deliveries created at or after `created_since`, at most `limit`.
    async fn fetch_webhook_deliveries(
        &self,
        webhook_id: String,
        created_since: String,
        limit: u32,
    ) -> Result<Vec<WebhookDeliveryInfo>, StackError>;

    /// Resends a delivery; returns the new delivery.
    async fn redeliver_webhook_delivery(
        &self,
        delivery_id: String,
    ) -> Result<WebhookDeliveryInfo, StackError>;

    /// One build upload.
    async fn fetch_build_upload(
        &self,
        build_upload_id: String,
    ) -> Result<BuildUploadInfo, StackError>;

    /// An app's App Store Server Notifications URLs.
    async fn fetch_server_notification_urls(
        &self,
        app_id: String,
    ) -> Result<AppServerNotificationUrls, StackError>;

    /// Changes the server-notification attributes `update` changes.
    async fn update_server_notification_urls(
        &self,
        app_id: String,
        update: AppServerNotificationUrlsUpdate,
    ) -> Result<AppServerNotificationUrls, StackError>;
}

/// UniFFI-exported Webhooks capability handle: an app's App Store Connect
/// webhooks, their test pings and deliveries, the build uploads their
/// `BUILD_UPLOAD_STATE_UPDATED` events point at, and the app's App Store
/// Server Notifications URLs. A thin, binding-friendly
/// wrapper around a boxed [`WebhooksImpl`]; async work runs on the tokio
/// runtime. Reached via [`crate::service::provider::Provider::webhooks`].
///
/// Managing webhooks needs the Account Holder, Admin or App Manager role.
/// Every call shares one error contract:
///
/// # Errors
/// [`StackError::Webhook`] for the failures the host explains specifically
/// (see [`crate::WebhookErrorReason`]: 409 too many webhooks, 409 invalid
/// attribute, 401, 403, 404, 429, 5xx; **after a 5xx a write may have been
/// applied**, so read back before retrying); [`StackError::PendingAgreements`]
/// on a pending-agreements 403; [`StackError::Http`] on any other non-2xx;
/// [`StackError::Decode`] on a 2xx body that is not a JSON:API document;
/// [`StackError::Network`] on transport failure; [`StackError::Unsupported`]
/// (without a request) for an account signed in with an Apple ID.
#[derive(uniffi::Object)]
pub struct Webhooks {
    inner: Box<dyn WebhooksImpl>,
    /// The audit target the provider bound this handle to (see
    /// [`crate::audit`]).
    audit: AuditBinding,
}

impl Webhooks {
    /// Wraps a concrete capability impl into the exported handle.
    pub(crate) fn new(inner: Box<dyn WebhooksImpl>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            audit: AuditBinding::default(),
        })
    }

    /// Audits this handle's calls into `target` (no-op for `None`).
    pub(crate) fn bind_audit(&self, target: Option<&AuditTarget>) {
        self.audit.bind(target);
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Webhooks {
    /// Lists every webhook of `app_id` (at most 10), each with its `app_id`.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn fetch_webhooks(&self, app_id: String) -> Result<Vec<WebhookInfo>, StackError> {
        self.audit
            .run("webhooks.fetch_webhooks", self.inner.fetch_webhooks(app_id))
            .await
    }

    /// Reads one webhook's configuration (never its secret). Its `app_id` is
    /// set only when App Store Connect includes the `app` relationship.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn fetch_webhook(&self, webhook_id: String) -> Result<WebhookInfo, StackError> {
        self.audit
            .run(
                "webhooks.fetch_webhook",
                self.inner.fetch_webhook(webhook_id),
            )
            .await
    }

    /// Creates a webhook for `create.app_id`. Returns it with
    /// `app_id = create.app_id` (App Store Connect's answer omits the app and
    /// the secret).
    ///
    /// # Errors
    /// See [`Webhooks`]; typically `TooManyWebhooks` on the 11th webhook of
    /// an app and `InvalidAttribute` on a non-HTTPS URL.
    pub async fn create_webhook(&self, create: WebhookCreate) -> Result<WebhookInfo, StackError> {
        self.audit
            .run("webhooks.create_webhook", self.inner.create_webhook(create))
            .await
    }

    /// Changes the attributes `update` sets (enable/disable, rename, move the
    /// URL, rotate the secret, replace the event types); takes effect
    /// immediately. An empty `update` sends no change and returns the
    /// webhook as [`Self::fetch_webhook`] reads it.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn update_webhook(
        &self,
        webhook_id: String,
        update: WebhookUpdate,
    ) -> Result<WebhookInfo, StackError> {
        self.audit
            .run(
                "webhooks.update_webhook",
                self.inner.update_webhook(webhook_id, update),
            )
            .await
    }

    /// Deletes a webhook.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn delete_webhook(&self, webhook_id: String) -> Result<(), StackError> {
        self.audit
            .run(
                "webhooks.delete_webhook",
                self.inner.delete_webhook(webhook_id),
            )
            .await
    }

    /// Sends a test event (`webhookPingCreated`) to a webhook and returns the
    /// ping's id. A ping to a disabled webhook is accepted and silently
    /// dropped, so offer it only for enabled webhooks.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn ping_webhook(&self, webhook_id: String) -> Result<String, StackError> {
        self.audit
            .run("webhooks.ping_webhook", self.inner.ping_webhook(webhook_id))
            .await
    }

    /// Lists the deliveries of a webhook created at or after `created_since`
    /// (an ISO8601 date such as `2026-12-10`, or a date-time with offset;
    /// App Store Connect requires this filter), at most `limit` (`0` returns
    /// an empty list without a request).
    ///
    /// # Errors
    /// See [`Webhooks`]; a malformed `created_since` is App Store Connect's
    /// 400 ([`StackError::Http`]).
    pub async fn fetch_webhook_deliveries(
        &self,
        webhook_id: String,
        created_since: String,
        limit: u32,
    ) -> Result<Vec<WebhookDeliveryInfo>, StackError> {
        self.audit
            .run(
                "webhooks.fetch_webhook_deliveries",
                self.inner
                    .fetch_webhook_deliveries(webhook_id, created_since, limit),
            )
            .await
    }

    /// Resends the delivery `delivery_id` to the webhook's **current** URL,
    /// with the original event (same event id). Returns the new delivery.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn redeliver_webhook_delivery(
        &self,
        delivery_id: String,
    ) -> Result<WebhookDeliveryInfo, StackError> {
        self.audit
            .run(
                "webhooks.redeliver_webhook_delivery",
                self.inner.redeliver_webhook_delivery(delivery_id),
            )
            .await
    }

    /// Reads a build upload (the resource of a `BUILD_UPLOAD_STATE_UPDATED`
    /// event): version string, build number and state.
    ///
    /// # Errors
    /// See [`Webhooks`].
    pub async fn fetch_build_upload(
        &self,
        build_upload_id: String,
    ) -> Result<BuildUploadInfo, StackError> {
        self.audit
            .run(
                "webhooks.fetch_build_upload",
                self.inner.fetch_build_upload(build_upload_id),
            )
            .await
    }

    /// Reads an app's App Store Server Notifications URLs (production and
    /// sandbox, each with its `"V1"`/`"V2"` version); a field that is empty
    /// in App Store Connect is `None`. Needs the Account Holder, Admin or
    /// App Manager role.
    ///
    /// # Errors
    /// See [`Webhooks`]; `NotFound` for an unknown app.
    pub async fn fetch_server_notification_urls(
        &self,
        app_id: String,
    ) -> Result<AppServerNotificationUrls, StackError> {
        self.audit
            .run(
                "webhooks.fetch_server_notification_urls",
                self.inner.fetch_server_notification_urls(app_id),
            )
            .await
    }

    /// Changes an app's App Store Server Notifications URLs: only the fields
    /// of `update` that are not `Keep` are sent, a `Clear` as `null`; takes
    /// effect immediately and returns the URLs as App Store Connect now
    /// reports them. An empty `update` sends no change and returns the URLs
    /// as [`Self::fetch_server_notification_urls`] reads them.
    ///
    /// The call overwrites whatever is set: to only fill an empty field,
    /// read first and send a change for the `None` fields alone.
    ///
    /// # Errors
    /// See [`Webhooks`]; typically `InvalidAttribute` (409/422) on a URL that
    /// is not HTTPS or a version other than `"V1"`/`"V2"`. Error messages
    /// never echo the URLs `update` sets.
    pub async fn update_server_notification_urls(
        &self,
        app_id: String,
        update: AppServerNotificationUrlsUpdate,
    ) -> Result<AppServerNotificationUrls, StackError> {
        self.audit
            .run(
                "webhooks.update_server_notification_urls",
                self.inner.update_server_notification_urls(app_id, update),
            )
            .await
    }
}
