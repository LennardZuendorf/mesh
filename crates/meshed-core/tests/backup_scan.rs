use meshed_core::backup::scan::{Inventory, Reason, ScanPolicy, scan, scan_with_common};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::Path,
    process::Command,
};

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?} failed");
    output.stdout
}

fn entry(inv: &Inventory, name: &[u8]) -> meshed_core::backup::scan::Entry {
    inv.entries()
        .map(Result::unwrap)
        .find(|e| e.path == name)
        .unwrap()
}

fn bytes(inv: &Inventory, root: &File, name: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    inv.read_stable(root, &entry(inv, name))
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

#[test]
fn plain_and_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain");
    fs::create_dir(&plain).unwrap();
    fs::write(plain.join("notes"), b"plain").unwrap();
    let fd = File::open(&plain).unwrap();
    let inv = scan(&fd, &ScanPolicy::default()).unwrap();
    assert_eq!(bytes(&inv, &fd, b"notes"), b"plain");
    assert_eq!(plain.read_dir().unwrap().count(), 1);
    git(&plain, &["init", "-q"]);
    git(&plain, &["add", "notes"]);
    git(&plain, &["commit", "-qm", "fixture"]);
    git(&plain, &["worktree", "add", "-q", "../linked"]);
    let common = File::open(plain.join(".git")).unwrap();
    fs::write(plain.join(".git/info/exclude"), b"private\n").unwrap();
    for path in [&plain, &dir.path().join("linked")] {
        fs::write(path.join("notes"), b"staged").unwrap();
        git(path, &["add", "notes"]);
        fs::write(path.join("notes"), b"working").unwrap();
        fs::write(path.join("private"), b"ignored").unwrap();
        let index = git(path, &["rev-parse", "--git-path", "index"]);
        let index = path.join(OsStr::from_bytes(index.strip_suffix(b"\n").unwrap()));
        let snapshot = || {
            (
                fs::read(&index).unwrap(),
                git(path, &["show-ref"]),
                git(path, &["show", ":notes"]),
            )
        };
        let git_before = snapshot();
        let root = File::open(path).unwrap();
        let inv = if path == &plain {
            scan(&root, &ScanPolicy::default())
        } else {
            scan_with_common(&root, Some(&common), &ScanPolicy::default())
        }
        .unwrap();
        assert_eq!(entry(&inv, b".git").reason, Reason::Git);
        assert_eq!(entry(&inv, b"private").reason, Reason::Ignored);
        assert_eq!(bytes(&inv, &root, b"notes"), b"working");
        let git_after = snapshot();
        assert_eq!(git_after, git_before);
        assert_eq!(git_after.2, b"staged");
    }
}

#[test]
fn default_git_excludes_are_pinned_to_private_user_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let Ok(case) = std::env::var("MESH_IGNORE_CHILD") else {
        // Never mutate the process environment shared with other tests.
        let home = dir.path().canonicalize().unwrap();
        for case in ["xdg", "insecure", "fallback"] {
            let config = home.join(if case == "fallback" {
                ".config"
            } else {
                "custom"
            });
            fs::create_dir_all(config.join("git")).unwrap();
            let file = config.join("git/ignore");
            fs::write(&file, "local\n").unwrap();
            let mode = if case == "insecure" { 0o664 } else { 0o644 };
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "default_git_excludes_are_pinned_to_private_user_configuration",
                ])
                .env("MESH_IGNORE_CHILD", case)
                .env_remove("XDG_CONFIG_HOME")
                .env("HOME", &home);
            if case != "fallback" {
                child.env("XDG_CONFIG_HOME", &config);
            }
            assert!(child.status().unwrap().success());
        }
        return;
    };
    let repo = dir.path();
    git(repo, &["init", "--quiet"]);
    fs::write(repo.join("local"), "private").unwrap();
    let root = File::open(repo).unwrap();
    if case == "insecure" {
        assert!(scan(&root, &ScanPolicy::default()).is_err());
        return;
    }
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    assert_eq!(entry(&inv, b"local").reason, Reason::Ignored);
    git(repo, &["config", "core.excludesFile", "/dev/null"]);
    assert!(inv.recheck(&root).is_err());
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    assert_eq!(entry(&inv, b"local").reason, Reason::Include);
}

