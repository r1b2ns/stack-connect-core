//! App Store Connect plugin (the first concrete provider).
//!
//! Auth is an ES256 API-key JWT (`crate::auth::es256`; a team key, or an
//! individual key when no issuer ID is stored) or, for accounts signed
//! in with an Apple ID, the web session (see [`auth`]); the API is JSON:API
//! with `links.next` pagination.

mod auth;
mod beta_feedback;
mod client;
mod normalize;
mod provider;
mod server_notifications;
mod stores;
mod webhooks;

use crate::service::kind::CredentialField;

pub(crate) use auth::SessionAuth;
pub(crate) use provider::AppStoreProvider;

/// Credential keys this provider reads from the host `CredentialStore`, in the
/// exact order `registry::build` consults them. `issuerId` is optional: left
/// missing or blank, the key is an individual API key.
pub(crate) const KEY_ISSUER_ID: &str = "issuerId";
pub(crate) const KEY_KEY_ID: &str = "keyId";
pub(crate) const KEY_PRIVATE_KEY_P8: &str = "privateKeyP8";

/// The credential form the host renders to connect an App Store Connect account.
pub(crate) fn credential_schema() -> Vec<CredentialField> {
    vec![
        CredentialField::new(KEY_ISSUER_ID, "Issuer ID", true, false),
        CredentialField::new(KEY_KEY_ID, "Key ID", true, false),
        CredentialField::new(KEY_PRIVATE_KEY_P8, "Private Key (.p8)", true, true),
    ]
}
