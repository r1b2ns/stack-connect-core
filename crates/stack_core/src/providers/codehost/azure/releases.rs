//! Azure Repos has no releases: what it calls a release is a deployment.

use super::AzureDevOps;
use crate::providers::codehost::areas::releases::ReleasesApi;

#[async_trait::async_trait]
impl ReleasesApi for AzureDevOps {}
