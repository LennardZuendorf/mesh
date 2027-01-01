//! File backups always use the authenticated daemon's explicit backup verbs.
use crate::{
    args::{
        Action, Connection, decimal, operation_id, repository_id, retry_key, seconds,
        valid_operation,
    },
    daemon::{api_error, client_error, connect, request},
    output::{Failure, Record},
};
use clap::{Args, Subcommand};
use meshed_client::RequestError;
use meshed_protocol::{
    ApiErrorV1, ClientFrameV1, CommandResultV1, CommandV1, MAX_FRAME_SIZE, RelativePath, Revision,
    RootId, backup::*,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::Instant;

mod wizard;

#[derive(Debug, PartialEq, Eq)]
enum Input {
    Command(Box<CommandV1>),
    Setup(Box<wizard::GithubSetup>),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BackupAction {
    input: Input,
    pub key: Option<String>,
    timeout: u64,
    selected: Option<String>,
}

pub(crate) fn action(command: BackupCommand, key: Option<String>, timeout: u64) -> Action {
    Action::Backup(BackupAction {
        input: Input::Command(Box::new(CommandV1::Backup(command))),
        key,
        timeout,
        selected: None,
    })
}

#[derive(Args)]
pub(crate) struct Options {
    #[command(flatten)]
    connection: Connection,
    /// Response budget in seconds
    #[arg(long,default_value_t=300,value_parser=seconds)]
    timeout: u64,
}

#[derive(Args)]
pub(crate) struct Confirm {
    #[command(flatten)]
    options: Options,
    /// ID of the exact reviewed preview
    #[arg(long,value_parser=operation_id)]
    preview: String,
    /// Registry revision shown in that preview
    #[arg(long,value_parser=decimal)]
    revision: u64,
    /// Unique non-secret retry key. Repeat only with identical arguments
    #[arg(long,value_parser=retry_key)]
    key: String,
    /// Accept the reviewed owner, readers and access policy
    #[arg(long)]
    access: bool,
    /// Accept sharing retained history, including deleted and newly excluded paths
    #[arg(long)]
    history: bool,
}

#[derive(Subcommand)]
pub(crate) enum Destinations {
    /// Show saved destinations and accounts
    List(Options),
    /// Set up a GitHub App, dedicated container login or dedicated SSH key
    #[command(
        after_help = r#"Example: mesh destination setup home --runtime "$RUNTIME"
Defaults to github.com. Use --host example.ghe.com for Enterprise Cloud. Supply public references only.
For an App, supply --owner, --method app, --app-id, --installation-id and --signer-id.
For container gh on github.com only, supply --owner, --method container and either --image or --session-id and --account-id.
For SSH, use --method ssh --key-id DIGEST --host-key DIGEST and --api-method app with the App options above.
Setup verifies API identity and returns a preview. Use destination apply to approve it.
Advanced import uses mesh destination preview NAME --owner OWNER --grant-file FILE --runtime "$RUNTIME"."#
    )]
    Setup {
        #[command(flatten)]
        setup: wizard::GithubSetup,
        #[command(flatten)]
        options: Options,
    },
    /// Review local storage or import an advanced grant file. Use the same ID to review an edit
    #[command(
        after_help = r#"Example: mesh destination preview home --owner alex --grant-file grant.json --runtime "$RUNTIME""#
    )]
    Preview {
        /// Destination ID (lowercase letters, digits, hyphens or underscores)
        #[arg(value_parser=repository_id)]
        name: String,
        #[arg(long)]
        label: Option<String>,
        /// GitHub login or organization, or reviewed server owner
        #[arg(long, required_unless_present = "local")]
        owner: Option<String>,
        /// Defaults to github.com, or localhost for --local. Generic hosts can include a port
        #[arg(long, conflicts_with = "local")]
        host: Option<String>,
        /// JSON with non-secret Mesh grant references for App, container gh, SSH or HTTPS
        #[arg(long, conflicts_with_all=["local","context","ssh_agent"])]
        grant_file: Option<PathBuf>,
        /// Legacy context. Use destination setup or --grant-file for new sync destinations
        #[arg(long, conflicts_with_all=["local","account"])]
        context: Option<String>,
        /// Legacy agent. New SSH destinations require a dedicated --grant-file
        #[arg(long, conflicts_with = "local")]
        ssh_agent: Option<String>,
        /// Generic Git account for a dedicated HTTPS or SSH grant
        #[arg(long, requires = "host")]
        account: Option<String>,
        /// Use explicitly selected local storage under the current account
        #[arg(long)]
        local: bool,
        /// Maximum bytes per file. GitHub.com permits up to 100 MiB
        #[arg(long,default_value_t=GITHUB_FILE_LIMIT,value_parser=clap::value_parser!(u64).range(1..))]
        byte_limit: u64,
        #[command(flatten)]
        options: Options,
    },
    /// Save a reviewed destination or update
    Apply(Confirm),
}

