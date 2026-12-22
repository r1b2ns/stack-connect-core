//! The Google services the core calls outside Google Play: host, OAuth scope
//! and log target of each.

use crate::logging::target;

/// One Google REST API. A closed set: every request names the service it is
/// for, which picks the host, the scope an error may ask for and where it is
/// logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoogleService {
    /// Firebase Management API: projects, apps, app configuration.
    FirebaseManagement,
    /// Firebase Remote Config API: templates and versions.
    RemoteConfig,
    /// Google Analytics Data API: reports and realtime.
    AnalyticsData,
    /// Firebase Cloud Messaging API: sending.
    Messaging,
    /// FCM Data API: aggregated delivery data.
    MessagingData,
    /// Firebase App Distribution API: releases.
    AppDistribution,
    /// Cloud Pub/Sub API.
    PubSub,
}

impl GoogleService {
    /// `https://` origin of the API.
    pub(super) fn base_url(self) -> &'static str {
        match self {
            Self::FirebaseManagement => "https://firebase.googleapis.com",
            Self::RemoteConfig => "https://firebaseremoteconfig.googleapis.com",
            Self::AnalyticsData => "https://analyticsdata.googleapis.com",
            Self::Messaging => "https://fcm.googleapis.com",
            Self::MessagingData => "https://fcmdata.googleapis.com",
            Self::AppDistribution => "https://firebaseappdistribution.googleapis.com",
            Self::PubSub => "https://pubsub.googleapis.com",
        }
    }

    /// The scope to ask the user for when Google says the token lacks one:
    /// the narrowest that covers what the core does with the service.
    pub(super) fn scope(self) -> &'static str {
        match self {
            Self::FirebaseManagement | Self::RemoteConfig => SCOPE_FIREBASE,
            Self::AnalyticsData => SCOPE_ANALYTICS,
            Self::Messaging => SCOPE_MESSAGING,
            Self::MessagingData | Self::AppDistribution => SCOPE_CLOUD_PLATFORM,
            Self::PubSub => SCOPE_PUBSUB,
        }
    }

    /// Where the service's own log lines go.
    pub(super) fn log_target(self) -> &'static str {
        match self {
            Self::PubSub => target::PUBSUB,
            _ => target::FIREBASE,
        }
    }
}

/// Firebase projects, apps and Remote Config.
const SCOPE_FIREBASE: &str = "https://www.googleapis.com/auth/firebase";
/// Google Cloud, needed by App Distribution and the FCM Data API.
const SCOPE_CLOUD_PLATFORM: &str = "https://www.googleapis.com/auth/cloud-platform";
/// Google Analytics reports, read-only.
const SCOPE_ANALYTICS: &str = "https://www.googleapis.com/auth/analytics.readonly";
/// Sending through Firebase Cloud Messaging.
const SCOPE_MESSAGING: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// Pub/Sub topics, subscriptions and their IAM policies.
const SCOPE_PUBSUB: &str = "https://www.googleapis.com/auth/pubsub";

/// What a Firebase service account asks for: every service above except
/// Pub/Sub, in one token.
pub(crate) const FIREBASE_SCOPES: &str = "https://www.googleapis.com/auth/firebase \
     https://www.googleapis.com/auth/cloud-platform \
     https://www.googleapis.com/auth/analytics.readonly \
     https://www.googleapis.com/auth/firebase.messaging";

/// What the Pub/Sub setup asks for.
pub(crate) const PUBSUB_SCOPES: &str = SCOPE_PUBSUB;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_firebase_service_account_asks_for_every_firebase_scope_once() {
        let asked: Vec<&str> = FIREBASE_SCOPES.split(' ').collect();
        assert_eq!(
            asked,
            [
                SCOPE_FIREBASE,
                SCOPE_CLOUD_PLATFORM,
                SCOPE_ANALYTICS,
                SCOPE_MESSAGING
            ]
        );
        for service in [
            GoogleService::FirebaseManagement,
            GoogleService::RemoteConfig,
            GoogleService::AnalyticsData,
            GoogleService::Messaging,
            GoogleService::MessagingData,
            GoogleService::AppDistribution,
        ] {
            assert!(asked.contains(&service.scope()), "{service:?}");
        }
        assert_eq!(PUBSUB_SCOPES, GoogleService::PubSub.scope());
    }

    #[test]
    fn each_service_has_its_own_host() {
        assert_eq!(
            GoogleService::RemoteConfig.base_url(),
            "https://firebaseremoteconfig.googleapis.com"
        );
        assert_eq!(
            GoogleService::MessagingData.base_url(),
            "https://fcmdata.googleapis.com"
        );
    }
}
