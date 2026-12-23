//! Code hosts: GitHub, GitLab and Azure DevOps behind one set of models and
//! calls.
//!
//! - [`provider`]: the connected account and its handles;
//! - [`areas`]: what a host does, area by area, as internal traits and the
//!   exported handles over them;
//! - [`github`], [`gitlab`]: the adapters;
//! - [`model`]: the records and enums every host maps to;
//! - [`logic`]: what needs no request (diffs, task lists, version bumps, how a
//!   run reads), exported as functions;
//! - [`http`]: authentication, redirects, status mapping, paging, polling.

mod adapter;
pub(crate) mod areas;
#[cfg(test)]
pub(crate) mod azure;
mod concurrency;
pub(crate) mod date;
pub(crate) mod error;
pub(crate) mod github;
pub(crate) mod gitlab;
pub(crate) mod http;
pub(crate) mod kind;
pub(crate) mod logic;
pub(crate) mod model;
pub(crate) mod polling;
pub(crate) mod provider;
#[cfg(test)]
pub(crate) mod test_support;
