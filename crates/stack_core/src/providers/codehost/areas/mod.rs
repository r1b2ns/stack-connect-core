//! What a code host does, by area: an internal trait each host's adapter
//! implements, and the exported handle over it.
//!
//! A method only some hosts have answers [`CodeHostError::Unsupported`]
//! unless the adapter writes it; the hosts that have it are in
//! [`super::kind::CodeHostCapability`].

use super::error::{CodeHostError, Result};
use super::kind::CodeHostCapability;

pub(crate) mod repositories;

/// A whole adapter: every area of one host.
pub(crate) trait CodeHostApi: repositories::RepositoriesApi {}

impl<T> CodeHostApi for T where T: repositories::RepositoriesApi {}

/// What a method answers on a host without it.
fn unsupported<T>(capability: CodeHostCapability) -> Result<T> {
    Err(CodeHostError::Unsupported { capability })
}
