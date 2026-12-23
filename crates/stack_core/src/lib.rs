//! `stack_core` — shared Rust core for [stack-connect](../stack-connect).
//!
//! A multi-service hub: each external service is a plugin implementing a uniform
//! contract. App Store Connect and Google Play (apps, reviews, app details, store
//! listings, tracks, app icons) are plugins of that contract; Firebase
//! ([`FirebaseProvider`]), Pub/Sub ([`GooglePubSub`]) and the code hosts
//! ([`CodeHostProvider`]) have objects of their own. The UniFFI facade exposes
//! a stable surface — `available_services`, `credential_schema`, `connect` →
//! `Provider` — that does not change as plugins are added. Consumed natively by
//! iOS via UniFFI and by the Flutter apps via flutter_rust_bridge (`frb`
//! feature).

uniffi::setup_scaffolding!();

mod apple_id;
mod audit;
mod auth;
mod domain;
mod error;
mod facade;
mod http_debug;
mod logging;
mod ports;
mod providers;
mod service;

// The encrypted container of `.scexport` and `.scbackup` files, byte-compatible
// with the iOS app, and its UniFFI surface.
mod export_container;
mod export_file;

// The `.scexport` payload of the Flutter binding. Consumed by the FRB facade;
// also compiled under `cargo test` so its unit tests run by default.
#[cfg(any(feature = "frb", test))]
mod crypto;

// Second binding: flutter_rust_bridge (Dart). Entirely behind the `frb` feature
// (default OFF) so the iOS staticlib and the default test build are unaffected.
// `frb_api` is the hand-written FRB facade; `frb_generated` is produced by
// `flutter_rust_bridge_codegen generate` and must not be edited by hand.
#[cfg(feature = "frb")]
pub mod frb_api;
#[cfg(feature = "frb")]
mod frb_generated;

/// Apple ID web sign-in internals, exposed only for the dev-only
/// `apple_signin_probe` binary (`--features apple-signin-probe`). The hosts
/// use the exported [`AppleIdSignIn`] and [`connect_with_apple_session`]
/// instead.
#[cfg(feature = "apple-signin-probe")]
pub mod apple_signin {
    pub use crate::auth::apple_session::error::AppleSignInError;
    pub use crate::auth::apple_session::flow::{
        AppleCodeDelivery, AppleCodeMethod, AppleSignIn, AppleSignInStep, AppleTrustedPhone,
    };
    pub use crate::auth::apple_session::portal::PORTAL_PROTOCOL_VERSION;
    pub use crate::auth::apple_session::probe::{
        failure_reason, portal_teams, summarize_errors, ProbeHost, ProbeReply, ProbeRequest,
        SessionProbe,
    };
    pub use crate::auth::apple_session::session::{
        AppleSession, AppleTeam, OlympusSession, SessionBlob, SessionResponse,
    };
    pub use crate::auth::apple_session::srp::Password;
    pub use crate::auth::apple_session::AppleEndpoints;
}

