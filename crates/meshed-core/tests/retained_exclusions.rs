//! Constrain only a disposable child. Historical snapshots must not share
//! the daemon's descriptor budget with active source files and Git pipes.
use meshed_core::backup::{
    history::History,
    scan::{ScanPolicy, scan},
};
use std::{
    fs::{self, File},
    process::Command,
};

#[tokio::test]
async fn retained_policies_outlive_the_descriptor_limit_and_preserve_exceptions() {
    const LIMIT: libc::rlim_t = 64;
    if std::env::var_os("MESH_EXCLUSION_CHILD").is_none() {
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "retained_policies_outlive_the_descriptor_limit_and_preserve_exceptions",
            ])
            .env("MESH_EXCLUSION_CHILD", "1")
            .status()
            .unwrap();
        assert!(child.success());
        return;
    }
    let limit = libc::rlimit {
        rlim_cur: LIMIT,
        rlim_max: LIMIT,
    };
    // SAFETY: the isolated test child passes a valid, initialized limit.
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    let home = tempfile::tempdir().unwrap();
    let base = home.path().canonicalize().unwrap();
    let work = base.join("work");
    fs::create_dir_all(work.join("nested")).unwrap();
    let root = File::open(&work).unwrap();
    let db = base.join("history");
    let history = History::new(&db);
    history.init().await.unwrap();

    // Each observed exclusion survives even after its original file vanishes.
    for i in 0..68 {
        let name = format!("protected-{i}");
        fs::write(work.join(&name), b"hidden").unwrap();
        let mut rules = ScanPolicy {
            exclusions: vec![name.as_bytes().to_vec()],
            ..Default::default()
        };
        let observed = scan(&root, &rules).unwrap();
        history.retain_exclusions(&observed, &mut rules).unwrap();
        fs::remove_file(work.join(name)).unwrap();
    }
    let ignore = work.join("nested/.gitignore");
    fs::write(&ignore, b"*.local\n!public.local\n").unwrap();
    let mut rules = ScanPolicy::default();
    let observed = scan(&root, &rules).unwrap();
    history.retain_exclusions(&observed, &mut rules).unwrap();
    drop((observed, history));
    assert!(fs::read_dir(db.join("mesh-rules")).unwrap().count() > LIMIT as usize);
    fs::remove_file(ignore).unwrap();
    for name in [
        "protected-0",
        "protected-67",
        "nested/review.local",
        "nested/public.local",
    ] {
        fs::write(work.join(name), name).unwrap();
    }
    let history = History::new(&db);
    let review = history
        .preview_exclusions(&scan(&root, &rules).unwrap())
        .unwrap();
    assert!(review.rule_files.contains(b"nested/.gitignore".as_slice()));
    assert_eq!(
        review.paths,
        [
            b"nested/review.local".to_vec(),
            b"protected-0".to_vec(),
            b"protected-67".to_vec()
        ]
    );
    history
        .replace_exclusions(1, review.previous, &[b"nested/review.local".to_vec()])
        .unwrap();
    drop(history);
    fs::write(work.join("nested/new.local"), b"new private file").unwrap();
    let history = History::new(&db);
    history.init().await.unwrap();
    let observed = scan(&root, &rules).unwrap();
    assert!(history.retain_exclusions(&observed, &mut rules).unwrap());
    rules.exclusions.sort();
    assert_eq!(
        rules.exclusions,
        [
            b"nested/new.local".to_vec(),
            b"protected-0".to_vec(),
            b"protected-67".to_vec()
        ]
    );
    let checked = scan(&root, &rules).unwrap();
    let save = history.capture(&root, &checked).await.unwrap();
    history
        .validate_input(&save.commit, &checked, &rules)
        .await
        .unwrap();
    let names = Command::new("/usr/bin/git")
        .current_dir(&db)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["ls-tree", "-r", "--name-only", "-z", &save.commit])
        .output()
        .unwrap();
    assert!(names.status.success());
    assert_eq!(names.stdout, b"nested/public.local\0nested/review.local\0");
}
