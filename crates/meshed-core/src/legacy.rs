use crate::{
    Config, Repository,
    candidate::{
        RepoGit, args, assert_no_recreated_deletions, changed_paths, display_bytes,
        git_has_gitlink, paths_input, split_nul, stage_paths, validate_candidate,
    },
    git::{GitRunner, OperationContext, ProcessGitRunner},
    locks::{acquire_lock, repository_lock_path},
    preflight::preflight,
    targets::{
        BlockReason, Delivery, DeliveryFailure, TargetOutcome, TargetPhase, TargetResult,
        TargetSpec, TargetSyncConfig, TargetSyncReport,
    },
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
pub(crate) fn exact_advertised_oid(output: &[u8], target_ref: &str) -> Result<String, String> {
    let mut found = None;
    for line in output
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
    {
        let pos = line
            .iter()
            .position(|b| *b == b'\t')
            .ok_or("Invalid target advertisement")?;
        if &line[pos + 1..] != target_ref.as_bytes() {
            continue;
        }
        if found.is_some() {
            return Err("Duplicate target advertisement".into());
        }
        let sha = oid(&line[..pos])?;
        if !matches!(sha.len(), 40 | 64) {
            return Err("Invalid advertised object ID".into());
        }
        found = Some(sha);
    }
    found.ok_or_else(|| "Target ref not advertised exactly".into())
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
    ordered: Option<(&[TargetSpec], &mut TargetSyncReport)>,
    mut phase: Option<&mut (dyn FnMut(TargetPhase) + Send)>,
) -> Result<SyncReport, String> {
    let mut ordered = ordered;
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
    if let Some(callback) = phase.as_mut() {
        callback(TargetPhase::Fetching);
    }
    let mut tips = Vec::new();
    let legacy_targets = [
        TargetSpec {
            id: "origin".into(),
            url: String::new(),
            target_ref: format!("refs/heads/{}", r.branch),
        },
        TargetSpec {
            id: "mirror".into(),
            url: String::new(),
            target_ref: format!("refs/heads/{}", r.branch),
        },
    ];
    let selected = ordered
        .as_ref()
        .map(|(targets, _)| *targets)
        .unwrap_or(&legacy_targets);
    for (index, target) in selected.iter().enumerate() {
        let name = target.id.as_str();
        let transport = if ordered.is_some() {
            target.url.as_str()
        } else {
            name
        };
        let result = async {
            if ordered.is_some() {
                let mut advertisement_args = args(&["ls-remote", "--refs", "--"]);
                advertisement_args.extend([transport.into(), target.target_ref.clone().into()]);
                let advertisement = g.checked(&advertisement_args, None, &[]).await?;
                let sha = exact_advertised_oid(&advertisement, &target.target_ref)?;
                let mut fetch = args(&[
                    "fetch",
                    "--no-tags",
                    "--no-recurse-submodules",
                    "--no-write-fetch-head",
                    "--no-prune",
                    "--no-prune-tags",
                    "--refmap=",
                    "--no-auto-maintenance",
                    "--",
                ]);
                fetch.extend([transport.into(), sha.clone().into()]);
                g.checked(&fetch, None, &[]).await?;
                let mut verify = args(&["rev-parse", "--verify"]);
                verify.push(format!("{sha}^{{commit}}").into());
                if oid(&g.checked(&verify, None, &[]).await?)? != sha {
                    return Err("Fetched object differs from advertised tip".into());
                }
                Ok(sha)
            } else {
                let refname = format!("refs/remotes/{name}/{}", r.branch);
                let refspec = format!("+{}:{refname}", target.target_ref);
                let mut fetch = args(&[
                    "fetch",
                    "--no-tags",
                    "--no-recurse-submodules",
                    "--no-write-fetch-head",
                    "--no-auto-maintenance",
                ]);
                fetch.extend([transport.into(), refspec.into()]);
                g.checked(&fetch, None, &[]).await?;
                let mut verify = args(&["rev-parse", "--verify"]);
                verify.push(format!("{refname}^{{commit}}").into());
                oid(&g.checked(&verify, None, &[]).await?)
            }
        }
        .await;
        match result {
            Ok(sha) => {
                line(file, o.emit, &format!("{}: {name} fetch OK {sha}", r.id))?;
                if let Some((_, report)) = ordered.as_mut() {
                    report.targets[index].fetched = Some(sha.clone());
                }
                tips.push((name, sha))
            }
            Err(e) => {
                if let Some((_, report)) = ordered.as_mut() {
                    report.targets[index].fetch_failed = true;
                }
                line(file, o.emit, &format!("{}: {name} fetch FAILED: {e}", r.id))?
            }
        }
    }
    if crate::sync::admit_inputs(
        selected.iter().map(|t| t.id.as_str()),
        tips.iter().map(|(name, id)| (*name, Some(id.as_str()))),
        false,
    )
    .is_none()
    {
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
    if let Some(callback) = phase.as_mut() {
        callback(TargetPhase::Committing);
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
    if let Some(callback) = phase.as_mut() {
        callback(TargetPhase::Integrating);
    }
    for (index, (name, sha)) in tips.iter().enumerate() {
        ready(g, r, &current).await?;
        use crate::sync::{Integration, integration};
        let included = ancestor(g, sha, &current).await?;
        let decision = integration(included, !included && ancestor(g, &current, sha).await?);
        if decision == Integration::Incorporated {
            line(
                file,
                o.emit,
                &format!("{}: {name} merge already incorporated {sha}", r.id),
            )?;
            if let Some((_, report)) = ordered.as_mut() {
                report.targets[index].integrated = true;
            }
            continue;
        }
        let ff = decision == Integration::FastForward;
        let merged = merge_tip(g, name, sha, &current, ff).await?;
        current = merged;
        if let Some((_, report)) = ordered.as_mut() {
            report.targets[index].integrated = true;
        }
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
    for (index, target) in selected.iter().enumerate() {
        if let Some(callback) = phase.as_mut() {
            callback(TargetPhase::Pushing);
        }
        let name = target.id.as_str();
        let transport = if ordered.is_some() {
            target.url.as_str()
        } else {
            name
        };
        let mut a = args(&["push", "--porcelain"]);
        if ordered.is_some() {
            a.extend([
                "--no-follow-tags".into(),
                "--recurse-submodules=no".into(),
                "--".into(),
            ]);
        }
        a.extend([
            transport.into(),
            format!("{current}:{}", target.target_ref).into(),
        ]);
        match g.checked(&a, None, &[]).await {
            Ok(_) => {
                if let Some(callback) = phase.as_mut() {
                    callback(TargetPhase::Verifying);
                }
                let mut a = args(&["ls-remote", "--refs", "--"]);
                a.extend([transport.into(), target.target_ref.clone().into()]);
                let verified = g
                    .checked(&a, None, &[])
                    .await
                    .ok()
                    .and_then(|out| exact_advertised_oid(&out, &target.target_ref).ok())
                    .is_some_and(|sha| {
                        crate::source::readback(&current, None, Some(&sha))
                            == crate::source::Readback::Verified
                    });
                if let Some((_, report)) = ordered.as_mut() {
                    report.targets[index].delivery = if verified {
                        Delivery::Verified {
                            sha: current.clone(),
                        }
                    } else {
                        Delivery::Failed {
                            reason: DeliveryFailure::VerificationFailed,
                        }
                    };
                }
                if verified {
                    line(
                        file,
                        o.emit,
                        &format!("{}: {name} OK {current} verified", r.id),
                    )?;
                } else {
                    ok = false;
                    line(
                        file,
                        o.emit,
                        &format!(
                            "{}: {name} FAILED: push accepted, verification failed",
                            r.id
                        ),
                    )?;
                }
            }
            Err(e) => {
                ok = false;
                if let Some((_, report)) = ordered.as_mut() {
                    report.targets[index].delivery = Delivery::Failed {
                        reason: DeliveryFailure::PushFailed,
                    };
                }
                line(file, o.emit, &format!("{}: {name} FAILED: {e}", r.id))?
            }
        }
    }
    if let Some((_, report)) = ordered.as_mut() {
        report.head = Some(current.clone());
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
    match cycle(&g, r, &mut options, &mut file, None, None).await {
        Ok(report) => Ok(report),
        Err(e) => {
            line(&mut file, options.emit, &format!("{}: FAILED: {e}", r.id))?;
            Ok(SyncReport::Failed)
        }
    }
}

async fn identity_locked<R: GitRunner>(
    g: &RepoGit<'_, R>,
) -> Result<crate::targets::RepositoryIdentity, String> {
    let root = g
        .checked(&args(&["rev-parse", "--show-toplevel"]), None, &[])
        .await
        .map_err(|_| "Cannot inspect worktree root")?;
    if fs::canonicalize(crate::candidate::path_output(root))
        .map_err(|_| "Cannot resolve worktree root")?
        != g.repo
    {
        return Err("Configured path is not the repository root".into());
    }
    let common = g
        .checked(
            &args(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
            None,
            &[],
        )
        .await
        .map_err(|_| "Cannot inspect Git common directory")?;
    let common_dir = fs::canonicalize(crate::candidate::path_output(common))
        .map_err(|_| "Cannot resolve Git common directory")?;
    Ok(crate::targets::RepositoryIdentity {
        canonical_root: g.repo.to_path_buf(),
        common_dir,
    })
}

pub(crate) async fn inspect_identity(
    config: &Config,
    repository: &Repository,
    state_dir: &Path,
    lease: &crate::LockGuard,
    context: &OperationContext,
) -> Result<crate::targets::RepositoryIdentity, String> {
    if !lease.owns_path(&state_dir.join("runner.lock")) {
        return Err("Legacy runner lease is not owned".into());
    }
    let canonical =
        fs::canonicalize(&repository.path).map_err(|_| "Cannot resolve repository root")?;
    if repository
        .path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
        && fs::canonicalize(crate::config::lexical_normalize_path(&repository.path))
            .map_err(|_| "Cannot resolve repository root")?
            != canonical
    {
        return Err("Configured path resolves differently after lexical normalization".into());
    }
    let _guard = acquire_lock(&repository_lock_path(state_dir, &canonical))
        .map_err(|_| "Repository lock failed")?
        .ok_or("Repository lock occupied")?;
    let runner = ProcessGitRunner::new(config.ssh_auth_sock.as_deref());
    let g = RepoGit {
        runner: &runner,
        repo: &canonical,
        timeout: Duration::from_secs(config.command_timeout_seconds),
        context,
    };
    identity_locked(&g).await
}

// Called with the legacy runner lease held by the caller; this function holds the
// same repository exclusion as the legacy entry point throughout the cycle.
pub(crate) async fn reconcile_ordered(
    mut input: TargetSyncConfig<'_>,
) -> Result<TargetSyncReport, String> {
    if !input.lease.owns_path(&input.state_dir.join("runner.lock")) {
        return Err("Legacy runner lease is not owned".into());
    }
    if input.targets.is_empty() {
        return Err("At least one target is required".into());
    }
    let canonical =
        fs::canonicalize(&input.repository.path).map_err(|_| "Cannot resolve repository root")?;
    if input
        .repository
        .path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        let lexical = crate::config::lexical_normalize_path(&input.repository.path);
        if fs::canonicalize(lexical).map_err(|_| "Cannot resolve repository root")? != canonical {
            return Err("Configured path resolves differently after lexical normalization".into());
        }
    }
    if input.repository.id.is_empty()
        || input.repository.id.len() > 64
        || !input
            .repository
            .id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
    {
        return Err("Invalid repository ID".into());
    }
    let mut ids = BTreeSet::new();
    for target in &input.targets {
        crate::targets::validate_target_fields(&target.id, &target.url, &target.target_ref)?;
        if !ids.insert(&target.id) {
            return Err("Duplicate target ID".into());
        }
    }
    let _guard = acquire_lock(&repository_lock_path(input.state_dir, &canonical))
        .map_err(|_| "Repository lock failed")?
        .ok_or("Repository lock occupied")?;
    let runner = ProcessGitRunner::new(input.config.ssh_auth_sock.as_deref());
    let g = RepoGit {
        runner: &runner,
        repo: &canonical,
        timeout: Duration::from_secs(input.config.command_timeout_seconds),
        context: input.context,
    };
    if &identity_locked(&g).await? != input.admitted {
        return Err("Admitted repository identity changed".into());
    }
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(input.log_dir.join(format!("{}.log", input.repository.id)))
        .map_err(|_| "Cannot open log")?;
    if !file.metadata().map_err(|_| "Cannot inspect log")?.is_file() {
        return Err("Log is not a regular file".into());
    }
    let rewrites = g
        .output(
            &args(&[
                "config",
                "--get-regexp",
                "^url\\..*\\.(insteadof|pushinsteadof)$",
            ]),
            None,
            &[],
        )
        .await
        .map_err(|_| "Cannot inspect Git URL rewrites")?;
    if rewrites.status.code() != Some(1) {
        return Err("Git URL rewrites are unsupported for target sync".into());
    }
    for target in &input.targets {
        let mut ref_args = args(&["check-ref-format"]);
        ref_args.push(target.target_ref.clone().into());
        g.checked(&ref_args, None, &[])
            .await
            .map_err(|_| "Invalid target ref")?;
    }
    let mut repository = input.repository.clone();
    repository.remotes.clear();
    let mut report = TargetSyncReport {
        head: None,
        outcome: TargetOutcome::Skipped,
        targets: input
            .targets
            .iter()
            .map(|t| TargetResult {
                id: t.id.clone(),
                fetched: None,
                fetch_failed: false,
                integrated: false,
                delivery: Delivery::NotAttempted,
            })
            .collect(),
    };
    let mut options = SyncOptions {
        repository: &repository,
        state_dir: input.state_dir,
        log_dir: input.log_dir,
        dry_run: input.dry_run,
        context: input.context,
        emit: &mut input.emit,
    };
    let outcome = cycle(
        &g,
        &repository,
        &mut options,
        &mut file,
        Some((&input.targets, &mut report)),
        Some(input.phase),
    )
    .await;
    report.outcome = match outcome {
        Ok(SyncReport::Published { .. }) => TargetOutcome::Published,
        Ok(SyncReport::Failed) => TargetOutcome::Partial,
        Ok(SyncReport::DryRun { .. }) => TargetOutcome::DryRun,
        Ok(SyncReport::Skipped) => TargetOutcome::Skipped,
        Err(_) => TargetOutcome::Blocked {
            reason: if report.targets.iter().any(|target| target.fetch_failed) {
                BlockReason::FetchFailed
            } else {
                BlockReason::ReconciliationFailed
            },
        },
    };
    Ok(report)
}

// A preview only reads local objects and remote advertisements. Unknown objects
// fail closed rather than fetching into the canonical checkout.
pub(crate) async fn validate_ordered(
    config: &Config,
    repository: &Repository,
    state_dir: &Path,
    lease: &crate::LockGuard,
    context: &OperationContext,
    targets: &[crate::targets::TargetValidationSpec],
) -> Result<crate::targets::TargetValidationReport, String> {
    use crate::targets::{TargetValidationEvidence, TargetValidationReport};
    if !lease.owns_path(&state_dir.join("runner.lock")) {
        return Err("Legacy runner lease is not owned".into());
    }
    if targets.is_empty() {
        return Err("At least one target is required".into());
    }
    let canonical =
        fs::canonicalize(&repository.path).map_err(|_| "Cannot resolve repository root")?;
    if repository
        .path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
        && fs::canonicalize(crate::config::lexical_normalize_path(&repository.path))
            .map_err(|_| "Cannot resolve repository root")?
            != canonical
    {
        return Err("Configured path resolves differently after lexical normalization".into());
    }
    let _guard = acquire_lock(&repository_lock_path(state_dir, &canonical))
        .map_err(|_| "Repository lock failed")?
        .ok_or("Repository lock occupied")?;
    let runner = ProcessGitRunner::new(config.ssh_auth_sock.as_deref());
    let g = RepoGit {
        runner: &runner,
        repo: &canonical,
        timeout: Duration::from_secs(config.command_timeout_seconds),
        context,
    };
    let partial = g
        .output(
            &args(&[
                "config",
                "--get-regexp",
                "^(extensions\\.partialclone|remote\\..*\\.promisor)$",
            ]),
            None,
            &[],
        )
        .await
        .map_err(|_| "Cannot inspect partial clone settings")?;
    if partial.status.code() != Some(1) {
        return Err("Partial clones are unsupported for read-only validation".into());
    }
    let mut local = repository.clone();
    local.remotes.clear();
    let head = oid(&preflight(&g, &local)
        .await
        .map_err(|_| "Local preflight failed")?)?;
    let common = g
        .checked(
            &args(&["rev-parse", "--path-format=absolute", "--git-common-dir"]),
            None,
            &[],
        )
        .await
        .map_err(|_| "Cannot inspect Git common directory")?;
    let common_dir = fs::canonicalize(crate::candidate::path_output(common))
        .map_err(|_| "Cannot resolve Git common directory")?;
    let rewrite = g
        .output(
            &args(&[
                "config",
                "--get-regexp",
                "^url\\..*\\.(insteadof|pushinsteadof)$",
            ]),
            None,
            &[],
        )
        .await
        .map_err(|_| "Cannot inspect Git URL rewrites")?;
    if rewrite.status.code() != Some(1) {
        return Err("Git URL rewrites are unsupported for target validation".into());
    }
    // Even an absolute file path can be a named remote in the source.
    // Advertise from an empty directory with only local transport enabled.
    let scratch = tempfile::tempdir_in(state_dir).map_err(|_| "Cannot isolate target preview")?;
    let local_transport = RepoGit {
        runner: &ProcessGitRunner::isolated(),
        repo: scratch.path(),
        timeout: g.timeout,
        context,
    };
    let mut ids = BTreeSet::new();
    let mut evidence = Vec::new();
    for target in targets {
        crate::targets::validate_target_fields(&target.id, &target.url, &target.target_ref)?;
        crate::targets::validate_checkpoint_namespace(&target.checkpoint_namespace)?;
        if !ids.insert(&target.id) {
            return Err("Duplicate target ID".into());
        }
        if !target.target_ref.starts_with("refs/heads/")
            || !target.checkpoint_namespace.starts_with("refs/")
            || target.target_ref == target.checkpoint_namespace
            || target
                .target_ref
                .starts_with(&format!("{}/", target.checkpoint_namespace))
            || target
                .checkpoint_namespace
                .starts_with(&format!("{}/", target.target_ref))
        {
            return Err("Invalid target ref or namespace".into());
        }
        for name in [&target.target_ref, &target.checkpoint_namespace] {
            let mut a = args(&["check-ref-format"]);
            a.push(name.into());
            g.checked(&a, None, &[])
                .await
                .map_err(|_| "Invalid target ref or namespace")?;
        }
        let url = &target.url;
        let mut namespace_args = args(&["ls-remote", "--refs", "--"]);
        namespace_args.push(url.into());
        let advertised_refs = local_transport
            .checked(
                &namespace_args,
                None,
                &[
                    ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
                    ("GIT_NO_LAZY_FETCH".into(), "1".into()),
                ],
            )
            .await
            .map_err(|_| "Target advertisement failed")?;
        for line in advertised_refs
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
        {
            let pos = line
                .iter()
                .position(|b| *b == b'\t')
                .ok_or("Invalid target advertisement")?;
            let name = &line[pos + 1..];
            let name = std::str::from_utf8(name).map_err(|_| "Invalid target advertisement")?;
            if name == target.checkpoint_namespace
                || target.checkpoint_namespace.starts_with(&format!("{name}/"))
            {
                return Err("Target namespace boundary is occupied".into());
            }
        }
        let sha = exact_advertised_oid(&advertised_refs, &target.target_ref)?;
        let mut object = args(&["cat-file", "-e"]);
        object.push(format!("{sha}^{{commit}}").into());
        let no_lazy = [(OsString::from("GIT_NO_LAZY_FETCH"), OsString::from("1"))];
        g.checked(&object, None, &no_lazy)
            .await
            .map_err(|_| "Advertised ancestry is unverified")?;
        let mut base = args(&["merge-base"]);
        base.extend([head.clone().into(), sha.clone().into()]);
        let result = g
            .output(&base, None, &no_lazy)
            .await
            .map_err(|_| "Advertised ancestry is unverified")?;
        if !result.status.success() {
            return Err("Advertised ancestry is unverified".into());
        }
        evidence.push(TargetValidationEvidence {
            id: target.id.clone(),
            advertised_sha: sha,
        });
    }
    let clean = g
        .checked(
            &args(&["status", "--porcelain=v1", "-z", "--untracked-files=normal"]),
            None,
            &[],
        )
        .await
        .map_err(|_| "Cannot inspect working tree")?
        .is_empty();
    if head
        != oid(&preflight(&g, &local)
            .await
            .map_err(|_| "Local preflight failed")?)?
    {
        return Err("Local HEAD changed during validation".into());
    }
    Ok(TargetValidationReport {
        head,
        clean,
        canonical_root: canonical,
        common_dir,
        targets: evidence,
    })
}
