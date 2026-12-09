use std::sync::Arc;

use async_trait::async_trait;

use crate::audit::{AuditBinding, AuditTarget};
use crate::domain::{BetaFeedbackInfo, BetaScreenshotFeedbackInfo};
use crate::error::StackError;

/// Internal, non-exported contract for the Beta Feedback (TestFlight tester
/// feedback) capability. Kept off the FFI for the same reason as
/// [`crate::service::provider::ProviderImpl`]: UniFFI cannot export an async
/// *trait* cleanly, so the public surface is the concrete [`BetaFeedback`]
/// object below, which delegates here.
///
/// `Send + Sync` so a `Box<dyn BetaFeedbackImpl>` can live inside an
/// `Arc<BetaFeedback>` shared across the tokio runtime.
#[async_trait]
pub(crate) trait BetaFeedbackImpl: Send + Sync {
    /// Lists the newest screenshot feedback of `app_id`, at most `limit`.
    async fn fetch_screenshot_feedback(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaScreenshotFeedbackInfo>, StackError>;

    /// Lists the newest crash feedback of `app_id`, at most `limit`.
    async fn fetch_crash_feedback(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaFeedbackInfo>, StackError>;

    /// The crash log text of the crash feedback `submission_id`.
    async fn fetch_crash_log(&self, submission_id: String) -> Result<Option<String>, StackError>;

    /// Deletes the screenshot feedback `submission_id`.
    async fn delete_screenshot_feedback(&self, submission_id: String) -> Result<(), StackError>;

    /// Deletes the crash feedback `submission_id`.
    async fn delete_crash_feedback(&self, submission_id: String) -> Result<(), StackError>;
}

/// UniFFI-exported Beta Feedback capability handle: the crash and screenshot
/// feedback TestFlight testers sent for an app. A thin, binding-friendly
/// wrapper around a boxed [`BetaFeedbackImpl`]; async work runs on the tokio
/// runtime. Reached via [`crate::service::provider::Provider::beta_feedback`].
#[derive(uniffi::Object)]
pub struct BetaFeedback {
    inner: Box<dyn BetaFeedbackImpl>,
    /// The audit target the provider bound this handle to (see
    /// [`crate::audit`]).
    audit: AuditBinding,
}

impl BetaFeedback {
    /// Wraps a concrete capability impl into the exported handle.
    pub(crate) fn new(inner: Box<dyn BetaFeedbackImpl>) -> Arc<Self> {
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
impl BetaFeedback {
    /// Lists the screenshot feedback testers sent for `app_id`, newest first,
    /// at most `limit` (`0` returns an empty list without a request). Each
    /// carries its tester and build when App Store Connect includes them, and
    /// its screenshots as pre-signed, expiring URLs (see
    /// [`crate::domain::BetaFeedbackScreenshotInfo`]).
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx page,
    /// [`StackError::Decode`] on a body that is not a JSON:API document, or
    /// [`StackError::Network`] on transport failure.
    pub async fn fetch_screenshot_feedback(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaScreenshotFeedbackInfo>, StackError> {
        self.audit
            .run(
                "beta_feedback.fetch_screenshot_feedback",
                self.inner.fetch_screenshot_feedback(app_id, limit),
            )
            .await
    }

    /// Lists the crash feedback testers sent for `app_id`, newest first, at
    /// most `limit` (`0` returns an empty list without a request). Load a
    /// crash's log with [`Self::fetch_crash_log`].
    ///
    /// # Errors
    /// As [`Self::fetch_screenshot_feedback`].
    pub async fn fetch_crash_feedback(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaFeedbackInfo>, StackError> {
        self.audit
            .run(
                "beta_feedback.fetch_crash_feedback",
                self.inner.fetch_crash_feedback(app_id, limit),
            )
            .await
    }

    /// The crash log text of the crash feedback `submission_id`, or `None`
    /// when App Store Connect returns the log without any text.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response (a `404`
    /// when the submission has no crash log), [`StackError::Decode`] on
    /// malformed JSON, or [`StackError::Network`] on transport failure.
    pub async fn fetch_crash_log(
        &self,
        submission_id: String,
    ) -> Result<Option<String>, StackError> {
        self.audit
            .run(
                "beta_feedback.fetch_crash_log",
                self.inner.fetch_crash_log(submission_id),
            )
            .await
    }

    /// Deletes the screenshot feedback `submission_id`.
    ///
    /// # Errors
    /// [`StackError::PendingAgreements`] when App Store Connect reports pending
    /// agreements, [`StackError::Http`] on any other non-2xx response, or
    /// [`StackError::Network`] on transport failure.
    pub async fn delete_screenshot_feedback(
        &self,
        submission_id: String,
    ) -> Result<(), StackError> {
        self.audit
            .run(
                "beta_feedback.delete_screenshot_feedback",
                self.inner.delete_screenshot_feedback(submission_id),
            )
            .await
    }

    /// Deletes the crash feedback `submission_id`.
    ///
    /// # Errors
    /// As [`Self::delete_screenshot_feedback`].
    pub async fn delete_crash_feedback(&self, submission_id: String) -> Result<(), StackError> {
        self.audit
            .run(
                "beta_feedback.delete_crash_feedback",
                self.inner.delete_crash_feedback(submission_id),
            )
            .await
    }
}
