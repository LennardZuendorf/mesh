use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum, error::ErrorKind};
use std::{ffi::OsString, path::PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum Entry {
    Legacy,
    Identity(crate::identity::Identity),
    Tui(PathBuf),
    Help(String),
    Completion(Vec<u8>),
    Daemon(DaemonArgs),
}

#[derive(Debug)]
pub struct UsageError {
    pub json: bool,
    pub usage: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DaemonArgs {
    pub runtime: PathBuf,
    pub json: bool,
    pub action: Action,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Backup(crate::backup::BackupAction),
    Recovery(Vec<OsString>),
    StatusShow,
    StatusWatch,
    RepoList,
    RepoShow {
        repo: String,
    },
    RepoPause {
        repo: String,
        key: String,
        wait: bool,
        timeout: u64,
    },
    EnrollPreview {
        repo: String,
        config: PathBuf,
        timeout: u64,
    },
    DestinationPreview {
        repo: String,
        revision: u64,
        file: PathBuf,
        timeout: u64,
    },
    OperationShow {
        id: String,
    },
    OperationWait {
        id: String,
        timeout: u64,
    },
}

#[derive(Parser)]
#[command(name = "mesh", color = clap::ColorChoice::Never,
    about = "Inspect and manage the local Mesh daemon",
    after_help = "Use 'meshed --help' for legacy sync options. Running meshed without arguments starts a live legacy sync.")]
struct Cli {
    #[command(subcommand)]
    resource: Resource,
}

#[derive(Subcommand)]
enum Resource {
    /// Choose locations and accounts for your Data Mesh
    #[command(subcommand)]
    Destination(crate::backup::Destinations),
    /// Reconcile both directions, inspect incoming changes and restore history
    #[command(subcommand, alias = "backup")]
    Sync(crate::backup::Backups),
    /// Show delivery status or watch live updates
    #[command(
        subcommand,
        after_help = "Use mesh status [--json] [--require-healthy] for automatic discovery. Explicit --runtime selects a daemon."
    )]
    Status(Status),
    /// List, inspect, pause or preview changes
    #[command(subcommand)]
    Repo(Repo),
    /// Inspect a receipt or wait for completion
    #[command(subcommand)]
    Operation(Operation),
    /// Open the read-only dashboard
    #[command(after_help = r#"Example: mesh tui --runtime "$RUNTIME""#)]
    Tui {
        /// Canonical path to the private daemon runtime directory
        #[arg(long, value_name = "DIR")]
        runtime: PathBuf,
    },
    /// Generate shell completions
    #[command(subcommand)]
    Completion(Completion),
}

#[derive(Args)]
pub(crate) struct Connection {
    /// Canonical path to the private daemon runtime directory
    #[arg(long, value_name = "DIR")]
    pub runtime: PathBuf,
    /// Write JSON to stdout, one record per line
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
struct Selection {
    /// Registered repository ID (1-64 lowercase letters, digits, hyphens or underscores)
    #[arg(value_parser = repository_id)]
    repo: String,
    #[command(flatten)]
    connection: Connection,
}

#[derive(Args)]
struct Receipt {
    /// Operation ID (32 lowercase hex digits)
    #[arg(value_name = "OPERATION", value_parser = operation_id)]
    id: String,
    #[command(flatten)]
    connection: Connection,
}

#[derive(Subcommand)]
enum Status {
    /// Read one delivery snapshot from the daemon (any mode)
    #[command(after_help = r#"Example: mesh status show --runtime "$RUNTIME" --json"#)]
    Show(Connection),
    /// Follow delivery updates from the daemon (any mode). Ctrl-C stops this client
    #[command(after_help = r#"Example: mesh status watch --runtime "$RUNTIME" --json"#)]
    Watch(Connection),
}

#[derive(Subcommand)]
enum Repo {
    /// List registered repositories and their delivery state (any daemon mode)
    #[command(after_help = r#"Example: mesh repo list --runtime "$RUNTIME""#)]
    List(Connection),
    /// Inspect one repository in the full daemon context (any mode)
    #[command(after_help = r#"Example: mesh repo show notes --runtime "$RUNTIME""#)]
    Show(Selection),
    /// Pause daemon work for one repository (requires admin state)
    #[command(
        after_help = r#"The version 1 schedule is unaffected. This CLI cannot resume paused work.
After a lost reply, check the operation ID first. Otherwise retry only with the same
key and arguments against the same trusted daemon and intact receipt store.
Example: mesh repo pause notes --runtime "$RUNTIME" --key="$KEY" --wait"#
    )]
    Pause {
        #[command(flatten)]
        selection: Selection,
        /// Unique non-secret retry key (1-256 ASCII letters, digits, dots, underscores or hyphens)
        #[arg(long, value_parser = retry_key)]
        key: String,
        /// Wait for a terminal receipt
        #[arg(long)]
        wait: bool,
        /// Overall wait budget in seconds (1-86400, default 60)
        #[arg(long, requires = "wait", value_name = "SECONDS", value_parser = seconds)]
        timeout: Option<u64>,
    },
    /// Review importing a version 1 repository
    #[command(subcommand)]
    Enroll(Enroll),
    /// Review changes to configured destinations
    #[command(subcommand)]
    Destination(Destination),
}