#[derive(Args)]
pub(crate) struct Targets {
    /// Reusable destination ID or ID=LOCATION
    #[arg(long)]
    primary: String,
    /// Additional ID or ID=LOCATION. Repeat in reconciliation order
    #[arg(long)]
    copy: Vec<String>,
    /// Confirm prior review of owner and policy for explicitly selected storage
    #[arg(long)]
    reviewed_access: bool,
    #[command(flatten)]
    options: Options,
}

#[derive(Args)]
pub(crate) struct Selection {
    /// Source ID from mesh sync list
    #[arg(value_parser=repository_id)]
    source: String,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand)]
pub(crate) enum Backups {
    /// List file sources and IDs
    List(Options),
    /// Review access and incoming changes without creating storage or changing the folder
    #[command(
        after_help = r#"Example: mesh sync preview "$HOME/Notes" --primary home --exclude cache --runtime "$RUNTIME""#
    )]
    Preview {
        path: PathBuf,
        #[arg(long)]
        label: Option<String>,
        /// Relative path to omit, including its subtree. Repeat as needed
        #[arg(long)]
        exclude: Vec<PathBuf>,
        #[command(flatten)]
        targets: Targets,
    },
    /// Review incoming edits and deletions before upgrading an existing file backup
    Upgrade(Selection),
    /// Poll all configured branches, including when no local files changed
    Refresh(Selection),
    /// Inspect unresolved changes. Select a path to retrieve the base and both sides
    Review {
        #[command(flatten)]
        selection: Selection,
        #[arg(long)]
        path: Option<PathBuf>,
        /// Review ID required to continue a page or byte range
        #[arg(long)]
        preview: Option<String>,
        #[arg(long, requires = "preview")]
        offset: Option<usize>,
        #[arg(long, requires_all=["preview","path"])]
        byte_offset: Option<u64>,
        /// List stale proposals, or read one with --preview VERSION --path PATH
        #[arg(long, conflicts_with = "tip")]
        archived: bool,
        /// Select an incoming tip when inspecting multiple histories
        #[arg(long, requires = "path")]
        tip: Option<String>,
    },
    /// List local saves or read a file from a saved version, even offline
    #[command(after_help = r#"Example: mesh sync pending notes --runtime "$RUNTIME"
Read a saved file with mesh sync pending notes --version "$VERSION" --path draft --runtime "$RUNTIME".
Omit --version to inspect the active pending save. Use the returned version for subsequent byte ranges.
For a held path, retained bytes come from the prior commit. Run mesh sync issues notes --runtime "$RUNTIME" to check held paths."#)]
    Pending {
        #[command(flatten)]
        selection: Selection,
        /// Continue a previous listing using its next cursor
        #[arg(long, conflicts_with = "path")]
        cursor: Option<String>,
        /// Read this relative file instead of listing saves
        #[arg(long)]
        path: Option<PathBuf>,
        /// Exact version ID from the listing
        #[arg(long, requires = "path")]
        version: Option<String>,
        /// Resume at this byte with the same version
        #[arg(long, requires = "path")]
        byte_offset: Option<u64>,
    },
    /// Stage a JSON array of resolutions for later inspection and confirmation
    Propose {
        #[command(flatten)]
        selection: Selection,
        #[arg(long)]
        preview: String,
        #[arg(long,value_parser=retry_key)]
        key: String,
        #[arg(long)]
        resolutions: PathBuf,
    },
    /// Confirm or decline exact incoming changes
    Decide {
        #[command(flatten)]
        selection: Selection,
        #[arg(long)]
        preview: String,
        #[arg(long, value_parser=retry_key)]
        key: String,
        #[arg(long, conflicts_with = "proposal")]
        decline: bool,
        #[arg(long)]
        proposal: Option<String>,
    },
    /// Preview the complete new set of locations, including retained copies
    Rebind {
        #[arg(value_parser=repository_id)]
        source: String,
        #[command(flatten)]
        targets: Targets,
    },
    /// Preview replacing all explicit exclusions without erasing backup history
    #[command(
        after_help = r#"Example: mesh backup exclusions notes --exclude cache --exclude tools/repo --runtime "$RUNTIME""#
    )]
    Exclusions {
        #[command(flatten)]
        selection: Selection,
        /// Relative path to omit. Repeat for every exclusion to keep
        #[arg(long, required_unless_present = "clear")]
        exclude: Vec<PathBuf>,
        /// Remove all explicit exclusions. Ignored files remain ignored
        #[arg(long, conflicts_with = "exclude")]
        clear: bool,
    },
    /// Preview pausing local saves and delivery
    Pause(Selection),
    /// Preview resuming saves and delivery
    Resume(Selection),
    /// Preview removing a source while keeping stored history
    Detach(Selection),
    /// Show incoming edits, deletions, exclusions, held paths and history
    Details {
        #[arg(long,value_parser=operation_id)]
        preview: String,
        #[arg(long,value_parser=decimal,requires="offset")]
        revision: Option<u64>,
        #[arg(long, requires = "revision")]
        offset: Option<usize>,
        #[command(flatten)]
        options: Options,
    },
    /// Enable backup or confirm the exact change in a reviewed preview
    #[command(
        after_help = r#"Example: mesh sync enable --preview "$ID" --revision "$REV" --key "$KEY" --access --runtime "$RUNTIME""#
    )]
    Enable(Confirm),
    /// Inspect local saves and independent verification for one or all backups
    Status {
        #[arg(value_parser=repository_id)]
        source: Option<String>,
        #[command(flatten)]
        options: Options,
    },
    #[command(flatten)]
    Files(crate::files::Files),
}
type Parsed = Result<(Connection, Action), &'static str>;

