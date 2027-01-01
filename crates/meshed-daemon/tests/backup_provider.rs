//! folder-backup/4 — provider reads and isolated Git authentication.
mod common;
use common::fake_gh::{self, requests, respond};
use meshed_daemon::provider::{Provider, local_user};
use meshed_protocol::{backup::*, *};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

fn storage() -> tempfile::TempDir {
    let dir = common::short_tempdir();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn provider(dir: &Path) -> Provider {
    Provider::with_tools(dir, &fake_gh::install(dir), &dir.join("ssh"))
}

fn github(dir: &Path, login: &str, id: u64) -> Profile {
    let ctx = dir.join(login);
    fs::create_dir(&ctx).unwrap();
    respond(&ctx, "GET /user", 200, json!({"login":login,"id":id}));
    Profile {
        profile_id: ProfileId(login.into()),
        revision: Revision(1),
        label: login.into(),
        host: "example.test".into(),
        owner: login.into(),
        account: Account::Github {
            user_id: id,
            owner_id: id,
            login: login.into(),
            context: Some(ctx.display().to_string()),
        },
        transport: Transport::GithubCli,
        byte_limit: 1000,
    }
}
fn binding(p: &Profile, url: &str) -> Binding {
    Binding {
        binding_id: TargetId("backup".into()),
        source_id: RootId("source".into()),
        profile_id: p.profile_id.clone(),
        profile_revision: p.revision,
        revision: Revision(1),
        role: Role::Primary,
        location: Location { url: url.into() },
        owner: p.owner.clone(),
        access: AccessPolicy {
            private: true,
            reviewed: true,
            readers: vec![],
            incomplete: true,
        },
        remote_id: None,
        device_ref: "refs/heads/mesh/device".into(),
    }
}

#[tokio::test]
async fn shared_host_two_contexts() {
    // Set hostile overrides in a disposable process without changing the
    // environment of concurrent tests.
    if std::env::var_os("MESH_CONTEXT_FIXTURE").is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shared_host_two_contexts"])
            .env("MESH_CONTEXT_FIXTURE", "1")
            .env("GH_HOST", "unexpected.invalid")
            .env("GH_TOKEN", "diagnostic-canary")
            .env("GITHUB_ENTERPRISE_TOKEN", "diagnostic-canary")
            .env("GH_DEBUG", "api")
            .env("GH_CONFIG_DIR", "/wrong")
            .env("GIT_CONFIG_COUNT", "9")
            .env("GIT_DIR", "/wrong")
            .output()
            .unwrap();
        for stream in [&child.stdout, &child.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("diagnostic-canary"));
        }
        assert!(child.status.success());
        return;
    }
    let dir = storage();
    let service = provider(dir.path());
    let a = github(dir.path(), "alex", 1);
    let b = github(dir.path(), "sam", 2);
    let (a, b) = tokio::join!(service.inspect(&a, None), service.inspect(&b, None));
    assert_eq!(a.unwrap().user_id, Some(1));
    assert_eq!(b.unwrap().user_id, Some(2));
    for login in ["alex", "sam"] {
        let ledger = requests(&dir.path().join(login));
        let posts = ledger.iter().filter(|e| e["method"] == "POST").count();
        assert_eq!(posts, 0);
        assert_eq!(
            ledger,
            vec![
                json!({"host":"example.test","method":"GET","endpoint":"/user","overrides":false,"prompts":false})
            ]
        );
    }
}

