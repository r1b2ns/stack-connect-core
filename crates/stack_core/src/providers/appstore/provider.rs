use std::sync::Arc;

use async_trait::async_trait;

use super::auth::SessionAuth;
use super::client::AppStoreClient;
use super::stores::AppStoreStores;
use crate::auth::es256::{AppStoreAuthenticator, KeyScope};
use crate::domain::localization_updates::{
    AppInfoLocalizationPrivacyUpdate, AppStoreLocalizationUpdate,
};
use crate::domain::server_notifications::{
    AppServerNotificationUrls, AppServerNotificationUrlsUpdate,
};
use crate::domain::webhooks::{
    BuildUploadInfo, WebhookCreate, WebhookDeliveryInfo, WebhookInfo, WebhookUpdate,
};
use crate::domain::{
    AccessibilityDeclarationInfo, AnalyticsReportData, AnalyticsReportInstancesPage,
    AnalyticsReportRequest, AnalyticsReportRequestsPage, AnalyticsReportSegmentsPage,
    AnalyticsReportsPage, AppCategoryInfo, AppInfo, AppInfoDetails, AppInfoLocalizationInfo,
    AppReviewDetailInfo, AppStoreLocalizationInfo, AppStoreVersionInfo, BetaAppLocalizationInfo,
    BetaAppReviewDetailInfo, BetaBuildLocalizationInfo, BetaFeedbackInfo, BetaGroupInfo,
    BetaScreenshotFeedbackInfo, BetaTesterInfo, BuildDetailInfo, BuildInfo, BuildsPage,
    BundleIdCapabilityInfo, BundleIdInfo, CertificateInfo, CustomerReview, CustomerReviewsPage,
    DeviceInfo, PhasedReleaseInfo, ProvisioningProfileInfo, ReviewResponse, ReviewSubmission,
    ScreenshotInfo, ScreenshotSetInfo, TeamMemberInfo, UserInfo,
};
use crate::error::StackError;
use crate::ports::DebugLogger;
use crate::service::capabilities::accessibility_declarations::{
    AccessibilityDeclarations, AccessibilityDeclarationsImpl,
};
use crate::service::capabilities::analytics::{Analytics, AnalyticsImpl};
use crate::service::capabilities::app_icons::{AppIcons, AppIconsImpl};
use crate::service::capabilities::app_metadata::{AppMetadata, AppMetadataImpl};
use crate::service::capabilities::app_store_versions::{AppStoreVersions, AppStoreVersionsImpl};
use crate::service::capabilities::beta_app_localizations::{
    BetaAppLocalizations, BetaAppLocalizationsImpl,
};
use crate::service::capabilities::beta_app_review_detail::{
    BetaAppReviewDetail, BetaAppReviewDetailImpl,
};
use crate::service::capabilities::beta_build_localizations::{
    BetaBuildLocalizations, BetaBuildLocalizationsImpl,
};
use crate::service::capabilities::beta_feedback::{BetaFeedback, BetaFeedbackImpl};
use crate::service::capabilities::beta_groups::{BetaGroups, BetaGroupsImpl};
use crate::service::capabilities::builds::{Builds, BuildsImpl};
use crate::service::capabilities::bundle_ids::{BundleIds, BundleIdsImpl};
use crate::service::capabilities::certificates::{Certificates, CertificatesImpl};
use crate::service::capabilities::devices::{Devices, DevicesImpl};
use crate::service::capabilities::profiles::{Profiles, ProfilesImpl};
use crate::service::capabilities::reviews::{Reviews, ReviewsImpl};
use crate::service::capabilities::stores::StoresImpl;
use crate::service::capabilities::users::{Users, UsersImpl};
use crate::service::capabilities::webhooks::{Webhooks, WebhooksImpl};
use crate::service::kind::ServiceKind;
use crate::service::provider::{Capability, ProviderImpl};

/// App Store Connect implementation of the internal [`ProviderImpl`] contract.
///
/// The [`AppStoreClient`] is held behind an `Arc` so capability sub-objects (the
/// [`Reviews`] handle) share the same client — and therefore the same
/// authenticator and token cache — as `validate`/`fetch_apps`.
pub(crate) struct AppStoreProvider {
    client: Arc<AppStoreClient>,
}

impl AppStoreProvider {
    /// Builds the provider from an API key: its [`KeyScope`] (team key with an
    /// issuer ID, or individual key), Key ID and `.p8`. When `debug_logger` is
    /// `Some`, the underlying [`AppStoreClient`] logs every HTTP
    /// request/response through it (see [`crate::ports::DebugLogger`]).
    pub(crate) fn new(
        scope: KeyScope,
        key_id: String,
        private_key_p8: Vec<u8>,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> Self {
        let auth = AppStoreAuthenticator::new(scope, key_id, private_key_p8);
        Self {
            client: Arc::new(AppStoreClient::new(auth).with_debug_logger(debug_logger)),
        }
    }

    /// Builds the provider for an account signed in with an Apple ID: every
    /// request is authorized with `session` (see [`super::auth`]). When
    /// `debug_logger` is `Some`, requests are traced with the session's
    /// secrets redacted.
    pub(crate) fn with_session(
        session: SessionAuth,
        debug_logger: Option<Arc<dyn DebugLogger>>,
    ) -> Self {
        Self {
            client: Arc::new(AppStoreClient::with_session(session).with_debug_logger(debug_logger)),
        }
    }
}

/// The capabilities a web session cannot use (see [`super::auth`]): the
/// session's `capabilities()` leaves them out so the host hides them, and
/// their calls fail with [`StackError::Unsupported`] without a request.
///
/// Provisioning (devices, bundle ids, certificates, profiles) is reachable
/// with a session through the Developer Portal; only renaming and deleting a
/// bundle id are not (those two calls fail with [`StackError::Unsupported`]
/// while [`Capability::BundleIds`] stays listed).
const API_KEY_ONLY_CAPABILITIES: [Capability; 2] = [Capability::Analytics, Capability::Webhooks];

#[async_trait]
impl ProviderImpl for AppStoreProvider {
    fn kind(&self) -> ServiceKind {
        ServiceKind::AppStoreConnect
    }

    fn capabilities(&self) -> Vec<Capability> {
        let mut all = vec![
            Capability::Apps,
            Capability::Reviews,
            Capability::AppStoreVersions,
            Capability::Builds,
            Capability::BetaGroups,
            Capability::BetaBuildLocalizations,
            Capability::BetaAppLocalizations,
            Capability::BetaAppReviewDetail,
            Capability::AppMetadata,
            Capability::AccessibilityDeclarations,
            Capability::Users,
            Capability::Devices,
            Capability::BundleIds,
            Capability::Certificates,
            Capability::Profiles,
            Capability::Analytics,
            Capability::AppIcons,
            Capability::BetaFeedback,
            Capability::Webhooks,
        ];
        if self.client.is_web_session() {
            all.retain(|c| !API_KEY_ONLY_CAPABILITIES.contains(c));
        }
        all
    }

    async fn validate(&self) -> Result<(), StackError> {
        self.client.validate().await
    }

    async fn fetch_apps(&self) -> Result<Vec<AppInfo>, StackError> {
        self.client.fetch_apps().await
    }

    fn reviews(&self) -> Option<Arc<Reviews>> {
        Some(Reviews::new(Box::new(AppStoreReviews {
            client: Arc::clone(&self.client),
        })))
    }

    fn app_store_versions(&self) -> Option<Arc<AppStoreVersions>> {
        Some(AppStoreVersions::new(Box::new(AppStoreAppStoreVersions {
            client: Arc::clone(&self.client),
        })))
    }