impl Options {
    fn with(self, command: BackupCommand) -> (Connection, Action) {
        (self.connection, action(command, None, self.timeout))
    }
}
impl Confirm {
    fn split(self, category: ConfirmationCategory) -> (Connection, Action) {
        let command = BackupCommand::Confirm(Confirmation {
            category: Some(category),
            preview_id: self.preview,
            expected_revision: Revision(self.revision),
            access: self.access,
            history: self.history,
        });
        (
            self.options.connection,
            action(command, Some(self.key), self.options.timeout),
        )
    }
}

impl Destinations {
    pub(crate) fn into_action(self) -> Parsed {
        Ok(match self {
            Self::List(o) => o.with(BackupCommand::ListProfiles),
            Self::Apply(c) => c.split(ConfirmationCategory::Destination),
            Self::Setup { setup, options } => {
                let setup = setup.prepare(options.connection.json)?;
                (
                    options.connection,
                    Action::Backup(BackupAction {
                        input: Input::Setup(Box::new(setup)),
                        key: None,
                        timeout: options.timeout,
                        selected: None,
                    }),
                )
            }
            Self::Preview {
                name,
                label,
                owner,
                host,
                context,
                grant_file,
                ssh_agent,
                account,
                local,
                byte_limit,
                options,
            } => {
                let (owner, host, account, transport) = if local {
                    let user = meshed_core::backup::local_user().ok_or("Missing local account.")?;
                    (
                        owner.unwrap_or_else(|| user.clone()),
                        "localhost".to_owned(),
                        Account::Generic { name: user },
                        Transport::Local,
                    )
                } else {
                    let account = match account {
                        Some(name) => Account::Generic { name },
                        None => Account::Github {
                            user_id: 0,
                            owner_id: 0,
                            login: String::new(),
                            context,
                        },
                    };
                    let transport = if let Some(path) = grant_file {
                        let bytes = meshed_core::config::read_regular_bounded(&path, 16384)
                            .map_err(|_| "Cannot read grant file.")?;
                        let grant = serde_json::from_slice(&bytes)
                            .map_err(|_| "Invalid Mesh grant references.")?;
                        Transport::Isolated { grant }
                    } else {
                        match ssh_agent {
                            Some(agent) => Transport::Ssh { agent },
                            None if matches!(account, Account::Generic { .. }) => Transport::Https,
                            None => Transport::GithubCli,
                        }
                    };
                    (
                        owner.ok_or("Missing owner.")?,
                        host.unwrap_or_else(|| "github.com".into()),
                        account,
                        transport,
                    )
                };
                let hostname = meshed_core::backup::transport::remote_hostname(&host)
                    .ok_or("Use a valid host and optional numeric port.")?;
                if hostname != host && matches!(account, Account::Github { .. }) {
                    return Err("Only generic Git hosts support an explicit port.");
                }
                if matches!(account, Account::Github { .. }) {
                    if let Transport::Isolated { grant } = &transport {
                        if !github_host(&host) {
                            return Err(
                                "Use github.com or a lowercase Enterprise Cloud host. Generic Git requires --account.",
                            );
                        }
                        if host != "github.com"
                            && !matches!(grant.api, Some(GithubAuthority::App { .. }))
                        {
                            return Err("Use a GitHub App for Enterprise Cloud API access.");
                        }
                    }
                } else if hostname.eq_ignore_ascii_case("github.com") {
                    return Err("Use a GitHub App or a dedicated container login for GitHub.com.");
                }
                let profile = Profile {
                    label: label.unwrap_or_else(|| name.clone()),
                    profile_id: ProfileId(name),
                    revision: Revision(0),
                    owner,
                    host,
                    account,
                    transport,
                    byte_limit,
                };
                if byte_limit > profile.effective_byte_limit() {
                    return Err(
                        "Managed GitHub destinations allow at most 104857600 bytes per file.",
                    );
                }
                options.with(BackupCommand::Preview(Change::Profile(Box::new(profile))))
            }
        })
    }
}

