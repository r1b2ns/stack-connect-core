//! Firebase: one [`provider::FirebaseProvider`] per connected account and a
//! handle per API behind it, all sharing one authorized client.

pub(crate) mod analytics;
pub(crate) mod apps;
pub(crate) mod projects;
pub(crate) mod provider;
pub(crate) mod remote_config;
