mod args;
mod backup;
mod brand;
mod daemon;
mod evidence;
mod files;
mod handoff;
mod identity;
mod install;
mod inventory;
mod launcher;
mod operations;
mod output;
mod package;
mod preview;
mod runtime;
mod setup;
mod skills;
mod status;
mod tui;
mod viewer;
mod watch;

use meshed_core::{
    Config, OperationContext, OperationId, SyncOptions, SyncReport, acquire_lock, ensure_directory,
    read_regular, render_launch_agent, sync_repository, validate_config,
};
use std::{
    env,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    pin::pin,
    process::ExitCode,
};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
fn absolute(p: &Path) -> Result<PathBuf, String> {
    let p = if p.is_absolute() {
        p.to_path_buf()
    } else {
        env::current_dir().map_err(|e| e.to_string())?.join(p)
    };
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::Normal(x) => out.push(x),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    Ok(out)
}
pub async fn start(name: &'static str) -> ExitCode {
    match run(name).await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let prefix = if name == "meshed" {
                "repo-sync"
            } else {
                "mesh"
            };
            eprintln!("{prefix}: {error}");
            ExitCode::FAILURE
        }
    }
}
#[derive(Default)]
struct Options {
    repo: Option<String>,
}
fn local_output(bytes: &[u8]) -> u8 {
    use std::io::Write;
    u8::from(std::io::stdout().lock().write_all(bytes).is_err())
}

async fn run(name: &'static str) -> Result<u8, String> {
    use args::Entry;
    // Keep packaged identity and the legacy default independent of the caller's argv[0].
    let argv: Vec<_> = std::iter::once(name.into())
        .chain(env::args_os().skip(1))
        .collect();
    if name == "mesh" {
        let cmd = argv.get(1).and_then(|a| a.to_str());
        let tail = &argv[1..];
        if cmd == Some("install") {
            if tail.get(1).is_some_and(|s| s == "--skills-only") {
                return skills::entry(&tail[2..]);
            }
            return setup::entry(&tail[1..]).await;
        }
        if cmd == Some("help") && tail.get(1).is_some_and(|s| s == "install") {
            return setup::entry(&["--help".into()]).await;
        }
        let json = tail.iter().any(|a| a == "--json");
        if cmd == Some("help")
            && tail.len() == 2
            && matches!(tail[1].to_str(), Some("init" | "service"))
        {
            return install::entry(&[tail[1].clone(), "--help".into()]);
        }
        if matches!(cmd, Some("init" | "service")) {
            return install::entry(tail);
        }
        if (cmd == Some("help")
            && tail.len() == 2
            && matches!(tail[1].to_str(), Some("doctor" | "run")))
            || (matches!(cmd, Some("doctor" | "run"))
                && tail.iter().any(|a| a == "-h" || a == "--help"))
        {
            return Ok(local_output(b"mesh doctor [--json] [--require-healthy]\nmesh status [show] [--json] [--require-healthy]\nmesh run [--config PATH] [--state-dir PATH] [--log-dir PATH] [--repo ID] (can commit and push)\n"));
        }
        if cmd == Some("doctor") {
            return inventory::inspect("doctor", &tail[1..]).await;
        }
        if cmd == Some("status") {
            let flags = if tail.get(1).is_some_and(|a| a == "show") {
                &tail[2..]
            } else {
                &tail[1..]
            };
            if flags
                .iter()
                .all(|a| a == "--json" || a == "--require-healthy")
            {
                return inventory::inspect("status", flags).await;
            }
        }
        if cmd == Some("run") {
            return run_legacy(name, &tail[1..]).await;
        }
        if json && tail.iter().any(|a| a == "--check") && cmd.is_some_and(|c| c.starts_with("--")) {
            return check_json(tail);
        }
    }
    Ok(match args::parse_entry(&argv) {
        Ok(Entry::Legacy) => {
            let tail = &argv[1..];
            // Preserve only the exact old generated LaunchAgent invocation.
            let scheduled = tail.len() == 6
                && tail[0] == "--config"
                && tail[2] == "--state-dir"
                && tail[4] == "--log-dir"
                && [1, 3, 5].iter().all(|i| Path::new(&tail[*i]).is_absolute());
            if name == "mesh"
                && !scheduled
                && !tail.iter().any(|a| {
                    matches!(
                        a.to_str(),
                        Some("--check" | "--dry-run" | "--version" | "--render-launch-agent")
                    )
                })
            {
                return Ok(
                    output::Failure::input("Use mesh run to explicitly start a sync.")
                        .report(tail.iter().any(|a| a == "--json")),
                );
            }
            return run_legacy(name, tail).await;
        }
        Ok(Entry::Help(text)) => local_output(text.as_bytes()),
        Ok(Entry::Completion(script)) => local_output(&script),
        Ok(Entry::Identity(cmd)) => tokio::task::spawn_blocking(move || identity::run(cmd))
            .await
            .map_err(|_| "Identity helper unavailable.")?,
        Ok(Entry::Tui(path)) => tui::run(&path).await,
        Ok(Entry::Daemon(options)) => daemon::run(options).await,
        Err(error) if error.json => {
            output::Failure::input("Invalid command or arguments.").report(true)
        }
        Err(error) => {
            eprint!("{}", error.usage);
            2
        }
    })
}