impl Targets {
    fn split(self) -> Result<(Options, Vec<Destination>), &'static str> {
        let mut destinations = Vec::new();
        for (index, target) in std::iter::once(self.primary).chain(self.copy).enumerate() {
            let (id, location) = match target.split_once('=') {
                None => (target.as_str(), None),
                Some((name, url)) => {
                    if url.chars().any(char::is_control)
                        || (!url.starts_with('/')
                            && meshed_core::backup::transport::parse_remote_location(url).is_none())
                    {
                        return Err("Use an explicit location without credentials.");
                    }
                    (
                        name,
                        Some(Location {
                            url: url.to_owned(),
                        }),
                    )
                }
            };
            destinations.push(Destination {
                profile_id: ProfileId(repository_id(id)?),
                role: if index == 0 {
                    Role::Primary
                } else {
                    Role::Copy
                },
                location,
                reviewed: self.reviewed_access,
            });
        }
        Ok((self.options, destinations))
    }
}

fn relative_exclusions(paths: &[PathBuf]) -> Result<Vec<RelativePath>, &'static str> {
    paths
        .iter()
        .map(|p| {
            let rel = RelativePath::from_bytes(p.as_os_str().as_encoded_bytes());
            rel.decode().map(|_| rel).map_err(|_| "Invalid exclusion.")
        })
        .collect()
}

impl Backups {
    pub(crate) fn into_action(self) -> Parsed {
        let (options, change) = match self {
            Self::List(o) => return Ok(o.with(BackupCommand::ListSources)),
            Self::Enable(c) => return Ok(c.split(ConfirmationCategory::Folder)),
            Self::Status { source, options } => {
                return Ok((
                    options.connection,
                    Action::Backup(BackupAction {
                        input: Input::Command(Box::new(CommandV1::Status)),
                        key: None,
                        timeout: options.timeout,
                        selected: source,
                    }),
                ));
            }
            Self::Upgrade(s) => (
                s.options,
                Change::Upgrade {
                    source_id: RootId(s.source),
                },
            ),
            Self::Refresh(s) => {
                return Ok(s
                    .options
                    .with(BackupCommand::Sync(Box::new(SyncCommand::Refresh {
                        source_id: RootId(s.source),
                    }))));
            }
            Self::Review {
                archived,
                selection: s,
                path,
                preview,
                offset,
                byte_offset,
                tip,
            } => {
                let path = path
                    .map(|p| relative_exclusions(&[p]).map(|mut p| p.remove(0)))
                    .transpose()?;
                return Ok(s
                    .options
                    .with(BackupCommand::Sync(Box::new(SyncCommand::Inspect {
                        archived,
                        source_id: RootId(s.source),
                        preview_id: preview,
                        offset: offset.unwrap_or_default(),
                        byte_offset: byte_offset.unwrap_or_default(),
                        tip,
                        path,
                    }))));
            }
            Self::Pending {
                selection: s,
                path,
                version,
                cursor,
                byte_offset,
            } => {
                if byte_offset.unwrap_or_default() > 0 && version.is_none() {
                    return Err("Supply the saved version for continued reads.");
                }
                let path = path
                    .map(|path| relative_exclusions(&[path]).map(|mut p| p.remove(0)))
                    .transpose()?;
                return Ok(s
                    .options
                    .with(BackupCommand::Sync(Box::new(SyncCommand::Pending {
                        source_id: RootId(s.source),
                        path,
                        version,
                        cursor,
                        byte_offset: byte_offset.unwrap_or_default(),
                    }))));
            }
            Self::Decide {
                selection: s,
                preview,
                key,
                decline,
                proposal,
            } => {
                let cmd = SyncCommand::Decide {
                    source_id: RootId(s.source),
                    preview_id: preview,
                    decline,
                    proposal,
                    resolutions: vec![],
                };
                return Ok((
                    s.options.connection,
                    action(
                        BackupCommand::Sync(Box::new(cmd)),
                        Some(key),
                        s.options.timeout,
                    ),
                ));
            }
            Self::Propose {
                selection: s,
                preview,
                key,
                resolutions: file,
            } => {
                let bytes = meshed_core::config::read_regular_bounded(&file, MAX_PAGE_BYTES)
                    .map_err(|_| "Cannot read resolution file. Send batches up to 256 KiB.")?;
                let resolutions: Vec<FileResolution> = serde_json::from_slice(&bytes)
                    .map_err(|_| "Expected a JSON array of file resolutions.")?;
                if resolutions.is_empty() {
                    return Err("Specify at least one path.");
                }
                let cmd = SyncCommand::Decide {
                    source_id: RootId(s.source),
                    preview_id: preview,
                    decline: false,
                    proposal: None,
                    resolutions,
                };
                return Ok((
                    s.options.connection,
                    action(
                        BackupCommand::Sync(Box::new(cmd)),
                        Some(key),
                        s.options.timeout,
                    ),
                ));
            }
            Self::Files(f) => return f.into_action(),
            Self::Details {
                preview,
                revision,
                offset,
                options,
            } => {
                let cursor = revision.zip(offset).map(|(r, offset)| PageCursor {
                    revision: Revision(r),
                    offset,
                });
                return Ok(options.with(BackupCommand::Details {
                    preview_id: preview,
                    cursor,
                }));
            }
            Self::Preview {
                path,
                label,
                exclude,
                targets,
            } => {
                let (o, destinations) = targets.split()?;
                let path = std::path::absolute(path).map_err(|_| "Invalid source path.")?;
                let label = label
                    .or_else(|| path.file_name()?.to_str().map(str::to_owned))
                    .ok_or("Missing label.")?;
                let path = path
                    .into_os_string()
                    .into_string()
                    .map_err(|_| "Invalid source path.")?;
                (
                    o,
                    Change::Synchronize {
                        path,
                        label,
                        exclusions: relative_exclusions(&exclude)?,
                        destinations,
                    },
                )
            }
            Self::Rebind { source, targets } => {
                let (o, destinations) = targets.split()?;
                (
                    o,
                    Change::Rebind {
                        source_id: RootId(source),
                        destinations,
                    },
                )
            }
            Self::Exclusions {
                selection, exclude, ..
            } => (
                selection.options,
                Change::Exclusions {
                    source_id: RootId(selection.source),
                    exclusions: relative_exclusions(&exclude)?,
                },
            ),
            Self::Pause(s) => (
                s.options,
                Change::Pause {
                    source_id: RootId(s.source),
                },
            ),
            Self::Resume(s) => (
                s.options,
                Change::Resume {
                    source_id: RootId(s.source),
                },
            ),
            Self::Detach(s) => (
                s.options,
                Change::Detach {
                    source_id: RootId(s.source),
                },
            ),
        };
        Ok(options.with(BackupCommand::Preview(change)))
    }
}

