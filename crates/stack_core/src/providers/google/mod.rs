//! What the Firebase and Pub/Sub providers share: the services they call
//! ([`service`]), the authorized transport ([`client`]) and the typed reading
//! of Google's error answers ([`error`]).
//!
//! Google Play keeps its own transport (`providers/googleplay`): its errors
//! are worded for Play Console and part of its published contract.

pub(crate) mod client;
pub(crate) mod error;
pub(crate) mod service;
#[cfg(test)]
pub(crate) mod test_support;