pub use apple_id::AppleIdSignIn;
pub use audit::{
    NetworkAuditBodyState, NetworkAuditCredentialKind, NetworkAuditEntry, NetworkAuditHeader,
    NetworkAuditProvider,
};
pub use auth::apple_session::flow::{
    AppleCodeDelivery, AppleCodeMethod, AppleSignInStep, AppleTrustedPhone,
};
pub use auth::apple_session::session::AppleTeam;
pub use domain::localization_updates::{
    AppInfoLocalizationPrivacyUpdate, AppStoreLocalizationUpdate, AttributeChange,
};
pub use domain::server_notifications::{
    AppServerNotificationUrls, AppServerNotificationUrlsUpdate, ServerNotificationFieldChange,
};
pub use domain::stores::{
    AppAccess, BuildState, MemberState, ReleaseChannel, ReleaseStatus, Rollout, StoreApp,
    StoreAppDetails, StoreBuild, StoreBuildDetails, StoreCapability, StoreListing,
    StoreListingDetails, StorePlatform, StoreProvider, StoreRecordOrigin, StoreRelease,
    StoreReleaseDetails, StoreReleasesAndTesterGroups, TeamMember, TeamMemberDetails, TeamRole,
    TesterGroup, TesterGroupDetails, TestingLevel,
};
pub use domain::webhooks::{
    webhook_event_type_from_raw, webhook_event_type_raw, BuildUploadInfo, WebhookCreate,
    WebhookDeliveryInfo, WebhookDeliveryState, WebhookEventType, WebhookInfo, WebhookUpdate,
};
pub use domain::{
    AccountExport, AnalyticsReport, AnalyticsReportData, AnalyticsReportInstance,
    AnalyticsReportInstancesPage, AnalyticsReportRequest, AnalyticsReportRequestsPage,
    AnalyticsReportSegment, AnalyticsReportSegmentsPage, AnalyticsReportsPage, AppDetailsInfo,
    AppInfo, AppReviewDetailInfo, AppStoreLocalizationInfo, AppStoreVersionInfo, BetaFeedbackInfo,
    BetaFeedbackScreenshotInfo, BetaGroupInfo, BetaScreenshotFeedbackInfo, BetaTesterInfo,
    BuildDetailInfo, BuildInfo, BuildsPage, BundleInfo, ChangesInReviewBehavior, CommitOptions,
    CountryTargetingInfo, CustomerReview, CustomerReviewsPage, LocalizedTextInfo, NewRelease,
    NewReleaseStatus, PhasedReleaseInfo, PlayGrantInfo, PlayUserInfo, ReleaseChange,
    ReleaseMetadataUpdate, ReleaseSummaryInfo, ReviewResponse, ReviewSubmission, ScreenshotInfo,
    ScreenshotSetInfo, StoreListingInfo, TrackInfo, TrackReleaseInfo,
};
pub use error::{StackError, WebhookErrorReason};
pub use export_file::{
    decrypt_scexport, encrypt_scexport, open_export_container, seal_export_container,
    ExportFileError, ScexportFile,
};
pub use facade::{
    available_services, connect, connect_code_host, connect_firebase,
    connect_firebase_with_access_token, connect_google_pubsub, connect_with_access_token,
    connect_with_apple_session, credential_schema, make_sync_service, set_core_logger,
};
pub use logging::LogLevel;
pub use ports::{
    AccessTokenProvider, BlobStore, CoreLogger, CredentialStore, NetworkAuditSink, SessionStore,
};
pub use providers::codehost::areas::contents::CodeHostContents;
pub use providers::codehost::areas::deployments::CodeHostDeployments;
pub use providers::codehost::areas::feed::CodeHostFeed;
pub use providers::codehost::areas::history::CodeHostHistory;
pub use providers::codehost::areas::issues::CodeHostIssues;
pub use providers::codehost::areas::pipelines::CodeHostPipelines;
pub use providers::codehost::areas::pull_requests::CodeHostPullRequests;
pub use providers::codehost::areas::releases::CodeHostReleases;
pub use providers::codehost::areas::repositories::CodeHostRepositories;
pub use providers::codehost::areas::settings::CodeHostRepositorySettings;
pub use providers::codehost::areas::webhooks::CodeHostWebhooks;
pub use providers::codehost::error::{code_host_error_is_account_wide, CodeHostError};
pub use providers::codehost::kind::{code_host_capabilities, CodeHostCapability, CodeHostKind};
pub use providers::codehost::logic::diffs::{
    code_contents_diff, code_file_diff, code_unified_diff,
};
pub use providers::codehost::logic::instance_address::{
    code_instance_address, CodeInstanceAddress,
};
pub use providers::codehost::logic::issues::{code_issue_filters, code_issue_matches};
pub use providers::codehost::logic::log_excerpt::code_log_excerpt;
pub use providers::codehost::logic::organization::code_organization_name;
pub use providers::codehost::logic::runs::{
    code_combined_status, code_run_overview, code_run_progress, CodeJobState, CodeRunJob,
    CodeRunJobCount, CodeRunOverview, CodeRunProgress, CodeRunSegment, CodeRunStage,
};
pub use providers::codehost::logic::tags::{code_tag_name_issue, CodeTagNameIssue};
pub use providers::codehost::logic::tasks::{
    code_task_list_segments, code_task_list_toggling, code_task_progress, CodeTaskListSegment,
};
pub use providers::codehost::logic::versions::{
    code_previous_tag, code_release_notes, code_version_suggestions, CodeVersionBump,
    CodeVersionSuggestion, CodeVersionSuggestions,
};
pub use providers::codehost::logic::workflow_inputs::{
    code_workflow_input_accepts, code_workflow_inputs,
};
pub use providers::codehost::model::content::{
    CodeFileBody, CodeFileContent, CodeReadme, CodeTreeEntry, CodeTreeEntryKind,
};
pub use providers::codehost::model::feed::{
    CodeActivityEvent, CodeActivityKind, CodeFeedCategory, CodeFeedEvent, CodeFeedEventKind,
    CodeFeedTarget, CodeInboxFilter, CodeInboxItem, CodeInboxReason, CodeInboxSubjectKind,
};
pub use providers::codehost::model::history::{
    code_branch_is_authored_by, CodeBranch, CodeCommit, CodeCommitDetail, CodeCommitPage, CodeDiff,
    CodeDiffHunk, CodeDiffLine, CodeDiffLineKind, CodeFileChange, CodeFileChangeKind,
    CodeFileChangePage, CodePushDetail, CodePushReference, CodeRef, CodeRefKind, CodeTag,
    CodeTagDraft,
};
pub use providers::codehost::model::issues::{
    CodeIssue, CodeIssueCloseReason, CodeIssueComment, CodeIssueDraft, CodeIssueEdit,
    CodeIssueFilter, CodeIssuePage, CodeIssueReference, CodeIssueState, CodeLabel,
    CodeTaskProgress, CodeWorkItemFields,
};
pub use providers::codehost::model::pipelines::{
    CodeCommitStatus, CodeDeploymentApprovalOutcome, CodeDeploymentApprovalRequest,
    CodeDeploymentApprovalStatus, CodeDeploymentDecision, CodePendingDeployment, CodePipelineJob,
    CodePipelineJobHold, CodePipelineRun, CodePipelineRunPage, CodePipelineStatus,
    CodePipelineStep, CodePipelineTrigger, CodeRunFilter, CodeRunStatusFilter, CodeWorkflow,
    CodeWorkflowInput, CodeWorkflowInputKind, CodeWorkflowInputValue,
};
pub use providers::codehost::model::pull_requests::{
    code_merge_bypass_is_offered, code_merge_method_takes_message,
    code_pull_request_awaits_review_from, code_review_line_position, code_review_position_matches,
    CodeComment, CodeMergeBlock, CodeMergeMethod, CodeMergeOptions, CodeMergeability,
    CodePullRequest, CodePullRequestClosure, CodePullRequestCount, CodePullRequestDetail,
    CodePullRequestState, CodeReviewComment, CodeReviewDraftComment, CodeReviewLinePosition,
    CodeReviewLineSide, CodeReviewSubmission, CodeReviewSubmissionVerdict, CodeReviewSummary,
    CodeReviewThread, CodeReviewThreadKind, CodeReviewVerdict, CodeReviewer,
};
pub use providers::codehost::model::releases::{
    CodeRelease, CodeReleaseAsset, CodeReleaseDraft, CodeReleaseLink, CodeReleaseLinkKind,
    CodeReleaseNotesRequest, CodeReleasePage,
};
pub use providers::codehost::model::repository::{
    code_repository_id, code_repository_ids_match, code_repository_namespace, CodeContributor,
    CodeDiscoveredRepository, CodeDiscoveredRepositoryPage, CodeForkDestination,
    CodeForkDestinationKind, CodeForkReadiness, CodeForkRequest, CodeHostRepository,
    CodeHostWriteAccess, CodeRepositoryExtras, CodeRepositorySearchSort, CodeRepositoryVisibility,
};
pub use providers::codehost::model::settings::{
    code_settings_applying, git_hub_merge_settings_normalized, AzureBranchPolicies,
    AzureBranchPolicyCount, AzureBuildPolicy, AzureSettings, CodeBranchRules, CodeHostSettings,
    CodeRepositorySettings, CodeSettingChange, CodeSettingFlag, CodeSettingFlagValue,
    CodeSettingsAccess, CodeSettingsPermission, GitHubBranchProtection, GitHubMergeMessage,
    GitHubMergeSettings, GitHubMergeTitle, GitHubPushRestrictions, GitHubSettings,
    GitHubSquashMessage, GitHubSquashTitle, GitLabAccessLevel, GitLabBranchAccess, GitLabFeature,
    GitLabFeatureAccess, GitLabMergeMethod, GitLabProtectedBranch, GitLabSettings,
    GitLabSquashOption,
};
pub use providers::codehost::model::webhooks::{
    code_webhook_events, code_webhook_is_up_to_date, code_webhook_project_events,
    code_webhook_repository_events, CodeProjectWebhookCleanup, CodeWebhook, CodeWebhookAlert,
    CodeWebhookConfig, CodeWebhookTarget,
};
pub use providers::codehost::model::CodeHostUser;
pub use providers::codehost::provider::CodeHostProvider;
pub use providers::firebase::analytics::{
    AnalyticsActiveUsersDay, AnalyticsActiveUsersInfo, AnalyticsCohortInfo, AnalyticsDashboardInfo,
    AnalyticsKeyMetricsInfo, AnalyticsRankedInfo, AnalyticsRealtimeInfo, AnalyticsSummaryInfo,
    AnalyticsVersionStabilityInfo, AnalyticsVersionStabilityRow, GoogleAnalyticsReports,
};
pub use providers::firebase::app_distribution::{
    AppDistributionReleaseInfo, AppDistributionReleases,
};
pub use providers::firebase::apps::{
    FirebaseAppConfigFile, FirebaseAppKind, FirebaseApps, FirebaseAppsFailure, FirebaseAppsResult,
    FirebasePlatformApp, NewFirebaseApp,
};
pub use providers::firebase::messaging::{
    cloud_message_topic, CloudMessage, CloudMessageDeliveryDay, CloudMessageDeliveryPage,
    CloudMessageTarget, CloudMessaging,
};
pub use providers::firebase::projects::{
    AnalyticsPropertyInfo, FirebaseProjectInfo, FirebaseProjectState, FirebaseProjects,
};
pub use providers::firebase::provider::FirebaseProvider;
pub use providers::firebase::remote_config::contents::{
    remote_config_contents, RemoteConfigContents, RemoteConfigContentsGroup,
    RemoteConfigContentsParameter, RemoteConfigPrioritizedCondition,
};
pub use providers::firebase::remote_config::diff::{
    RemoteConfigChangeKind, RemoteConfigConditionChange, RemoteConfigConditionField,
    RemoteConfigConditionOrderChange, RemoteConfigDiff, RemoteConfigGroupChange,
    RemoteConfigMovedCondition, RemoteConfigParameterChange, RemoteConfigParameterField,
    RemoteConfigValueChange,
};
pub use providers::firebase::remote_config::differ::remote_config_diff;
pub use providers::firebase::remote_config::json_text::format_json;
pub use providers::firebase::remote_config::line_diff::{
    TextDiffHunk, TextDiffLine, TextDiffLineKind,
};
pub use providers::firebase::remote_config::model::{
    RemoteConfigConditionInfo, RemoteConfigGroupInfo, RemoteConfigParameterInfo,
    RemoteConfigRevision, RemoteConfigTagColor, RemoteConfigTemplateInfo, RemoteConfigValueContent,
    RemoteConfigValueInfo, RemoteConfigValueType, RemoteConfigVariantInfo,
};
pub use providers::firebase::remote_config::snapshot::{
    remote_config_snapshot, RemoteConfigSnapshotInfo,
};
pub use providers::firebase::remote_config::text_change::{
    remote_config_line_change, remote_config_text_change, RemoteConfigTextChange,
};
pub use providers::firebase::remote_config::version::{
    is_remote_config_version_older, RemoteConfigAuthor, RemoteConfigOrigin, RemoteConfigVersionInfo,
};
pub use providers::firebase::remote_config::{RemoteConfigTemplates, RemoteConfigVersionPage};
pub use providers::google::error::{GoogleApiError, GoogleRefusal, GoogleRefusalReason};
pub use providers::pubsub::GooglePubSub;
pub use service::capabilities::analytics::Analytics;
pub use service::capabilities::app_details::AppDetails;
pub use service::capabilities::app_icons::AppIcons;
pub use service::capabilities::app_store_versions::AppStoreVersions;
pub use service::capabilities::beta_feedback::BetaFeedback;
pub use service::capabilities::beta_groups::BetaGroups;
pub use service::capabilities::builds::Builds;
pub use service::capabilities::play_users::PlayUsers;
pub use service::capabilities::reviews::Reviews;
pub use service::capabilities::store_listings::StoreListings;
pub use service::capabilities::stores::Stores;
pub use service::capabilities::tracks::Tracks;
pub use service::capabilities::webhooks::Webhooks;
pub use service::kind::{CredentialField, ServiceKind};
pub use service::provider::{Capability, Provider};
pub use service::sync::SyncService;