#[derive(Args)]
struct PreviewArgs {
    /// Repository ID
    #[arg(value_parser = repository_id)]
    repo: String,
    #[command(flatten)]
    connection: Connection,
    /// Response budget in seconds (1-86400)
    #[arg(long, value_name = "SECONDS", default_value_t = 300, value_parser = seconds)]
    timeout: u64,
}

#[derive(Subcommand)]
enum Enroll {
    /// Preview importing one repository without enrolling it (requires daemon admin state)
    #[command(
        after_help = r#"Example: mesh repo enroll preview notes --config ./repos.json --runtime "$RUNTIME""#
    )]
    Preview {
        #[command(flatten)]
        preview: PreviewArgs,
        /// Version 1 JSON configuration file, or - for stdin
        #[arg(long, value_name = "FILE")]
        config: PathBuf,
    },
}

#[derive(Subcommand)]
enum Destination {
    /// Preview replacing all destinations in order (requires daemon admin state)
    #[command(
        after_help = r#"Example: mesh repo destination preview notes --revision "$REV" --file ./targets.json --runtime "$RUNTIME""#
    )]
    Preview {
        #[command(flatten)]
        preview: PreviewArgs,
        /// Reviewed registry revision from status show
        #[arg(long, value_parser = decimal)]
        revision: u64,
        /// JSON array of destinations, or - for stdin
        #[arg(long)]
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum Operation {
    /// Read one receipt from the daemon (any mode)
    #[command(after_help = r#"Example: mesh operation show "$OP" --runtime "$RUNTIME""#)]
    Show(Receipt),
    /// Poll the daemon for a terminal receipt (any mode). Ctrl-C stops only this client
    #[command(
        after_help = r#"Example: mesh operation wait "$OP" --runtime "$RUNTIME" --timeout 60"#
    )]
    Wait {
        #[command(flatten)]
        receipt: Receipt,
        /// Overall wait budget in seconds (1-86400)
        #[arg(long, value_name = "SECONDS", default_value_t = 60, value_parser = seconds)]
        timeout: u64,
    },
}

#[derive(Subcommand)]
enum Completion {
    /// Write a completion script to stdout without installing it
    #[command(after_help = "Example: mesh completion generate zsh")]
    Generate { shell: Shell },
}

#[derive(Clone, ValueEnum)]
enum Shell {
    Bash,
    Zsh,
    Fish,
}

pub fn valid_repo(id: &str) -> bool {
    id.len() <= 64
        && id.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

pub fn valid_operation(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(crate) fn repository_id(id: &str) -> Result<String, &'static str> {
    valid_repo(id)
        .then(|| id.to_owned())
        .ok_or("invalid repository ID")
}

pub(crate) fn operation_id(id: &str) -> Result<String, &'static str> {
    valid_operation(id)
        .then(|| id.to_owned())
        .ok_or("invalid operation ID")
}

