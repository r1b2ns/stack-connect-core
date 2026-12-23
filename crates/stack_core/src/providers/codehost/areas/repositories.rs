//! The account's repositories, finding others, and starring, watching and
//! forking them.

use std::sync::Arc;
use std::time::Duration;

use super::unsupported;
use crate::audit::AuditBinding;
use crate::providers::codehost::error::{CodeHostError, Result};
use crate::providers::codehost::kind::CodeHostCapability;
use crate::providers::codehost::model::repository::{
    CodeContributor, CodeDiscoveredRepository, CodeDiscoveredRepositoryPage, CodeForkDestination,
    CodeForkReadiness, CodeForkRequest, CodeHostRepository, CodeHostWriteAccess,
    CodeRepositoryExtras, CodeRepositorySearchSort,
};
use crate::providers::codehost::model::CodeHostUser;

/// Before each look at a fork being created: a minute in all.
const FORK_DELAYS_SECS: [u64; 12] = [0, 1, 2, 2, 3, 3, 5, 5, 5, 10, 10, 15];

#[async_trait::async_trait]
pub(crate) trait RepositoriesApi: Send + Sync {
    async fn current_user(&self) -> Result<CodeHostUser>;

    async fn repositories(&self) -> Result<Vec<CodeHostRepository>>;

    async fn repository(&self, full_path: &str) -> Result<CodeHostRepository>;

    async fn write_access(&self, repository: &CodeHostRepository) -> CodeHostWriteAccess;

    async fn extras(&self, _repository: &CodeHostRepository) -> Result<CodeRepositoryExtras> {
        unsupported(CodeHostCapability::RepositoryExtras)
    }

    async fn starred(&self) -> Result<Vec<CodeDiscoveredRepository>> {
        unsupported(CodeHostCapability::Starring)
    }

    async fn set_starred(&self, _repository: &CodeHostRepository, _is_starred: bool) -> Result<()> {
        unsupported(CodeHostCapability::Starring)
    }

    /// `known`: where a host without a list of them (GitLab) looks.
    async fn watched(
        &self,
        _known: &[CodeHostRepository],
    ) -> Result<Vec<CodeDiscoveredRepository>> {
        unsupported(CodeHostCapability::Watching)
    }

    async fn set_watching(
        &self,
        _repository: &CodeHostRepository,
        _is_watching: bool,
    ) -> Result<()> {
        unsupported(CodeHostCapability::Watching)
    }

    async fn search(
        &self,
        _query: &str,
        _sort: CodeRepositorySearchSort,
        _cursor: Option<&str>,
    ) -> Result<CodeDiscoveredRepositoryPage> {
        unsupported(CodeHostCapability::RepositorySearch)
    }

    async fn contributors(&self, _repository: &CodeHostRepository) -> Result<Vec<CodeContributor>> {
        unsupported(CodeHostCapability::Contributors)
    }

    async fn fork_destinations(
        &self,
        repository: &CodeHostRepository,
    ) -> Result<Vec<CodeForkDestination>>;

    async fn fork(
        &self,
        repository: &CodeHostRepository,
        request: &CodeForkRequest,
    ) -> Result<CodeHostRepository>;

    async fn fork_readiness(&self, fork: &CodeHostRepository) -> Result<CodeForkReadiness>;
}

/// Looks at `fork` after each of `delays` until it exists. One still being
/// created at the end is returned as it is: the host finishes it later.
async fn wait_for_fork(
    api: &dyn RepositoriesApi,
    fork: CodeHostRepository,
    delays: impl IntoIterator<Item = Duration>,
) -> Result<CodeHostRepository> {
    for delay in delays {
        tokio::time::sleep(delay).await;
        match api.fork_readiness(&fork).await {
            Ok(CodeForkReadiness::Ready { repository }) => return Ok(repository),
            Ok(CodeForkReadiness::Creating) => {}
            Ok(CodeForkReadiness::Failed) => {
                return Err(CodeHostError::Rejected { host_message: None })
            }
            Err(
                error @ (CodeHostError::Rejected { .. }
                | CodeHostError::MissingScope
                | CodeHostError::InvalidToken),
            ) => return Err(error),
            // A hiccup while the host works: look again.
            Err(_) => {}
        }
    }
    Ok(fork)
}

/// The repositories of an account. Reached via
/// [`crate::CodeHostProvider::repositories`].
#[derive(uniffi::Object)]
pub struct CodeHostRepositories {
    api: Arc<dyn RepositoriesApi>,
    audit: AuditBinding,
}