#[tokio::test]
async fn wrong_account() {
    let dir = storage();
    let service = provider(dir.path());
    let p = github(dir.path(), "alex", 1);
    let ctx = dir.path().join("alex");
    respond(&ctx, "GET /user", 200, json!({"id":8,"login":"alex"}));
    assert_eq!(
        service.inspect(&p, None).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
    assert_eq!(requests(&ctx).len(), 1);
}

#[tokio::test]
async fn missing_cli() {
    let dir = storage();
    let service = Provider::with_tools(
        dir.path(),
        &dir.path().join("missing"),
        &dir.path().join("ssh"),
    );
    let p = github(dir.path(), "alex", 1);
    assert_eq!(
        service.inspect(&p, None).await.unwrap_err(),
        BackupError::Unavailable
    );
    assert!(requests(&dir.path().join("alex")).is_empty());
}

#[tokio::test]
async fn child_output_redacted() {
    let dir = storage();
    let service = provider(dir.path());
    let p = github(dir.path(), "alex", 1);
    let ctx = dir.path().join("alex");
    for (status, reason) in [
        (401, BackupError::SignInRequired),
        (403, BackupError::AccessDenied),
        (404, BackupError::Unverified),
        (302, BackupError::Unverified),
    ] {
        respond(
            &ctx,
            "GET /user",
            status,
            json!({"message":"diagnostic-canary"}),
        );
        let result = service.inspect(&p, None).await;
        assert!(!format!("{result:?}").contains("diagnostic-canary"));
        assert_eq!(result.unwrap_err(), reason);
    }
    assert!(requests(&ctx).iter().all(|e| e["method"] == "GET"));
}

#[tokio::test]
async fn verify_org_and_exact_private_location() {
    let dir = storage();
    let service = provider(dir.path());
    let mut p = github(dir.path(), "alex", 1);
    p.owner = "team".into();
    if let Account::Github { owner_id, .. } = &mut p.account {
        *owner_id = 9
    }
    let ctx = dir.path().join("alex");
    respond(&ctx, "GET /orgs/team", 200, json!({"id":9,"login":"team"}));
    let url = "https://example.test/team/notes.git";
    let mut b = binding(&p, url);
    let endpoint = "GET /repos/team/notes";
    respond(&ctx, endpoint, 404, json!({"message":"Missing or private"}));
    let absent = service.inspect(&p, Some(&b.location)).await.unwrap();
    assert!(absent.missing);
    assert_eq!(absent.repository_id, None);
    assert_eq!(absent.private, None);
    let mut body = json!({"name":"notes","id":13,"private":true,"visibility":"private","owner":{"id":9,"login":"team"},"clone_url":url});
    respond(&ctx, endpoint, 200, body.clone());
    let access = service.inspect(&p, Some(&b.location)).await.unwrap();
    assert!(access.incomplete);
    assert_eq!(access.repository_id, Some(13));
    assert_eq!(access.private, Some(true));
    b.remote_id = Some(99);
    assert_eq!(
        service.inspect_binding(&p, &b).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
    for (key, bad) in [
        ("private", json!(false)),
        ("visibility", json!("internal")),
        ("name", json!("other")),
        ("clone_url", json!("https://example.test/team/other.git")),
        ("owner", json!({"id":5,"login":"team"})),
    ] {
        let saved = body[key].take();
        body[key] = bad;
        respond(&ctx, endpoint, 200, body.clone());
        assert!(service.inspect(&p, Some(&b.location)).await.is_err());
        body[key] = saved;
    }
    assert!(requests(&ctx).iter().all(|e| e["method"] == "GET"));
}

#[tokio::test]
async fn bad_location_never_launches_provider() {
    let dir = storage();
    let service = provider(dir.path());
    let p = github(dir.path(), "alex", 1);
    for url in [
        "https://alex@example.test/alex/notes.git",
        "https://example.test.evil/alex/notes.git",
        "https://example.test/alex/subgroup/notes.git",
        "https://example.test/alex/../notes.git",
        "https://example.test/alex/notes.git?x",
        "ext::test",
        "file:///tmp/x",
        "ssh://git@example.test/alex/notes.git",
    ] {
        let location = Location { url: url.into() };
        assert!(service.inspect(&p, Some(&location)).await.is_err());
        assert!(service.transport(&p, &location).is_err());
    }
    assert!(requests(&dir.path().join("alex")).is_empty());
}

#[test]
fn generic_server_paths_are_independent_of_owner_and_require_safe_components() {
    use meshed_daemon::provider::validate_location;
    let dir = storage();
    let mut p = github(dir.path(), "team", 1);
    let ssh = Transport::Ssh {
        agent: "/fixture/agent".into(),
    };
    for (transport, prefix) in [
        (Transport::Https, "https://example.test/"),
        (ssh.clone(), "ssh://git@example.test/"),
        (ssh.clone(), "git@example.test:"),
    ] {
        let location = |tail: &str| Location {
            url: format!("{prefix}{tail}"),
        };
        let nested = location("team/sub-group/research_2/notes.git");
        p.transport = if transport == Transport::Https {
            Transport::GithubCli
        } else {
            ssh.clone()
        };
        assert_eq!(validate_location(&p, &nested), Err(BackupError::Invalid));
        let root = location("notes.git");
        assert_eq!(validate_location(&p, &root), Err(BackupError::Invalid));
        let mut generic = p.clone();
        generic.transport = transport;
        generic.account = Account::Generic {
            name: "backup".into(),
        };
        validate_location(&generic, &root).unwrap();
        validate_location(&generic, &nested).unwrap();
        validate_location(&generic, &location("team/notes")).unwrap();
        validate_location(&generic, &location("srv/repos/notes.git")).unwrap();
        assert_eq!(
            validate_location(&p, &location("srv/notes.git")),
            Err(BackupError::Invalid)
        );
        for tail in [
            "team//notes",
            "team/sub/",
            "team/sub/../notes",
            "team/./notes",
            "team/%2e%2e/notes",
            "team/a%2fb/notes",
            "team/-group/notes",
            "team/sub?/notes",
            "team/sub/notes.git.git",
            &format!("team/{}/notes", "x".repeat(256)),
            &format!("team/{}notes", "sub/".repeat(1024)),
        ] {
            assert_eq!(
                validate_location(&generic, &location(tail)),
                Err(BackupError::Invalid),
                "{tail}"
            );
        }
    }
}

#[test]
fn ssh_login_is_bound_to_generic_account_or_git() {
    use meshed_daemon::provider::validate_location;
    let dir = storage();
    let mut profile = github(dir.path(), "team", 1);
    profile.transport = Transport::Ssh {
        agent: "/fixture/agent".into(),
    };
    let location = |url: &str| Location { url: url.into() };
    let custom = location("ssh://backup@example.test/team/notes.git");
    assert_eq!(
        validate_location(&profile, &custom),
        Err(BackupError::Invalid)
    );
    profile.account = Account::Generic {
        name: "backup".into(),
    };
    validate_location(&profile, &custom).unwrap();
    validate_location(&profile, &location("backup@example.test:notes.git")).unwrap();
    for url in [
        "ssh://other@example.test/notes.git",
        "other@example.test:team/notes.git",
        "ssh://backup@example.test.evil/notes.git",
        "ssh://backup:private@example.test/notes.git",
        "ssh://backup@example.test@other.test/notes.git",
        "ssh://backup@example.test//notes.git",
        "backup@example.test://notes.git",
        "backup@example.test:/../notes.git",
        "backup@example.test:/",
        "ssh://backup@example.test/../notes.git",
        "ssh://backup@example.test/%2fnotes.git",
        "ssh://backup@example.test/notes.git?x",
        "https://backup@example.test/notes.git",
        "https://example.test/notes.git",
    ] {
        assert_eq!(
            validate_location(&profile, &location(url)),
            Err(BackupError::Invalid),
            "{url}"
        );
    }
}

#[test]
fn generic_ports_must_be_valid_and_match_the_reviewed_authority() {
    use meshed_daemon::provider::{validate_location, validate_profile};
    let dir = storage();
    let mut profile = github(dir.path(), "team", 1);
    profile.host = "example.test:2222".into();
    assert_eq!(validate_profile(&profile), Err(BackupError::Invalid));
    profile.transport = Transport::Ssh {
        agent: "/fixture/agent".into(),
    };
    assert_eq!(validate_profile(&profile), Err(BackupError::Invalid));
    profile.account = Account::Generic {
        name: "backup".into(),
    };
    let location = |url: &str| Location { url: url.into() };
    validate_location(
        &profile,
        &location("ssh://backup@example.test:2222/srv/repos/notes.git"),
    )
    .unwrap();
    for url in [
        "ssh://backup@example.test/srv/repos/notes.git",
        "ssh://backup@example.test:22/srv/repos/notes.git",
        "backup@example.test:2222/srv/repos/notes.git",
        "https://example.test:2222/srv/repos/notes.git",
    ] {
        assert_eq!(
            validate_location(&profile, &location(url)),
            Err(BackupError::Invalid)
        );
    }
    profile.transport = Transport::Https;
    for port in ["1", "443", "65535"] {
        profile.host = format!("example.test:{port}");
        let url = location(&format!("https://{}/srv/repos/notes.git", profile.host));
        validate_location(&profile, &url).unwrap();
        assert_eq!(
            validate_location(&profile, &location("https://example.test/notes.git")),
            Err(BackupError::Invalid)
        );
    }
    for host in [
        "example.test:",
        "example.test:0",
        "example.test:65536",
        "example.test:+80",
        "example.test:022",
        "example.test:22:22",
        "example.test:abc",
        "GitHub.COM:443",
    ] {
        profile.host = host.into();
        assert_eq!(
            validate_profile(&profile),
            Err(BackupError::Invalid),
            "{host}"
        );
    }
    profile.transport = Transport::Local;
    profile.host = "localhost:2222".into();
    assert_eq!(validate_profile(&profile), Err(BackupError::Invalid));
}

fn bare(dir: &Path) -> PathBuf {
    let path = dir.join("empty.git");
    assert!(
        std::process::Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["init", "-q", "--bare"])
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[tokio::test]
async fn generic_owner_unknown() {
    let dir = storage();
    let service = provider(dir.path());
    let path = bare(dir.path());
    let user = local_user().unwrap();
    let mut p = github(dir.path(), "alex", 1);
    p.transport = Transport::Local;
    p.host = "localhost".into();
    p.owner = user.clone();
    p.account = Account::Generic { name: user };
    let mut b = binding(&p, path.to_str().unwrap());
    assert!(service.inspect(&p, Some(&b.location)).await.is_err());
    b.access.reviewed = false;
    assert!(service.inspect_binding(&p, &b).await.is_err());
    b.access.reviewed = true;
    let access = service.inspect_binding(&p, &b).await.unwrap();
    assert!(access.incomplete);
    assert!(access.identity.is_some());
    service
        .check_empty(&p, &b.location, &b.device_ref, 19)
        .await
        .unwrap();
    let offline = dir.path().join("offline");
    fs::rename(&path, &offline).unwrap();
    assert_eq!(
        service.inspect_binding(&p, &b).await,
        Err(BackupError::Unavailable)
    );
    fs::rename(&offline, &path).unwrap();
    assert_eq!(service.inspect_binding(&p, &b).await.unwrap(), access);
    fs::rename(path.join("HEAD"), path.join("saved")).unwrap();
    assert_eq!(
        service.inspect_binding(&p, &b).await,
        Err(BackupError::UnsafePath)
    );
    fs::rename(path.join("saved"), path.join("HEAD")).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    assert!(
        service
            .transport(
                &p,
                &Location {
                    url: alias.display().to_string()
                }
            )
            .is_err()
    );
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    assert!(service.transport(&p, &b.location).is_err());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(service.transport(&p, &b.location).is_err());
}

#[tokio::test]
async fn git_child_pins_ssh_and_rejects_nonempty_refs() {
    let dir = storage();
    let service = provider(dir.path());
    let path = bare(dir.path());
    let agent = dir.path().join("agent socket");
    fake_gh::script(
        &dir.path().join("ssh"),
        r#"#!/usr/bin/python3
import os,sys,pathlib
root = pathlib.Path(__file__).parent
agent = str(root / 'agent socket')
assert os.environ['SSH_AUTH_SOCK'] == agent
assert 'IdentityAgent="' + agent + '"' in sys.argv
assert 'BatchMode=yes' in sys.argv
assert 'StrictHostKeyChecking=yes' in sys.argv
assert tuple(sys.argv[-2:]) in [
    ('git@example.test', "git-upload-pack '/team/archive/notes.git'"),
    ('git@example.test', "git-upload-pack '/srv/absolute.git'"),
    ('git@example.test', "git-upload-pack 'srv/relative.git'"),
    ('backup@example.test', "git-upload-pack '/srv/repos/notes.git'"),
]
if sys.argv[-2] == 'backup@example.test':
    assert sys.argv[sys.argv.index('-p')+1] == '2222'
os.execv('/usr/bin/git',['git','upload-pack',str(root / 'empty.git')])
"#,
    );
    let mut p = github(dir.path(), "alex", 1);
    p.transport = Transport::Ssh {
        agent: agent.display().to_string(),
    };
    p.owner = "team".into();
    p.account = Account::Generic {
        name: "backup".into(),
    };
    let mut archive = p.clone();
    archive.host = "example.test:2222".into();
    let mut root = binding(
        &archive,
        "ssh://backup@example.test:2222/srv/repos/notes.git",
    );
    root.access.reviewed = false;
    assert_eq!(
        service.inspect_binding(&archive, &root).await.unwrap_err(),
        BackupError::Unverified
    );
    root.access.reviewed = true;
    root.owner = "srv".into();
    assert_eq!(
        service.inspect_binding(&archive, &root).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
    root.owner = archive.owner.clone();
    let access = service.inspect_binding(&archive, &root).await.unwrap();
    assert_eq!(access.login, "backup");
    assert_eq!(access.owner, "team");
    assert!(access.incomplete);
    for url in [
        "git@example.test:/srv/absolute.git",
        "git@example.test:srv/relative.git",
    ] {
        let target = binding(&p, url);
        service.inspect_binding(&p, &target).await.unwrap();
        service
            .check_empty(&p, &target.location, &target.device_ref, 19)
            .await
            .unwrap();
    }
    let mut b = binding(&p, "ssh://git@example.test/team/archive/notes.git");
    // Generic Git does not attest to a reader list. Require a reviewed
    // policy without treating that review as evidence of private visibility.
    b.access.private = false;
    assert_eq!(service.inspect_binding(&p, &b).await.unwrap().private, None);
    service
        .check_empty(&p, &b.location, &b.device_ref, 19)
        .await
        .unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&path)
            .args(args)
            .output()
            .unwrap()
    };
    let tree = git(&["mktree"]);
    assert!(tree.status.success());
    assert!(
        git(&[
            "update-ref",
            "refs/tags/example",
            std::str::from_utf8(&tree.stdout).unwrap().trim()
        ])
        .status
        .success()
    );
    assert_eq!(
        service
            .check_empty(&p, &b.location, &b.device_ref, 19)
            .await
            .unwrap_err(),
        BackupError::NotEmpty
    );
}

#[tokio::test]
async fn discovery_resolves_but_never_replaces_expected_identity() {
    let dir = storage();
    let service = provider(dir.path());
    let expected = github(dir.path(), "alex", 22);
    let ctx = dir.path().join("alex");
    let mut p = expected.clone();
    if let Account::Github {
        user_id,
        owner_id,
        login,
        ..
    } = &mut p.account
    {
        *user_id = 0;
        *owner_id = 0;
        login.clear();
    }
    assert_eq!(service.discover(&p).await.unwrap(), expected);
    p.owner = "team".into();
    respond(&ctx, "GET /orgs/team", 200, json!({"login":"team","id":13}));
    assert!(matches!(
        service.discover(&p).await.unwrap().account,
        Account::Github {
            user_id: 22,
            owner_id: 13,
            ..
        }
    ));
    if let Account::Github { login, .. } = &mut p.account {
        *login = "someone".into()
    }
    assert_eq!(
        service.discover(&p).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
    respond(&ctx, "GET /user", 200, json!({"login":"alex","id":14}));
    assert_eq!(
        service.discover(&expected).await.unwrap_err(),
        BackupError::IdentityMismatch
    );
}

#[tokio::test]
async fn selected_context_and_helper_apply_only_to_the_destination_host() {
    use meshed_core::{GitRunner, OperationContext, ProcessGitRunner};
    let dir = storage();
    let service = provider(dir.path());
    let p = github(dir.path(), "alex", 1);
    let b = binding(&p, "https://example.test/alex/notes.git");
    let policy = service.transport(&p, &b.location).unwrap();
    let context = OperationContext {
        operation_id: meshed_core::OperationId("helper".into()),
        cancellation: Default::default(),
    };
    assert!(policy.env.contains(&(
        "GH_CONFIG_DIR".into(),
        dir.path().join("alex").into_os_string()
    )));
    let lookup = async |url: &str| {
        let mut args = policy.args.clone();
        args.extend([
            "config".into(),
            "--get-urlmatch".into(),
            "credential.helper".into(),
            url.into(),
        ]);
        ProcessGitRunner::isolated()
            .run(
                dir.path(),
                &args,
                std::time::Duration::from_secs(5),
                None,
                &policy.env,
                &context,
            )
            .await
            .unwrap()
    };
    let allowed = lookup(&b.location.url).await;
    assert!(allowed.status.success());
    assert!(allowed.stdout.ends_with(b" auth git-credential\n"));
    let other = lookup("https://other.example.test/alex/notes.git").await;
    assert!(other.stdout.iter().all(u8::is_ascii_whitespace));
    assert!(requests(&dir.path().join("alex")).is_empty());
}

#[tokio::test]
async fn cancelling_account_check_stops_descendants() {
    use std::time::Duration;
    let dir = storage();
    let token = tokio_util::sync::CancellationToken::new();
    let service = provider(dir.path()).with_cancellation(token.clone());
    let p = github(dir.path(), "alex", 1);
    fake_gh::script(
        &dir.path().join("gh"),
        "#!/bin/sh\nsleep 30 & echo $! > pid\nwait\n",
    );
    let marker = dir.path().join("pid");
    let stop = async {
        for _ in 0..200 {
            if let Some(pid) = fs::read_to_string(&marker)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                token.cancel();
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("fake child did not start")
    };
    let (result, pid) = tokio::join!(service.inspect(&p, None), stop);
    assert_eq!(result.unwrap_err(), BackupError::Unavailable);
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("cancelled provider child survived")
}

#[tokio::test]
async fn github_com_limit_applies_before_discovery_and_preserves_oversized_replacements() {
    use meshed_core::backup::{
        history::History,
        scan::{ScanPolicy, scan},
    };
    use meshed_daemon::provider::validate_profile;
    let dir = storage();
    let service = provider(dir.path());
    let mut p = github(dir.path(), "alex", 1);
    let maximum = 100 * 1024 * 1024;
    p.host = "GitHub.COM".into();
    p.byte_limit = maximum + 1;
    assert_eq!(service.discover(&p).await, Err(BackupError::Invalid));
    assert_eq!(validate_profile(&p), Err(BackupError::Invalid));
    assert!(requests(&dir.path().join("alex")).is_empty());
    p.byte_limit = maximum;
    validate_profile(&p).unwrap();
    let source = dir.path().join("notes");
    fs::create_dir(&source).unwrap();
    let root = fs::File::open(&source).unwrap();
    let history = History::new(dir.path().join("history"));
    history.init().await.unwrap();
    let policy = ScanPolicy {
        byte_limit: p.byte_limit,
        ..Default::default()
    };
    fs::write(source.join("large"), "saved").unwrap();
    history
        .capture(&root, &scan(&root, &policy).unwrap())
        .await
        .unwrap();
    fs::File::create(source.join("large"))
        .unwrap()
        .set_len(maximum + 1)
        .unwrap();
    fs::write(source.join("other"), "new").unwrap();
    let save = history
        .capture(&root, &scan(&root, &policy).unwrap())
        .await
        .unwrap();
    assert!(save.changed);
    assert_eq!(save.held.len(), 1);
    let exposure = history.exposure(&save.commit).await.unwrap();
    assert_eq!(exposure.largest_blob, 5);
    assert_eq!(exposure.paths.len(), 2);
    p.account = Account::Generic {
        name: "alex".into(),
    };
    p.transport = Transport::Ssh {
        agent: "/agent".into(),
    };
    assert_eq!(validate_profile(&p), Err(BackupError::Invalid));
}

#[tokio::test]
async fn readers_include_inherited_organization_access_and_bounded_team_and_collaborator_lists() {
    let dir = storage();
    let service = provider(dir.path());
    let mut p = github(dir.path(), "alex", 1);
    p.owner = "company".into();
    if let Account::Github { owner_id, .. } = &mut p.account {
        *owner_id = 9;
    }
    let ctx = dir.path().join("alex");
    respond(
        &ctx,
        "GET /orgs/company",
        200,
        json!({"login":"company","id":9,"default_repository_permission":"read"}),
    );
    respond(
        &ctx,
        "GET /orgs/company/members?role=admin&per_page=100",
        200,
        json!([{"login":"boss"}]),
    );
    let url = "https://example.test/company/notes.git";
    let b = binding(&p, url);
    respond(&ctx, "GET /repos/company/notes", 404, json!({}));
    let planned = service.inspect_binding(&p, &b).await.unwrap();
    assert!(planned.readers.contains(&"boss".into()));
    assert!(planned.readers.contains(&"company members (read)".into()));
    assert!(planned.incomplete && planned.missing);
    respond(
        &ctx,
        "GET /repos/company/notes",
        200,
        json!({"name":"notes","id":13,"private":true,"visibility":"private","owner":{"id":9,"login":"company"},"clone_url":url}),
    );
    let collaborators = "GET /repos/company/notes/collaborators?affiliation=outside&per_page=100";
    let teams = "GET /repos/company/notes/teams?per_page=100";
    respond(&ctx, collaborators, 200, json!([{"login":"guest"}]));
    respond(&ctx, teams, 200, json!([{"slug":"dev"}]));
    let reviewed = service.inspect_binding(&p, &b).await.unwrap();
    assert!(reviewed.readers.contains(&"guest".into()));
    assert!(reviewed.readers.contains(&"team company/dev".into()));
    assert!(!reviewed.incomplete);
    for (endpoint, reply) in [
        (
            "GET /orgs/company/members?role=admin&per_page=100",
            json!([{"login":"boss"}]),
        ),
        (teams, json!([{"slug":"dev"}])),
    ] {
        respond(&ctx, endpoint, 503, json!({}));
        assert_eq!(
            service.inspect_binding(&p, &b).await,
            Err(BackupError::Unavailable)
        );
        respond(&ctx, endpoint, 200, reply);
        assert_eq!(service.inspect_binding(&p, &b).await.unwrap(), reviewed);
    }
    respond(&ctx, teams, 403, json!({}));
    let denied = service.inspect_binding(&p, &b).await.unwrap();
    assert!(denied.incomplete && denied.readers.contains(&"guest".into()));
    respond(&ctx, teams, 200, json!([{"slug":"dev"}]));
    respond(&ctx, collaborators, 200, json!([{"login":"other"}]));
    assert_ne!(service.inspect_binding(&p, &b).await.unwrap(), reviewed);
    respond(
        &ctx,
        collaborators,
        200,
        json!(
            (0..110)
                .map(|i| json!({"login":format!("user{i}")}))
                .collect::<Vec<_>>()
        ),
    );
    let limited = service.inspect_binding(&p, &b).await.unwrap();
    assert!(limited.incomplete);
    assert_eq!(
        limited
            .readers
            .iter()
            .filter(|s| s.starts_with("user"))
            .count(),
        100
    );
    assert!(requests(&ctx).iter().all(|r| r["method"] == "GET"));
}

#[tokio::test]
async fn host_login_and_personal_keyring_are_never_selected() {
    let dir = storage();
    let mut profile = github(dir.path(), "alex", 1);
    let p = Provider::new(dir.path());
    assert_eq!(p.discover(&profile).await, Err(BackupError::SignInRequired));
    assert_eq!(
        p.inspect(&profile, None).await,
        Err(BackupError::SignInRequired)
    );
    let injected = provider(dir.path());
    if let Account::Github { context, .. } = &mut profile.account {
        *context = None;
    }
    assert_eq!(
        injected.discover(&profile).await,
        Err(BackupError::SignInRequired)
    );
    assert!(requests(&dir.path().join("alex")).is_empty());
}

#[path = "fixtures/backup.rs"]
mod backup_fixture;

#[tokio::test]
async fn sha256_storage_is_rejected_at_preview_and_confirmation() {
    use backup_fixture::{Fixture, git};
    use meshed_daemon::{
        activation::Activation,
        actor::{Actor, initial_snapshot},
        ipc::Handler,
        operations::OperationStore,
        status::StatusJournal,
    };
    let f = Fixture::new();
    let reg = f.service.registry().unwrap();
    let actor = Actor::new(
        StatusJournal::create(
            &f.path("runtime/status.json"),
            initial_snapshot(&reg),
            128,
            16,
        )
        .unwrap(),
        OperationStore::create(&f.path("runtime/operations.json")).unwrap(),
    )
    .with_backup(std::sync::Arc::new(Activation::new(
        f.service.owner.clone(),
        f.service.provider.clone(),
    )));
    actor.reconcile_registry(&reg).await.unwrap();
    let request = |command, key| {
        actor.request(
            f.ctx.clone(),
            RequestV1 {
                version: VERSION,
                request_id: RequestId("format".into()),
                command: CommandV1::Backup(command),
                idempotency_key: key,
            },
        )
    };
    let change = f.add("a");
    let preview = request(BackupCommand::Preview(change.clone()), None)
        .await
        .result
        .unwrap();
    let CommandResultV1::Backup(BackupReply::Preview(p)) = preview else {
        panic!("{preview:?}")
    };
    git(
        &f.path("storage"),
        &["init", "--bare", "--object-format=sha256", "sha256.git"],
    );
    // Change only the format of an empty store while keeping its inode.
    fs::copy(
        f.path("storage/sha256.git/config"),
        f.path("storage/a/config"),
    )
    .unwrap();
    assert_eq!(
        git(&f.path("storage/a"), &["rev-parse", "--show-object-format"]),
        "sha256"
    );
    assert_eq!(git(&f.path("storage/a"), &["for-each-ref"]), "");
    assert_eq!(
        f.service.preview(&f.ctx, change).await.unwrap_err(),
        BackupError::Unsupported
    );
    let confirm = BackupCommand::Confirm(Confirmation {
        category: Some(meshed_protocol::backup::ConfirmationCategory::Folder),
        preview_id: p.preview_id,
        expected_revision: p.revision,
        access: true,
        history: true,
    });
    let reply = request(confirm, Some(IdempotencyKey("format".into())))
        .await
        .result
        .unwrap();
    assert_eq!(
        reply,
        CommandResultV1::Backup(BackupReply::Error(BackupError::Unsupported))
    );
    assert_eq!(f.service.registry().unwrap(), reg);
}

#[tokio::test]
async fn failed_probe_is_retryable_but_non_bare_is_unsafe() {
    use backup_fixture::{Fixture, git};
    let f = Fixture::new();
    let change = f.add("a");
    let path = f.path("storage/a");
    let config = path.join("config");
    let original = fs::read(&config).unwrap();
    fs::write(&config, "[invalid").unwrap();
    assert_eq!(
        f.service.preview(&f.ctx, change.clone()).await.unwrap_err(),
        BackupError::Unavailable
    );
    fs::write(&config, &original).unwrap();
    git(&path, &["config", "core.bare", "false"]);
    assert_eq!(
        f.service.preview(&f.ctx, change.clone()).await.unwrap_err(),
        BackupError::UnsafePath
    );
    fs::write(&config, original).unwrap();
    f.service.preview(&f.ctx, change).await.unwrap();
}

#[test]
fn old_credentials_decode_but_cannot_dispatch() {
    let dir = storage();
    let service = Provider::new(dir.path());
    let mut profile = github(dir.path(), "alex", 1);
    let account = Account::Generic {
        name: "alex".into(),
    };
    for (transport, url) in [
        (Transport::GithubCli, "https://example.test/alex/notes.git"),
        (Transport::Https, "https://example.test/alex/notes.git"),
        (
            Transport::Ssh {
                agent: "/fixture/socket".into(),
            },
            "git@example.test:alex/notes.git",
        ),
    ] {
        profile.transport = transport;
        if profile.transport != Transport::GithubCli {
            profile.account = account.clone();
        }
        let decoded: Profile =
            serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        assert_eq!(decoded, profile);
        assert!(matches!(
            service.transport(&decoded, &Location { url: url.into() }),
            Err(BackupError::SignInRequired)
        ));
    }
}

#[test]
fn isolated_grant_requires_generation_and_distinct_github_api_authority() {
    let dir = storage();
    let mut profile = github(dir.path(), "alex", 1);
    profile.host = "github.com".into();
    if let Account::Github { context, .. } = &mut profile.account {
        *context = None;
    }
    let mut data = serde_json::to_value(&profile).unwrap();
    let grant = json!({"generation":1, "git":{"ssh":{"key_id":"a".repeat(64),"host_key":"b".repeat(64)}}, "create":false, "api":{"container":{"account_id":1,"session_id":"c".repeat(64)}}});
    data["transport"] = json!({"isolated":{"grant":grant}});
    let validate = |v: &serde_json::Value| {
        meshed_daemon::provider::validate_profile(&serde_json::from_value(v.clone()).unwrap())
    };
    assert_eq!(validate(&data), Ok(()));
    data["transport"]["isolated"]["grant"]["generation"] = json!(0);
    assert!(validate(&data).is_err());
    data["transport"]["isolated"]["grant"]["generation"] = json!(1);
    data["transport"]["isolated"]["grant"]["api"] = serde_json::Value::Null;
    assert!(validate(&data).is_err());
    data["account"] = json!({"generic":{"name":"git"}});
    data["host"] = json!("git.example.test");
    assert_eq!(validate(&data), Ok(()));
    data["transport"]["isolated"]["grant"]["create"] = json!(true);
    assert!(validate(&data).is_err());
}

#[tokio::test]
async fn scoped_ssh_ignores_agents_and_rejects_replaced_pins() {
    if std::env::var_os("MESH_ISOLATED_SSH_FIXTURE").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scoped_ssh_ignores_agents_and_rejects_replaced_pins",
            ])
            .env("MESH_ISOLATED_SSH_FIXTURE", "1")
            .env("SSH_AUTH_SOCK", "/synthetic-agent")
            .env("GIT_SSH_COMMAND", "false")
            .env("GIT_CONFIG_COUNT", "5")
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/synthetic-bus")
            .env("GH_TOKEN", "synthetic-canary")
            .env("GITHUB_TOKEN", "synthetic-canary")
            .output()
            .unwrap();
        assert!(output.status.success());
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("synthetic-canary"));
        }
        return;
    }
    fn pin(path: &Path, fixture: &str) -> String {
        use sha2::{Digest, Sha256};
        fs::write(path, fixture).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        Sha256::digest(fixture.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    let base = storage();
    let dir = base.path().canonicalize().unwrap();
    let provider = provider(&dir);
    let mut profile = github(&dir, "alex", 1);
    profile.account = Account::Generic { name: "git".into() };
    let identity = dir.join("identities/alex/3");
    fs::create_dir_all(&identity).unwrap();
    for d in identity.ancestors().take(3) {
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap()
    }
    let key_id = pin(&identity.join("ssh.key"), "synthetic signer");
    let host_key = pin(&identity.join("known_hosts"), "synthetic host");
    profile.transport = Transport::Isolated {
        grant: Grant {
            generation: 3,
            git: GitIdentity::Ssh { key_id, host_key },
            api: None,
            create: false,
        },
    };
    let location = Location {
        url: "git@example.test:alex/notes.git".into(),
    };
    bare(&dir);
    fake_gh::script(
        &dir.join("ssh"),
        r#"#!/usr/bin/python3
import pathlib,sys,os
root=pathlib.Path(__file__).parent
assert not any(k in os.environ for k in ("SSH_AUTH_SOCK","GH_TOKEN","GITHUB_TOKEN","GIT_CONFIG_COUNT","DBUS_SESSION_BUS_ADDRESS"))
assert "IdentityAgent=none" in sys.argv and "IdentitiesOnly=yes" in sys.argv
assert "GlobalKnownHostsFile=/dev/null" in sys.argv and "StrictHostKeyChecking=yes" in sys.argv
source=root/"identities/alex/3"
key=pathlib.Path(sys.argv[sys.argv.index("-i")+1])
hosts=pathlib.Path(next(a for a in sys.argv if a.startswith("UserKnownHostsFile=")).split("=",1)[1].strip('"'))
# Replace the original paths after Git has launched its SSH child. Neither
# replacement may reach this session, even on a second read.
(source/"ssh.key").write_text("different signer")
(source/"known_hosts").rename(source/"previous")
(source/"known_hosts").write_text("different host")
assert key.is_fifo() and hosts.is_fifo() and key.parent==hosts.parent
assert "IdentityFile=none" in sys.argv
for _ in range(2):
    assert key.read_bytes()==b"synthetic signer"
    assert hosts.read_bytes()==b"synthetic host"
(root/"session").write_text(str(key.parent))
(root/"called").touch()
os.execv('/usr/bin/git',['git','upload-pack',str(root/'empty.git')])
"#,
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(8),
        provider.check_empty(&profile, &location, "refs/heads/main", 19),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(dir.join("called").exists());
    let session = PathBuf::from(fs::read_to_string(dir.join("session")).unwrap());
    assert!(!session.exists());
    pin(&identity.join("ssh.key"), "synthetic signer");
    pin(&identity.join("known_hosts"), "synthetic host");
    for (name, original) in [
        ("known_hosts", "synthetic host"),
        ("ssh.key", "synthetic signer"),
    ] {
        pin(&identity.join(name), "replacement");
        assert_eq!(
            provider
                .check_empty(&profile, &location, "refs/heads/main", 19)
                .await,
            Err(BackupError::IdentityMismatch)
        );
        pin(&identity.join(name), original);
    }
    fs::set_permissions(identity.join("ssh.key"), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        provider
            .check_empty(&profile, &location, "refs/heads/main", 19)
            .await,
        Err(BackupError::UnsafePath)
    );
}

#[tokio::test]
async fn generic_storage_has_no_provider_proof_of_privacy() {
    let fixture = backup_fixture::Fixture::new();
    let preview = fixture
        .service
        .preview(&fixture.ctx, fixture.add("a"))
        .await
        .unwrap();
    assert_eq!(preview.bindings.len(), 1);
    assert!(!preview.bindings[0].access.private);
    assert!(preview.bindings[0].access.incomplete);
}

#[tokio::test]
async fn signer_replacement_requires_a_newer_generation_even_before_first_binding() {
    use meshed_daemon::registry::RegistryStore;
    let f = backup_fixture::Fixture::new();
    let before = f.service.registry().unwrap();
    let mut after = before.clone();
    after.revision += 1;
    let profile = |generation: u64, key: &str| Profile {
        profile_id: ProfileId("archive".into()),
        revision: Revision(1),
        label: "Archive".into(),
        host: "example.test".into(),
        owner: "alex".into(),
        account: Account::Generic { name: "git".into() },
        byte_limit: 1024,
        transport: Transport::Isolated {
            grant: Grant {
                generation,
                api: None,
                create: false,
                git: GitIdentity::Ssh {
                    key_id: key.repeat(64),
                    host_key: "b".repeat(64),
                },
            },
        },
    };
    after.profiles.insert("archive".into(), profile(2, "a"));
    RegistryStore::new(f.path("registry.json"))
        .commit_backups(&before, &after)
        .unwrap();
    for generation in [1, 2] {
        let proposal = Change::Profile(Box::new(profile(generation, "c")));
        assert_eq!(
            f.service.preview(&f.ctx, proposal).await.unwrap_err(),
            BackupError::Conflict
        );
    }
    let proposal = Change::Profile(Box::new(profile(3, "c")));
    let preview = f.service.preview(&f.ctx, proposal).await.unwrap();
    assert!(preview.access);
    assert_eq!(f.service.registry().unwrap(), after);
}

#[tokio::test]
async fn isolated_ssh_supports_openssh_and_children_that_do_not_open_the_pipes() {
    use sha2::{Digest, Sha256};
    let home = storage();
    let dir = home.path().canonicalize().unwrap();
    let provider = provider(&dir);
    let mut profile = github(&dir, "archive", 1);
    profile.account = Account::Generic { name: "git".into() };
    let identity = dir.join("identities/archive/1");
    fs::create_dir_all(&identity).unwrap();
    for d in identity.ancestors().take(3) {
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A public parser fixture only. ProxyCommand fails locally before connecting.
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEB\n";
    let pin = |name: &str, data: &str| {
        let path = identity.join(name);
        fs::write(&path, data).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    profile.transport = Transport::Isolated {
        grant: Grant {
            generation: 1,
            git: GitIdentity::Ssh {
                key_id: pin("ssh.key", key),
                host_key: pin("known_hosts", &format!("example.test {key}")),
            },
            api: None,
            create: false,
        },
    };
    let location = Location {
        url: "git@example.test:archive/notes.git".into(),
    };
    bare(&dir);
    fake_gh::script(
        &dir.join("ssh"),
        r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
for arg in "$@"; do
  case "$arg" in UserKnownHostsFile=*) hosts=${arg#*=} ;; esac
done
if test ! -f "$dir/read"; then
  /usr/bin/ssh-keygen -F example.test -f "$hosts" >/dev/null
  /usr/bin/ssh -vv -o ProxyCommand=/usr/bin/false "$@" 2>&1 |
    grep -E 'identity file /tmp/mesh-ssh-.*/key type [0-9]+' >/dev/null
  touch "$dir/read"
fi
printf '%s' "$hosts" > "$dir/session"
exec /usr/bin/git upload-pack "$dir/empty.git"
"#,
    );
    for _ in 0..2 {
        tokio::time::timeout(
            std::time::Duration::from_secs(8),
            provider.check_empty(&profile, &location, "refs/heads/main", 19),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(dir.join("read").is_file());
        let path = PathBuf::from(fs::read_to_string(dir.join("session")).unwrap());
        assert!(!path.parent().unwrap().exists());
    }
}

#[tokio::test]
async fn reviewed_branch_preflight_is_private_non_applicable_and_pinned() {
    use meshed_daemon::{provider::ReviewedBranch, registry::Target};
    use sha2::{Digest, Sha256};
    let home = storage();
    let dir = home.path().canonicalize().unwrap();
    let provider = provider(&dir);
    let mut profile = github(&dir, "alex", 1);
    profile.account = Account::Generic { name: "git".into() };
    let identity = dir.join("identities/alex/3");
    fs::create_dir_all(&identity).unwrap();
    for d in identity.ancestors().take(3) {
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let pin = |name: &str| {
        let path = identity.join(name);
        fs::write(&path, name).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        Sha256::digest(name)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    profile.transport = Transport::Isolated {
        grant: Grant {
            generation: 3,
            git: GitIdentity::Ssh {
                key_id: pin("ssh.key"),
                host_key: pin("known_hosts"),
            },
            api: None,
            create: false,
        },
    };
    let mut b = binding(&profile, "git@example.test:alex/notes.git");
    b.device_ref = "refs/heads/main".into();
    let source = b.source_id.clone();
    let target = Target {
        id: b.binding_id.0.clone(),
        url: b.location.url.clone(),
        enabled: true,
        target_ref: b.device_ref.clone(),
        checkpoint_namespace: "refs/meshed/checkpoints".into(),
    };
    let remote = bare(&dir);
    let git = |args: &[&str]| {
        let out = std::process::Command::new("/usr/bin/git")
            .current_dir(&remote)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let tree = git(&["mktree"]);
    let tip = git(&["commit-tree", &tree, "-m", "fixture"]);
    git(&["update-ref", "refs/heads/main", &tip]);
    let refs = git(&["show-ref"]);
    fake_gh::script(
        &dir.join("ssh"),
        r#"#!/bin/sh
set -eu
dir=$(dirname "$0")
test -z "${SSH_AUTH_SOCK-}"
case "$PWD" in "$dir"/*/transfer.git) ;; *) exit 1 ;; esac
printf '%s\n' "$PWD" >> "$dir/calls"
exec /usr/bin/git upload-pack "$dir/empty.git"
"#,
    );
    let mut reviewed = ReviewedBranch {
        binding: b,
        generation: 3,
        source_revision: 19,
        tip,
    };
    for mismatch in [
        "generation",
        "branch",
        "review",
        "revision",
        "source_revision",
        "source",
        "endpoint",
        "account",
        "tip",
        "disabled",
    ] {
        let mut bad = reviewed.clone();
        let mut configured = target.clone();
        match mismatch {
            "generation" => bad.generation = 2,
            "branch" => configured.target_ref = "refs/heads/other".into(),
            "review" => bad.binding.access.reviewed = false,
            "revision" => bad.binding.profile_revision = Revision(2),
            "source_revision" => bad.source_revision = 18,
            "source" => bad.binding.source_id = RootId("other".into()),
            "endpoint" => configured.url = "git@example.test:alex/other.git".into(),
            "account" => bad.binding.owner = "other".into(),
            "tip" => bad.tip = "0".repeat(40),
            "disabled" => configured.enabled = false,
            _ => unreachable!(),
        }
        assert!(
            provider
                .preflight_branch(&source, 19, &configured, &profile, &bad)
                .await
                .is_err(),
            "{mismatch}"
        );
    }
    assert!(!dir.join("calls").exists());
    provider
        .preflight_branch(&source, 19, &target, &profile, &reviewed)
        .await
        .unwrap();
    reviewed.tip = "a".repeat(40);
    assert_eq!(
        provider
            .preflight_branch(&source, 19, &target, &profile, &reviewed)
            .await
            .unwrap_err(),
        BackupError::Stale
    );
    assert_eq!(git(&["show-ref"]), refs);
    let calls = fs::read_to_string(dir.join("calls")).unwrap();
    assert!(calls.lines().count() >= 4);
    assert!(calls.lines().all(|path| !Path::new(path).exists()));
}