pub(crate) fn retry_key(key: &str) -> Result<String, &'static str> {
    ((1..=256).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
    .then(|| key.to_owned())
    .ok_or("invalid retry key")
}

pub(crate) fn decimal(s: &str) -> Result<u64, &'static str> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("expected unsigned decimal integer");
    }
    s.parse().map_err(|_| "expected unsigned decimal integer")
}

pub(crate) fn seconds(s: &str) -> Result<u64, &'static str> {
    decimal(s)
        .ok()
        .filter(|n| (1..=86400).contains(n))
        .ok_or("expected 1-86400 seconds")
}

// Rebuild local usage from known command names. clap errors can contain arbitrary input.
fn usage_error(name: &'static str, args: &[OsString], kind: ErrorKind) -> UsageError {
    let mut root = Cli::command().bin_name(name);
    root.build();
    let mut cmd = &mut root;
    let path = args.strip_prefix(&[OsString::from("help")]).unwrap_or(args);
    for arg in path {
        let Some(name) = arg.to_str() else { break };
        if !cmd.get_subcommands().any(|child| child.get_name() == name) {
            break;
        }
        cmd = cmd.find_subcommand_mut(name).unwrap();
    }
    let diagnosis = match kind {
        ErrorKind::MissingRequiredArgument => "Missing a required argument or option.",
        ErrorKind::InvalidValue | ErrorKind::ValueValidation | ErrorKind::InvalidUtf8 => {
            "Invalid argument value."
        }
        ErrorKind::ArgumentConflict => "Conflicting or repeated options.",
        ErrorKind::MissingSubcommand | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            "Choose a command below."
        }
        _ => "Unknown command or option.",
    };
    UsageError {
        json: args.iter().any(|arg| arg == "--json"),
        usage: help_text(name, format!("{diagnosis}\n\n{}", cmd.render_help())),
    }
}

fn help_text(name: &str, text: String) -> String {
    if name == "meshed" {
        text.replace("Example: mesh ", "Example: meshed ")
    } else {
        text
    }
}

// Keep local-only commands in public help and completion without exposing
// them on the compatibility binary or sending them to daemon dispatch.
#[derive(Parser)]
#[command(name="mesh identity",bin_name="mesh identity",color=clap::ColorChoice::Never)]
struct IdentityArgs {
    #[command(subcommand)]
    action: crate::identity::Identity,
}

fn public_commands() -> clap::Command {
    use clap::{Arg, ArgAction, Command};
    let flag = |name: &'static str| Arg::new(name).long(name).action(ArgAction::SetTrue);
    let inspect = |cmd: Command| cmd.arg(flag("json")).arg(flag("require-healthy"));
    let service = Command::new("service")
        .about("Preview or manage the login job")
        .subcommand(Command::new("preview").arg(flag("json")))
        .subcommands(["install", "uninstall", "rollback"].map(|name| {
            Command::new(name)
                .arg(Arg::new("preview").long("preview").value_name("ID"))
                .arg(flag("approve"))
                .arg(flag("json"))
        }));
    Cli::command()
        .mut_subcommand("status", inspect)
        .subcommand(inspect(
            Command::new("doctor").about("Inspect versions and sync health"),
        ))
        .subcommand(
            Command::new("init")
                .about("Prepare private local storage")
                .arg(flag("json")),
        )
        .subcommand(service)
        .subcommand(
            IdentityArgs::command()
                .name("identity")
                .bin_name("mesh identity")
                .about("Manage dedicated credentials and check repository access"),
        )
        .subcommand(
            Command::new("install")
                .about("Guide local setup or install the Mesh agent skill")
                .args(["json", "approve", "skills-only"].map(flag))
                .arg(Arg::new("preview").long("preview").num_args(0..=1))
                .args(["revision", "key"].map(|n| Arg::new(n).long(n))),
        )
        .subcommand(
            Command::new("run")
                .about("Sync now, including commits and pushes")
                .args(
                    ["config", "state-dir", "log-dir", "repo"]
                        .map(|name| Arg::new(name).long(name)),
                ),
        )
}