impl CodeHostRepositories {
    pub(crate) fn new(api: Arc<dyn RepositoriesApi>, audit: AuditBinding) -> Arc<Self> {
        Arc::new(Self { api, audit })
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl CodeHostRepositories {
    /// Every repository the token reaches as a member, most recent activity
    /// first. Archived ones are left out.
    pub async fn list(&self) -> Result<Vec<CodeHostRepository>, CodeHostError> {
        self.audit
            .run("code_repositories.list", self.api.repositories())
            .await
    }

    /// The repository at `full_path`: `owner/name` on GitHub,
    /// `group/subgroup/name` on GitLab, `organization/project/name` on Azure
    /// DevOps.
    ///
    /// # Errors
    /// [`CodeHostError::NotFound`] when there is none, the token cannot see
    /// it, or the path has another shape.
    pub async fn find(&self, full_path: String) -> Result<CodeHostRepository, CodeHostError> {
        self.audit
            .run("code_repositories.find", self.api.repository(&full_path))
            .await
    }

    /// Whether the token can write to the repository, as far as the host says
    /// before trying. Never fails: what cannot be told is
    /// [`CodeHostWriteAccess::Unknown`].
    pub async fn write_access(&self, repository: CodeHostRepository) -> CodeHostWriteAccess {
        self.audit
            .run("code_repositories.write_access", async {
                Ok::<_, CodeHostError>(self.api.write_access(&repository).await)
            })
            .await
            .unwrap_or(CodeHostWriteAccess::Unknown)
    }

    /// Stars, forks, license and the rest of a repository's page.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn extras(
        &self,
        repository: CodeHostRepository,
    ) -> Result<CodeRepositoryExtras, CodeHostError> {
        self.audit
            .run("code_repositories.extras", self.api.extras(&repository))
            .await
    }

    /// The repositories the user starred: at most 300.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn starred(&self) -> Result<Vec<CodeDiscoveredRepository>, CodeHostError> {
        self.audit
            .run("code_repositories.starred", self.api.starred())
            .await
    }