fn rejected(error: BackupError) -> Failure {
    use BackupError::*;
    let (code, message, next) = match error {
        AccessDenied => (
            "access_denied",
            "Access or history approval is missing.",
            "Review the readers and retained history before using --access or --history.",
        ),
        Stale => (
            "stale",
            "The preview has expired or changed.",
            "Review a fresh preview.",
        ),
        SignInRequired => (
            "sign_in_required",
            "The destination needs sign-in.",
            "Reconnect the same account. For GitHub use mesh destination setup, then preview again.",
        ),
        BranchMissing => (
            "branch_missing",
            "A previously observed branch is missing.",
            "Inspect the destination and recover its history before approving sync again.",
        ),
        BranchRewritten => (
            "branch_rewritten",
            "The destination branch no longer contains its trusted history.",
            "Inspect the destination and recover its history before approving sync again.",
        ),
        MonitoringUnavailable => (
            "monitoring_unavailable",
            "The file watcher is unavailable.",
            "Mesh checks periodically while it retries the watcher.",
        ),
        IdentityMismatch => (
            "identity_mismatch",
            "The account, source or storage identity changed.",
            "Check the selected account and location before retrying.",
        ),
        Conflict => (
            "conflict",
            "The source or location conflicts with other work.",
            "Review ownership and active operations.",
        ),
        Capacity => (
            "capacity",
            "A storage or request limit was reached.",
            "Review the proposed limits and history size.",
        ),
        NotEmpty => (
            "not_empty",
            "This location already contains data.",
            "Choose a separate empty location.",
        ),
        Collision => (
            "collision",
            "This location is already in use.",
            "Choose an independent location.",
        ),
        UnsafePath => (
            "unsafe_path",
            "Mesh could not safely read the selected path.",
            "Check folder ownership. For a repository, select its working tree root. Use --exclude for nested repositories and other folders to omit.",
        ),
        Unverified => (
            "unverified",
            "Mesh could not verify this location.",
            "Check the location owner and access policy.",
        ),
        Unsupported => (
            "unsupported",
            "File backup is unavailable.",
            "Use a daemon configured for backups.",
        ),
        Invalid => (
            "invalid",
            "The requested backup settings are invalid.",
            "Review the IDs, roles, owner and selected locations.",
        ),
        Unauthorized => (
            "unauthorized",
            "Backup administration requires owner access.",
            "Verify the runtime and account.",
        ),
        Unavailable => (
            "unavailable",
            "Backup service unavailable.",
            "Check daemon and destination availability.",
        ),
        Io => (
            "io",
            "The backup operation stopped.",
            "Check storage and access permissions.",
        ),
    };
    Failure::new(
        if error == Unauthorized { 4 } else { 5 },
        code,
        message,
        next,
    )
}

