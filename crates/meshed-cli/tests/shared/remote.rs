use super::fixture::{Fixture, assert_status, files_under, hook, shell_quote, text};
use std::fs;
use std::path::Path;

fn install_hook(f: &Fixture, name: &str, body: &str) {
    hook(
        &f.repo.join(".git/hooks").join(name),
        &format!("#!/bin/sh\n{body}\n"),
    );
}

fn commit_file(f: &Fixture, repo: &Path, path: &str, content: &str, subject: &str) {
    fs::write(repo.join(path), content).unwrap();
    f.git(repo, &["add", path]);
    f.git(repo, &["commit", "-m", subject]);
}

fn local_commit(f: &Fixture) {
    commit_file(f, &f.repo, "local.txt", "local\n", "chore: local");
}

fn contents(f: &Fixture, name: &str) -> String {
    fs::read_to_string(f.repo.join(name)).unwrap()
}

#[test]
fn origin_ahead_fast_forward_reaches_local_and_mirror_without_an_empty_commit() {
    let f = Fixture::new();
    let remote = f.advance("origin", &[("remote.txt", "origin\n")]);
    assert_status(&f.invoke(&[]), 0);
    assert_eq!(f.head(), remote);
    f.all_equal();
    assert_eq!(f.git(&f.repo, &["rev-list", "--count", "HEAD"]), "2");
}

#[test]
fn mirror_only_commit_reaches_local_and_origin() {
    let f = Fixture::new();
    let remote = f.advance("mirror", &[("remote.txt", "mirror\n")]);
    assert_status(&f.invoke(&[]), 0);
    assert_eq!(f.head(), remote);
    f.all_equal();
    assert_eq!(contents(&f, "remote.txt"), "mirror\n");
}

fn merged_pr(remote: &str) {
    let f = Fixture::new();
    let writer = f.writer(remote);
    f.git(&writer, &["switch", "-c", "feature"]);
    commit_file(&f, &writer, "pr.txt", "merged PR\n", "feat: PR change");
    f.git(&writer, &["switch", "main"]);
    f.git(
        &writer,
        &["merge", "--no-ff", "-m", "Merge pull request", "feature"],
    );
    let merged = f.git(&writer, &["rev-parse", "HEAD"]);
    assert_eq!(
        f.git(&writer, &["rev-list", "--parents", "-n", "1", &merged])
            .split_whitespace()
            .count(),
        3
    );
    f.git(&writer, &["push", "origin", "main"]);
    fs::write(f.repo.join("local.txt"), "local pending\n").unwrap();
    assert_status(&f.invoke(&[]), 0);
    f.all_equal();
    f.git(&f.repo, &["merge-base", "--is-ancestor", &merged, "HEAD"]);
    assert_eq!(contents(&f, "pr.txt"), "merged PR\n");
    assert_eq!(contents(&f, "local.txt"), "local pending\n");
    let snapshot = f.head();
    assert_status(&f.invoke(&[]), 0);
    assert_eq!(f.head(), snapshot);
    f.all_equal();
}

#[test]
fn merged_pr_on_origin_reaches_both_remotes_and_preserves_local_edits() {
    merged_pr("origin");
}
#[test]
fn merged_pr_on_mirror_reaches_both_remotes_and_preserves_local_edits() {
    merged_pr("mirror");
}

#[test]
fn both_remote_histories_merge_in_origin_then_mirror_order_regardless_of_config_order() {
    let mut f = Fixture::new();
    let origin = f.advance("origin", &[("origin.txt", "origin\n")]);
    let mirror = f.advance("mirror", &[("mirror.txt", "mirror\n")]);
    f.config["repos"][0]["remotes"]
        .as_array_mut()
        .unwrap()
        .reverse();
    f.save();
    fs::write(f.repo.join("local.txt"), "local\n").unwrap();
    assert_status(&f.invoke(&[]), 0);
    f.all_equal();
    assert_eq!(f.git(&f.repo, &["rev-parse", "HEAD^2"]), mirror);
    assert_eq!(f.git(&f.repo, &["rev-parse", "HEAD^1^2"]), origin);
    assert_eq!(
        f.git(&f.repo, &["show", "-s", "--format=%s", "HEAD^1"]),
        "chore(sync): merge origin"
    );
    assert_eq!(
        f.git(&f.repo, &["show", "-s", "--format=%s", "HEAD"]),
        "chore(sync): merge mirror"
    );
    for (name, value) in [
        ("origin.txt", "origin\n"),
        ("mirror.txt", "mirror\n"),
        ("local.txt", "local\n"),
    ] {
        assert_eq!(contents(&f, name), value);
    }
}