    /// Stars a repository, or takes the star back.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn set_starred(
        &self,
        repository: CodeHostRepository,
        is_starred: bool,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_repositories.set_starred",
                self.api.set_starred(&repository, is_starred),
            )
            .await
    }

    /// The repositories the user watches: at most 300 on GitHub. GitLab has no
    /// such list and looks among `known`.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn watched(
        &self,
        known: Vec<CodeHostRepository>,
    ) -> Result<Vec<CodeDiscoveredRepository>, CodeHostError> {
        self.audit
            .run("code_repositories.watched", self.api.watched(&known))
            .await
    }

    /// Watches every activity of a repository, or goes back to the default.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn set_watching(
        &self,
        repository: CodeHostRepository,
        is_watching: bool,
    ) -> Result<(), CodeHostError> {
        self.audit
            .run(
                "code_repositories.set_watching",
                self.api.set_watching(&repository, is_watching),
            )
            .await
    }

    /// Searches every repository of the host, 30 per page. GitHub allows 30
    /// searches a minute.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn search(
        &self,
        query: String,
        sort: CodeRepositorySearchSort,
        cursor: Option<String>,
    ) -> Result<CodeDiscoveredRepositoryPage, CodeHostError> {
        self.audit
            .run(
                "code_repositories.search",
                self.api.search(&query, sort, cursor.as_deref()),
            )
            .await
    }

    /// The 30 people with the most commits.
    ///
    /// # Errors
    /// [`CodeHostError::Unsupported`] on Azure DevOps.
    pub async fn contributors(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodeContributor>, CodeHostError> {
        self.audit
            .run(
                "code_repositories.contributors",
                self.api.contributors(&repository),
            )
            .await
    }

    /// Where the user can fork a repository to, their own account first. On
    /// Azure DevOps, the projects of the organization.
    pub async fn fork_destinations(
        &self,
        repository: CodeHostRepository,
    ) -> Result<Vec<CodeForkDestination>, CodeHostError> {
        self.audit
            .run(
                "code_repositories.fork_destinations",
                self.api.fork_destinations(&repository),
            )
            .await
    }

    /// Asks for a fork and returns it at once: the host copies the contents
    /// afterwards. Follow it with [`Self::wait_for_fork`].
    pub async fn fork(
        &self,
        repository: CodeHostRepository,
        request: CodeForkRequest,
    ) -> Result<CodeHostRepository, CodeHostError> {
        self.audit
            .run(
                "code_repositories.fork",
                self.api.fork(&repository, &request),
            )
            .await
    }

    /// Whether a fork is ready to open.
    pub async fn fork_readiness(
        &self,
        fork: CodeHostRepository,
    ) -> Result<CodeForkReadiness, CodeHostError> {
        self.audit
            .run(
                "code_repositories.fork_readiness",
                self.api.fork_readiness(&fork),
            )
            .await
    }

    /// Waits up to a minute for a fork to be ready and returns it as the host
    /// then describes it. One still being created is returned as given.
    ///
    /// # Errors
    /// [`CodeHostError::Rejected`] when the host gave up on it.
    pub async fn wait_for_fork(
        &self,
        fork: CodeHostRepository,
    ) -> Result<CodeHostRepository, CodeHostError> {
        self.audit
            .run(
                "code_repositories.wait_for_fork",
                wait_for_fork(
                    self.api.as_ref(),
                    fork,
                    FORK_DELAYS_SECS.map(Duration::from_secs),
                ),
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::providers::codehost::model::repository::testing::repository;

    /// Answers `fork_readiness` with a script, last answer first.
    struct Forks(Mutex<Vec<Result<CodeForkReadiness>>>);

    impl Forks {
        fn new(mut answers: Vec<Result<CodeForkReadiness>>) -> Self {
            answers.reverse();
            Self(Mutex::new(answers))
        }

        fn left(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    #[async_trait::async_trait]
    impl RepositoriesApi for Forks {
        async fn current_user(&self) -> Result<CodeHostUser> {
            Err(CodeHostError::NotFound)
        }
        async fn repositories(&self) -> Result<Vec<CodeHostRepository>> {
            Ok(Vec::new())
        }
        async fn repository(&self, _full_path: &str) -> Result<CodeHostRepository> {
            Err(CodeHostError::NotFound)
        }
        async fn write_access(&self, _repository: &CodeHostRepository) -> CodeHostWriteAccess {
            CodeHostWriteAccess::Unknown
        }
        async fn fork_destinations(
            &self,
            _repository: &CodeHostRepository,
        ) -> Result<Vec<CodeForkDestination>> {
            Ok(Vec::new())
        }
        async fn fork(
            &self,
            repository: &CodeHostRepository,
            _request: &CodeForkRequest,
        ) -> Result<CodeHostRepository> {
            Ok(repository.clone())
        }
        async fn fork_readiness(&self, _fork: &CodeHostRepository) -> Result<CodeForkReadiness> {
            self.0
                .lock()
                .unwrap()
                .pop()
                .unwrap_or(Ok(CodeForkReadiness::Creating))
        }
    }

    async fn wait(answers: Vec<Result<CodeForkReadiness>>) -> (Result<CodeHostRepository>, usize) {
        let forks = Forks::new(answers);
        let result = wait_for_fork(&forks, repository("aurora/notes"), [Duration::ZERO; 3]).await;
        (result, forks.left())
    }

    #[tokio::test]
    async fn a_fork_is_followed_past_hiccups_until_it_is_ready() {
        let ready = CodeHostRepository {
            default_branch: Some("develop".into()),
            ..repository("aurora/notes")
        };
        let (result, _) = wait(vec![
            Ok(CodeForkReadiness::Creating),
            Err(CodeHostError::Server { status: 502 }),
            Ok(CodeForkReadiness::Ready {
                repository: ready.clone(),
            }),
        ])
        .await;
        assert_eq!(result, Ok(ready));
    }

    #[tokio::test]
    async fn a_failed_fork_and_a_refusal_end_the_wait() {
        let (failed, left) = wait(vec![
            Ok(CodeForkReadiness::Failed),
            Ok(CodeForkReadiness::Creating),
        ])
        .await;
        assert_eq!(failed, Err(CodeHostError::Rejected { host_message: None }));
        assert_eq!(left, 1);

        let (refused, _) = wait(vec![Err(CodeHostError::MissingScope)]).await;
        assert_eq!(refused, Err(CodeHostError::MissingScope));
    }

    #[tokio::test]
    async fn a_fork_still_being_created_is_returned_as_given() {
        let (result, _) = wait(vec![]).await;
        assert_eq!(result, Ok(repository("aurora/notes")));
    }

    #[tokio::test]
    async fn what_a_host_lacks_says_which_capability() {
        let host = Forks::new(vec![]);
        assert_eq!(
            host.starred().await,
            Err(CodeHostError::Unsupported {
                capability: CodeHostCapability::Starring
            })
        );
        assert_eq!(
            host.extras(&repository("aurora/notes")).await,
            Err(CodeHostError::Unsupported {
                capability: CodeHostCapability::RepositoryExtras
            })
        );
    }
}
