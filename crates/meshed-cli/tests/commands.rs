use std::{fs, path::Path, process::Command};

fn invoke(home: &Path, args: &str, code: i32) -> String {
    invoke_binary(env!("CARGO_BIN_EXE_meshed"), home, args, code)
}

fn invoke_binary(exe: &str, home: &Path, args: &str, code: i32) -> String {
    let output = Command::new(exe)
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .args(args.split_ascii_whitespace())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(code), "{args}: {output:?}");
    assert_eq!(fs::read_dir(home).unwrap().count(), 0, "{args}");
    if code == 0 || args.contains("--json") {
        assert!(output.stderr.is_empty(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    } else {
        assert!(output.stdout.is_empty(), "{output:?}");
        String::from_utf8(output.stderr).unwrap()
    }
}

const ACTIONS: &[&str] = &[
    "status show",
    "status watch",
    "destination setup",
    "repo list",
    "repo show",
    "repo pause",
    "repo enroll preview",
    "repo destination preview",
    "operation show",
    "operation wait",
    "completion generate",
];

#[test]
fn discovery_is_local_and_each_action_has_an_example() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &str| invoke(dir.path(), args, 0);
    for args in ["help", "-h"] {
        let root = run(args);
        for group in ["status", "repo", "operation", "completion"] {
            assert!(root.contains(group), "{root}");
        }
    }
    for path in ACTIONS {
        let help = run(&format!("{path} --help"));
        assert_eq!(help, run(&format!("help {path}")));
        assert!(help.contains(&format!("Usage: meshed {path}")), "{help}");
        assert!(help.contains("Example"), "{help}");
        let daemon = !path.starts_with("completion");
        for option in ["--runtime", "--json"] {
            assert_eq!(help.contains(option), daemon, "{help}");
        }
        assert_eq!(
            help.split_whitespace()
                .any(|token| token.trim_start_matches('[') == "--key"),
            *path == "repo pause",
            "{help}"
        );
        assert_eq!(help.contains("--wait"), *path == "repo pause", "{help}");
    }
    let pause = run("repo pause --help");
    for term in ["resume", "version 1", "daemon"] {
        assert!(pause.contains(term), "{pause}");
    }
}

#[test]
fn incomplete_groups_offer_children_without_assuming_an_action() {
    let dir = tempfile::tempdir().unwrap();
    for (group, children) in [
        ("status", "show watch"),
        ("destination", "list setup preview apply"),
        ("repo", "list show pause enroll destination"),
        ("repo enroll", "preview"),
        ("repo destination", "preview"),
        ("operation", "show wait"),
        ("completion", "generate"),
    ] {
        let help = invoke(dir.path(), &format!("help {group}"), 0);
        let usage = invoke(dir.path(), group, 2);
        for text in [help, usage] {
            for child in children.split_ascii_whitespace() {
                assert!(text.contains(child), "{text}");
            }
            assert!(text.contains("Usage:"), "{text}");
        }
    }
}

#[test]
fn invalid_paths_fail_locally_and_never_echo_untrusted_arguments() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        "pause brain",
        "sync now brain",
        "status --watch",
        "operation get",
        "repo brain pause",
        "rep list",
        "repo lis",
        "unknown",
        "help unknown",
        "repo resume brain",
        "repo sync brain",
        "repo destination apply",
        "repo enroll apply",
        "folder list",
        "history list",
        "restore preview",
        "conflict list",
        "approval list",
        "access list",
        "file read",
        "completion generate powershell",
        "status show --config private",
        "status show --runtime private --check",
        "repo show private! --runtime private",
        "status show --runtime private --runtime private",
        "private\x1b[31m",
    ] {
        let error = invoke(dir.path(), args, 2);
        assert!(error.contains("Usage:"), "{args}: {error}");
        assert!(
            !error.contains("private!") && !error.contains('\x1b'),
            "{error}"
        );
    }
    let failure = invoke(dir.path(), "repo pause private! --key secret! --json", 2);
    let json: serde_json::Value = serde_json::from_str(&failure).unwrap();
    assert_eq!(json["schema"], "meshed.cli.v1");
    assert_eq!(json["kind"], "error");
    assert!(!failure.contains("private!") && !failure.contains("secret!"));
}

#[test]
fn completions_cover_supported_commands_and_never_install_anything() {
    let dir = tempfile::tempdir().unwrap();
    for shell in ["bash", "zsh", "fish"] {
        let script = invoke(dir.path(), &format!("completion generate {shell}"), 0);
        if shell == "fish" {
            for (group, option) in [
                ("destination", "revision"),
                ("destination", "file"),
                ("enroll", "config"),
            ] {
                assert!(
                    script.lines().any(|line| line.contains(group)
                        && line.contains("preview")
                        && line.contains(&format!("-l {option} "))),
                    "{group} {option}"
                );
            }
        }
        for word in ACTIONS
            .iter()
            .flat_map(|path| path.split_ascii_whitespace())
        {
            assert!(script.contains(word), "{shell} missing {word}");
        }
        for word in [
            "--runtime",
            "--key",
            "--revision",
            "--json",
            "--timeout",
            "--wait",
        ] {
            assert!(
                script.contains(word) || shell == "fish" && script.contains(&word[2..]),
                "{shell} missing {word}"
            );
        }
    }
}

