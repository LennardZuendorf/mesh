use crate::git::{GitRunner, OperationContext, run_git};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::Duration,
};
pub struct RepoGit<'a, R: GitRunner> {
    pub runner: &'a R,
    pub repo: &'a Path,
    pub timeout: Duration,
    pub context: &'a OperationContext,
}
impl<R: GitRunner> RepoGit<'_, R> {
    pub async fn output(
        &self,
        args: &[OsString],
        input: Option<&[u8]>,
        env: &[(OsString, OsString)],
    ) -> Result<crate::git::GitOutput, String> {
        run_git(
            self.runner,
            self.repo,
            args,
            self.timeout,
            input,
            env,
            self.context,
        )
        .await
        .map_err(|e| format!("Git failed: {e:?}"))
    }
    pub async fn checked(
        &self,
        args: &[OsString],
        input: Option<&[u8]>,
        env: &[(OsString, OsString)],
    ) -> Result<Vec<u8>, String> {
        let o = self.output(args, input, env).await?;
        if !o.status.success() {
            let err = if o.stderr.is_empty() {
                &o.stdout
            } else {
                &o.stderr
            };
            return Err(format!(
                "Git {} failed ({}): {}",
                args.first()
                    .map(|a| display_bytes(a.as_bytes()))
                    .unwrap_or_default(),
                o.status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| o.status.to_string()),
                display_bytes(err)
            ));
        }
        Ok(o.stdout)
    }
}
pub fn args(a: &[&str]) -> Vec<OsString> {
    a.iter().map(OsString::from).collect()
}
pub fn split_nul(b: &[u8]) -> Vec<OsString> {
    b.split(|x| *x == 0)
        .filter(|x| !x.is_empty())
        .map(|x| OsString::from_vec(x.to_vec()))
        .collect()
}
pub fn display_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim_end().to_owned(),
        Err(_) => format!(
            "hex:{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ),
    }
}
pub fn git_has_gitlink(entries: &[u8]) -> bool {
    entries
        .split(|b| *b == 0)
        .any(|entry| entry.starts_with(b"160000 "))
}
pub fn path_output(mut b: Vec<u8>) -> PathBuf {
    if b.last() == Some(&b'\n') {
        b.pop();
    }
    PathBuf::from(OsString::from_vec(b))
}
pub(crate) fn paths_input(p: &[OsString]) -> Vec<u8> {
    let mut b = Vec::new();
    for x in p {
        b.extend_from_slice(x.as_bytes());
        b.push(0)
    }
    b
}
pub async fn assert_no_recreated_deletions<R: GitRunner>(g: &RepoGit<'_, R>) -> Result<(), String> {
    let b = g
        .checked(
            &args(&[
                "diff",
                "--cached",
                "--diff-filter=D",
                "--name-only",
                "--no-renames",
                "-z",
            ]),
            None,
            &[],
        )
        .await?;
    for p in split_nul(&b) {
        match fs::symlink_metadata(g.repo.join(p)) {
            Ok(_) => {
                return Err(
                    "Overlapping staged and unstaged paths; a staged deletion was recreated".into(),
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
pub async fn changed_paths<R: GitRunner>(g: &RepoGit<'_, R>) -> Result<Vec<OsString>, String> {
    assert_no_recreated_deletions(g).await?;
    let staged = split_nul(
        &g.checked(
            &args(&["diff", "--cached", "--name-only", "--no-renames", "-z"]),
            None,
            &[],
        )
        .await?,
    );
    let mut working = split_nul(
        &g.checked(
            &args(&["diff", "--name-only", "--no-renames", "-z"]),
            None,
            &[],
        )
        .await?,
    );
    working.extend(split_nul(
        &g.checked(
            &args(&["ls-files", "--others", "--exclude-standard", "-z"]),
            None,
            &[],
        )
        .await?,
    ));
    let s: BTreeSet<_> = staged.into_iter().collect();
    if working.iter().any(|p| s.contains(p)) {
        return Err("Overlapping staged and unstaged paths".into());
    }
    Ok(s.into_iter()
        .chain(working)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect())
}
// Git can retain a tracked directory's spelling when adding a file discovered
// under another spelling on a case-insensitive filesystem.
fn directory_entry(repo: &Path, path: &OsStr) -> Result<(u64, u64, OsString), String> {
    let path = Path::new(path);
    let name = path.file_name().ok_or("Missing filename in Git path")?;
    let parent = fs::metadata(repo.join(path.parent().ok_or("Missing parent in Git path")?))
        .map_err(|e| e.to_string())?;
    Ok((parent.dev(), parent.ino(), name.into()))
}

pub async fn stage_paths<R: GitRunner>(
    g: &RepoGit<'_, R>,
    paths: &[OsString],
    env: &[(OsString, OsString)],
) -> Result<BTreeMap<OsString, OsString>, String> {
    let tracked: BTreeSet<_> = split_nul(
        &g.checked(&args(&["ls-files", "--cached", "-z"]), None, env)
            .await?,
    )
    .into_iter()
    .collect();
    let untracked: BTreeSet<_> = split_nul(
        &g.checked(
            &args(&["ls-files", "--others", "--exclude-standard", "-z"]),
            None,
            env,
        )
        .await?,
    )
    .into_iter()
    .collect();
    let updates: Vec<_> = paths
        .iter()
        .filter(|p| tracked.contains(*p))
        .cloned()
        .collect();
    let additions: Vec<_> = paths
        .iter()
        .filter(|p| untracked.contains(*p))
        .cloned()
        .collect();
    for (flag, selected) in [("-u", &updates), ("-A", &additions)] {
        if !selected.is_empty() {
            let mut a = if env.is_empty() {
                vec![]
            } else {
                args(&["-c", "core.splitIndex=false"])
            };
            a.extend(args(&[
                "add",
                flag,
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ]));
            g.checked(&a, Some(&paths_input(selected)), env).await?;
        }
    }
    let entries = g
        .checked(&args(&["ls-files", "--stage", "-z"]), None, env)
        .await?;
    if git_has_gitlink(&entries) {
        return Err("Staged snapshot contains a gitlink (nested repository)".into());
    }

    let mut aliases = BTreeMap::new();
    if !additions.is_empty() {
        let mut new_names = BTreeSet::new();
        for entry in entries.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            let tab = entry
                .iter()
                .position(|&b| b == b'\t')
                .ok_or("Invalid Git index entry")?;
            let name = OsStr::from_bytes(&entry[tab + 1..]);
            if !tracked.contains(name) {
                new_names.insert(name);
            }
        }
        let unmatched: Vec<_> = additions
            .iter()
            .filter(|p| !new_names.remove(p.as_os_str()))
            .collect();
        let mut by_entry = BTreeMap::new();
        for name in new_names {
            if by_entry
                .insert(directory_entry(g.repo, name)?, name)
                .is_some()
            {
                return Err("Ambiguous directory spelling in staged index".into());
            }
        }
        for path in unmatched {
            let name = by_entry
                .remove(&directory_entry(g.repo, path)?)
                .ok_or("Addition did not match a new Git index entry")?;
            aliases.insert(path.clone(), name.into());
        }
        if !by_entry.is_empty() {
            return Err("Unexpected new entries in staged index".into());
        }
    }
    Ok(aliases)
}
fn quote_alt(p: &OsStr) -> OsString {
    let mut b = vec![b'"'];
    for &x in p.as_bytes() {
        match x {
            b'\\' | b'"' => {
                b.push(b'\\');
                b.push(x)
            }
            0..=31 | 127..=255 => b.extend_from_slice(format!("\\{:03o}", x).as_bytes()),
            _ => b.push(x),
        }
    }
    b.push(b'"');
    OsString::from_vec(b)
}
pub async fn validate_candidate<R: GitRunner>(
    g: &RepoGit<'_, R>,
    state: &Path,
    paths: &[OsString],
) -> Result<BTreeMap<OsString, OsString>, String> {
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let index = path_output(
        g.checked(
            &args(&["rev-parse", "--path-format=absolute", "--git-path", "index"]),
            None,
            &[],
        )
        .await?,
    );
    let objects = path_output(
        g.checked(
            &args(&[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ]),
            None,
            &[],
        )
        .await?,
    );
    let bytes = crate::read_regular(&index).map_err(|e| e.to_string())?;
    let dir = tempfile::Builder::new()
        .prefix("candidate-")
        .tempdir_in(state)
        .map_err(|e| e.to_string())?;
    let ix = dir.path().join("index");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&ix)
        .map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    let obj = dir.path().join("objects");
    std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(false), 0o700)
        .create(&obj)
        .map_err(|e| e.to_string())?;
    let env = vec![
        ("GIT_INDEX_FILE".into(), ix.into_os_string()),
        ("GIT_OBJECT_DIRECTORY".into(), obj.into_os_string()),
        (
            "GIT_ALTERNATE_OBJECT_DIRECTORIES".into(),
            quote_alt(objects.as_os_str()),
        ),
    ];
    stage_paths(g, paths, &env).await
}
