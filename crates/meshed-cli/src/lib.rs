mod args;
mod backup;
mod brand;
mod daemon;
mod files;
mod operations;
mod output;
mod preview;
mod runtime;
mod status;
mod tui;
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
    Ok(match args::parse_entry(&argv) {
        Ok(Entry::Legacy) => return run_legacy(name, &argv[1..]).await,
        Ok(Entry::Help(text)) => local_output(text.as_bytes()),
        Ok(Entry::Completion(script)) => local_output(&script),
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
    let Some(runner_lock) = acquire_lock(&state.join("runner.lock")).map_err(|e| e.to_string())?
    else {
        println!("Global sync lock occupied; skipped");
        return Ok(0);
    };
    use meshed_core::ownership::{ClaimDecision, load_claims};
    let claims = load_claims(state).map_err(|_| "Invalid backup ownership state")?;
    let config = load_config(config_path)?;
    if let Some(id) = selected_repo
        && !config.repos.iter().any(|repo| repo.id == id)
    {
        return Err(format!("Unknown repository: {id}"));
    }
    let mut failed = false;
    let mut emit = |line: &str| println!("{line}");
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
            eprintln!(
                "{}: FAILED: backup ownership conflict or unknown identity",
                repository.id
            );
            continue;
        }
        let options = SyncOptions {
            repository,
            state_dir: state,
            log_dir: log,
            dry_run,
            context,
            emit: &mut emit,
        };
        match sync_repository(&config, options).await {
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
