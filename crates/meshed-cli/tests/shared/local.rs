use super::fixture::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::ffi::OsStrExt;
use std::{fs, os::unix::fs::symlink, path::Path};

const SKILLS: &str = ".claude/skills";
const IGNORE_SKILLS: &str = ".env\nignored/\n.claude/skills/\n";

fn write(f: &Fixture, name: &str, data: &str) {
    let path = f.repo.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn index(f: &Fixture) -> Vec<u8> {
    fs::read(f.repo.join(".git/index")).unwrap()
}

fn run(f: &Fixture, args: &[&str], code: i32) -> String {
    let output = f.invoke(args);
    assert_status(&output, code);
    text(&output.stdout).to_owned()
}

fn success(f: &Fixture) {
    run(f, &[], 0);
}

fn set_groups(f: &mut Fixture, groups: &[(&str, &str)]) {
    f.config["repos"][0]["groups"] = groups
        .iter()
        .map(|(path, message)| json!({"path":path,"commitMessage":message}))
        .collect();
    f.save();
}

fn tree(f: &Fixture) -> Vec<String> {
    f.git(&f.repo, &["ls-tree", "-rz", "--name-only", "HEAD"])
        .split_terminator('\0')
        .map(str::to_owned)
        .collect()
}

fn track(f: &Fixture) {
    f.git(&f.repo, &["add", "."]);
    f.git(&f.repo, &["commit", "-m", "chore: track fixture"]);
}

fn clean(f: &Fixture) {
    assert_eq!(f.git(&f.repo, &["status", "--porcelain"]), "");
}

#[test]
fn cli_exists_as_central_standalone_entry_point() {
    assert!(Path::new(env!("CARGO_BIN_EXE_meshed")).is_file());
}

#[test]
fn commits_edits_additions_deletions_and_odd_names_excludes_ignored_files() {
    let f = Fixture::new();
    let before = f.head();
    write(&f, "tracked.txt", "after\n");
    fs::remove_file(f.repo.join("delete.txt")).unwrap();
    write(&f, "hö g\nfile.txt", "odd\n");
    write(&f, ".env", "do not commit\n");
    success(&f);
    assert_ne!(before, f.head());
    f.all_equal();
    let paths = tree(&f);
    assert!(paths.iter().any(|p| p == "hö g\nfile.txt"));
    assert!(paths.iter().all(|p| p != ".env" && p != "delete.txt"));
    assert_eq!(
        f.git(&f.repo, &["log", "-1", "--format=%s"]),
        "chore(sync): save changes"
    );
}

fn ignored_parent_deletion(link: bool, staged: bool) {
    let f = Fixture::new();
    let name = ".claude/skills/deleted\nentry";
    fs::create_dir_all(f.repo.join(SKILLS)).unwrap();
    if link {
        symlink("/missing-target", f.repo.join(name)).unwrap();
    } else {
        write(&f, name, "formerly tracked\n");
    }
    track(&f);
    if staged {
        f.git(&f.repo, &["rm", "--", name]);
    } else {
        fs::remove_file(f.repo.join(name)).unwrap();
    }
    write(&f, ".claude/skills/private.txt", "keep private\n");
    write(&f, ".gitignore", IGNORE_SKILLS);
    write(&f, "new\nfile.txt", "eligible\n");
    let before = (
        f.head(),
        index(&f),
        f.remote_heads(),
        files_under(&f.repo.join(".git/objects")),
    );
    run(&f, &["--dry-run"], 0);
    assert_eq!(
        before,
        (
            f.head(),
            index(&f),
            f.remote_heads(),
            files_under(&f.repo.join(".git/objects"))
        )
    );
    success(&f);
    f.all_equal();
    let paths = tree(&f);
    assert!(
        paths
            .iter()
            .all(|p| p != name && p != ".claude/skills/private.txt")
    );
    assert!(paths.iter().any(|p| p == "new\nfile.txt"));
    assert_eq!(f.git(&f.repo, &["show", "HEAD:new\nfile.txt"]), "eligible");
    assert_eq!(
        fs::read(f.repo.join(".claude/skills/private.txt")).unwrap(),
        b"keep private\n"
    );
    clean(&f);
}

#[test]
fn ignored_parent_file_unstaged() {
    ignored_parent_deletion(false, false);
}
#[test]
fn ignored_parent_file_staged() {
    ignored_parent_deletion(false, true);
}
#[test]
fn ignored_parent_symlink_unstaged() {
    ignored_parent_deletion(true, false);
}
#[test]
fn ignored_parent_symlink_staged() {
    ignored_parent_deletion(true, true);
}

fn recreate_ignored_deletion(link: bool) {
    let f = Fixture::new();
    let name = ".claude/skills/recreated";
    write(&f, name, "tracked before\n");
    track(&f);
    f.git(&f.repo, &["rm", "--", name]);
    fs::create_dir_all(f.repo.join(SKILLS)).unwrap();
    write(&f, ".gitignore", IGNORE_SKILLS);
    if link {
        symlink("/missing-secret", f.repo.join(name)).unwrap();
    } else {
        write(&f, name, "recreated secret\n");
    }
    let before = (f.head(), index(&f), f.remote_heads());
    for args in [&["--dry-run"][..], &[]] {
        assert_overlap(&run(&f, args, 1));
        assert_eq!(before, (f.head(), index(&f), f.remote_heads()));
        if link {
            assert_eq!(
                fs::read_link(f.repo.join(name)).unwrap(),
                Path::new("/missing-secret")
            );
        } else {
            assert_eq!(fs::read(f.repo.join(name)).unwrap(), b"recreated secret\n");
        }
    }
}

#[test]
fn recreated_ignored_staged_deletion_file() {
    recreate_ignored_deletion(false);
}
#[test]
fn recreated_ignored_staged_deletion_symlink() {
    recreate_ignored_deletion(true);
}

#[test]
fn tracked_ignored_edits_and_prestaged_additions_preserve_grouped_snapshots() {
    let mut f = Fixture::new();
    write(&f, ".claude/skills/tracked.txt", "old\n");
    track(&f);
    write(&f, ".gitignore", IGNORE_SKILLS);
    write(&f, ".claude/skills/tracked.txt", "tracked edit\n");
    write(&f, ".claude/skills/approved\nnew.txt", "prestaged\n");
    f.git(
        &f.repo,
        &["add", "-f", "--", ".claude/skills/approved\nnew.txt"],
    );
    write(&f, ".claude/skills/private.txt", "keep private\n");
    write(&f, "other/new.txt", "other staged\n");
    f.git(&f.repo, &["add", "other/new.txt"]);
    let evidence = f.dir.join("staged-evidence");
    hook(
        &f.repo.join(".git/hooks/pre-commit"),
        &format!(
            "#!/bin/sh\nGIT_INDEX_FILE={} git show :other/new.txt >> {}",
            shell_quote(&f.repo.join(".git/index")),
            shell_quote(&evidence)
        ),
    );
    set_groups(
        &mut f,
        &[
            (".claude", "chore(skills): sync files"),
            ("other", "chore(other): sync files"),
        ],
    );
    success(&f);
    f.all_equal();
    assert_eq!(
        f.git(&f.repo, &["show", "HEAD:.claude/skills/tracked.txt"]),
        "tracked edit"
    );
    assert_eq!(
        f.git(&f.repo, &["show", "HEAD:.claude/skills/approved\nnew.txt"]),
        "prestaged"
    );
    assert_eq!(
        fs::read(f.repo.join(".claude/skills/private.txt")).unwrap(),
        b"keep private\n"
    );
    assert!(tree(&f).iter().all(|p| p != ".claude/skills/private.txt"));
    assert_eq!(
        fs::read(evidence).unwrap(),
        b"other staged\nother staged\nother staged\n"
    );
    assert_eq!(
        f.git(&f.repo, &["log", "-3", "--format=%s"]),
        "chore(sync): save changes\nchore(other): sync files\nchore(skills): sync files"
    );
    clean(&f);
}

fn recreated_between_groups(ignored: bool) {
    let mut f = Fixture::new();
    let name = ".claude/skills/recreated";
    write(&f, name, "tracked before\n");
    track(&f);
    f.git(&f.repo, &["rm", "--", name]);
    write(
        &f,
        ".gitignore",
        if ignored {
            IGNORE_SKILLS
        } else {
            ".env\nignored/\n"
        },
    );
    write(&f, "a/new.txt", "first group\n");
    hook(
        &f.repo.join(".git/hooks/post-commit"),
        "#!/bin/sh\nmkdir -p .claude/skills\nprintf 'concurrent secret\\n' > .claude/skills/recreated",
    );
    set_groups(
        &mut f,
        &[
            ("a", "chore(a): sync files"),
            (".claude", "chore(skills): sync files"),
        ],
    );
    let tips = f.remote_heads();
    assert_overlap(&run(&f, &[], 1));
    assert_eq!(tips, f.remote_heads());
    assert_eq!(
        f.git(&f.repo, &["log", "-1", "--format=%s"]),
        "chore(a): sync files"
    );
    assert_eq!(
        f.git(&f.repo, &["show", &format!("HEAD:{name}")]),
        "tracked before"
    );
    assert_eq!(fs::read(f.repo.join(name)).unwrap(), b"concurrent secret\n");
    assert_eq!(
        f.git(
            &f.repo,
            &["diff", "--cached", "--name-only", "--diff-filter=D"]
        ),
        name
    );
}
#[test]
fn recreated_between_groups_ignored() {
    recreated_between_groups(true);
}
#[test]
fn recreated_between_groups_not_ignored() {
    recreated_between_groups(false);
}

#[test]
fn failed_fetch_preserves_state_and_attempts_other_remote() {
    let f = Fixture::new();
    let mirror = f.advance("mirror", &[("remote.txt", "mirror update\n")]);
    write(&f, "tracked.txt", "local pending\n");
    let before = (f.head(), index(&f), f.remote_heads());
    let origin = f.dir.join("origin.git");
    let offline = f.dir.join("origin.git.offline");
    fs::rename(&origin, &offline).unwrap();
    let out = run(&f, &[], 1);
    fs::rename(&offline, &origin).unwrap();
    assert_eq!(before, (f.head(), index(&f), f.remote_heads()));
    assert_eq!(
        fs::read(f.repo.join("tracked.txt")).unwrap(),
        b"local pending\n"
    );
    assert_eq!(
        f.git(&f.repo, &["rev-parse", "refs/remotes/mirror/main"]),
        mirror
    );
    assert!(
        out.contains("origin fetch FAILED") && out.contains("mirror fetch OK"),
        "{out}"
    );
    success(&f);
    f.all_equal();
}

#[test]
fn local_edits_survive_nonconflicting_remote_merge() {
    let f = Fixture::new();
    let remote = f.advance("origin", &[("remote.txt", "remote\n")]);
    write(&f, "local.txt", "local\n");
    for (name, value) in [
        ("pull.rebase", "true"),
        ("merge.autoStash", "true"),
        ("merge.ff", "only"),
    ] {
        f.git(&f.repo, &["config", name, value]);
    }
    success(&f);
    f.all_equal();
    assert_eq!(fs::read(f.repo.join("local.txt")).unwrap(), b"local\n");
    assert_eq!(fs::read(f.repo.join("remote.txt")).unwrap(), b"remote\n");
    f.git(&f.repo, &["merge-base", "--is-ancestor", &remote, "HEAD"]);
    assert_eq!(f.git(&f.repo, &["rev-parse", "HEAD^2"]), remote);
    assert_eq!(
        f.git(&f.repo, &["log", "-1", "--format=%s"]),
        "chore(sync): merge origin"
    );
    assert_eq!(f.git(&f.repo, &["config", "pull.rebase"]), "true");
    assert_eq!(f.git(&f.repo, &["stash", "list"]), "");
}

#[test]
fn dry_run_reports_changes_without_modifying_index_head_or_remotes() {
    let f = Fixture::new();
    write(&f, "tracked.txt", "dry\n");
    let before = (f.head(), index(&f), f.remote_heads());
    let text = run(&f, &["--dry-run"], 0).to_lowercase();
    assert!(
        text.contains("dry run") || text.contains("dry-run"),
        "{text}"
    );
    assert_eq!(before, (f.head(), index(&f), f.remote_heads()));
    f.all_equal();
}

enum UnsafeState {
    Branch,
    Detached,
    Merge,
    Gitlink,
    Remote,
}
fn rejects_before_staging(state: UnsafeState) {
    let f = Fixture::new();
    match state {
        UnsafeState::Branch => {
            f.git(&f.repo, &["checkout", "-b", "other"]);
        }
        UnsafeState::Detached => {
            f.git(&f.repo, &["checkout", "--detach"]);
        }
        UnsafeState::Merge => {
            write(&f, ".git/MERGE_HEAD", &format!("{}\n", f.head()));
        }
        UnsafeState::Gitlink => {
            f.git(
                &f.repo,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{},nested", f.head()),
                ],
            );
        }
        UnsafeState::Remote => {
            f.git(
                &f.repo,
                &[
                    "remote",
                    "set-url",
                    "mirror",
                    f.dir.join("wrong.git").to_str().unwrap(),
                ],
            );
        }
    }
    write(&f, "tracked.txt", "unsafe\n");
    let before = (f.head(), index(&f));
    run(&f, &[], 1);
    assert_eq!(before, (f.head(), index(&f)));
}
#[test]
fn rejects_unsafe_branch() {
    rejects_before_staging(UnsafeState::Branch);
}
#[test]
fn rejects_unsafe_detached() {
    rejects_before_staging(UnsafeState::Detached);
}
#[test]
fn rejects_unsafe_merge() {
    rejects_before_staging(UnsafeState::Merge);
}
#[test]
fn rejects_unsafe_gitlink() {
    rejects_before_staging(UnsafeState::Gitlink);
}
#[test]
fn rejects_unsafe_remote() {
    rejects_before_staging(UnsafeState::Remote);
}