    fn builds(&self) -> Option<Arc<Builds>> {
        Some(Builds::new(Box::new(AppStoreBuilds {
            client: Arc::clone(&self.client),
        })))
    }

    fn beta_groups(&self) -> Option<Arc<BetaGroups>> {
        Some(BetaGroups::new(Box::new(AppStoreBetaGroups {
            client: Arc::clone(&self.client),
        })))
    }

    fn beta_build_localizations(&self) -> Option<Arc<BetaBuildLocalizations>> {
        Some(BetaBuildLocalizations::new(Box::new(
            AppStoreBetaBuildLocalizations {
                client: Arc::clone(&self.client),
            },
        )))
    }

    fn beta_app_localizations(&self) -> Option<Arc<BetaAppLocalizations>> {
        Some(BetaAppLocalizations::new(Box::new(
            AppStoreBetaAppLocalizations {
                client: Arc::clone(&self.client),
            },
        )))
    }

    fn beta_app_review_detail(&self) -> Option<Arc<BetaAppReviewDetail>> {
        Some(BetaAppReviewDetail::new(Box::new(
            AppStoreBetaAppReviewDetail {
                client: Arc::clone(&self.client),
            },
        )))
    }

    fn app_metadata(&self) -> Option<Arc<AppMetadata>> {
        Some(AppMetadata::new(Box::new(AppStoreAppMetadata {
            client: Arc::clone(&self.client),
        })))
    }

    fn accessibility_declarations(&self) -> Option<Arc<AccessibilityDeclarations>> {
        Some(AccessibilityDeclarations::new(Box::new(
            AppStoreAccessibilityDeclarations {
                client: Arc::clone(&self.client),
            },
        )))
    }

    fn users(&self) -> Option<Arc<Users>> {
        Some(Users::new(Box::new(AppStoreUsers {
            client: Arc::clone(&self.client),
        })))
    }

    fn stores(&self) -> Option<Box<dyn StoresImpl>> {
        Some(Box::new(AppStoreStores::new(Arc::clone(&self.client))))
    }

    fn devices(&self) -> Option<Arc<Devices>> {
        Some(Devices::new(Box::new(AppStoreDevices {
            client: Arc::clone(&self.client),
        })))
    }

    fn bundle_ids(&self) -> Option<Arc<BundleIds>> {
        Some(BundleIds::new(Box::new(AppStoreBundleIds {
            client: Arc::clone(&self.client),
        })))
    }

    fn certificates(&self) -> Option<Arc<Certificates>> {
        Some(Certificates::new(Box::new(AppStoreCertificates {
            client: Arc::clone(&self.client),
        })))
    }

    fn profiles(&self) -> Option<Arc<Profiles>> {
        Some(Profiles::new(Box::new(AppStoreProfiles {
            client: Arc::clone(&self.client),
        })))
    }

    fn analytics(&self) -> Option<Arc<Analytics>> {
        Some(Analytics::new(Box::new(AppStoreAnalytics {
            client: Arc::clone(&self.client),
        })))
    }

    fn app_icons(&self) -> Option<Arc<AppIcons>> {
        Some(AppIcons::new(Box::new(AppStoreAppIcons {
            client: Arc::clone(&self.client),
        })))
    }

    fn beta_feedback(&self) -> Option<Arc<BetaFeedback>> {
        Some(BetaFeedback::new(Box::new(AppStoreBetaFeedback {
            client: Arc::clone(&self.client),
        })))
    }

    fn webhooks(&self) -> Option<Arc<Webhooks>> {
        Some(Webhooks::new(Box::new(AppStoreWebhooks {
            client: Arc::clone(&self.client),
        })))
    }
}

/// App Store Connect implementation of the [`WebhooksImpl`] capability
/// contract. Holds the shared [`AppStoreClient`]; with an Apple ID web
/// session every call fails with [`StackError::Unsupported`].
struct AppStoreWebhooks {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl WebhooksImpl for AppStoreWebhooks {
    async fn fetch_webhooks(&self, app_id: String) -> Result<Vec<WebhookInfo>, StackError> {
        self.client.fetch_webhooks(&app_id).await
    }

    async fn fetch_webhook(&self, webhook_id: String) -> Result<WebhookInfo, StackError> {
        self.client.fetch_webhook(&webhook_id).await
    }

    async fn create_webhook(&self, create: WebhookCreate) -> Result<WebhookInfo, StackError> {
        self.client.create_webhook(&create).await
    }

    async fn update_webhook(
        &self,
        webhook_id: String,
        update: WebhookUpdate,
    ) -> Result<WebhookInfo, StackError> {
        self.client.update_webhook(&webhook_id, &update).await
    }

    async fn delete_webhook(&self, webhook_id: String) -> Result<(), StackError> {
        self.client.delete_webhook(&webhook_id).await
    }

    async fn ping_webhook(&self, webhook_id: String) -> Result<String, StackError> {
        self.client.ping_webhook(&webhook_id).await
    }

    async fn fetch_webhook_deliveries(
        &self,
        webhook_id: String,
        created_since: String,
        limit: u32,
    ) -> Result<Vec<WebhookDeliveryInfo>, StackError> {
        self.client
            .fetch_webhook_deliveries(&webhook_id, &created_since, limit)
            .await
    }

    async fn redeliver_webhook_delivery(
        &self,
        delivery_id: String,
    ) -> Result<WebhookDeliveryInfo, StackError> {
        self.client.redeliver_webhook_delivery(&delivery_id).await
    }

    async fn fetch_build_upload(
        &self,
        build_upload_id: String,
    ) -> Result<BuildUploadInfo, StackError> {
        self.client.fetch_build_upload(&build_upload_id).await
    }

    async fn fetch_server_notification_urls(
        &self,
        app_id: String,
    ) -> Result<AppServerNotificationUrls, StackError> {
        self.client.fetch_server_notification_urls(&app_id).await
    }