#[test]
fn nested_needs_exclusion() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::write(dir.path().join(".gitignore"), "inner/\n").unwrap();
    fs::create_dir(dir.path().join("inner")).unwrap();
    git(&dir.path().join("inner"), &["init", "-q"]);
    assert!(scan(&root, &ScanPolicy::default()).is_err());
    let policy = ScanPolicy {
        exclusions: vec![b"inner".to_vec()],
        ..Default::default()
    };
    let inv = scan(&root, &policy).unwrap();
    assert_eq!(entry(&inv, b"inner").reason, Reason::Excluded);
    assert_eq!(inv.entries().count(), 2);
}

#[test]
fn raw_names_and_ignores() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::write(
        dir.path().join(".gitignore"),
        b"*.tmp\n!keep.tmp\nignored/\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("a")).unwrap();
    fs::create_dir(dir.path().join("ignored")).unwrap();
    fs::write(dir.path().join("a/.gitignore"), b"!more.tmp\n").unwrap();
    let names: &[(&[u8], Reason)] = &[
        (b":(glob)x.tmp", Reason::Ignored),
        (b"a-/x", Reason::Include),
        (b"\n.tmp", Reason::Ignored),
        (b"a/x.tmp", Reason::Ignored),
        (b"keep.tmp", Reason::Include),
        (b"a/more.tmp", Reason::Include),
        (b"ignored/keep.tmp", Reason::Ignored),
    ];
    fs::create_dir(dir.path().join("a-")).unwrap();
    for (name, _) in names {
        fs::write(dir.path().join(OsStr::from_bytes(name)), b"x").unwrap();
    }
    let raw = b"\xff.tmp";
    let supports_raw = fs::write(dir.path().join(OsStr::from_bytes(raw)), b"x").is_ok();
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    for (name, reason) in names {
        assert_eq!(entry(&inv, name).reason, *reason);
    }
    if supports_raw {
        assert_eq!(entry(&inv, raw).reason, Reason::Ignored);
    } else {
        eprintln!("filesystem cannot create non-UTF-8 names");
    }
    let names: Vec<_> = inv.entries().map(|e| e.unwrap().path).collect();
    assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn directory_swap() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("file"), b"allowed").unwrap();
    fs::write(outside.path().join("file"), b"outside").unwrap();
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    fs::rename(&sub, dir.path().join("moved")).unwrap();
    symlink(outside.path(), &sub).unwrap();
    assert!(inv.read_stable(&root, &entry(&inv, b"sub/file")).is_err());
    assert!(inv.recheck(&root).is_err());
    assert_eq!(fs::read(outside.path().join("file")).unwrap(), b"outside");
}

#[test]
fn modes_links_and_uncertain_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::write(dir.path().join("exec"), b"abc").unwrap();
    fs::set_permissions(dir.path().join("exec"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(dir.path().join("large"), b"123456789").unwrap();
    symlink("exec", dir.path().join("safe")).unwrap();
    symlink("../other", dir.path().join("outside")).unwrap();
    let policy = ScanPolicy {
        byte_limit: 8,
        ..Default::default()
    };
    let inv = scan(&root, &policy).unwrap();
    assert_eq!(entry(&inv, b"exec").mode, 0o100755);
    assert_eq!(entry(&inv, b"large").reason, Reason::Oversized);
    assert_eq!(entry(&inv, b"outside").reason, Reason::UnsafeLink);
    assert_eq!(bytes(&inv, &root, b"safe"), b"exec");
    fs::write(dir.path().join("exec"), b"xyz").unwrap();
    assert!(inv.read_stable(&root, &entry(&inv, b"exec")).is_err());
}

#[test]
fn traversal_and_ambiguous_exclusions_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::create_dir(dir.path().join("Private")).unwrap();
    fs::write(dir.path().join("Private/file"), b"sensitive").unwrap();
    let policy = |path: &[u8]| ScanPolicy {
        exclusions: vec![path.to_vec()],
        ..Default::default()
    };
    for bad in ["../other", "/absolute", "x//y", "./file", "x\0y"] {
        assert!(scan(&root, &policy(bad.as_bytes())).is_err());
    }
    if dir.path().join("private").exists() {
        assert!(scan(&root, &policy(b"private/file")).is_err());
        assert!(scan(&root, &policy(b"Private/FILE")).is_err());
    }
    let inv = scan(&root, &policy(b"Private/file")).unwrap();
    assert_eq!(entry(&inv, b"Private/file").reason, Reason::Excluded);
    assert!(
        inv.read_stable(&root, &entry(&inv, b"Private/file"))
            .is_err()
    );
}

