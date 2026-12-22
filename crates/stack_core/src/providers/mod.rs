//! Concrete service plugins. One module per external service; each implements the
//! internal `service::provider::ProviderImpl` contract, except [`firebase`]
//! and [`pubsub`], which have objects of their own (see their docs). [`google`] is the transport
//! they share.

pub(crate) mod appstore;
// `GoogleApiError` carries Google's whole answer inline: UniFFI cannot export a
// boxed field, and every one of these calls costs a network round trip.
#[allow(clippy::result_large_err)]
pub(crate) mod firebase;
#[allow(clippy::result_large_err)]
pub(crate) mod google;
pub(crate) mod googleplay;
#[allow(clippy::result_large_err)]
pub(crate) mod pubsub;