#[test]
fn both_fetches_finish_before_any_local_commit() {
    let f = Fixture::new();
    let origin = f.advance("origin", &[("origin.txt", "origin\n")]);
    let mirror = f.advance("mirror", &[("mirror.txt", "mirror\n")]);
    install_hook(
        &f,
        "pre-commit",
        &format!(
            "test \"$(git rev-parse refs/remotes/origin/main)\" = '{origin}' && test \"$(git rev-parse refs/remotes/mirror/main)\" = '{mirror}'"
        ),
    );
    fs::write(f.repo.join("local.txt"), "local\n").unwrap();
    assert_status(&f.invoke(&[]), 0);
    f.all_equal();
}

#[test]
fn remote_gitlink_is_rejected_before_local_commit_or_merge() {
    let f = Fixture::new();
    let writer = f.writer("mirror");
    let head = f.head();
    f.git(
        &writer,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},nested"),
        ],
    );
    f.git(&writer, &["commit", "-m", "chore: remote gitlink"]);
    f.git(&writer, &["push", "origin", "main"]);
    fs::write(f.repo.join("tracked.txt"), "local pending\n").unwrap();
    let index = fs::read(f.repo.join(".git/index")).unwrap();
    let tips = f.remote_heads();
    let r = f.invoke(&[]);
    assert_status(&r, 1);
    let output = text(&r.stdout).to_lowercase();
    assert!(
        output.contains("gitlink") || output.contains("submodule"),
        "{output}"
    );
    assert_eq!(f.head(), head);
    assert_eq!(fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(contents(&f, "tracked.txt"), "local pending\n");
    assert!(!f.repo.join("nested").exists());
}

#[test]
fn local_and_remote_conflict_preserves_merge_state_and_blocks_both_pushes() {
    let f = Fixture::new();
    f.advance("mirror", &[("tracked.txt", "remote version\n")]);
    fs::write(f.repo.join("tracked.txt"), "local version\n").unwrap();
    let tips = f.remote_heads();
    let r = f.invoke(&[]);
    assert_status(&r, 1);
    assert_eq!(f.remote_heads(), tips);
    assert!(f.repo.join(".git/MERGE_HEAD").exists());
    assert!(
        f.git(&f.repo, &["ls-files", "--unmerged"])
            .contains("tracked.txt")
    );
    let conflict = contents(&f, "tracked.txt");
    assert!(conflict.contains("local version") && conflict.contains("remote version"));
    let message = text(&r.stdout).to_lowercase();
    assert!(
        message.contains("manual")
            || message.lines().any(|line| line
                .split_once("resolve")
                .is_some_and(|(_, rest)| rest.contains("conflict"))),
        "{message}"
    );
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(contents(&f, "tracked.txt"), conflict);
}

#[test]
fn origin_and_mirror_conflict_blocks_both_pushes_after_the_origin_fast_forward() {
    let f = Fixture::new();
    let origin = f.advance("origin", &[("tracked.txt", "origin version\n")]);
    f.advance("mirror", &[("tracked.txt", "mirror version\n")]);
    let tips = f.remote_heads();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(f.head(), origin);
    assert!(f.repo.join(".git/MERGE_HEAD").exists());
    assert!(
        f.git(&f.repo, &["ls-files", "--unmerged"])
            .contains("tracked.txt")
    );
}

#[test]
fn ignored_local_file_is_not_overwritten_by_fetched_content() {
    let f = Fixture::new();
    let writer = f.writer("mirror");
    fs::write(writer.join(".env"), "remote tracked value\n").unwrap();
    f.git(&writer, &["add", "-f", ".env"]);
    f.git(&writer, &["commit", "-m", "chore: track env"]);
    f.git(&writer, &["push", "origin", "main"]);
    fs::write(f.repo.join(".env"), "local private value\n").unwrap();
    let head = f.head();
    let tips = f.remote_heads();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.head(), head);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(contents(&f, ".env"), "local private value\n");
}

fn merge_policy_failure(sign: bool) {
    let f = Fixture::new();
    f.advance("origin", &[("remote.txt", "remote\n")]);
    local_commit(&f);
    if sign {
        f.git(&f.repo, &["config", "commit.gpgsign", "true"]);
        f.git(&f.repo, &["config", "gpg.format", "ssh"]);
        f.git(
            &f.repo,
            &[
                "config",
                "user.signingkey",
                f.dir.join("missing-key").to_str().unwrap(),
            ],
        );
    } else {
        install_hook(&f, "pre-merge-commit", "exit 1");
    }
    let head = f.head();
    let tips = f.remote_heads();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.head(), head);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(
        f.git(&f.repo, &["config", "commit.gpgsign"]),
        sign.to_string()
    );
    assert!(f.repo.join(".git/MERGE_HEAD").exists());
}