#[test]
fn bare_mesh_shows_help() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let help = invoke_binary(env!("CARGO_BIN_EXE_mesh"), home, "", 0);
    assert!(help.contains("mesh <command> [options]"));
    let writer_started = home.join(".local/state/repo-sync").exists()
        || home.join("Library/Logs/repo-sync").exists();
    assert!(!writer_started);
}

#[test]
fn public_help_is_safe_and_legacy_identity_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let old = |args| invoke(dir.path(), args, 0);
    let mesh = |args: &str| invoke_binary(env!("CARGO_BIN_EXE_mesh"), dir.path(), args, 0);
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(mesh("--version"), format!("mesh {version}\n"));
    assert_eq!(old("--version"), format!("meshed {version}\n"));
    assert_eq!(
        old("--help"),
        "repo-sync [--config PATH] [--repo ID] [--check | --dry-run | --render-launch-agent]\nDefault: fetch both remotes, commit eligible changes, merge both histories, and push. Read README before activating.\n"
    );
    let help = mesh("help");
    for alias in [
        "-h",
        "--help",
        "--state-dir -h",
        "--log-dir -h",
        "--config -h",
        "--repo -h",
        "--config missing --help",
    ] {
        assert_eq!(mesh(alias), help);
    }
    for text in [
        "Mesh",
        "Keep your repositories in sync.",
        "Usage",
        "mesh <command> [options]",
        "Commands",
        "Open the read-only dashboard",
        "Examples",
        "mesh help repo",
        r#"mesh status show --runtime "$RUNTIME" --json"#,
        r#"mesh tui --runtime "$RUNTIME""#,
    ] {
        assert!(help.contains(text), "{text}: {help}");
    }
    assert!(help.is_ascii() && !help.contains('\x1b'));
    for path in ACTIONS.iter().copied().chain(["tui"]) {
        let detail = mesh(&format!("help {path}"));
        assert_eq!(detail, mesh(&format!("{path} --help")));
        assert!(detail.contains(&format!("Usage: mesh {path}")), "{detail}");
        assert!(
            detail.contains(&format!("Example: mesh {path}")),
            "{detail}"
        );
        assert!(!detail.contains("meshed"), "{detail}");
    }
}

#[test]
fn tui_accepts_only_runtime_and_machine_errors_keep_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mesh = |args, code| invoke_binary(env!("CARGO_BIN_EXE_mesh"), dir.path(), args, code);
    let help = mesh("tui --help", 0);
    assert!(help.contains("--runtime <DIR>"));
    assert!(!help.contains("--json"));
    for args in [
        "tui",
        "tui --runtime r --key k",
        "tui --runtime r --runtime r",
        "tui --runtime r --wait",
        "tui repo --runtime r",
    ] {
        let error = mesh(args, 2);
        assert!(
            error.contains("Usage: mesh tui") && !error.contains("meshed"),
            "{error}"
        );
    }
    let error = mesh("tui --runtime r --json", 2);
    let parsed = serde_json::from_str::<serde_json::Value>(&error).unwrap();
    assert_eq!(parsed["schema"], "meshed.cli.v1");
    assert_eq!(parsed["kind"], "error");
    assert!(
        parsed["error"]["next_step"]
            .as_str()
            .unwrap()
            .contains("mesh help")
    );
}

#[test]
fn new_shell_completions_include_tui_and_nested_options() {
    let dir = tempfile::tempdir().unwrap();
    for shell in ["bash", "zsh", "fish"] {
        let script = invoke_binary(
            env!("CARGO_BIN_EXE_mesh"),
            dir.path(),
            &format!("completion generate {shell}"),
            0,
        );
        assert!(script.contains("tui") && script.contains("mesh"));
        for word in [
            "doctor",
            "require-healthy",
            "service",
            "rollback",
            "init",
            "run",
        ] {
            assert!(script.contains(word), "{shell} omitted {word}");
        }
        assert!(!script.contains("meshed") && !script.contains('\x1b'));
        if shell == "fish" {
            assert!(
                script
                    .lines()
                    .any(|line| line.starts_with("complete -c mesh ")
                        && line.contains("__fish_mesh_using_subcommand repo")
                        && line.contains("preview")
                        && line.contains("-l revision "))
            );
        }
    }
}

#[test]
fn public_flag_errors_do_not_echo_input_or_enter_legacy_sync() {
    let dir = tempfile::tempdir().unwrap();
    let mesh = |args: &str| invoke_binary(env!("CARGO_BIN_EXE_mesh"), dir.path(), args, 2);
    let error = mesh("--private\x1b[31m");
    assert!(!error.contains("private") && !error.contains('\x1b'));
    let result = mesh("--json status show --runtime r");
    let parsed = serde_json::from_str::<serde_json::Value>(&result).unwrap();
    assert_eq!(parsed["error"]["code"], "invalid_input");
}