    async fn update_server_notification_urls(
        &self,
        app_id: String,
        update: AppServerNotificationUrlsUpdate,
    ) -> Result<AppServerNotificationUrls, StackError> {
        self.client
            .update_server_notification_urls(&app_id, &update)
            .await
    }
}

/// App Store Connect implementation of the [`BetaFeedbackImpl`] capability
/// contract. Holds the shared [`AppStoreClient`], so an Apple ID account reads
/// the same feedback through iris with its web session.
struct AppStoreBetaFeedback {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BetaFeedbackImpl for AppStoreBetaFeedback {
    async fn fetch_screenshot_feedback(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaScreenshotFeedbackInfo>, StackError> {
        self.client.fetch_screenshot_feedback(&app_id, limit).await
    }

    async fn fetch_crash_feedback(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaFeedbackInfo>, StackError> {
        self.client.fetch_crash_feedback(&app_id, limit).await
    }

    async fn fetch_crash_log(&self, submission_id: String) -> Result<Option<String>, StackError> {
        self.client.fetch_crash_log(&submission_id).await
    }

    async fn delete_screenshot_feedback(&self, submission_id: String) -> Result<(), StackError> {
        self.client.delete_screenshot_feedback(&submission_id).await
    }

    async fn delete_crash_feedback(&self, submission_id: String) -> Result<(), StackError> {
        self.client.delete_crash_feedback(&submission_id).await
    }
}

/// App Store Connect implementation of the [`ReviewsImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreReviews {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl ReviewsImpl for AppStoreReviews {
    async fn fetch_customer_reviews(
        &self,
        app_id: String,
    ) -> Result<Vec<CustomerReview>, StackError> {
        self.client.fetch_customer_reviews(&app_id).await
    }

    async fn fetch_customer_reviews_page(
        &self,
        app_id: String,
        sort: String,
        filter_rating: Vec<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<CustomerReviewsPage, StackError> {
        self.client
            .fetch_customer_reviews_page(
                &app_id,
                &sort,
                &filter_rating,
                limit,
                page_token.as_deref(),
            )
            .await
    }

    async fn fetch_review_submissions(
        &self,
        app_id: String,
    ) -> Result<Vec<ReviewSubmission>, StackError> {
        self.client.fetch_review_submissions(&app_id).await
    }

    async fn reply_to_review(
        &self,
        review_id: String,
        body: String,
    ) -> Result<ReviewResponse, StackError> {
        self.client.reply_to_review(&review_id, &body).await
    }

    async fn delete_review_response(&self, response_id: String) -> Result<(), StackError> {
        self.client.delete_review_response(&response_id).await
    }

    async fn submit_review_submission(&self, submission_id: String) -> Result<(), StackError> {
        self.client.submit_review_submission(&submission_id).await
    }

    async fn discard_review_submission(&self, submission_id: String) -> Result<(), StackError> {
        self.client.discard_review_submission(&submission_id).await
    }
}

/// App Store Connect implementation of the [`AppStoreVersionsImpl`] capability
/// contract. Holds a shared [`AppStoreClient`] so it reuses the provider's token
/// cache.
struct AppStoreAppStoreVersions {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl AppStoreVersionsImpl for AppStoreAppStoreVersions {
    async fn fetch_versions(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<AppStoreVersionInfo>, StackError> {
        self.client.fetch_versions(&app_id, limit).await
    }

    async fn create_version(
        &self,
        app_id: String,
        platform: String,
        version_string: String,
    ) -> Result<AppStoreVersionInfo, StackError> {
        self.client
            .create_version(&app_id, &platform, &version_string)
            .await
    }

    async fn update_version(
        &self,
        id: String,
        version_string: Option<String>,
        copyright: Option<String>,
        release_type: Option<String>,
        earliest_release_date: Option<String>,
    ) -> Result<(), StackError> {
        self.client
            .update_version(
                &id,
                version_string.as_deref(),
                copyright.as_deref(),
                release_type.as_deref(),
                earliest_release_date.as_deref(),
            )
            .await
    }

    async fn delete_version(&self, id: String) -> Result<(), StackError> {
        self.client.delete_version(&id).await
    }

    async fn submit_for_review(
        &self,
        app_id: String,
        version_id: String,
        platform: Option<String>,
    ) -> Result<(), StackError> {
        self.client
            .submit_for_review(&app_id, &version_id, platform.as_deref())
            .await
    }

    async fn cancel_review(&self, app_id: String) -> Result<(), StackError> {
        self.client.cancel_review(&app_id).await
    }

    async fn release_version(&self, version_id: String) -> Result<(), StackError> {
        self.client.release_version(&version_id).await
    }

    async fn cancel_submission(&self, app_id: String) -> Result<(), StackError> {
        self.client.cancel_submission(&app_id).await
    }

    async fn reject_version(&self, version_id: String) -> Result<(), StackError> {
        self.client.reject_version(&version_id).await
    }

    async fn fetch_phased_release(
        &self,
        version_id: String,
    ) -> Result<Option<PhasedReleaseInfo>, StackError> {
        self.client.fetch_phased_release(&version_id).await
    }

    async fn create_phased_release(
        &self,
        version_id: String,
        state: String,
    ) -> Result<PhasedReleaseInfo, StackError> {
        self.client.create_phased_release(&version_id, &state).await
    }

    async fn delete_phased_release(&self, id: String) -> Result<(), StackError> {
        self.client.delete_phased_release(&id).await
    }

    async fn update_phased_release_state(
        &self,
        id: String,
        state: String,
    ) -> Result<PhasedReleaseInfo, StackError> {
        self.client.update_phased_release_state(&id, &state).await
    }

    async fn fetch_localizations(
        &self,
        version_id: String,
    ) -> Result<Vec<AppStoreLocalizationInfo>, StackError> {
        self.client.fetch_localizations(&version_id).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_localization(
        &self,
        id: String,
        description: Option<String>,
        keywords: Option<String>,
        promotional_text: Option<String>,
        support_url: Option<String>,
        marketing_url: Option<String>,
        whats_new: Option<String>,
    ) -> Result<(), StackError> {
        self.client
            .update_localization(
                &id,
                description.as_deref(),
                keywords.as_deref(),
                promotional_text.as_deref(),
                support_url.as_deref(),
                marketing_url.as_deref(),
                whats_new.as_deref(),
            )
            .await
    }

    async fn fetch_screenshot_sets(
        &self,
        localization_id: String,
    ) -> Result<Vec<ScreenshotSetInfo>, StackError> {
        self.client.fetch_screenshot_sets(&localization_id).await
    }

    async fn create_screenshot_set(
        &self,
        localization_id: String,
        display_type: String,
    ) -> Result<ScreenshotSetInfo, StackError> {
        self.client
            .create_screenshot_set(&localization_id, &display_type)
            .await
    }

    async fn upload_screenshot(
        &self,
        screenshot_set_id: String,
        file_name: String,
        file_data: Vec<u8>,
    ) -> Result<ScreenshotInfo, StackError> {
        self.client
            .upload_screenshot(&screenshot_set_id, &file_name, &file_data)
            .await
    }

    async fn delete_screenshot(&self, screenshot_id: String) -> Result<(), StackError> {
        self.client.delete_screenshot(&screenshot_id).await
    }

    async fn delete_screenshot_set(&self, screenshot_set_id: String) -> Result<(), StackError> {
        self.client.delete_screenshot_set(&screenshot_set_id).await
    }

    async fn fetch_app_review_detail(
        &self,
        version_id: String,
    ) -> Result<Option<AppReviewDetailInfo>, StackError> {
        self.client.fetch_app_review_detail(&version_id).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_app_review_detail(
        &self,
        detail_id: String,
        contact_first_name: Option<String>,
        contact_last_name: Option<String>,
        contact_email: Option<String>,
        contact_phone: Option<String>,
        notes: Option<String>,
        demo_account_name: Option<String>,
        demo_account_password: Option<String>,
        is_demo_account_required: Option<bool>,
    ) -> Result<AppReviewDetailInfo, StackError> {
        self.client
            .update_app_review_detail(
                &detail_id,
                contact_first_name.as_deref(),
                contact_last_name.as_deref(),
                contact_email.as_deref(),
                contact_phone.as_deref(),
                notes.as_deref(),
                demo_account_name.as_deref(),
                demo_account_password.as_deref(),
                is_demo_account_required,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_app_review_detail(
        &self,
        version_id: String,
        contact_first_name: Option<String>,
        contact_last_name: Option<String>,
        contact_email: Option<String>,
        contact_phone: Option<String>,
        notes: Option<String>,
        demo_account_name: Option<String>,
        demo_account_password: Option<String>,
        is_demo_account_required: Option<bool>,
    ) -> Result<AppReviewDetailInfo, StackError> {
        self.client
            .create_app_review_detail(
                &version_id,
                contact_first_name.as_deref(),
                contact_last_name.as_deref(),
                contact_email.as_deref(),
                contact_phone.as_deref(),
                notes.as_deref(),
                demo_account_name.as_deref(),
                demo_account_password.as_deref(),
                is_demo_account_required,
            )
            .await
    }

    async fn change_localization(
        &self,
        id: String,
        update: AppStoreLocalizationUpdate,
    ) -> Result<(), StackError> {
        self.client.change_localization(&id, &update).await
    }
}

/// App Store Connect implementation of the [`BuildsImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreBuilds {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BuildsImpl for AppStoreBuilds {
    async fn fetch_builds(&self, app_id: String, limit: u32) -> Result<Vec<BuildInfo>, StackError> {
        self.client.fetch_builds(&app_id, limit).await
    }

    async fn fetch_builds_page(
        &self,
        app_id: String,
        platform: Option<String>,
        processing_states: Vec<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<BuildsPage, StackError> {
        self.client
            .fetch_builds_page(
                &app_id,
                platform.as_deref(),
                &processing_states,
                limit,
                page_token.as_deref(),
            )
            .await
    }

    async fn fetch_builds_for_group(
        &self,
        group_id: String,
        limit: u32,
    ) -> Result<Vec<BuildInfo>, StackError> {
        self.client.fetch_builds_for_group(&group_id, limit).await
    }

    async fn fetch_build_detail(&self, build_id: String) -> Result<BuildDetailInfo, StackError> {
        self.client.fetch_build_detail(&build_id).await
    }

    async fn fetch_current_build(
        &self,
        version_id: String,
    ) -> Result<Option<BuildInfo>, StackError> {
        self.client.fetch_current_build(&version_id).await
    }

    async fn expire_build(&self, build_id: String) -> Result<(), StackError> {
        self.client.expire_build(&build_id).await
    }

    async fn attach_build(&self, version_id: String, build_id: String) -> Result<(), StackError> {
        self.client.attach_build(&version_id, &build_id).await
    }

    async fn submit_build_for_beta_review(&self, build_id: String) -> Result<(), StackError> {
        self.client.submit_build_for_beta_review(&build_id).await
    }

    async fn add_build_to_groups(
        &self,
        build_id: String,
        group_ids: Vec<String>,
    ) -> Result<(), StackError> {
        self.client.add_build_to_groups(&build_id, &group_ids).await
    }

    async fn remove_build_from_group(
        &self,
        build_id: String,
        group_id: String,
    ) -> Result<(), StackError> {
        self.client
            .remove_build_from_group(&build_id, &group_id)
            .await
    }
}

/// App Store Connect implementation of the [`BetaGroupsImpl`] capability
/// contract. Holds a shared [`AppStoreClient`] so it reuses the provider's token
/// cache.
struct AppStoreBetaGroups {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BetaGroupsImpl for AppStoreBetaGroups {
    async fn fetch_beta_groups(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaGroupInfo>, StackError> {
        self.client.fetch_beta_groups(&app_id, limit).await
    }

    async fn fetch_beta_testers(
        &self,
        group_id: String,
        limit: u32,
    ) -> Result<Vec<BetaTesterInfo>, StackError> {
        self.client.fetch_beta_testers(&group_id, limit).await
    }

    async fn create_beta_group(
        &self,
        app_id: String,
        name: String,
        is_internal: bool,
        public_link_enabled: bool,
        has_access_to_all_builds: bool,
    ) -> Result<BetaGroupInfo, StackError> {
        self.client
            .create_beta_group(
                &app_id,
                &name,
                is_internal,
                public_link_enabled,
                has_access_to_all_builds,
            )
            .await
    }

    async fn update_beta_group(
        &self,
        group_id: String,
        name: Option<String>,
        public_link_enabled: Option<bool>,
        public_link_limit: Option<i32>,
        feedback_enabled: Option<bool>,
    ) -> Result<BetaGroupInfo, StackError> {
        self.client
            .update_beta_group(
                &group_id,
                name.as_deref(),
                public_link_enabled,
                public_link_limit,
                feedback_enabled,
            )
            .await
    }

    async fn delete_beta_group(&self, group_id: String) -> Result<(), StackError> {
        self.client.delete_beta_group(&group_id).await
    }

    async fn add_beta_tester(
        &self,
        group_id: String,
        email: String,
        first_name: Option<String>,
        last_name: Option<String>,
    ) -> Result<BetaTesterInfo, StackError> {
        self.client
            .add_beta_tester(
                &group_id,
                &email,
                first_name.as_deref(),
                last_name.as_deref(),
            )
            .await
    }

    async fn remove_beta_tester(
        &self,
        group_id: String,
        tester_id: String,
    ) -> Result<(), StackError> {
        self.client.remove_beta_tester(&group_id, &tester_id).await
    }

    async fn fetch_tester_count(&self, group_id: String) -> Result<u32, StackError> {
        self.client.fetch_tester_count(&group_id).await
    }

    async fn resend_invite(&self, tester_id: String, app_id: String) -> Result<(), StackError> {
        self.client.resend_invite(&tester_id, &app_id).await
    }
}

/// App Store Connect implementation of the [`BetaBuildLocalizationsImpl`]
/// capability contract. Holds a shared [`AppStoreClient`] so it reuses the
/// provider's token cache.
struct AppStoreBetaBuildLocalizations {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BetaBuildLocalizationsImpl for AppStoreBetaBuildLocalizations {
    async fn fetch_beta_build_localizations(
        &self,
        build_id: String,
        limit: u32,
    ) -> Result<Vec<BetaBuildLocalizationInfo>, StackError> {
        self.client
            .fetch_beta_build_localizations(&build_id, limit)
            .await
    }

    async fn create_beta_build_localization(
        &self,
        build_id: String,
        locale: String,
        whats_new: String,
    ) -> Result<BetaBuildLocalizationInfo, StackError> {
        self.client
            .create_beta_build_localization(&build_id, &locale, &whats_new)
            .await
    }

    async fn update_beta_build_localization(
        &self,
        id: String,
        whats_new: String,
    ) -> Result<BetaBuildLocalizationInfo, StackError> {
        self.client
            .update_beta_build_localization(&id, &whats_new)
            .await
    }
}

/// App Store Connect implementation of the [`BetaAppLocalizationsImpl`]
/// capability contract. Holds a shared [`AppStoreClient`] so it reuses the
/// provider's token cache.
struct AppStoreBetaAppLocalizations {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BetaAppLocalizationsImpl for AppStoreBetaAppLocalizations {
    async fn fetch_beta_app_localizations(
        &self,
        app_id: String,
        limit: u32,
    ) -> Result<Vec<BetaAppLocalizationInfo>, StackError> {
        self.client
            .fetch_beta_app_localizations(&app_id, limit)
            .await
    }

    async fn create_beta_app_localization(
        &self,
        app_id: String,
        locale: String,
        feedback_email: Option<String>,
        description: Option<String>,
    ) -> Result<BetaAppLocalizationInfo, StackError> {
        self.client
            .create_beta_app_localization(
                &app_id,
                &locale,
                feedback_email.as_deref(),
                description.as_deref(),
            )
            .await
    }

    async fn update_beta_app_localization(
        &self,
        id: String,
        feedback_email: Option<String>,
        description: Option<String>,
    ) -> Result<BetaAppLocalizationInfo, StackError> {
        self.client
            .update_beta_app_localization(&id, feedback_email.as_deref(), description.as_deref())
            .await
    }
}

/// App Store Connect implementation of the [`BetaAppReviewDetailImpl`]
/// capability contract. Holds a shared [`AppStoreClient`] so it reuses the
/// provider's token cache.
struct AppStoreBetaAppReviewDetail {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BetaAppReviewDetailImpl for AppStoreBetaAppReviewDetail {
    async fn fetch_beta_app_review_detail(
        &self,
        app_id: String,
    ) -> Result<BetaAppReviewDetailInfo, StackError> {
        self.client.fetch_beta_app_review_detail(&app_id).await
    }

    async fn update_beta_app_review_detail(
        &self,
        detail_id: String,
        contact_first_name: Option<String>,
        contact_last_name: Option<String>,
        contact_email: Option<String>,
        contact_phone: Option<String>,
        demo_account_name: Option<String>,
        demo_account_password: Option<String>,
        is_demo_account_required: Option<bool>,
        notes: Option<String>,
    ) -> Result<BetaAppReviewDetailInfo, StackError> {
        self.client
            .update_beta_app_review_detail(
                &detail_id,
                contact_first_name.as_deref(),
                contact_last_name.as_deref(),
                contact_email.as_deref(),
                contact_phone.as_deref(),
                demo_account_name.as_deref(),
                demo_account_password.as_deref(),
                is_demo_account_required,
                notes.as_deref(),
            )
            .await
    }
}

/// App Store Connect implementation of the [`AppIconsImpl`] capability
/// contract: the same latest-build `iconAssetToken` lookup as
/// [`AppMetadataImpl::fetch_icon_url`], which stays in place for existing
/// callers. Holds a shared [`AppStoreClient`] so it reuses the provider's token
/// cache.
struct AppStoreAppIcons {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl AppIconsImpl for AppStoreAppIcons {
    async fn fetch_icon_url(&self, app_id: String) -> Result<Option<String>, StackError> {
        self.client.fetch_icon_url(&app_id).await
    }
}

/// App Store Connect implementation of the [`AppMetadataImpl`] capability
/// contract. Holds a shared [`AppStoreClient`] so it reuses the provider's token
/// cache.
struct AppStoreAppMetadata {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl AppMetadataImpl for AppStoreAppMetadata {
    async fn fetch_app_info_localizations(
        &self,
        app_info_id: String,
    ) -> Result<Vec<AppInfoLocalizationInfo>, StackError> {
        self.client.fetch_app_info_localizations(&app_info_id).await
    }

    async fn update_app_info_localization(
        &self,
        id: String,
        name: String,
        subtitle: Option<String>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        self.client
            .update_app_info_localization(&id, &name, subtitle.as_deref())
            .await
    }

    async fn update_app_info_localization_privacy(
        &self,
        id: String,
        privacy_policy_url: Option<String>,
        privacy_choices_url: Option<String>,
        privacy_policy_text: Option<String>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        self.client
            .update_app_info_localization_privacy(
                &id,
                privacy_policy_url.as_deref(),
                privacy_choices_url.as_deref(),
                privacy_policy_text.as_deref(),
            )
            .await
    }

    async fn change_app_info_localization_privacy(
        &self,
        id: String,
        update: AppInfoLocalizationPrivacyUpdate,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        self.client
            .change_app_info_localization_privacy(&id, &update)
            .await
    }

    async fn create_app_info_localization(
        &self,
        app_info_id: String,
        locale: String,
        name: String,
        subtitle: Option<String>,
    ) -> Result<AppInfoLocalizationInfo, StackError> {
        self.client
            .create_app_info_localization(&app_info_id, &locale, &name, subtitle.as_deref())
            .await
    }

    async fn delete_app_info_localization(&self, id: String) -> Result<(), StackError> {
        self.client.delete_app_info_localization(&id).await
    }

    async fn fetch_app_info(&self, app_id: String) -> Result<AppInfoDetails, StackError> {
        self.client.fetch_app_info(&app_id).await
    }

    async fn fetch_app_categories(&self) -> Result<Vec<AppCategoryInfo>, StackError> {
        self.client.fetch_app_categories().await
    }

    async fn update_app_info_category(
        &self,
        app_info_id: String,
        primary_category_id: Option<String>,
        subcategory_one_id: Option<String>,
        secondary_category_id: Option<String>,
        secondary_subcategory_one_id: Option<String>,
    ) -> Result<(), StackError> {
        self.client
            .update_app_info_category(
                &app_info_id,
                primary_category_id.as_deref(),
                subcategory_one_id.as_deref(),
                secondary_category_id.as_deref(),
                secondary_subcategory_one_id.as_deref(),
            )
            .await
    }

    async fn update_app(
        &self,
        id: String,
        content_rights_declaration: Option<String>,
        primary_locale: Option<String>,
    ) -> Result<(), StackError> {
        self.client
            .update_app(
                &id,
                content_rights_declaration.as_deref(),
                primary_locale.as_deref(),
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_age_rating(
        &self,
        id: String,
        alcohol_tobacco: String,
        contests: String,
        gambling_simulated: String,
        guns_or_other_weapons: String,
        medical_information: String,
        profanity: String,
        sexual_content_graphic: String,
        sexual_content_or_nudity: String,
        horror_or_fear: String,
        mature_or_suggestive: String,
        violence_cartoon: String,
        violence_realistic: String,
        violence_graphic: String,
        is_advertising: bool,
        is_gambling: bool,
        is_unrestricted_web_access: bool,
        is_user_generated_content: bool,
        age_rating_override: String,
    ) -> Result<(), StackError> {
        self.client
            .update_age_rating(
                &id,
                &alcohol_tobacco,
                &contests,
                &gambling_simulated,
                &guns_or_other_weapons,
                &medical_information,
                &profanity,
                &sexual_content_graphic,
                &sexual_content_or_nudity,
                &horror_or_fear,
                &mature_or_suggestive,
                &violence_cartoon,
                &violence_realistic,
                &violence_graphic,
                is_advertising,
                is_gambling,
                is_unrestricted_web_access,
                is_user_generated_content,
                &age_rating_override,
            )
            .await
    }

    async fn fetch_icon_url(&self, app_id: String) -> Result<Option<String>, StackError> {
        self.client.fetch_icon_url(&app_id).await
    }
}

/// App Store Connect implementation of the [`AccessibilityDeclarationsImpl`]
/// capability contract. Holds a shared [`AppStoreClient`] so it reuses the
/// provider's token cache.
struct AppStoreAccessibilityDeclarations {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl AccessibilityDeclarationsImpl for AppStoreAccessibilityDeclarations {
    async fn fetch_accessibility_declarations(
        &self,
        app_id: String,
        limit: i64,
    ) -> Result<Vec<AccessibilityDeclarationInfo>, StackError> {
        self.client
            .fetch_accessibility_declarations(&app_id, limit)
            .await
    }

    async fn create_accessibility_declaration(
        &self,
        app_id: String,
        device_family: String,
    ) -> Result<AccessibilityDeclarationInfo, StackError> {
        self.client
            .create_accessibility_declaration(&app_id, &device_family)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn update_accessibility_declaration(
        &self,
        id: String,
        publish: bool,
        supports_audio_descriptions: bool,
        supports_captions: bool,
        supports_dark_interface: bool,
        supports_differentiate_without_color: bool,
        supports_larger_text: bool,
        supports_reduced_motion: bool,
        supports_sufficient_contrast: bool,
        supports_voice_control: bool,
        supports_voiceover: bool,
    ) -> Result<AccessibilityDeclarationInfo, StackError> {
        self.client
            .update_accessibility_declaration(
                &id,
                publish,
                supports_audio_descriptions,
                supports_captions,
                supports_dark_interface,
                supports_differentiate_without_color,
                supports_larger_text,
                supports_reduced_motion,
                supports_sufficient_contrast,
                supports_voice_control,
                supports_voiceover,
            )
            .await
    }

    async fn delete_accessibility_declaration(&self, id: String) -> Result<(), StackError> {
        self.client.delete_accessibility_declaration(&id).await
    }
}

/// App Store Connect implementation of the [`UsersImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreUsers {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl UsersImpl for AppStoreUsers {
    async fn fetch_team_members(&self) -> Result<Vec<TeamMemberInfo>, StackError> {
        self.client.fetch_team_members().await
    }

    async fn fetch_users(&self) -> Result<Vec<UserInfo>, StackError> {
        self.client.fetch_users().await
    }

    async fn invite_user(
        &self,
        email: String,
        first_name: String,
        last_name: String,
        roles: Vec<String>,
        all_apps_visible: bool,
        provisioning_allowed: bool,
    ) -> Result<(), StackError> {
        self.client
            .invite_user(
                &email,
                &first_name,
                &last_name,
                &roles,
                all_apps_visible,
                provisioning_allowed,
            )
            .await
    }

    async fn delete_user(&self, id: String, is_pending: bool) -> Result<(), StackError> {
        self.client.delete_user(&id, is_pending).await
    }

    async fn update_user(
        &self,
        id: String,
        roles: Vec<String>,
        all_apps_visible: bool,
        provisioning_allowed: bool,
    ) -> Result<(), StackError> {
        self.client
            .update_user(&id, &roles, all_apps_visible, provisioning_allowed)
            .await
    }

    async fn fetch_user_visible_apps(&self, id: String) -> Result<Vec<String>, StackError> {
        self.client.fetch_user_visible_apps(&id).await
    }

    async fn update_user_visible_apps(
        &self,
        id: String,
        app_ids: Vec<String>,
    ) -> Result<(), StackError> {
        self.client.update_user_visible_apps(&id, &app_ids).await
    }
}

/// App Store Connect implementation of the [`DevicesImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreDevices {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl DevicesImpl for AppStoreDevices {
    async fn fetch_devices(&self) -> Result<Vec<DeviceInfo>, StackError> {
        self.client.fetch_devices().await
    }

    async fn create_device(
        &self,
        name: String,
        platform: String,
        udid: String,
    ) -> Result<DeviceInfo, StackError> {
        self.client.create_device(&name, &platform, &udid).await
    }

    async fn update_device(
        &self,
        id: String,
        name: Option<String>,
        status: Option<String>,
    ) -> Result<(), StackError> {
        self.client
            .update_device(&id, name.as_deref(), status.as_deref())
            .await
    }
}

/// App Store Connect implementation of the [`BundleIdsImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreBundleIds {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl BundleIdsImpl for AppStoreBundleIds {
    async fn fetch_bundle_ids(&self) -> Result<Vec<BundleIdInfo>, StackError> {
        self.client.fetch_bundle_ids().await
    }

    async fn create_bundle_id(
        &self,
        identifier: String,
        name: String,
        platform: String,
    ) -> Result<BundleIdInfo, StackError> {
        self.client
            .create_bundle_id(&identifier, &name, &platform)
            .await
    }

    async fn update_bundle_id(&self, id: String, name: String) -> Result<(), StackError> {
        self.client.update_bundle_id(&id, &name).await
    }

    async fn delete_bundle_id(&self, id: String) -> Result<(), StackError> {
        self.client.delete_bundle_id(&id).await
    }

    async fn fetch_bundle_id_capabilities(
        &self,
        bundle_id: String,
    ) -> Result<Vec<BundleIdCapabilityInfo>, StackError> {
        self.client.fetch_bundle_id_capabilities(&bundle_id).await
    }

    async fn enable_capability(
        &self,
        bundle_id: String,
        capability_type: String,
    ) -> Result<BundleIdCapabilityInfo, StackError> {
        self.client
            .enable_capability(&bundle_id, &capability_type)
            .await
    }

    async fn disable_capability(&self, capability_id: String) -> Result<(), StackError> {
        self.client.disable_capability(&capability_id).await
    }
}

/// App Store Connect implementation of the [`CertificatesImpl`] capability
/// contract. Holds a shared [`AppStoreClient`] so it reuses the provider's token
/// cache.
struct AppStoreCertificates {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl CertificatesImpl for AppStoreCertificates {
    async fn fetch_certificates(&self) -> Result<Vec<CertificateInfo>, StackError> {
        self.client.fetch_certificates().await
    }

    async fn fetch_certificate_content(&self, id: String) -> Result<Option<String>, StackError> {
        self.client.fetch_certificate_content(&id).await
    }

    async fn create_certificate(
        &self,
        csr_content: String,
        certificate_type: String,
        pass_type_id: Option<String>,
        merchant_id: Option<String>,
    ) -> Result<CertificateInfo, StackError> {
        self.client
            .create_certificate(
                &csr_content,
                &certificate_type,
                pass_type_id.as_deref(),
                merchant_id.as_deref(),
            )
            .await
    }

    async fn revoke_certificate(&self, id: String) -> Result<(), StackError> {
        self.client.revoke_certificate(&id).await
    }
}

/// App Store Connect implementation of the [`ProfilesImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreProfiles {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl ProfilesImpl for AppStoreProfiles {
    async fn fetch_profiles(&self) -> Result<Vec<ProvisioningProfileInfo>, StackError> {
        self.client.fetch_profiles().await
    }

    async fn create_profile(
        &self,
        name: String,
        profile_type: String,
        bundle_id_id: String,
        certificate_ids: Vec<String>,
        device_ids: Vec<String>,
    ) -> Result<ProvisioningProfileInfo, StackError> {
        self.client
            .create_profile(
                &name,
                &profile_type,
                &bundle_id_id,
                &certificate_ids,
                &device_ids,
            )
            .await
    }

    async fn delete_profile(&self, id: String) -> Result<(), StackError> {
        self.client.delete_profile(&id).await
    }

    async fn fetch_profile_content(&self, id: String) -> Result<Option<String>, StackError> {
        self.client.fetch_profile_content(&id).await
    }
}

/// App Store Connect implementation of the [`AnalyticsImpl`] capability contract.
/// Holds a shared [`AppStoreClient`] so it reuses the provider's token cache.
struct AppStoreAnalytics {
    client: Arc<AppStoreClient>,
}

#[async_trait]
impl AnalyticsImpl for AppStoreAnalytics {
    async fn create_analytics_report_request(
        &self,
        app_id: String,
        access_type: String,
    ) -> Result<AnalyticsReportRequest, StackError> {
        self.client
            .create_analytics_report_request(&app_id, &access_type)
            .await
    }

    async fn fetch_analytics_report_requests_page(
        &self,
        app_id: String,
        filter_access_type: Option<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportRequestsPage, StackError> {
        self.client
            .fetch_analytics_report_requests_page(
                &app_id,
                filter_access_type.as_deref(),
                limit,
                page_token.as_deref(),
            )
            .await
    }

    async fn fetch_analytics_reports_page(
        &self,
        request_id: String,
        filter_category: Option<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportsPage, StackError> {
        self.client
            .fetch_analytics_reports_page(
                &request_id,
                filter_category.as_deref(),
                limit,
                page_token.as_deref(),
            )
            .await
    }

    async fn fetch_analytics_report_instances_page(
        &self,
        report_id: String,
        filter_granularity: Option<String>,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportInstancesPage, StackError> {
        self.client
            .fetch_analytics_report_instances_page(
                &report_id,
                filter_granularity.as_deref(),
                limit,
                page_token.as_deref(),
            )
            .await
    }

    async fn fetch_analytics_report_segments_page(
        &self,
        instance_id: String,
        limit: u32,
        page_token: Option<String>,
    ) -> Result<AnalyticsReportSegmentsPage, StackError> {
        self.client
            .fetch_analytics_report_segments_page(&instance_id, limit, page_token.as_deref())
            .await
    }

    async fn download_analytics_segment(
        &self,
        url: String,
        max_bytes: u64,
    ) -> Result<AnalyticsReportData, StackError> {
        self.client
            .download_analytics_segment(&url, max_bytes)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PRIVATE_P8: &[u8] = include_bytes!("../../../tests/fixtures/test_ec_private.p8");

    fn provider() -> AppStoreProvider {
        AppStoreProvider::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            include_bytes!("../../../tests/fixtures/test_ec_private.p8").to_vec(),
            None,
        )
    }

    #[test]
    fn reports_kind_and_capabilities() {
        let p = provider();
        assert_eq!(p.kind(), ServiceKind::AppStoreConnect);
        assert_eq!(
            p.capabilities(),
            vec![
                Capability::Apps,
                Capability::Reviews,
                Capability::AppStoreVersions,
                Capability::Builds,
                Capability::BetaGroups,
                Capability::BetaBuildLocalizations,
                Capability::BetaAppLocalizations,
                Capability::BetaAppReviewDetail,
                Capability::AppMetadata,
                Capability::AccessibilityDeclarations,
                Capability::Users,
                Capability::Devices,
                Capability::BundleIds,
                Capability::Certificates,
                Capability::Profiles,
                Capability::Analytics,
                Capability::AppIcons,
                Capability::BetaFeedback,
                Capability::Webhooks
            ]
        );
    }

    #[test]
    fn lacks_the_google_play_only_capabilities() {
        // The Play-shaped capabilities stay off App Store Connect: not
        // advertised, and their accessors keep the trait's `None` default.
        let p = provider();
        for capability in [
            Capability::AppDetails,
            Capability::StoreListings,
            Capability::Tracks,
        ] {
            assert!(!p.capabilities().contains(&capability), "{capability:?}");
        }
        assert!(p.app_details().is_none());
        assert!(p.store_listings().is_none());
        assert!(p.tracks().is_none());
        assert!(p.play_users().is_none());
    }

    #[test]
    fn exposes_reviews_capability_handle() {
        // App Store Connect supports Reviews, so the accessor must return `Some`.
        // (Appstore is the only provider today; a `None` provider cannot yet be
        // constructed to assert the unsupported branch.)
        assert!(provider().reviews().is_some());
        assert!(provider().capabilities().contains(&Capability::Reviews));
    }

    #[test]
    fn exposes_app_store_versions_capability_handle() {
        // App Store Connect supports App Store Versions, so the accessor must
        // return `Some`.
        assert!(provider().app_store_versions().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::AppStoreVersions));
    }

    #[test]
    fn exposes_builds_capability_handle() {
        // App Store Connect supports Builds, so the accessor must return `Some`.
        assert!(provider().builds().is_some());
        assert!(provider().capabilities().contains(&Capability::Builds));
    }

    #[test]
    fn exposes_beta_groups_capability_handle() {
        // App Store Connect supports Beta Groups, so the accessor must return
        // `Some`.
        assert!(provider().beta_groups().is_some());
        assert!(provider().capabilities().contains(&Capability::BetaGroups));
    }

    #[test]
    fn exposes_beta_build_localizations_capability_handle() {
        // App Store Connect supports Beta Build Localizations, so the accessor
        // must return `Some`.
        assert!(provider().beta_build_localizations().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::BetaBuildLocalizations));
    }

    #[test]
    fn exposes_beta_app_localizations_capability_handle() {
        // App Store Connect supports Beta App Localizations, so the accessor must
        // return `Some`.
        assert!(provider().beta_app_localizations().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::BetaAppLocalizations));
    }

    #[test]
    fn exposes_beta_app_review_detail_capability_handle() {
        // App Store Connect supports the Beta App Review Detail, so the accessor
        // must return `Some`.
        assert!(provider().beta_app_review_detail().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::BetaAppReviewDetail));
    }

    #[test]
    fn exposes_app_metadata_capability_handle() {
        // App Store Connect supports App Metadata, so the accessor must return
        // `Some`.
        assert!(provider().app_metadata().is_some());
        assert!(provider().capabilities().contains(&Capability::AppMetadata));
    }

    #[test]
    fn exposes_accessibility_declarations_capability_handle() {
        // App Store Connect supports Accessibility Declarations, so the accessor
        // must return `Some`.
        assert!(provider().accessibility_declarations().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::AccessibilityDeclarations));
    }

    #[test]
    fn exposes_users_capability_handle() {
        // App Store Connect supports Users, so the accessor must return `Some`.
        assert!(provider().users().is_some());
        assert!(provider().capabilities().contains(&Capability::Users));
    }

    #[test]
    fn exposes_devices_capability_handle() {
        // App Store Connect supports Devices, so the accessor must return `Some`.
        assert!(provider().devices().is_some());
        assert!(provider().capabilities().contains(&Capability::Devices));
    }

    #[test]
    fn exposes_bundle_ids_capability_handle() {
        // App Store Connect supports BundleIds, so the accessor must return `Some`.
        assert!(provider().bundle_ids().is_some());
        assert!(provider().capabilities().contains(&Capability::BundleIds));
    }

    #[test]
    fn exposes_certificates_capability_handle() {
        // App Store Connect supports Certificates, so the accessor must return
        // `Some`.
        assert!(provider().certificates().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::Certificates));
    }

    #[test]
    fn exposes_profiles_capability_handle() {
        // App Store Connect supports Profiles, so the accessor must return `Some`.
        assert!(provider().profiles().is_some());
        assert!(provider().capabilities().contains(&Capability::Profiles));
    }

    #[test]
    fn exposes_analytics_capability_handle() {
        // App Store Connect supports Analytics, so the accessor must return `Some`.
        assert!(provider().analytics().is_some());
        assert!(provider().capabilities().contains(&Capability::Analytics));
    }

    #[test]
    fn exposes_app_icons_capability_handle() {
        // App Store Connect supports App Icons, so the accessor must return
        // `Some`.
        assert!(provider().app_icons().is_some());
        assert!(provider().capabilities().contains(&Capability::AppIcons));
    }

    #[test]
    fn exposes_webhooks_capability_handle() {
        assert!(provider().webhooks().is_some());
        assert!(provider().capabilities().contains(&Capability::Webhooks));
    }

    #[tokio::test]
    async fn webhooks_handle_delegates_server_notification_urls_to_the_client() {
        use crate::domain::server_notifications::ServerNotificationFieldChange;

        let server = MockServer::start().await;
        let app = |version: &str| {
            serde_json::json!({
                "data": { "type": "apps", "id": "app-1",
                          "attributes": { "subscriptionStatusUrlVersion": version } }
            })
        };
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1"))
            .and(query_param(
                "fields[apps]",
                "subscriptionStatusUrl,subscriptionStatusUrlVersion,\
                 subscriptionStatusUrlForSandbox,subscriptionStatusUrlVersionForSandbox",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(app("V1")))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/apps/app-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(app("V2")))
            .expect(1)
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let p = AppStoreProvider {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        };
        let webhooks = p.webhooks().unwrap();

        assert_eq!(
            webhooks
                .fetch_server_notification_urls("app-1".into())
                .await
                .unwrap()
                .production_version
                .as_deref(),
            Some("V1")
        );
        assert_eq!(
            webhooks
                .update_server_notification_urls(
                    "app-1".into(),
                    AppServerNotificationUrlsUpdate {
                        production_version: ServerNotificationFieldChange::Set {
                            value: "V2".into()
                        },
                        ..AppServerNotificationUrlsUpdate::default()
                    },
                )
                .await
                .unwrap()
                .production_version
                .as_deref(),
            Some("V2")
        );
    }

    #[tokio::test]
    async fn webhooks_handle_delegates_every_call_to_the_client() {
        let server = MockServer::start().await;
        let hook = serde_json::json!({
            "data": { "type": "webhooks", "id": "wh-1", "attributes": { "enabled": true } }
        });
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/webhooks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [hook["data"].clone()]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/webhooks/wh-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(hook.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/webhooks"))
            .respond_with(ResponseTemplate::new(201).set_body_json(hook.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/v1/webhooks/wh-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(hook.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/webhooks/wh-1"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/webhookPings"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "webhookPings", "id": "p-1" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/webhooks/wh-1/deliveries"))
            .and(query_param(
                "filter[createdDateGreaterThanOrEqualTo]",
                "2026-12-10",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "webhookDeliveries", "id": "d-1" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/webhookDeliveries"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "data": { "type": "webhookDeliveries", "id": "d-2" }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/buildUploads/bu-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "buildUploads", "id": "bu-1",
                          "attributes": { "cfBundleVersion": "7" } }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let p = AppStoreProvider {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        };
        let webhooks = p.webhooks().unwrap();

        assert_eq!(
            webhooks.fetch_webhooks("app-1".into()).await.unwrap()[0].id,
            "wh-1"
        );
        assert_eq!(
            webhooks.fetch_webhook("wh-1".into()).await.unwrap().id,
            "wh-1"
        );
        let created = webhooks
            .create_webhook(WebhookCreate {
                app_id: "app-1".into(),
                name: "StackConnect".into(),
                url: "https://relay.example.com/asc/h".into(),
                secret: "s".into(),
                event_types: vec![],
                enabled: true,
            })
            .await
            .unwrap();
        assert_eq!(created.app_id.as_deref(), Some("app-1"));
        webhooks
            .update_webhook(
                "wh-1".into(),
                WebhookUpdate {
                    enabled: Some(true),
                    ..WebhookUpdate::default()
                },
            )
            .await
            .unwrap();
        webhooks.delete_webhook("wh-1".into()).await.unwrap();
        assert_eq!(webhooks.ping_webhook("wh-1".into()).await.unwrap(), "p-1");
        let deliveries = webhooks
            .fetch_webhook_deliveries("wh-1".into(), "2026-12-10".into(), 20)
            .await
            .unwrap();
        assert_eq!(deliveries[0].id, "d-1");
        assert_eq!(
            webhooks
                .redeliver_webhook_delivery("d-1".into())
                .await
                .unwrap()
                .id,
            "d-2"
        );
        assert_eq!(
            webhooks
                .fetch_build_upload("bu-1".into())
                .await
                .unwrap()
                .build_number
                .as_deref(),
            Some("7")
        );
    }

    #[test]
    fn exposes_beta_feedback_capability_handle() {
        // App Store Connect serves TestFlight tester feedback, so the accessor
        // must return `Some`.
        assert!(provider().beta_feedback().is_some());
        assert!(provider()
            .capabilities()
            .contains(&Capability::BetaFeedback));
    }

    #[tokio::test]
    async fn beta_feedback_handle_delegates_every_call_to_the_client() {
        use wiremock::matchers::path_regex;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaFeedbackScreenshotSubmissions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "betaFeedbackScreenshotSubmissions", "id": "ss-1",
                    "attributes": { "comment": "looks off", "screenshots": [
                        { "url": "https://img.example.com/1.png", "width": 10, "height": 20 }
                    ] }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/betaFeedbackCrashSubmissions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "type": "betaFeedbackCrashSubmissions", "id": "c-1" }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/betaFeedbackCrashSubmissions/c-1/crashLog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "type": "betaCrashLogs", "id": "l-1", "attributes": { "logText": "boom" } }
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path_regex(
                "^/v1/betaFeedback(Screenshot|Crash)Submissions/(ss|c)-1$",
            ))
            .respond_with(ResponseTemplate::new(204))
            .expect(2)
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let p = AppStoreProvider {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        };
        let feedback = p.beta_feedback().unwrap();

        let screenshots = feedback
            .fetch_screenshot_feedback("app-1".into(), 10)
            .await
            .unwrap();
        assert_eq!(
            screenshots[0].feedback.comment.as_deref(),
            Some("looks off")
        );
        assert_eq!(
            screenshots[0].screenshots[0].url,
            "https://img.example.com/1.png"
        );
        let crashes = feedback
            .fetch_crash_feedback("app-1".into(), 10)
            .await
            .unwrap();
        assert_eq!(crashes[0].id, "c-1");
        assert_eq!(
            feedback
                .fetch_crash_log("c-1".into())
                .await
                .unwrap()
                .as_deref(),
            Some("boom")
        );
        feedback
            .delete_screenshot_feedback("ss-1".into())
            .await
            .unwrap();
        feedback.delete_crash_feedback("c-1".into()).await.unwrap();
    }

    #[tokio::test]
    async fn app_icons_delegates_to_the_latest_build_icon_like_app_metadata() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .and(query_param("filter[app]", "app-1"))
            .and(query_param("sort", "-uploadedDate"))
            .and(query_param("limit", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "type": "builds",
                    "id": "build-1",
                    "attributes": {
                        "iconAssetToken": {
                            "templateUrl": "https://img.example.com/{w}x{h}bb.{f}"
                        }
                    }
                }],
                "links": {}
            })))
            // Once through AppIcons, once through the legacy AppMetadata path.
            .expect(2)
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let p = AppStoreProvider {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        };

        let icon = p
            .app_icons()
            .unwrap()
            .fetch_icon_url("app-1".into())
            .await
            .unwrap();
        assert_eq!(
            icon.as_deref(),
            Some("https://img.example.com/512x512bb.png")
        );
        let legacy = p
            .app_metadata()
            .unwrap()
            .fetch_icon_url("app-1".into())
            .await
            .unwrap();
        assert_eq!(icon, legacy);
    }

    #[tokio::test]
    async fn app_icons_is_none_without_a_build() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [], "links": {} })),
            )
            .expect(1)
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let icons = AppIcons::new(Box::new(AppStoreAppIcons {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        }));
        assert_eq!(icons.fetch_icon_url("app-1".into()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn app_icons_surfaces_pending_agreements() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/builds"))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "errors": [{
                    "status": "403",
                    "code": "FORBIDDEN.REQUIRED_AGREEMENTS_MISSING_OR_EXPIRED",
                    "title": "A required agreement is missing or has expired.",
                    "detail": "This request requires an in-effect agreement."
                }]
            })))
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let icons = AppIcons::new(Box::new(AppStoreAppIcons {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        }));
        let err = icons.fetch_icon_url("app-1".into()).await.unwrap_err();
        assert!(
            matches!(err, StackError::PendingAgreements { .. }),
            "{err:?}"
        );
    }
    #[tokio::test]
    async fn stores_releases_read_versions_and_the_live_phased_release() {
        use crate::domain::stores::{ReleaseStatus, StoreProvider};
        use crate::service::provider::Provider;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/apps/app-1/appStoreVersions"))
            .and(query_param("limit", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    {"type": "appStoreVersions", "id": "v2", "attributes": {
                        "platform": "IOS", "appStoreState": "WAITING_FOR_REVIEW",
                        "versionString": "2.0"}},
                    {"type": "appStoreVersions", "id": "v1", "attributes": {
                        "platform": "IOS", "appStoreState": "READY_FOR_SALE",
                        "versionString": "1.0"}}
                ],
                "links": {}
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/appStoreVersions/v1/appStoreVersionPhasedRelease"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {"type": "appStoreVersionPhasedReleases", "id": "pr", "attributes": {
                    "phasedReleaseState": "ACTIVE", "currentDayNumber": 2}}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let auth = AppStoreAuthenticator::new(
            KeyScope::from_issuer_id(Some("issuer")),
            "kid".into(),
            PRIVATE_P8.to_vec(),
        );
        let provider = AppStoreProvider {
            client: Arc::new(AppStoreClient::with_base_url(auth, server.uri())),
        };
        let p = Provider::new(Box::new(provider), "acct-asc");
        let stores = p.stores().expect("App Store Connect is a store");
        assert_eq!(stores.provider(), StoreProvider::Apple);

        let releases = stores.releases("app-1".into()).await.unwrap();

        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].status, ReleaseStatus::InReview);
        assert_eq!(releases[1].status, ReleaseStatus::RollingOut);
        assert_eq!(releases[1].rollout.as_ref().unwrap().fraction, Some(0.02));
        assert_eq!(releases[1].id, "acct-asc.v1");
    }
}
