//! Public backup contract. Filesystem pins and private history stay in the daemon.
use super::{OperationSnapshot, RelativePath, Revision, RootId, TargetId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProfileId(pub String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Account {
    Github {
        user_id: u64,
        owner_id: u64,
        login: String,
        context: Option<String>,
    },
    Generic {
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Transport {
    GithubCli,
    Https,
    Ssh { agent: String },
    Isolated { grant: Grant },
    Local,
}

/// A replacement signer or authority needs a new generation. Ordinary renewal
/// preserves the identity. IDs never contain paths, tokens or private keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub generation: u64,
    pub git: GitIdentity,
    pub api: Option<GithubAuthority>,
    pub create: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum GitIdentity {
    GithubHttps,
    Ssh { key_id: String, host_key: String },
    Https { credential_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum GithubAuthority {
    App {
        app_id: u64,
        installation_id: u64,
        signer_id: String,
    },
    Container {
        account_id: u64,
        session_id: String,
    },
    PrivateGh {
        account_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub profile_id: ProfileId,
    pub revision: Revision,
    pub label: String,
    pub host: String,
    pub owner: String,
    pub account: Account,
    pub transport: Transport,
    pub byte_limit: u64,
}

pub const GITHUB_FILE_LIMIT: u64 = 100 * 1024 * 1024;

/// Only canonical GitHub Cloud names may select a managed API authority.
/// Do not reinterpret a generic Git profile as a GitHub installation.
pub fn github_host(host: &str) -> bool {
    host == "github.com"
        || host.strip_suffix(".ghe.com").is_some_and(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

impl Profile {
    pub fn github_ssh_login(&self) -> &str {
        // Preserve the exact login of version 1 agent-backed profiles.
        // Tenant-specific logins belong to explicitly isolated GitHub grants.
        if matches!(self.transport, Transport::Isolated { .. })
            && matches!(self.account, Account::Github { .. })
        {
            self.host.strip_suffix(".ghe.com").unwrap_or("git")
        } else {
            "git"
        }
    }

    pub fn effective_byte_limit(&self) -> u64 {
        if self.host.eq_ignore_ascii_case("github.com")
            || (matches!(self.transport, Transport::Isolated { .. })
                && matches!(self.account, Account::Github { .. })
                && github_host(&self.host))
        {
            self.byte_limit.min(GITHUB_FILE_LIMIT)
        } else {
            self.byte_limit
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum SourceMode {
    /// Previously issued consent only covered outbound copies.
    Backup,
    /// The user reviewed changes arriving from all selected branches.
    Sync,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub source_id: RootId,
    pub label: String,
    pub path: String,
    pub mode: SourceMode,
    pub exclusions: Vec<RelativePath>,
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Role {
    Primary,
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Location {
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessPolicy {
    pub private: bool,
    pub reviewed: bool,
    pub readers: Vec<String>,
    pub incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub binding_id: TargetId,
    pub source_id: RootId,
    pub profile_id: ProfileId,
    pub profile_revision: Revision,
    pub revision: Revision,
    pub role: Role,
    pub location: Location,
    pub owner: String,
    pub access: AccessPolicy,
    pub remote_id: Option<u64>,
    pub device_ref: String,
}

/// Stable reason codes only. No raw provider or filesystem error payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum BackupError {
    Unsupported,
    Invalid,
    Capacity,
    Stale,
    Conflict,
    Unavailable,
    MonitoringUnavailable,
    BranchMissing,
    BranchRewritten,
    Unauthorized,
    IdentityMismatch,
    AccessDenied,
    SignInRequired,
    NotEmpty,
    Collision,
    Unverified,
    UnsafePath,
    Io,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub profile_id: ProfileId,
    pub role: Role,
    pub location: Option<Location>,
    pub reviewed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum Change {
    Profile(Box<Profile>),
    Add {
        label: String,
        path: String,
        exclusions: Vec<RelativePath>,
        destinations: Vec<Destination>,
    },
    Synchronize {
        label: String,
        path: String,
        exclusions: Vec<RelativePath>,
        destinations: Vec<Destination>,
    },
    Upgrade {
        source_id: RootId,
    },
    Rebind {
        source_id: RootId,
        destinations: Vec<Destination>,
    },
    Exclusions {
        source_id: RootId,
        exclusions: Vec<RelativePath>,
    },
    Pause {
        source_id: RootId,
    },
    Resume {
        source_id: RootId,
    },
    Detach {
        source_id: RootId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationCategory {
    Destination,
    Folder,
}

impl Change {
    pub fn category(&self) -> ConfirmationCategory {
        match self {
            Self::Profile(_) => ConfirmationCategory::Destination,
            _ => ConfirmationCategory::Folder,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
    /// Absent on restore requests and pre-category operation receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<ConfirmationCategory>,
    pub preview_id: String,
    pub expected_revision: Revision,
    pub history: bool,
    pub access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub preview_id: String,
    pub revision: Revision,
    pub sources: Vec<Source>,
    pub profiles: Vec<Profile>,
    pub bindings: Vec<Binding>,
    pub effects: Vec<String>,
    pub exposure: Vec<ExposureSummary>,
    pub included: u64,
    pub bytes: u64,
    pub excluded: u64,
    pub held: u64,
    pub history: bool,
    pub access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExposureSummary {
    pub source_id: RootId,
    pub first: String,
    pub tip: String,
    pub bytes: u64,
    pub paths: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageCursor {
    pub revision: Revision,
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detail {
    pub source_id: RootId,
    pub path: RelativePath,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetailPage {
    pub entries: Vec<Detail>,
    pub next: Option<PageCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum BackupCommand {
    Sync(Box<SyncCommand>),
    Files(Box<FileCommand>),
    ListProfiles,
    ListSources,
    Preview(Change),
    Confirm(Confirmation),
    Details {
        preview_id: String,
        cursor: Option<PageCursor>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum BackupReply {
    Sync(serde_json::Value),
    Files(serde_json::Value),
    Profiles(Vec<Profile>),
    Sources(Vec<Source>),
    Preview(Box<Preview>),
    Operation(OperationSnapshot),
    Details(DetailPage),
    Error(BackupError),
}

/// Administrative sync requests. A decision is bound to the exact preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum SyncCommand {
    /// Without a path, enumerate immutable local saves newest first.
    /// A version is an opaque per-source save ID, never a caller-supplied Git ref.
    Pending {
        source_id: RootId,
        path: Option<RelativePath>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        #[serde(default)]
        byte_offset: u64,
    },
    Inspect {
        #[serde(default)]
        archived: bool,
        source_id: RootId,
        path: Option<RelativePath>,
        #[serde(default)]
        preview_id: Option<String>,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        byte_offset: u64,
        #[serde(default)]
        tip: Option<String>,
    },
    Decide {
        source_id: RootId,
        preview_id: String,
        decline: bool,
        proposal: Option<String>,
        resolutions: Vec<FileResolution>,
    },
    Refresh {
        source_id: RootId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileResolution {
    pub path: RelativePath,
    /// Delete requests a deletion. A missing field must never imply deletion.
    pub result: ResolutionValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum ResolutionValue {
    File {
        file: String,
        sha256: String,
        executable: bool,
    },
    Delete,
    Write {
        contents: Vec<u8>,
        executable: bool,
    },
}

pub const MAX_PAGE_BYTES: usize = 256 * 1024;
impl DetailPage {
    pub fn new(
        revision: Revision,
        entries: &[Detail],
        cursor: Option<PageCursor>,
    ) -> Result<Self, BackupError> {
        let offset = match cursor {
            None => 0,
            Some(c) if c.revision == revision && c.offset < entries.len() => c.offset,
            Some(_) => return Err(BackupError::Stale),
        };
        // Include the worst possible cursor and separators in the byte budget.
        let mut page = Self {
            entries: vec![],
            next: Some(PageCursor {
                revision,
                offset: entries.len(),
            }),
        };
        let mut bytes = serde_json::to_vec(&page)
            .map_err(|_| BackupError::Invalid)?
            .len();
        for entry in entries[offset..].iter().take(100) {
            bytes += serde_json::to_vec(entry)
                .map_err(|_| BackupError::Invalid)?
                .len()
                + 1;
            if bytes > MAX_PAGE_BYTES {
                if page.entries.is_empty() {
                    return Err(BackupError::Capacity);
                }
                break;
            }
            page.entries.push(entry.clone());
        }
        let offset = offset + page.entries.len();
        page.next = (offset < entries.len()).then_some(PageCursor { revision, offset });
        Ok(page)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    Idle,
    Pending,
    RemoteHistory,
    RecreateBranch,
    Import,
    Conflict,
    Deletion,
    Declined,
}
impl SyncStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Idle => "Two-way sync",
            Self::Pending => "Sync pending",
            Self::RemoteHistory => "Review incoming history",
            Self::RecreateBranch => "Review branch creation",
            Self::Import => "Review overlapping files",
            Self::Conflict => "Resolve conflicting edits",
            Self::Deletion => "Review incoming deletions",
            Self::Declined => "Changes declined",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSave {
    /// Opaque version accepted by the pending inspection command.
    pub version: String,
    pub saved_at: Option<u64>,
    pub held: Option<usize>,
    pub excluded: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<SyncStatus>,
    /// Private capture awaiting reconciliation. Commit evidence stays separate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_save: Option<PendingSave>,
    pub label: String,
    pub commit: Option<String>,
    pub saved_at: Option<u64>,
    pub pending: bool,
    pub held: usize,
    pub excluded: Option<u64>,
    pub problem: Option<BackupError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub source: RootId,
    pub target: Option<TargetId>,
    pub version: Option<String>,
    pub path: Option<RelativePath>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum FileCommand {
    Issues {
        source: RootId,
        cursor: Option<String>,
    },
    History {
        selection: Selection,
        cursor: Option<String>,
    },
    Compare {
        selection: Selection,
        other: String,
        cursor: Option<String>,
    },
    Extract {
        selection: Selection,
        directory: String,
    },
    Export {
        source: RootId,
        target: TargetId,
        file: String,
    },
    PreviewRestore(Selection),
    RestorePage {
        selection: Selection,
        cursor: String,
    },
    ApplyRestore(Confirmation),
}
