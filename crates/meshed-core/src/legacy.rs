use crate::{
    Config, Repository,
    candidate::{
        RepoGit, args, assert_no_recreated_deletions, changed_paths, display_bytes,
        git_has_gitlink, paths_input, split_nul, stage_paths, validate_candidate,
    },
    git::{GitRunner, OperationContext, ProcessGitRunner},
    locks::{acquire_lock, repository_lock_path},
    preflight::preflight,
};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Component, Path},
    time::Duration,
};
pub struct SyncOptions<'a> {
    pub repository: &'a Repository,
    pub state_dir: &'a Path,
    pub log_dir: &'a Path,
    pub dry_run: bool,
    pub context: &'a OperationContext,
    pub emit: &'a mut (dyn FnMut(&str) + Send),
}
#[derive(Debug)]
pub enum SyncReport {
    Skipped,
    DryRun { changed_paths: usize, head: String },
    Published { head: String },
    Failed,
}
pub type SyncError = String;
fn line(file: &mut File, emit: &mut (dyn FnMut(&str) + Send), s: &str) -> Result<(), String> {
    let format = time::format_description::parse_borrowed::<2>(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z",
    )
    .map_err(|e| e.to_string())?;
    let stamp = time::OffsetDateTime::now_utc()
        .format(&format)
        .map_err(|e| e.to_string())?;
    let msg = format!("{stamp} {s}");
    writeln!(file, "{msg}").map_err(|e| e.to_string())?;
    emit(&msg);
    Ok(())
}
fn oid(b: &[u8]) -> Result<String, String> {
    let b = b.strip_suffix(b"\n").unwrap_or(b);
    let s = std::str::from_utf8(b).map_err(|e| e.to_string())?;
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Invalid Git object ID".into());
    }
    Ok(s.into())
}
async fn head<R: GitRunner>(g: &RepoGit<'_, R>) -> Result<String, String> {
    oid(&g.checked(&args(&["rev-parse", "HEAD"]), None, &[]).await?)
}
async fn tree<R: GitRunner>(g: &RepoGit<'_, R>, label: &str, sha: &str) -> Result<(), String> {
    let mut a = args(&["ls-tree", "-rz"]);
    a.push(sha.into());
    if git_has_gitlink(&g.checked(&a, None, &[]).await?) {
        return Err(format!(
            "{label} contains gitlinks/submodules; no merge or push performed"
        ));
    }
    Ok(())
}
async fn ancestor<R: GitRunner>(g: &RepoGit<'_, R>, old: &str, new: &str) -> Result<bool, String> {
    let mut a = args(&["merge-base", "--is-ancestor"]);
    a.extend([old.into(), new.into()]);
    let o = g.output(&a, None, &[]).await?;
    match o.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "Git merge-base failed ({}): {}",
            o.status,
            display_bytes(if o.stderr.is_empty() {
                &o.stdout
            } else {
                &o.stderr
            })
        )),
    }
}
async fn ready<R: GitRunner>(
    g: &RepoGit<'_, R>,
    r: &Repository,
    current: &str,
) -> Result<(), String> {
    if oid(&preflight(g, r).await?)? != current {
        return Err(
            "Branch or HEAD moved concurrently; no further merges or pushes performed".into(),
        );
    }
    if !g
        .checked(
            &args(&["status", "--porcelain=v1", "-z", "--untracked-files=normal"]),
            None,
            &[],
        )
        .await?
        .is_empty()
    {
        return Err("Working tree or index changed concurrently; preserve the edits and retry when clean; no pushes performed".into());
    }
    tree(g, "Local HEAD", current).await
}
async fn merge_tip<R: GitRunner>(
    g: &RepoGit<'_, R>,
    name: &str,
    sha: &str,
    current: &str,
    ff: bool,
) -> Result<String, String> {
    let mut command = args(&[
        "-c",
        "rerere.enabled=false",
        "merge",
        if ff { "--ff-only" } else { "--no-ff" },
        "--no-edit",
        "--no-autostash",
        "--no-overwrite-ignore",
        "--no-rerere-autoupdate",
    ]);
    if !ff {
        command.extend([
            OsString::from("-m"),
            format!("chore(sync): merge {name}").into(),
        ]);
    }
    command.push(sha.into());
    let result = async {
        g.checked(&command, None, &[]).await?;
        let new = head(g).await?;
        if ff {
            if new != sha {
                return Err("HEAD moved during fast-forward".into());
            }
        } else {
            let mut command = args(&["rev-list", "--parents", "-n", "1"]);
            command.push(new.clone().into());
            let output = g.checked(&command, None, &[]).await?;
            let parents: Vec<_> = output
                .split(|b| b.is_ascii_whitespace())
                .filter(|p| !p.is_empty())
                .collect();
            if parents.len() != 3
                || parents[0] != new.as_bytes()
                || parents[1] != current.as_bytes()
                || parents[2] != sha.as_bytes()
            {
                return Err("HEAD moved during merge".into());
            }
        }
        Ok(new)
    }
    .await;
    result.map_err(|e: String| format!("{name} merge failed: {e}. No pushes performed; Git state and files were preserved. Manual recovery: stop the scheduler and inspect git status; resolve and commit an in-progress merge before retrying. No automatic merge abort or reset was attempted"))
}
async fn cycle<R: GitRunner>(
    g: &RepoGit<'_, R>,
    r: &Repository,
    o: &mut SyncOptions<'_>,
    file: &mut File,
) -> Result<SyncReport, String> {
    let initial = oid(&preflight(g, r).await?)?;
    if o.dry_run {
        let p = changed_paths(g).await?;
        validate_candidate(g, o.state_dir, &p).await?;
        line(
            file,
            o.emit,
            &format!(
                "{}: dry-run: {} changed paths; {} explicit groups; HEAD {}; would fetch and reconcile origin then mirror before pushing; remote state/auth/signing not tested",
                r.id,
                p.len(),
                r.groups.len(),
                initial
            ),
        )?;
        return Ok(SyncReport::DryRun {
            changed_paths: p.len(),
            head: initial,
        });
    }
    let mut tips = Vec::new();
    for name in ["origin", "mirror"] {
        let refname = format!("refs/remotes/{name}/{}", r.branch);
        let refspec = format!("+refs/heads/{}:{refname}", r.branch);
        let mut a = args(&[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
        ]);
        a.extend([name.into(), refspec.into()]);
        let result = async {
            g.checked(&a, None, &[]).await?;
            let mut a = args(&["rev-parse", "--verify"]);
            a.push(format!("{refname}^{{commit}}").into());
            oid(&g.checked(&a, None, &[]).await?)
        }
        .await;
        match result {
            Ok(sha) => {
                line(file, o.emit, &format!("{}: {name} fetch OK {sha}", r.id))?;
                tips.push((name, sha))
            }
            Err(e) => line(file, o.emit, &format!("{}: {name} fetch FAILED: {e}", r.id))?,
        }
    }
    if tips.len() != 2 {
        return Err("Fetch failed; no local commits, merges, or pushes performed. Both remotes must be reachable; retry later".into());
    }
    for (name, sha) in &tips {
        tree(g, &format!("{name} fetched tree"), sha).await?;
        let mut a = args(&["merge-base"]);
        a.extend([initial.clone().into(), sha.into()]);
        let res = g.output(&a, None, &[]).await?;
        match res.status.code() {
            Some(0) => {}
            Some(1) => {
                return Err(format!(
                    "{name} has unrelated history (no common ancestor); manual reconciliation required before any local commit or push"
                ));
            }
            _ => {
                return Err(format!(
                    "Git merge-base failed: {}",
                    display_bytes(&res.stderr)
                ));
            }
        }
    }
    if oid(&preflight(g, r).await?)? != initial {
        return Err(
            "Branch or HEAD moved during fetch; no local commits, merges, or pushes performed"
                .into(),
        );
    }
    let paths = changed_paths(g).await?;
    let aliases = validate_candidate(g, o.state_dir, &paths).await?;
    let mut grouped: Vec<Vec<OsString>> = vec![Vec::new(); r.groups.len() + 1];
    for path in paths {
        let bytes = aliases.get(&path).unwrap_or(&path).as_bytes();
        let index = r
            .groups
            .iter()
            .position(|group| {
                let prefix = group.path.as_bytes();
                bytes == prefix
                    || (bytes.starts_with(prefix) && bytes.get(prefix.len()) == Some(&b'/'))
            })
            .unwrap_or(r.groups.len());
        grouped[index].push(path);
    }
    let groups = grouped.into_iter().zip(
        r.groups
            .iter()
            .map(|g| g.commit_message.as_str())
            .chain(std::iter::once(r.commit_message.as_str())),
    );
    let mut current = initial;
    for (paths, message) in groups {
        if paths.is_empty() {
            continue;
        }
        let branch = g
            .checked(
                &args(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
                None,
                &[],
            )
            .await?;
        if head(g).await? != current
            || branch.strip_suffix(b"\n").unwrap_or(&branch) != r.branch.as_bytes()
        {
            return Err("Branch or HEAD moved concurrently; no further commits, merges, or pushes performed".into());
        }
        assert_no_recreated_deletions(g).await?;
        let staged_aliases = stage_paths(g, &paths, &[]).await?;
        if paths
            .iter()
            .any(|p| staged_aliases.get(p) != aliases.get(p))
        {
            return Err("Staged path spelling changed since candidate validation".into());
        }
        let commit_paths: Vec<_> = paths
            .into_iter()
            .map(|p| aliases.get(&p).cloned().unwrap_or(p))
            .collect();
        let staged: BTreeSet<_> = split_nul(
            &g.checked(
                &args(&["diff", "--cached", "--name-only", "--no-renames", "-z"]),
                None,
                &[],
            )
            .await?,
        )
        .into_iter()
        .collect();
        if commit_paths.iter().any(|p| staged.contains(p)) {
            assert_no_recreated_deletions(g).await?;
            let mut a = args(&[
                "commit",
                "--only",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
                "-m",
            ]);
            a.push(message.into());
            g.checked(&a, Some(&paths_input(&commit_paths)), &[])
                .await?;
            current = head(g).await?;
            line(
                file,
                o.emit,
                &format!("{}: committed {current} ({message})", r.id),
            )?
        }
    }
    for (name, sha) in &tips {
        ready(g, r, &current).await?;
        if ancestor(g, sha, &current).await? {
            line(
                file,
                o.emit,
                &format!("{}: {name} merge already incorporated {sha}", r.id),
            )?;
            continue;
        }
        let ff = ancestor(g, &current, sha).await?;
        let merged = merge_tip(g, name, sha, &current, ff).await?;
        current = merged;
        line(
            file,
            o.emit,
            &format!(
                "{}: {name} merge {} {current}",
                r.id,
                if ff { "fast-forward" } else { "OK" }
            ),
        )?;
    }
    ready(g, r, &current).await?;
    let mut ok = true;
    for name in ["origin", "mirror"] {
        let mut a = args(&["push", "--porcelain"]);
        a.extend([
            name.into(),
            format!("{current}:refs/heads/{}", r.branch).into(),
        ]);
        match g.checked(&a, None, &[]).await {
            Ok(_) => line(file, o.emit, &format!("{}: {name} OK {current}", r.id))?,
            Err(e) => {
                ok = false;
                line(file, o.emit, &format!("{}: {name} FAILED: {e}", r.id))?
            }
        }
    }
    Ok(if ok {
        SyncReport::Published { head: current }
    } else {
        SyncReport::Failed
    })
}
pub async fn sync_repository(
    config: &Config,
    mut options: SyncOptions<'_>,
) -> Result<SyncReport, SyncError> {
    let configured_path = &options.repository.path;
    let canonical = fs::canonicalize(configured_path)
        .map_err(|e| format!("Configured path cannot be resolved: {e}"))?;
    if configured_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        let lexical = crate::config::lexical_normalize_path(configured_path);
        let lexical_canonical = fs::canonicalize(&lexical)
            .map_err(|e| format!("Configured path cannot be resolved lexically: {e}"))?;
        if lexical_canonical != canonical {
            return Err("Configured path resolves differently after lexical normalization".into());
        }
    }
    let lock = acquire_lock(&repository_lock_path(options.state_dir, &canonical))
        .map_err(|e| e.to_string())?;
    let Some(_guard) = lock else {
        (options.emit)(&format!(
            "{}: sync lock occupied; skipped",
            options.repository.id
        ));
        return Ok(SyncReport::Skipped);
    };
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(
            options
                .log_dir
                .join(format!("{}.log", options.repository.id)),
        )
        .map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Log is not a regular file".into());
    }
    let runner = ProcessGitRunner::new(config.ssh_auth_sock.as_deref());
    let g = RepoGit {
        runner: &runner,
        repo: &canonical,
        timeout: Duration::from_secs(config.command_timeout_seconds),
        context: options.context,
    };
    let r = options.repository;
    match cycle(&g, r, &mut options, &mut file).await {
        Ok(report) => Ok(report),
        Err(e) => {
            line(&mut file, options.emit, &format!("{}: FAILED: {e}", r.id))?;
            Ok(SyncReport::Failed)
        }
    }
}
