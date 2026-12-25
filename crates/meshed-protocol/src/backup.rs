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
    Local,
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

impl Profile {
    pub fn effective_byte_limit(&self) -> u64 {
        if self.host.eq_ignore_ascii_case("github.com") {
            self.byte_limit.min(GITHUB_FILE_LIMIT)
        } else {
            self.byte_limit
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum SourceMode {
    Backup,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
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
    Files(serde_json::Value),
    Profiles(Vec<Profile>),
    Sources(Vec<Source>),
    Preview(Box<Preview>),
    Operation(OperationSnapshot),
    Details(DetailPage),
    Error(BackupError),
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
pub struct BackupStatus {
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