async fn run_legacy(name: &str, argv: &[OsString]) -> Result<u8, String> {
    // `home_dir` falls back to the account database when HOME is absent, like Node.
    #[allow(deprecated)]
    let home = env::home_dir().ok_or("Cannot determine home directory")?;
    let mut options = Options::default();
    let (mut config, mut state, mut log) = (
        home.join(".config/repo-sync/repos.json"),
        home.join(".local/state/repo-sync"),
        home.join("Library/Logs/repo-sync"),
    );
    let (mut check, mut dry, mut render, mut help) = (false, false, false, false);
    let mut args = argv.iter();
    while let Some(a) = args.next() {
        let a = a.to_str().ok_or("Expected a UTF-8 option name")?;
        match a {
            "--config" | "--state-dir" | "--log-dir" | "--repo" => {
                let v = args
                    .next()
                    .filter(|v| !v.is_empty() && !v.as_encoded_bytes().starts_with(b"--"))
                    .ok_or_else(|| format!("Missing value for {a}"))?;
                match a {
                    "--config" => config = v.into(),
                    "--state-dir" => state = v.into(),
                    "--log-dir" => log = v.into(),
                    _ => {
                        options.repo = Some(
                            v.to_str()
                                .ok_or("Expected a UTF-8 repository ID")?
                                .to_owned(),
                        )
                    }
                }
            }
            "--check" => check = true,
            "--dry-run" => dry = true,
            "--render-launch-agent" => render = true,
            "--help" => help = true,
            "--version" => {
                // Answered before any configured path is touched: packagers run this to identify
                // the binary, and the default invocation is a live sync.
                println!("{name} {}", env!("CARGO_PKG_VERSION"));
                return Ok(0);
            }
            _ => return Err(format!("Unknown argument: {a}")),
        }
    }
    if [check, dry, render].into_iter().filter(|v| *v).count() > 1 {
        return Err("Choose one of --check, --dry-run, --render-launch-agent".into());
    }
    config = absolute(&config)?;
    state = absolute(&state)?;
    log = absolute(&log)?;
    if help {
        print!(
            "repo-sync [--config PATH] [--repo ID] [--check | --dry-run | --render-launch-agent]\nDefault: fetch both remotes, commit eligible changes, merge both histories, and push. Read README before activating.\n"
        );
        return Ok(0);
    }
    if !check && !render {
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
        let mut terminate = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
        let context = OperationContext {
            operation_id: OperationId(format!(
                "cli-{}-{}",
                std::process::id(),
                time::OffsetDateTime::now_utc().unix_timestamp_nanos()
            )),
            cancellation: CancellationToken::new(),
        };
        let mut run = pin!(sync_from_config(
            &config,
            &state,
            &log,
            options.repo.as_deref(),
            dry,
            &context,
        ));
        let exit = tokio::select! {
            _ = interrupt.recv() => 130,
            _ = terminate.recv() => 143,
            result = &mut run => return result,
        };

        // Await Git cleanup so the run can release its locks in order.
        context.cancellation.cancel();
        let _ = run.await;
        return Ok(exit);
    }

    let cfg = load_config(&config)?;
    if render {
        let exe = env::current_exe()
            .and_then(std::fs::canonicalize)
            .map_err(|e| e.to_string())?;
        // LaunchAgent XML cannot represent arbitrary Unix path bytes.
        if [&exe, &config, &state, &log]
            .iter()
            .any(|path| path.to_str().is_none())
        {
            return Err("Launch agent paths must be UTF-8".into());
        }
        print!("{}", render_launch_agent(&exe, &config, &state, &log, &cfg));
    } else {
        println!(
            "Configuration OK: {}",
            cfg.repos
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(0)
}

fn load_config(path: &Path) -> Result<Config, String> {
    let data = read_regular(path).map_err(|e| e.to_string())?;
    validate_config(serde_json::from_slice(&data).map_err(|e| e.to_string())?)
}

async fn sync_from_config(
    config_path: &Path,
    state: &Path,
    log: &Path,
    selected_repo: Option<&str>,
    dry_run: bool,
    context: &OperationContext,
) -> Result<u8, String> {
    ensure_directory(state).map_err(|e| e.to_string())?;
    ensure_directory(log).map_err(|e| e.to_string())?;
    let mut journal = evidence::Journal::new(log, context, dry_run);
    let Some(runner_lock) = acquire_lock(&state.join("runner.lock")).map_err(|e| e.to_string())?
    else {
        journal.record(None, "runner_lock_occupied", None);
        println!("Global sync lock occupied; skipped");
        return Ok(0);
    };
    use meshed_core::ownership::{ClaimDecision, load_claims};
    let claims = load_claims(state).map_err(|_| "Invalid backup ownership state")?;
    let raw = read_regular(config_path).map_err(|e| e.to_string())?;
    journal.bind(&raw);
    let config = validate_config(serde_json::from_slice(&raw).map_err(|e| e.to_string())?)?;
    if let Some(id) = selected_repo
        && !config.repos.iter().any(|repo| repo.id == id)
    {
        return Err(format!("Unknown repository: {id}"));
    }
    let mut failed = false;
    for repository in config
        .repos
        .iter()
        .filter(|repo| selected_repo.is_none_or(|id| repo.id == id))
    {
        if context.cancellation.is_cancelled() {
            break;
        }
        if !runner_lock.owns_path(&state.join("runner.lock")) {
            return Err("Lost global sync lock".into());
        }
        if let Some(claims) = &claims
            && !matches!(claims.decision(state, repository), Ok(ClaimDecision::Allow))
        {
            failed = true;
            journal.record(Some(&repository.id), "ownership_conflict", None);
            eprintln!(
                "{}: FAILED: backup ownership conflict or unknown identity",
                repository.id
            );
            continue;
        }
        let mut observation = evidence::Observation::default();
        let mut emit = |line: &str| {
            observation.record(line);
            println!("{line}");
        };
        let options = SyncOptions {
            repository,
            state_dir: state,
            log_dir: log,
            dry_run,
            context,
            emit: &mut emit,
        };
        let result = sync_repository(&config, options).await;
        journal.record(
            Some(&repository.id),
            observation.outcome(&result),
            Some(&observation),
        );
        match result {
            Ok(SyncReport::Failed) => failed = true,
            Ok(_) => {}
            Err(error) => {
                failed = true;
                eprintln!("{}: FAILED: {error}", repository.id);
            }
        }
    }
    Ok(u8::from(failed))
}

fn check_json(args: &[OsString]) -> Result<u8, String> {
    let mut path =
        env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/repo-sync/repos.json"));
    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        match a.to_str() {
            Some("--json" | "--check") => (),
            Some("--config" | "--repo" | "--state-dir" | "--log-dir") => {
                let Some(v) = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.as_encoded_bytes().starts_with(b"--"))
                else {
                    return Ok(output::Failure::input("Missing option value.").report(true));
                };
                if a == "--config" {
                    path = Some(v.into())
                }
            }
            _ => return Ok(output::Failure::input("Invalid configuration check.").report(true)),
        }
    }
    let Some(cfg) = path
        .and_then(|p| meshed_core::config::read_regular_bounded(&p, 1024 * 1024).ok())
        .and_then(|b| serde_json::from_slice::<meshed_protocol::StrictValue>(&b).ok())
        .and_then(|v| validate_config(v.0).ok())
    else {
        return Ok(output::Failure::input("Cannot read or validate configuration.").report(true));
    };
    output::write_record(
        &mut std::io::stdout().lock(),
        output::Record {
            kind: "check",
            data: serde_json::json!({"repository_count":cfg.repos.len()}),
            human: String::new(),
            exit: 0,
        },
        true,
    )
    .map_err(|e| e.to_string())
}