#[test]
fn merge_hook_failure_preserves_policy_and_blocks_pushes() {
    merge_policy_failure(false);
}

#[test]
fn merge_signing_failure_preserves_policy_and_blocks_pushes() {
    merge_policy_failure(true);
}

#[test]
fn remote_advancement_after_fetch_rejects_one_push_and_converges_on_the_next_cycle() {
    let f = Fixture::new();
    let writer = f.writer("origin");
    commit_file(
        &f,
        &writer,
        "racing.txt",
        "remote race\n",
        "chore: racing update",
    );
    let remote = f.git(&writer, &["rev-parse", "HEAD"]);
    let marker = shell_quote(&f.dir.join("raced"));
    let clone = shell_quote(&writer);
    install_hook(
        &f,
        "pre-push",
        &format!(
            "if [ \"$1\" = origin ] && [ ! -e {marker} ]; then\n  : > {marker}\n  unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR\n  /usr/bin/git -C {clone} push origin main || exit 1\nfi"
        ),
    );
    fs::write(f.repo.join("local.txt"), "local\n").unwrap();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.remote_head("origin"), remote);
    assert_eq!(f.remote_head("mirror"), f.head());
    assert_status(&f.invoke(&[]), 0);
    f.all_equal();
    f.git(&f.repo, &["merge-base", "--is-ancestor", &remote, "HEAD"]);
    assert_eq!(contents(&f, "racing.txt"), "remote race\n");
    assert_eq!(contents(&f, "local.txt"), "local\n");
}

#[test]
fn a_prior_origin_integration_resumes_without_duplicate_merges() {
    let f = Fixture::new();
    let origin = f.advance("origin", &[("origin.txt", "origin\n")]);
    let mirror = f.advance("mirror", &[("mirror.txt", "mirror\n")]);
    local_commit(&f);
    f.git(&f.repo, &["fetch", "origin"]);
    f.git(
        &f.repo,
        &[
            "merge",
            "--no-edit",
            "-m",
            "chore: prior origin merge",
            &origin,
        ],
    );
    let prior = f.head();
    assert_status(&f.invoke(&[]), 0);
    f.all_equal();
    assert_eq!(f.git(&f.repo, &["rev-parse", "HEAD^1"]), prior);
    assert_eq!(f.git(&f.repo, &["rev-parse", "HEAD^2"]), mirror);
    assert_eq!(
        f.git(&f.repo, &["rev-list", "--merges", "--count", "HEAD"]),
        "2"
    );
}

#[test]
fn dry_run_with_remote_changes_leaves_refs_and_object_database_unchanged() {
    let f = Fixture::new();
    f.advance("mirror", &[("remote.txt", "not fetched by dry run\n")]);
    fs::write(f.repo.join("local.txt"), "local pending\n").unwrap();
    let head = f.head();
    let index = fs::read(f.repo.join(".git/index")).unwrap();
    let refs = f.git(&f.repo, &["for-each-ref"]);
    let objects = files_under(&f.repo.join(".git/objects"));
    let tips = f.remote_heads();
    let r = f.invoke(&["--dry-run"]);
    assert_status(&r, 0);
    let stdout = text(&r.stdout).to_lowercase();
    assert!(
        stdout.lines().any(|line| line
            .split_once("would fetch")
            .and_then(|(_, s)| s.split_once("origin"))
            .is_some_and(|(_, s)| s.contains("mirror"))),
        "{stdout}"
    );
    assert_eq!(f.head(), head);
    assert_eq!(fs::read(f.repo.join(".git/index")).unwrap(), index);
    assert_eq!(f.git(&f.repo, &["for-each-ref"]), refs);
    assert_eq!(files_under(&f.repo.join(".git/objects")), objects);
    assert_eq!(f.remote_heads(), tips);
}

#[test]
fn concurrent_local_edits_remain_intact_when_a_merge_hook_fails() {
    let f = Fixture::new();
    f.advance("mirror", &[("remote.txt", "remote\n")]);
    local_commit(&f);
    install_hook(
        &f,
        "pre-merge-commit",
        "printf 'concurrent user edit\\n' > tracked.txt\nexit 1",
    );
    let tips = f.remote_heads();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(contents(&f, "tracked.txt"), "concurrent user edit\n");
    assert!(f.repo.join(".git/MERGE_HEAD").exists());
}

