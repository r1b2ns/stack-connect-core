//! What a code host call fails with.

use super::kind::CodeHostCapability;

/// Why a call to a code host failed. Append only: the order is part of the
/// exported contract.
///
/// `host_message` is the host's own words, one line of at most 300 characters,
/// meant for the person: it may name a private repository or a branch, so
/// never log it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum CodeHostError {
    /// The token is wrong, expired or revoked (401).
    #[error("the code host did not accept the token")]
    InvalidToken,
    /// The token (or the person) lacks a permission this call needs (403).
    #[error("the token does not have the permission this needs")]
    MissingScope,
    /// The organization enforces single sign-on and the token is not
    /// authorized for it. `authorization_url` is where to do it, when the
    /// host says.
    #[error("the organization requires the token to be authorized for single sign-on")]
    SsoRequired { authorization_url: Option<String> },
    /// The Azure DevOps organization does not exist.
    #[error("the organization was not found")]
    OrganizationNotFound,
    /// The address is not a server of this host.
    #[error("no code host answered at this address")]
    InstanceNotFound,
    /// It does not exist, or the token may not see it (404).
    #[error("not found")]
    NotFound,
    /// Too many requests. `retry_after_secs` is how long to wait, when the
    /// host says.
    #[error("the code host is limiting requests")]
    RateLimited { retry_after_secs: Option<i64> },
    /// No connection: the name did not resolve or the network is unreachable.
    #[error("there is no connection")]
    Offline,
    /// The request did not complete for another reason (a timeout, a refused
    /// connection, a certificate).
    #[error("the request did not complete: {detail}")]
    Network { detail: String },
    /// Any other status.
    #[error("the code host answered {status}")]
    Server { status: u16 },
    /// An answer the core cannot read.
    #[error("unexpected answer from the code host: {detail}")]
    InvalidResponse { detail: String },
    /// The host refused a write as it stands (400, 405, 406, 409, 422).
    #[error("the code host did not accept this")]
    Rejected { host_message: Option<String> },
    /// The tag or release name is taken.
    #[error("this name already exists")]
    AlreadyExists,
    /// A rule of the repository forbids it (a ruleset, a protected tag).
    #[error("a rule of the repository does not allow this")]
    BlockedByRule { host_message: Option<String> },
    /// Approving or requesting changes on the viewer's own pull request.
    #[error("you cannot review your own pull request")]
    OwnPullRequest,
    /// The source branch moved since the detail was read: read it again
    /// before merging.
    #[error("the pull request has new commits")]
    HeadChanged,
    /// This server cannot merge while bypassing the rules. Nothing was merged.
    #[error("this server cannot merge while bypassing the rules")]
    BypassUnsupported,
    /// The host accepted the merge and had not finished it when the core
    /// stopped waiting: read the pull request again later.
    #[error("the merge is still being processed")]
    MergeStillProcessing,
    /// The pull request went to the merge queue instead of being merged.
    #[error("the pull request was added to the merge queue")]
    MergeQueued,
    /// The person's role does not allow this setting.
    #[error("your role does not allow this")]
    NotAdmin,
    /// The repository's plan does not include this (branch protection of a
    /// private repository on a free plan).
    #[error("this needs a paid plan")]
    PlanRequired,
    /// The host answered OK and kept the old value.
    #[error("the code host did not apply this change")]
    NotApplied,
    /// The environment does not let who started the run approve it.
    #[error("you cannot approve a deployment you started")]
    SelfApprovalNotAllowed,
    /// The viewer is not a reviewer of the environment.
    #[error("you are not an approver of this environment")]
    NotAnApprover,
    /// This host does not have it (see
    /// [`CodeHostCapability`]).
    #[error("this code host does not support {capability:?}")]
    Unsupported { capability: CodeHostCapability },
    /// An argument no host would accept (a blank name, a path with `..`):
    /// nothing was sent.
    #[error("invalid argument: {detail}")]
    InvalidArgument { detail: String },
}

impl CodeHostError {
    pub(crate) fn invalid_response(detail: impl Into<String>) -> Self {
        Self::InvalidResponse {
            detail: detail.into(),
        }
    }

    pub(crate) fn invalid_argument(detail: impl Into<String>) -> Self {
        Self::InvalidArgument {
            detail: detail.into(),
        }
    }

    /// Nothing else of the account would work either (the token, the
    /// connection, the host's limits): a listing made of several calls stops
    /// instead of skipping one item.
    pub(crate) fn is_account_wide(&self) -> bool {
        matches!(
            self,
            Self::InvalidToken
                | Self::RateLimited { .. }
                | Self::Offline
                | Self::Network { .. }
                | Self::OrganizationNotFound
                | Self::InstanceNotFound
        )
    }
}

/// Whether nothing else of the account would work after `error` (the token,
/// the connection, the host's limits): a sync of several repositories should
/// stop instead of moving to the next one.
#[uniffi::export]
pub fn code_host_error_is_account_wide(error: CodeHostError) -> bool {
    error.is_account_wide()
}

pub(crate) type Result<T, E = CodeHostError> = std::result::Result<T, E>;