fn profile_failure(profile: &Profile, error: BackupError) -> Failure {
    let mut failure = rejected(error);
    let Transport::Isolated { grant } = &profile.transport else {
        return failure;
    };
    use BackupError::*;
    failure.next = match error {
        SignInRequired | Unavailable => match &grant.api {
            Some(GithubAuthority::Container { .. }) => {
                "Check the dedicated container, keyring and account on the selected host. For a lost session, repeat mesh destination setup with a higher --generation."
            }
            Some(GithubAuthority::App { .. }) => {
                "Check the App installation on the selected host, signer digest and private app.pem for this generation. Preview again with mesh destination setup."
            }
            Some(GithubAuthority::PrivateGh { .. }) => {
                "Review the Mesh-owned Keychain credential for the selected host and generation."
            }
            None => failure.next,
        },
        AccessDenied if grant.api.is_some() => {
            "Check repository selection, owner and granted permissions on the selected host. Review creation access if requested."
        }
        IdentityMismatch if matches!(grant.git, GitIdentity::Ssh { .. }) => {
            "Verify the account, dedicated SSH key and host pin independently. Review any replacement with a higher --generation."
        }
        Conflict => {
            "Inspect mesh destination list and active operations. For rotation use a higher --generation and review a fresh preview."
        }
        _ => failure.next,
    };
    failure
}

fn unknown() -> Failure {
    Failure::new(
        6,
        "submission_unknown",
        "The daemon may have accepted the change.",
        "Inspect the receipt first. Only retry identical arguments and key on the same trusted runtime with its original receipt store.",
    )
}

pub(crate) async fn prepare_setup(
    b: &BackupAction,
    helper: &mut Option<tokio::process::Child>,
) -> Result<Option<CommandV1>, Failure> {
    match &b.input {
        Input::Setup(setup) => setup.command(helper).await.map(Some),
        Input::Command(_) => Ok(None),
    }
}

pub(crate) async fn run(
    path: &Path,
    b: &BackupAction,
    known: &mut Option<String>,
    prepared: Option<CommandV1>,
) -> Result<Record, Failure> {
    let command = match &b.input {
        Input::Command(command) => command.as_ref(),
        Input::Setup(_) => prepared.as_ref().ok_or_else(Failure::protocol)?,
    };
    let req = request(command.clone(), b.key.as_deref());
    if serde_json::to_vec(&ClientFrameV1::Request(req.clone()))
        .map_err(|_| Failure::protocol())?
        .len()
        > MAX_FRAME_SIZE
    {
        return Err(Failure::input("Backup request exceeds the frame limit."));
    }
    let client = if matches!(command, CommandV1::Status) {
        crate::daemon::status_connection(
            path,
            meshed_client::StatusRole::for_explicit_runtime(path),
        )
        .await?
    } else {
        connect(path).await?
    };
    let submitted = b.key.is_some();
    let result = client
        .request_until(req, Instant::now() + Duration::from_secs(b.timeout))
        .await
        .map_err(|err| match err {
            RequestError::AfterSend(_) if submitted => unknown(),
            RequestError::BeforeSend(e) | RequestError::AfterSend(e) => client_error(e),
        })?
        .result
        .map_err(|e| match e {
            ApiErrorV1::Internal | ApiErrorV1::InvalidCursor if submitted => unknown(),
            _ => api_error(e),
        })?;
    match (command, result) {
        (CommandV1::Status, CommandResultV1::Status(s)) => {
            crate::status::backup_snapshot(s, b.selected.as_deref())
        }
        (
            CommandV1::Backup(BackupCommand::Preview(Change::Profile(profile))),
            CommandResultV1::Backup(BackupReply::Error(e)),
        ) => Err(profile_failure(profile, e)),
        (_, CommandResultV1::Backup(BackupReply::Error(e))) => Err(rejected(e)),
        (
            _,
            CommandResultV1::Operation(op) | CommandResultV1::Backup(BackupReply::Operation(op)),
        ) if submitted => {
            if !valid_operation(&op.operation_id.0) {
                return Err(unknown());
            }
            *known = Some(op.operation_id.0.clone());
            crate::operations::backup_receipt(op).ok_or_else(unknown)
        }
        (CommandV1::Backup(cmd), CommandResultV1::Backup(reply)) => match &b.input {
            Input::Setup(setup) => setup.review(cmd, reply),
            Input::Command(_) => render(cmd, reply),
        },
        _ if submitted => Err(unknown()),
        _ => Err(Failure::protocol()),
    }
}

fn safe(value: &str) -> String {
    value.chars().flat_map(char::escape_debug).collect()
}