#[test]
fn a_successful_merge_with_concurrent_untracked_edits_still_blocks_pushes() {
    let f = Fixture::new();
    f.advance("mirror", &[("remote.txt", "remote\n")]);
    local_commit(&f);
    install_hook(
        &f,
        "pre-merge-commit",
        "printf 'concurrent\\n' > concurrent.txt",
    );
    let tips = f.remote_heads();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(contents(&f, "concurrent.txt"), "concurrent\n");
}

#[test]
fn unrelated_fetched_histories_are_refused_without_a_local_commit_or_push() {
    let f = Fixture::new();
    let other = f.dir.join("unrelated");
    fs::create_dir(&other).unwrap();
    f.git(&other, &["init", "-b", "main"]);
    f.git(&other, &["config", "user.name", "Fixture"]);
    f.git(&other, &["config", "user.email", "fixture@example.test"]);
    commit_file(&f, &other, "other.txt", "unrelated\n", "chore: unrelated");
    // Install an unrelated root in this disposable bare remote.
    let mirror = f.git(&f.repo, &["remote", "get-url", "mirror"]);
    f.git(&other, &["push", &mirror, "+main:main"]);
    fs::write(f.repo.join("local.txt"), "local pending\n").unwrap();
    let head = f.head();
    let tips = f.remote_heads();
    let r = f.invoke(&[]);
    assert_status(&r, 1);
    assert_eq!(f.head(), head);
    assert_eq!(f.remote_heads(), tips);
    assert_eq!(contents(&f, "local.txt"), "local pending\n");
    let stdout = text(&r.stdout).to_lowercase();
    assert!(
        stdout.contains("unrelated") || stdout.contains("common ancestor"),
        "{stdout}"
    );
}

#[test]
fn saved_rerere_resolution_cannot_replace_conflict_contents_during_sync() {
    let f = Fixture::new();
    f.advance("origin", &[("tracked.txt", "remote conflict version\n")]);
    commit_file(
        &f,
        &f.repo,
        "tracked.txt",
        "local conflict version\n",
        "chore: local conflict",
    );
    let local = f.head();
    f.git(&f.repo, &["config", "rerere.enabled", "true"]);
    f.git(&f.repo, &["config", "rerere.autoupdate", "true"]);
    f.git(&f.repo, &["fetch", "origin"]);
    let training = f.git_output(&f.repo, &["merge", "--no-edit", "origin/main"]);
    assert_status(&training, 1);
    commit_file(
        &f,
        &f.repo,
        "tracked.txt",
        "remembered resolution\n",
        "chore: train saved resolution",
    );
    // Replay the trained conflict from the original disposable fixture commit.
    f.git(&f.repo, &["reset", "--hard", &local]);
    let tips = f.remote_heads();
    assert_status(&f.invoke(&[]), 1);
    assert_eq!(f.remote_heads(), tips);
    assert!(f.repo.join(".git/MERGE_HEAD").exists());
    let conflict = contents(&f, "tracked.txt");
    for expected in [
        "local conflict version",
        "remote conflict version",
        "<<<<<<<",
    ] {
        assert!(conflict.contains(expected), "{conflict}");
    }
    assert_eq!(f.git(&f.repo, &["config", "rerere.enabled"]), "true");
    assert_eq!(f.git(&f.repo, &["config", "rerere.autoupdate"]), "true");
}

#[test]
fn custom_branch_merge_options_cannot_silently_discard_a_remote_history_tree() {
    let f = Fixture::new();
    f.advance("origin", &[("remote.txt", "remote work\n")]);
    commit_file(&f, &f.repo, "local.txt", "local work\n", "chore: local");
    f.git(&f.repo, &["config", "branch.main.mergeOptions", "-s ours"]);
    let head = f.head();
    let tips = f.remote_heads();
    let r = f.invoke(&[]);
    assert_status(&r, 1);
    assert_eq!(f.head(), head);
    assert_eq!(f.remote_heads(), tips);
    let stdout = text(&r.stdout).to_lowercase();
    assert!(
        stdout.contains("mergeoptions")
            || stdout.lines().any(|line| line
                .split_once("custom")
                .is_some_and(|(_, rest)| rest.contains("merge"))),
        "{stdout}"
    );
    assert_eq!(
        f.git(&f.repo, &["config", "branch.main.mergeOptions"]),
        "-s ours"
    );
}
