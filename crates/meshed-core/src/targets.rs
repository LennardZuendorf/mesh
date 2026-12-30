use crate::{Config, OperationContext, Repository};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct TargetSpec {
    pub id: String,
    pub url: String,
    pub target_ref: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryFailure {
    PushFailed,
    VerificationFailed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    NotAttempted,
    Verified { sha: String },
    Failed { reason: DeliveryFailure },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetResult {
    pub id: String,
    pub fetched: Option<String>,
    pub fetch_failed: bool,
    pub integrated: bool,
    pub delivery: Delivery,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    FetchFailed,
    ReconciliationFailed,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetOutcome {
    Published,
    Partial,
    Blocked { reason: BlockReason },
    DryRun,
    Skipped,
}
#[derive(Debug)]
pub struct TargetSyncReport {
    pub outcome: TargetOutcome,
    pub targets: Vec<TargetResult>,
    pub head: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPhase {
    Fetching,
    Committing,
    Integrating,
    Pushing,
    Verifying,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryIdentity {
    pub canonical_root: std::path::PathBuf,
    pub common_dir: std::path::PathBuf,
}
pub async fn inspect_repository_identity(
    config: &Config,
    repository: &Repository,
    state_dir: &Path,
    lease: &crate::LockGuard,
    context: &OperationContext,
) -> Result<RepositoryIdentity, String> {
    crate::legacy::inspect_identity(config, repository, state_dir, lease, context).await
}
pub struct TargetSyncConfig<'a> {
    pub admitted: &'a RepositoryIdentity,
    pub lease: &'a crate::LockGuard,
    pub config: &'a Config,
    pub repository: &'a Repository,
    pub state_dir: &'a Path,
    pub log_dir: &'a Path,
    pub dry_run: bool,
    pub context: &'a OperationContext,
    pub emit: &'a mut (dyn FnMut(&str) + Send),
    pub phase: &'a mut (dyn FnMut(TargetPhase) + Send),
    pub targets: Vec<TargetSpec>,
}
pub async fn reconcile_targets(config: TargetSyncConfig<'_>) -> Result<TargetSyncReport, String> {
    crate::legacy::reconcile_ordered(config).await
}

pub fn targets_from_v1(repository: &Repository) -> Result<Vec<TargetSpec>, String> {
    ["origin", "mirror"]
        .into_iter()
        .map(|name| {
            let mut matches = repository
                .remotes
                .iter()
                .filter(|remote| remote.name == name);
            let remote = matches.next().ok_or("Missing legacy remote")?;
            if matches.next().is_some() {
                return Err("Duplicate legacy remote".into());
            }
            Ok(TargetSpec {
                id: name.into(),
                url: remote.url.clone(),
                target_ref: format!("refs/heads/{}", repository.branch),
            })
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct TargetValidationSpec {
    pub id: String,
    pub url: String,
    pub target_ref: String,
    pub checkpoint_namespace: String,
}
#[derive(Debug, Clone)]
pub struct TargetValidationEvidence {
    pub id: String,
    pub advertised_sha: String,
}
#[derive(Debug, Clone)]
pub struct TargetValidationReport {
    pub head: String,
    pub clean: bool,
    pub canonical_root: std::path::PathBuf,
    pub common_dir: std::path::PathBuf,
    pub targets: Vec<TargetValidationEvidence>,
}
/// Legacy targets carry URLs, without a reviewed binding or credential grant.
/// Reject the entire preview before consulting Git, even for mixed lists.
pub fn require_local_preview(targets: &[TargetValidationSpec]) -> Result<(), String> {
    if targets.iter().any(|t| !Path::new(&t.url).is_absolute()) {
        return Err("Connected previews require reviewed destination grants".into());
    }
    Ok(())
}

pub async fn validate_targets(
    config: &Config,
    repository: &Repository,
    state_dir: &Path,
    lease: &crate::LockGuard,
    context: &OperationContext,
    targets: &[TargetValidationSpec],
) -> Result<TargetValidationReport, String> {
    require_local_preview(targets)?;
    crate::legacy::validate_ordered(config, repository, state_dir, lease, context, targets).await
}

fn valid_ref(name: &str) -> bool {
    name.len() <= 512
        && name.starts_with("refs/")
        && !name.ends_with(['/', '.'])
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains("//")
        && !name
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.ends_with(".lock"))
        && !name
            .bytes()
            .any(|b| b <= 32 || b == 127 || b"~^:?*[\\".contains(&b))
}
pub fn validate_checkpoint_namespace(namespace: &str) -> Result<(), String> {
    if valid_ref(namespace) {
        Ok(())
    } else {
        Err("Invalid target namespace".into())
    }
}
pub fn validate_target_fields(id: &str, url: &str, target_ref: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
    {
        return Err("Invalid target ID".into());
    }
    if !target_ref.starts_with("refs/heads/") || !valid_ref(target_ref) {
        return Err("Invalid target ref".into());
    }
    let scp = url
        .split_once('@')
        .and_then(|(user, rest)| rest.split_once(':').map(|(host, path)| (user, host, path)))
        .is_some_and(|(user, host, path)| {
            !user.is_empty()
                && !host.is_empty()
                && !path.is_empty()
                && user
                    .chars()
                    .chain(host.chars())
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        });
    if url.len() > 4096
        || url.contains(['\0', '\n', '\r'])
        || !(url.starts_with('/')
            || url.starts_with("https://")
            || url.starts_with("ssh://")
            || scp)
    {
        return Err("Invalid target URL".into());
    }
    if url.starts_with("https://") || url.starts_with("ssh://") {
        let parsed = url::Url::parse(url).map_err(|_| "Invalid target URL")?;
        if parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || (url.starts_with("https://") && !parsed.username().is_empty())
        {
            return Err("Credentials in target URL are unsupported".into());
        }
    }
    Ok(())
}