pub fn parse_entry(args: &[OsString]) -> Result<Entry, UsageError> {
    let Some((binary, tail)) = args.split_first() else {
        return Ok(Entry::Legacy);
    };
    let name = if binary == "mesh" { "mesh" } else { "meshed" };
    if name == "mesh" {
        let first = tail.first().and_then(|arg| arg.to_str());
        if first == Some("identity")
            || (first == Some("help") && tail.get(1).is_some_and(|s| s == "identity"))
        {
            let help = first == Some("help");
            let mut input = vec![OsString::from("mesh identity")];
            input.extend_from_slice(&tail[if help { 2 } else { 1 }..]);
            if help {
                input.push("--help".into());
            }
            return match IdentityArgs::try_parse_from(input) {
                Ok(parsed) => Ok(Entry::Identity(parsed.action)),
                Err(err) if err.kind() == ErrorKind::DisplayHelp => {
                    Ok(Entry::Help(err.to_string()))
                }
                Err(err) => Err(usage_error(name, tail, err.kind())),
            };
        }
        if tail.is_empty() || tail.len() == 1 && matches!(first, Some("help" | "-h" | "--help")) {
            return Ok(Entry::Help(crate::brand::help(&public_commands())));
        }
        // Only a recognized legacy option can select the sync engine on the new binary.
        if matches!(
            first,
            Some(
                "--config"
                    | "--state-dir"
                    | "--log-dir"
                    | "--repo"
                    | "--check"
                    | "--dry-run"
                    | "--render-launch-agent"
                    | "--version"
            )
        ) {
            // A legacy directory argument must never swallow a request for help.
            if tail.iter().any(|arg| arg == "-h" || arg == "--help") {
                return Ok(Entry::Help(crate::brand::help(&public_commands())));
            }
            return Ok(Entry::Legacy);
        }
    } else if tail
        .first()
        .is_none_or(|first| first.as_encoded_bytes().starts_with(b"-") && first != "-h")
    {
        return Ok(Entry::Legacy);
    }

    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) if err.kind() == ErrorKind::DisplayHelp => {
            return Ok(Entry::Help(help_text(name, err.to_string())));
        }
        Err(err) => return Err(usage_error(name, tail, err.kind())),
    };
    let invalid = |_: &'static str| usage_error(name, tail, ErrorKind::ValueValidation);
    let (connection, action) = match cli.resource {
        Resource::Destination(d) => d.into_action().map_err(invalid)?,
        Resource::Sync(b) => b.into_action().map_err(invalid)?,
        Resource::Tui { runtime } => return Ok(Entry::Tui(runtime)),
        Resource::Status(Status::Show(c)) => (c, Action::StatusShow),
        Resource::Status(Status::Watch(c)) => (c, Action::StatusWatch),
        Resource::Repo(Repo::List(c)) => (c, Action::RepoList),
        Resource::Repo(Repo::Show(s)) => (s.connection, Action::RepoShow { repo: s.repo }),
        Resource::Repo(Repo::Pause {
            selection,
            key,
            wait,
            timeout,
        }) => (
            selection.connection,
            Action::RepoPause {
                repo: selection.repo,
                key,
                wait,
                timeout: timeout.unwrap_or(60),
            },
        ),
        Resource::Repo(Repo::Enroll(Enroll::Preview { preview, config })) => (
            preview.connection,
            Action::EnrollPreview {
                repo: preview.repo,
                config,
                timeout: preview.timeout,
            },
        ),
        Resource::Repo(Repo::Destination(Destination::Preview {
            preview,
            revision,
            file,
        })) => (
            preview.connection,
            Action::DestinationPreview {
                repo: preview.repo,
                revision,
                file,
                timeout: preview.timeout,
            },
        ),
        Resource::Operation(Operation::Show(r)) => {
            (r.connection, Action::OperationShow { id: r.id })
        }
        Resource::Operation(Operation::Wait { receipt, timeout }) => (
            receipt.connection,
            Action::OperationWait {
                id: receipt.id,
                timeout,
            },
        ),
        Resource::Completion(Completion::Generate { shell }) => {
            let generator = match shell {
                Shell::Bash => clap_complete::Shell::Bash,
                Shell::Zsh => clap_complete::Shell::Zsh,
                Shell::Fish => clap_complete::Shell::Fish,
            };
            let mut script = Vec::new();
            let mut root = if name == "mesh" {
                public_commands()
            } else {
                Cli::command().name(name)
            };
            clap_complete::generate(generator, &mut root, name, &mut script);
            if generator == clap_complete::Shell::Fish {
                fish_preview_options(&root, &mut script);
            }
            return Ok(Entry::Completion(script));
        }
    };
    Ok(Entry::Daemon(DaemonArgs {
        runtime: connection.runtime,
        json: connection.json,
        action,
    }))
}