#[test]
fn inventory_is_repeatable_across_pages_and_scans() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    for i in 0..1031 {
        fs::write(dir.path().join(format!("file-{i}")), b"").unwrap();
    }
    let first = scan(&root, &ScanPolicy::default()).unwrap();
    let second = scan(&root, &ScanPolicy::default()).unwrap();
    let paths = |inv: &Inventory| inv.entries().map(|e| e.unwrap().path).collect::<Vec<_>>();
    let ordered = paths(&first);
    assert_eq!(ordered.len(), 1031);
    assert!(ordered.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(paths(&second), ordered);
    assert_eq!(paths(&first), ordered);
}

#[test]
fn changed_rules_invalidate_the_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    let rules = dir.path().join(".gitignore");
    fs::write(&rules, b"private\n").unwrap();
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    fs::write(&rules, b"new-private\n").unwrap();
    assert!(inv.recheck(&root).is_err());
}

#[tokio::test]
async fn check_ignore_preserves_non_utf8_git_input() {
    use meshed_core::{GitRunner, OperationContext, OperationId, ProcessGitRunner};
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-q"]);
    fs::write(dir.path().join(".gitignore"), b"*.tmp\n").unwrap();
    let ctx = OperationContext {
        operation_id: OperationId("ignore-fixture".into()),
        cancellation: Default::default(),
    };
    let result = ProcessGitRunner::isolated()
        .run(
            dir.path(),
            &["check-ignore", "--no-index", "-z", "--stdin"].map(Into::into),
            std::time::Duration::from_secs(10),
            Some(b"./:(glob)\xff\n.tmp\0./\xff.included\0"),
            &[],
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.status.success());
    assert_eq!(result.stdout, b"./:(glob)\xff\n.tmp\0");
}

#[test]
fn historical_files_are_checked_against_current_rules() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::write(dir.path().join(".gitignore"), b"*.tmp\n!keep.tmp\nold/\n").unwrap();
    let inventory = scan(&root, &ScanPolicy::default()).unwrap();
    let paths = [
        b":(glob)x.tmp".to_vec(),
        b"keep.tmp".to_vec(),
        b"old/absent".to_vec(),
    ];
    assert_eq!(
        inventory.ignored_paths(&paths).unwrap(),
        [paths[0].clone(), paths[2].clone()].into()
    );
    assert!(inventory.ignored_paths(&[b"../outside".to_vec()]).is_err());
}