fn profile_line(p: &Profile) -> String {
    let account = match &p.account {
        Account::Github {
            login, owner_id, ..
        } if matches!(p.transport, Transport::Isolated { .. }) => {
            format!("{} · owner {}", safe(login), owner_id)
        }
        Account::Github { login, context, .. } => format!(
            "{} · GitHub CLI {}",
            safe(login),
            context
                .as_deref()
                .map(safe)
                .unwrap_or_else(|| "default context".into())
        ),
        Account::Generic { name } => safe(name),
    };
    let transport = match &p.transport {
        Transport::Ssh { agent } => format!("SSH agent {}", safe(agent)),
        Transport::Isolated { grant } => {
            let route = match (&grant.git, &grant.api) {
                (GitIdentity::GithubHttps, Some(GithubAuthority::App { .. })) => "GitHub App",
                (GitIdentity::GithubHttps, Some(GithubAuthority::PrivateGh { .. })) => "private gh",
                (GitIdentity::GithubHttps, Some(GithubAuthority::Container { .. })) => {
                    "container gh"
                }
                (GitIdentity::Ssh { .. }, Some(GithubAuthority::App { .. })) => {
                    "dedicated SSH + GitHub App API"
                }
                (GitIdentity::Ssh { .. }, Some(GithubAuthority::Container { .. })) => {
                    "dedicated SSH + container gh API"
                }
                (GitIdentity::Ssh { .. }, _) => "dedicated SSH",
                _ => "dedicated HTTPS",
            };
            format!(
                "{route} · grant generation {} · creation {}",
                grant.generation, grant.create
            )
        }
        Transport::Local => "local storage".into(),
        Transport::GithubCli => "GitHub CLI credentials".into(),
        Transport::Https => "HTTPS system credential helper".into(),
    };
    format!(
        "{} ({}) · {}/{} · {} · {} · {} bytes per file",
        safe(&p.label),
        safe(&p.profile_id.0),
        safe(&p.host),
        safe(&p.owner),
        account,
        transport,
        p.byte_limit
    )
}

fn source_line(s: &Source) -> String {
    format!(
        "{} ({}) · {}{}",
        safe(&s.label),
        safe(&s.source_id.0),
        safe(&s.path),
        if s.paused { " · paused" } else { "" }
    )
}

fn relative(path: &RelativePath) -> String {
    match path {
        RelativePath::Utf8 { path } => safe(path),
        RelativePath::UnixBytes { base64 } => format!("[base64 {}]", safe(base64)),
    }
}

pub(crate) fn revisions(value: &mut Value) {
    visit_ids(value, &mut |id| {
        if id.is_number() {
            *id = Value::String(id.to_string());
        }
    });
}

pub(crate) fn restore_numeric_ids(value: &mut Value) {
    visit_ids(value, &mut |id| {
        if let Some(number) = id.as_str().and_then(|text| decimal(text).ok()) {
            *id = Value::from(number);
        }
    });
}

fn visit_ids(value: &mut Value, visit: &mut impl FnMut(&mut Value)) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(|value| visit_ids(value, visit)),
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(
                    key.as_str(),
                    "revision"
                        | "profile_revision"
                        | "user_id"
                        | "owner_id"
                        | "app_id"
                        | "installation_id"
                        | "account_id"
                        | "remote_id"
                        | "repository_id"
                ) {
                    visit(value);
                } else {
                    visit_ids(value, visit);
                }
            }
        }
        _ => {}
    }
}