// clap_complete 4.6 skips options below two subcommands in Fish.
// Generate the preview leaves separately and scope each rule to its path.
fn fish_preview_options(root: &clap::Command, script: &mut Vec<u8>) {
    use clap_complete::Generator;
    let name = root.get_name();
    let repo = root.find_subcommand("repo").expect("repo command");
    for group in repo.get_subcommands() {
        let Some(preview) = group.find_subcommand("preview") else {
            continue;
        };
        let mut rules = Vec::new();
        clap_complete::Shell::Fish.generate(preview, &mut rules);
        let prefix = format!(
            r#"complete -c {name} -n "__fish_{name}_using_subcommand repo; and __fish_seen_subcommand_from {}; and __fish_seen_subcommand_from preview""#,
            group.get_name()
        );
        let source = String::from_utf8(rules).expect("Fish script is UTF-8");
        let leaf = format!("complete -c {}", preview.get_bin_name().unwrap());
        for rule in source.lines() {
            if let Some(options) = rule.strip_prefix(&leaf) {
                script.extend_from_slice(prefix.as_bytes());
                script.extend_from_slice(options.as_bytes());
                script.push(b'\n');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn parse(line: &str) -> Result<Entry, UsageError> {
        let args = std::iter::once("meshed")
            .chain(line.split_ascii_whitespace())
            .map(OsString::from)
            .collect::<Vec<_>>();
        parse_entry(&args)
    }

    #[test]
    fn legacy_entry_does_not_run_the_default() {
        for args in [
            "",
            "--help",
            "--version",
            "--check",
            "--dry-run",
            "--render-launch-agent",
            "--repo list",
            "--config c --state-dir s --log-dir l",
            "--config -h --check",
        ] {
            assert_eq!(parse(args).unwrap(), Entry::Legacy);
        }
    }

    #[test]
    fn only_enabled_actions_are_exposed() {
        Cli::command().debug_assert();
        fn paths(cmd: &clap::Command, prefix: String, result: &mut Vec<String>) {
            if !cmd.has_subcommands() {
                result.push(prefix);
                return;
            }
            for child in cmd.get_subcommands() {
                paths(child, format!("{prefix} {}", child.get_name()), result);
            }
        }
        let mut actual = Vec::new();
        paths(&Cli::command(), "meshed".into(), &mut actual);
        assert_eq!(
            actual,
            [
                "meshed destination list",
                "meshed destination setup",
                "meshed destination preview",
                "meshed destination apply",
                "meshed sync list",
                "meshed sync preview",
                "meshed sync upgrade",
                "meshed sync refresh",
                "meshed sync review",
                "meshed sync pending",
                "meshed sync propose",
                "meshed sync decide",
                "meshed sync rebind",
                "meshed sync exclusions",
                "meshed sync pause",
                "meshed sync resume",
                "meshed sync detach",
                "meshed sync details",
                "meshed sync enable",
                "meshed sync status",
                "meshed sync issues",
                "meshed sync history",
                "meshed sync compare",
                "meshed sync restore",
                "meshed sync restore-apply",
                "meshed sync recovery export",
                "meshed sync recovery inspect",
                "meshed sync recovery extract",
                "meshed status show",
                "meshed status watch",
                "meshed repo list",
                "meshed repo show",
                "meshed repo pause",
                "meshed repo enroll preview",
                "meshed repo destination preview",
                "meshed operation show",
                "meshed operation wait",
                "meshed tui",
                "meshed completion generate",
            ]
        );
    }

    #[test]
    fn dispatch_and_defaults() {
        assert_eq!(parse("tui --runtime r").unwrap(), Entry::Tui("r".into()));
        let id = String::from("0123456789abcdef0123456789abcdef");
        for (line, action) in [
            ("status show", Action::StatusShow),
            ("status watch", Action::StatusWatch),
            ("repo list", Action::RepoList),
            (
                "repo show show",
                Action::RepoShow {
                    repo: "show".into(),
                },
            ),
            (
                "repo pause list --key=--help",
                Action::RepoPause {
                    repo: "list".into(),
                    key: "--help".into(),
                    wait: false,
                    timeout: 60,
                },
            ),
            (
                "repo pause list --wait --timeout 1 --key A.b_9-",
                Action::RepoPause {
                    repo: "list".into(),
                    key: "A.b_9-".into(),
                    wait: true,
                    timeout: 1,
                },
            ),
            (
                "repo enroll preview a --config -",
                Action::EnrollPreview {
                    repo: "a".into(),
                    config: "-".into(),
                    timeout: 300,
                },
            ),
            (
                "repo destination preview b --revision 18446744073709551615 --file f --timeout 86400",
                Action::DestinationPreview {
                    repo: "b".into(),
                    file: "f".into(),
                    revision: u64::MAX,
                    timeout: 86400,
                },
            ),
            (
                "operation show 0123456789abcdef0123456789abcdef",
                Action::OperationShow { id: id.clone() },
            ),
            (
                "operation wait 0123456789abcdef0123456789abcdef",
                Action::OperationWait { id, timeout: 60 },
            ),
        ] {
            assert!(parse(line).is_err(), "runtime is required: {line}");
            assert_eq!(
                parse(&format!("{line} --json --runtime r")).unwrap(),
                Entry::Daemon(DaemonArgs {
                    runtime: "r".into(),
                    json: true,
                    action
                })
            );
        }
    }

    #[test]
    fn options_are_scoped_and_values_are_bounded() {
        for bad in [
            "repo pause list",
            "repo pause list --key=",
            "repo pause list --key !",
            "repo pause list --key x --timeout 2",
            "status show --key k",
            "status watch --timeout 60",
            "repo show _leading",
            "repo show Upper",
            "repo show a/b",
            "repo list --wait",
            "repo list --json --json",
            "repo list --runtime",
            "operation show abc",
            "operation wait 0123456789abcdef0123456789abcdef --timeout 86401",
            "repo destination preview a --revision 1",
            "repo destination preview a --revision 18446744073709551616 --file -",
            "repo destination preview a --revision +1 --file -",
            "repo destination preview a --file -",
            "repo enroll preview a",
            "repo enroll preview a --config c --timeout 0",
            "repo --json list",
            "status --runtime r show",
            "status show --dry-run",
        ] {
            assert!(parse(&format!("{bad} --runtime r")).is_err(), "{bad}");
        }
        for (command, limit) in [("repo pause list --key", 256), ("repo show", 64)] {
            let at_limit = "x".repeat(limit);
            assert!(parse(&format!("{command} {at_limit} --runtime r")).is_ok());
            assert!(parse(&format!("{command} {at_limit}x --runtime r")).is_err());
        }
    }

    #[test]
    fn only_paths_accept_non_utf8() {
        let bad = OsString::from_vec(vec![0xff]);
        let mut argv = [
            "meshed",
            "repo",
            "enroll",
            "preview",
            "a",
            "--config",
            "c",
            "--runtime",
            "r",
        ]
        .map(OsString::from);
        argv[6] = bad.clone();
        argv[8] = bad.clone();
        assert_eq!(
            parse_entry(&argv).unwrap(),
            Entry::Daemon(DaemonArgs {
                runtime: bad.clone().into(),
                json: false,
                action: Action::EnrollPreview {
                    repo: "a".into(),
                    config: bad.clone().into(),
                    timeout: 300
                }
            })
        );
        argv[4] = bad;
        assert!(parse_entry(&argv).is_err());
    }
}