#[test]
fn ambiguous_siblings_are_held_on_case_sensitive_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::write(dir.path().join("Name"), b"A").unwrap();
    let case_sensitive = !dir.path().join("name").exists();
    if case_sensitive {
        fs::write(dir.path().join("name"), b"B").unwrap();
        fs::create_dir(dir.path().join("nAME")).unwrap();
        fs::write(dir.path().join("nAME/private"), b"held subtree").unwrap();
    } else {
        eprintln!("case-sensitive names unavailable on this volume");
    }
    // Force the alias check to merge runs, preserving both raw name bytes
    // and neighboring names that share a prefix but do not collide.
    for i in 0..2200 {
        fs::write(dir.path().join(format!("Name-{i:0230}")), b"").unwrap();
    }
    let inventory = scan(&root, &ScanPolicy::default()).unwrap();
    let mut held = Vec::new();
    let mut included = 0;
    for row in inventory.entries() {
        let row = row.unwrap();
        if row.reason == Reason::Unsupported {
            held.push(row.path);
        } else {
            assert_eq!(row.reason, Reason::Include);
            if !case_sensitive && row.path == b"Name" {
                continue;
            }
            assert!(row.path.starts_with(b"Name-"));
            included += 1;
        }
    }
    assert_eq!(included, 2200);
    if case_sensitive {
        assert_eq!(held, [b"Name", b"nAME", b"name"]);
    } else {
        assert!(held.is_empty());
        assert_eq!(entry(&inventory, b"Name").reason, Reason::Include);
    }
}

#[test]
fn unicode_case_equivalent_siblings_are_both_held_before_capture() {
    let dir = tempfile::tempdir().unwrap();
    let root = File::open(dir.path()).unwrap();
    fs::write(dir.path().join("σ"), b"one").unwrap();
    if dir.path().join("ς").exists() {
        eprintln!("this volume cannot store both Greek sigma variants");
        return;
    }
    fs::write(dir.path().join("ς"), b"two").unwrap();
    let inv = scan(&root, &ScanPolicy::default()).unwrap();
    for name in ["σ", "ς"] {
        let sibling = entry(&inv, name.as_bytes());
        assert_eq!(sibling.reason, Reason::Unsupported);
        assert!(inv.read_stable(&root, &sibling).is_err());
    }
}

#[test]
fn legacy_recovery_rules_keep_the_plain_folder_case_default() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(".gitignore"), "*.local\n").unwrap();
    let plain = scan(&File::open(dir.path()).unwrap(), &ScanPolicy::default()).unwrap();
    let old = b"\x0a\x00.gitignore\x02\x08\0\0\0\0\0\0\0*.local\n\0\0";
    let restored = Inventory::read_recovery_policy(&old[..]).unwrap();
    let paths = [b"private.LOCAL".to_vec(), b"private.local".to_vec()];
    assert_eq!(
        restored.ignored_paths(&paths).unwrap(),
        plain.ignored_paths(&paths).unwrap()
    );
}

#[test]
fn recovery_rules_require_a_safe_directory_and_exact_rule_name() {
    let too_deep = format!("{}.gitignore", "d/".repeat(129));
    for path in [
        too_deep.as_str(),
        "child/.Git/.gitignore",
        "child/../.gitignore",
        "child/.gitignore.",
        "child/rules",
    ] {
        let mut bytes = (path.len() as u16).to_le_bytes().to_vec();
        bytes.extend_from_slice(path.as_bytes());
        bytes.push(2);
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&0u16.to_le_bytes());
        assert!(
            Inventory::read_recovery_policy(&bytes[..]).is_err(),
            "{path}"
        );
    }
}

#[test]
fn private_recovery_rules_cover_ignored_paths_without_copying_their_contents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("child")).unwrap();
    fs::write(root.join("child/.gitignore"), "*.private\n").unwrap();
    fs::write(root.join("child/a.private"), "do not archive this").unwrap();
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/exclude"), "old\n").unwrap();
    let data = scan(&File::open(root).unwrap(), &ScanPolicy::default()).unwrap();
    let mut bytes = vec![];
    data.write_recovery_policy(&mut bytes).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("do not archive this"));
    drop(data);
    drop(dir);
    let restored = Inventory::read_recovery_policy(&bytes[..]).unwrap();
    assert!(entry(&restored, b"child/a.private").reason.excluded());
    let missing = [b"child/missing.private".to_vec(), b"old".to_vec()];
    assert_eq!(restored.ignored_paths(&missing).unwrap().len(), 2);
    assert!(Inventory::read_recovery_policy(&bytes[..bytes.len() - 1]).is_err());
}