fn human_preview(change: &Change, p: &Preview) -> Vec<String> {
    let mut lines = vec![format!(
        "Preview {} · revision {}",
        p.preview_id, p.revision.0
    )];
    if let Change::Exclusions { exclusions, .. } = change {
        lines.push(if exclusions.is_empty() {
            "Clear all explicit exclusions.".into()
        } else {
            "Replace all explicit exclusions with the paths shown below.".into()
        });
        lines.push("Previously excluded files may enter future backups. Existing backup history is preserved.".into());
    }
    if matches!(change, Change::Synchronize { .. }) {
        lines.push("Backup commit author and committer · Mesh <mesh@localhost>".into());
    }
    lines.extend(p.effects.iter().map(|e| safe(e)));
    for source in &p.sources {
        lines.push(source_line(source));
        for path in &source.exclusions {
            lines.push(format!("  Exclude {}", relative(path)));
        }
    }
    lines.extend(p.profiles.iter().map(profile_line));
    for b in &p.bindings {
        let role = if b.role == Role::Primary {
            "Primary"
        } else {
            "Copy"
        };
        lines.push(format!(
            "{role} · {} · {} · owner {} · source {}",
            safe(&b.profile_id.0),
            safe(&b.location.url),
            safe(&b.owner),
            safe(&b.source_id.0)
        ));
        lines.push(format!(
            "  Recovery target {} · branch {}",
            safe(&b.binding_id.0),
            safe(&b.device_ref)
        ));
        if p.profiles
            .iter()
            .any(|d| d.profile_id == b.profile_id && matches!(d.account, Account::Generic { .. }))
        {
            lines.push("  Check the access policy with the operator. Git cannot verify who can read this location.".into());
        } else if b.access.private {
            lines.push("  Requires private storage".into());
        }
        lines.push(format!(
            "  Readers{} · {}",
            if b.access.incomplete {
                " (incomplete list)"
            } else {
                ""
            },
            b.access
                .readers
                .iter()
                .map(|x| safe(x))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !p.sources.is_empty() && !matches!(change, Change::Pause { .. } | Change::Detach { .. }) {
        lines.push(format!(
            "Included {} files ({} bytes) · Excluded {} · Held back {}",
            p.included, p.bytes, p.excluded, p.held
        ));
        lines.push("Only working files, names and executable flags are saved. Empty directories, ownership, timestamps and extended attributes are omitted.".into());
        lines.push(
            "Remote access is off. Providers and authorized readers can read private backups."
                .into(),
        );
    }
    for history in &p.exposure {
        lines.push(format!(
            "History of {} · {} through {} · {} paths · {} bytes",
            safe(&history.source_id.0),
            safe(&history.first),
            safe(&history.tip),
            history.paths,
            history.bytes
        ));
    }
    if p.history {
        lines.push(
            "This change shares all retained history, including deleted and newly excluded files."
                .into(),
        );
    }
    if p.excluded > 0
        || p.held > 0
        || p.history
        || matches!(
            change,
            Change::Synchronize { .. }
                | Change::Upgrade { .. }
                | Change::Rebind { .. }
                | Change::Exclusions { .. }
        )
    {
        lines.push(format!(
            "Review paths with mesh sync details --preview {} --runtime \"$RUNTIME\"",
            p.preview_id
        ));
    }
    let verb = if matches!(change, Change::Profile(_)) {
        "destination apply"
    } else if matches!(change, Change::Synchronize { .. } | Change::Upgrade { .. }) {
        "sync enable"
    } else {
        "backup enable"
    };
    lines.push(format!("To confirm, run mesh {verb} --preview {} --revision {} --key \"$KEY\"{}{} --runtime \"$RUNTIME\"",p.preview_id,p.revision.0,if p.access{" --access"}else{""},if p.history{" --history"}else{""}));
    lines.push(
        "Run preview again to edit, or stop here to cancel. No changes have been applied.".into(),
    );
    lines
}

fn render(cmd: &BackupCommand, reply: BackupReply) -> Result<Record, Failure> {
    let (kind, mut data, lines) = match (cmd, reply) {
        (BackupCommand::Sync(command), BackupReply::Sync(data)) => {
            let mut lines = Vec::new();
            if let SyncCommand::Pending { path: Some(_), .. } = command.as_ref() {
                match data["content_origin"].as_str() {
                    Some("retained") => lines.push(
                        "Mesh held this path. These bytes come from the prior commit.".into(),
                    ),
                    Some("captured") => (),
                    _ => lines.push("The origin of these saved bytes is unknown.".into()),
                }
            }
            lines.push(serde_json::to_string_pretty(&data).map_err(|_| Failure::protocol())?);
            ("sync", data, lines)
        }
        (BackupCommand::Files(_), BackupReply::Files(data)) => return crate::files::render(data),
        (BackupCommand::ListProfiles, BackupReply::Profiles(profiles)) => {
            let mut lines = vec![format!("{} destinations", profiles.len())];
            lines.extend(profiles.iter().map(profile_line));
            ("destinations", json!({"profiles":profiles}), lines)
        }
        (BackupCommand::ListSources, BackupReply::Sources(sources)) => {
            let mut lines = vec![format!("{} sources", sources.len())];
            lines.extend(sources.iter().map(source_line));
            ("sources", json!({"sources":sources}), lines)
        }
        (BackupCommand::Preview(change), BackupReply::Preview(p))
            if valid_operation(&p.preview_id) =>
        {
            let lines = human_preview(change, &p);
            ("preview", json!(p), lines)
        }
        (BackupCommand::Details { preview_id, .. }, BackupReply::Details(page)) => {
            let mut lines = Vec::new();
            for entry in &page.entries {
                let path = relative(&entry.path);
                lines.push(format!(
                    "{} · {} · {path}",
                    safe(&entry.source_id.0),
                    safe(&entry.reason)
                ));
            }
            if let Some(next) = &page.next {
                lines.push(format!("Next page · mesh sync details --preview {preview_id} --revision {} --offset {} --runtime \"$RUNTIME\"",next.revision.0,next.offset));
            }
            ("details", json!(page), lines)
        }
        (BackupCommand::Confirm(_), _) => return Err(unknown()),
        _ => return Err(Failure::protocol()),
    };
    revisions(&mut data);
    Ok(Record {
        kind,
        data,
        human: lines.join("\n"),
        exit: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_bytes_are_identified_before_displaying_them() {
        let cmd = BackupCommand::Sync(Box::new(SyncCommand::Pending {
            source_id: RootId("notes".into()),
            path: Some(RelativePath::from_bytes(b"draft")),
            version: None,
            cursor: None,
            byte_offset: 0,
        }));
        let record = render(
            &cmd,
            BackupReply::Sync(json!({
                "content_origin": "retained", "held_reason":"oversized", "contents":[1]
            })),
        )
        .unwrap();
        assert!(
            record
                .human
                .lines()
                .next()
                .unwrap()
                .contains("prior commit")
        );
        assert_eq!(record.data["held_reason"], "oversized");
    }
}
