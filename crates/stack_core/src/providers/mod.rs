//! Concrete service plugins. One module per external service; each implements the
//! internal `service::provider::ProviderImpl` contract, except [`firebase`],
//! which has an object of its own (see its docs). [`google`] is the transport
//! it shares with other Google Cloud services.

pub(crate) mod appstore;
pub(crate) mod firebase;
pub(crate) mod google;
pub(crate) mod googleplay;
