use crate::{
    Repository,
    candidate::{RepoGit, args, display_bytes, git_has_gitlink, path_output},
    git::GitRunner,
};
use std::{ffi::OsString, fs};
pub async fn preflight<R: GitRunner>(
    g: &RepoGit<'_, R>,
    repo: &Repository,
) -> Result<Vec<u8>, String> {
    let root = path_output(
        g.checked(&args(&["rev-parse", "--show-toplevel"]), None, &[])
            .await?,
    );
    if fs::canonicalize(root).map_err(|e| e.to_string())? != g.repo {
        return Err("Configured path is not the repository root".into());
    }
    let mut a = args(&["check-ref-format", "--branch"]);
    a.push(repo.branch.clone().into());
    g.checked(&a, None, &[]).await?;
    let branch = g
        .checked(
            &args(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
            None,
            &[],
        )
        .await?;
    if branch.strip_suffix(b"\n").unwrap_or(&branch) != repo.branch.as_bytes() {
        return Err(format!(
            "Expected branch {}, found {}",
            repo.branch,
            display_bytes(branch.strip_suffix(b"\n").unwrap_or(&branch))
        ));
    }
    let a = vec![
        OsString::from("config"),
        "--get".into(),
        "--default".into(),
        "".into(),
        format!("branch.{}.mergeOptions", repo.branch).into(),
    ];
    let options = g.checked(&a, None, &[]).await?;
    if options.iter().any(|b| !b.is_ascii_whitespace()) {
        return Err("Custom branch mergeOptions are unsupported; review that Git configuration before enabling automatic merges".into());
    }
    let gitdir = path_output(
        g.checked(&args(&["rev-parse", "--absolute-git-dir"]), None, &[])
            .await?,
    );
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "BISECT_START",
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "index.lock",
    ] {
        match fs::symlink_metadata(gitdir.join(name)) {
            Ok(_) => return Err(format!("Git operation or lock exists: {name}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    if !g
        .checked(&args(&["ls-files", "--unmerged", "-z"]), None, &[])
        .await?
        .is_empty()
    {
        return Err("Unmerged index entries exist".into());
    }
    let index = g
        .checked(&args(&["ls-files", "--stage", "-z"]), None, &[])
        .await?;
    if git_has_gitlink(&index) {
        return Err(
            "Gitlinks/submodules exist; repair their parent tracking before enabling sync".into(),
        );
    }
    for remote in &repo.remotes {
        for push in [false, true] {
            let mut a = args(&["remote", "get-url"]);
            if push {
                a.push("--push".into())
            }
            a.push("--all".into());
            a.push(remote.name.clone().into());
            let out = g.checked(&a, None, &[]).await?;
            if out.strip_suffix(b"\n").unwrap_or(&out) != remote.url.as_bytes() {
                return Err(format!(
                    "Unexpected {} {} URL",
                    remote.name,
                    if push { "push" } else { "fetch" }
                ));
            }
        }
    }
    for v in ["GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"] {
        g.checked(&args(&["var", v]), None, &[]).await?;
    }
    let mut head = g.checked(&args(&["rev-parse", "HEAD"]), None, &[]).await?;
    if head.last() == Some(&b'\n') {
        head.pop();
    }
    Ok(head)
}