#[test]
fn stale_repository_lock_remains_unchanged_and_prevents_writes() {
    let f = Fixture::new();
    let state = f.dir.join("state");
    fs::create_dir(&state).unwrap();
    let canonical = f.repo.canonicalize().unwrap();
    let digest = Sha256::digest(canonical.as_os_str().as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let lock = state.join(format!("repo-{hex}.lock"));
    fs::write(&lock, "foreign owner").unwrap();
    write(&f, "tracked.txt", "blocked\n");
    let before = f.head();
    success(&f);
    assert_eq!(f.head(), before);
    assert_eq!(fs::read(lock).unwrap(), b"foreign owner");
}

#[test]
fn failed_commit_hook_blocks_pushes_and_preserves_signing_policy() {
    let f = Fixture::new();
    hook(&f.repo.join(".git/hooks/pre-commit"), "#!/bin/sh\nexit 1\n");
    write(&f, "tracked.txt", "hook\n");
    let before = f.head();
    run(&f, &[], 1);
    assert_eq!(f.head(), before);
    f.all_equal();
    assert_eq!(f.git(&f.repo, &["config", "commit.gpgsign"]), "false");
}

#[test]
fn path_groups_preserve_staged_changes_and_create_separate_commits() {
    let mut f = Fixture::new();
    write(&f, "pa-agent/new\nfile.md", "pa");
    write(&f, "pm-agent/new.md", "pm");
    write(&f, "shared.md", "shared");
    f.git(&f.repo, &["add", "pm-agent", "shared.md"]);
    set_groups(
        &mut f,
        &[
            ("pa-agent", "chore(pa-agent): sync files"),
            ("pm-agent", "chore(pm-agent): sync files"),
        ],
    );
    success(&f);
    f.all_equal();
    assert_eq!(
        f.git(&f.repo, &["log", "-3", "--format=%s"]),
        "chore(sync): save changes\nchore(pm-agent): sync files\nchore(pa-agent): sync files"
    );
    assert_eq!(
        f.git(&f.repo, &["show", "--format=", "--name-only", "HEAD~1"]),
        "pm-agent/new.md"
    );
    clean(&f);
}

#[test]
fn parent_tracked_folder_can_contain_old_nested_git_metadata() {
    let f = Fixture::new();
    write(&f, "Raw/meetings/old.md", "old");
    track(&f);
    let nested = f.repo.join("Raw/meetings");
    f.git(&nested, &["init", "-b", "old"]);
    let nested_head = nested.join(".git/HEAD");
    let before = fs::read(&nested_head).unwrap();
    write(&f, "Raw/meetings/old.md", "changed");
    write(&f, "Raw/meetings/new.md", "new");
    success(&f);
    f.all_equal();
    assert_eq!(before, fs::read(nested_head).unwrap());
    assert!(
        f.git(&f.repo, &["ls-files", "Raw/meetings"])
            .contains("new.md")
    );
}
