use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

struct Fixture {
    _temp: tempfile::TempDir,
    profile: Profile,
}
impl Fixture {
    fn new(commands: &[&str]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let bin = home.join("fake-bin");
        fs::create_dir(&bin).unwrap();
        for command in commands {
            let path = bin.join(command);
            fs::write(&path, "#!/bin/sh\nexit 99\n").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut profile = Profile::new(home).unwrap();
        profile.command_paths.push(bin);
        Self {
            _temp: temp,
            profile,
        }
    }

    fn binding(&self, version: &str) -> Binding {
        Binding {
            cli: self
                .profile
                .home
                .join(version)
                .join("Mesh.app/Contents/MacOS/mesh"),
            sha256: digest(version),
            version: version.into(),
            team: "A1B2C3D4E5".into(),
            uid: uid(),
        }
    }

    fn approval(
        &self,
        action: Action,
        group: Option<Group>,
        binding: &Binding,
    ) -> (String, String) {
        let record = preview(&self.profile, action, group, Some(binding.clone())).unwrap();
        (
            record.data["preview_id"].as_str().unwrap().into(),
            record.data["revision"].as_str().unwrap().into(),
        )
    }

    fn apply(&self, action: Action, group: Option<Group>, binding: Binding, key: &str) {
        let (id, revision) = self.approval(action, group, &binding);
        apply(
            &self.profile,
            action,
            group,
            binding,
            (&id, &revision, key),
            |_| Ok(()),
        )
        .unwrap();
    }
}

#[test]
fn six_detected_readers_share_three_unwritten_targets_until_approval() {
    let mut fx = Fixture::new(&["claude", "codex", "opencode", "droid", "omp", "hermes"]);
    fx.profile.claude_home = fx.profile.home.join("custom Claude");
    let binding = fx.binding("one");
    let record = preview(&fx.profile, Action::Install, None, Some(binding.clone())).unwrap();
    let outcomes = record.data["targets"].as_array().unwrap();
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[1]["target"]["readers"], json!(SHARED));
    for name in [".agents", "custom Claude", ".hermes", ".mesh-skill-install"] {
        assert!(!fx.profile.home.join(name).exists(), "{name}");
    }
    fx.apply(Action::Install, None, binding, "install-all");
    for relative in ["custom Claude/skills", ".agents/skills", ".hermes/skills"] {
        assert!(
            fx.profile
                .home
                .join(relative)
                .join("mesh/SKILL.md")
                .is_file(),
            "{relative}"
        );
    }
    let store = fx.profile.storage(false).unwrap().unwrap();
    let state = read_state(Some(&store)).unwrap();
    assert_eq!(state.owned.len(), 3);
    assert_eq!(
        state.owned[&fx.profile.home.join(".agents/skills/mesh/SKILL.md")].readers,
        ["codex", "droid", "omp", "opencode"]
    );
}

#[test]
fn hermes_uses_an_existing_shared_hub_without_config_changes() {
    let fx = Fixture::new(&["hermes"]);
    fs::create_dir(&fx.profile.hermes_home).unwrap();
    let config = fx.profile.hermes_home.join("config.yaml");
    let original = "skills:\n  external_dirs: ['~/.agents/skills']\n";
    fs::write(&config, original).unwrap();
    let binding = fx.binding("one");
    fx.apply(Action::Install, None, binding.clone(), "install");
    assert!(
        fx.profile
            .home
            .join(".agents/skills/mesh/SKILL.md")
            .is_file()
    );
    assert!(!fx.profile.hermes_home.join("skills").exists());
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
    fs::write(&config, "skills: {external_dirs: [").unwrap();
    let record = preview(&fx.profile, Action::Install, None, Some(binding)).unwrap();
    assert_eq!(record.data["blocking_code"], "skill_target_blocked");
}

#[test]
fn changed_parent_and_symlink_are_refused_before_any_skill_write() {
    let fx = Fixture::new(&["codex"]);
    let root = fx.profile.home.join(".agents");
    fs::create_dir(&root).unwrap();
    let binding = fx.binding("one");
    let (id, revision) = fx.approval(Action::Install, None, &binding);
    fs::rename(&root, fx.profile.home.join("old")).unwrap();
    fs::create_dir(&root).unwrap();
    match apply(
        &fx.profile,
        Action::Install,
        None,
        binding.clone(),
        (&id, &revision, "changed"),
        |_| Ok(()),
    ) {
        Err(err) => assert_eq!(err.kind(), io::ErrorKind::TimedOut),
        Ok(_) => panic!("changed parent accepted"),
    }
    fs::remove_dir(&root).unwrap();
    symlink(fx.profile.home.join("old"), &root).unwrap();
    let record = preview(&fx.profile, Action::Install, None, Some(binding)).unwrap();
    assert_eq!(record.data["blocking_code"], "skill_target_blocked");
    assert!(!fx.profile.home.join("old/skills").exists());
    assert!(!fx.profile.home.join(".mesh-skill-install").exists());
}

#[test]
fn update_rollback_and_group_removal_preserve_edited_copies() {
    let fx = Fixture::new(&["codex", "claude"]);
    let one = fx.binding("one");
    let two = fx.binding("two");
    let shared = fx.profile.home.join(".agents/skills/mesh/SKILL.md");
    let claude = fx.profile.home.join(".claude/skills/mesh/SKILL.md");
    fx.apply(Action::Install, None, one.clone(), "one");
    let original = fs::read(&shared).unwrap();
    fx.apply(Action::Install, Some(Group::Shared), two.clone(), "two");
    assert_ne!(fs::read(&shared).unwrap(), original);
    fx.apply(
        Action::Rollback,
        Some(Group::Shared),
        two.clone(),
        "rollback",
    );
    assert_eq!(fs::read(&shared).unwrap(), original);
    fs::write(&claude, "user edits").unwrap();
    let record = preview(&fx.profile, Action::Uninstall, None, Some(two.clone())).unwrap();
    assert_eq!(record.data["blocking_code"], "skill_target_blocked");
    fx.apply(Action::Uninstall, Some(Group::Shared), two, "uninstall");
    assert!(!shared.exists());
    assert_eq!(fs::read_to_string(claude).unwrap(), "user edits");
}

#[test]
fn retry_recovers_published_file_and_refuses_mismatched_key() {
    let fx = Fixture::new(&["opencode"]);
    let binding = fx.binding("one");
    let (id, revision) = fx.approval(Action::Install, None, &binding);
    let mut state = State::default();
    let plan = plan(
        &fx.profile,
        &state,
        Action::Install,
        None,
        Some(&binding),
        false,
    )
    .unwrap();
    let key = digest("retry");
    let request = digest(
        serde_json::to_vec(&(Action::Install, None::<Group>, &id, &revision, &binding)).unwrap(),
    );
    state.pending = Some(Pending {
        request,
        key: key.clone(),
        changes: plan.changes.clone(),
        saved: None,
    });
    let store = fx.profile.storage(true).unwrap().unwrap();
    save_state(&store, &state).unwrap();
    publish(
        &fx.profile,
        &plan.changes[0],
        &CString::new(format!(".mesh-stage-{key}")).unwrap(),
    )
    .unwrap();
    let first = apply(
        &fx.profile,
        Action::Install,
        None,
        binding.clone(),
        (&id, &revision, "retry"),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(first.data["replayed"], false);
    let replay = apply(
        &fx.profile,
        Action::Install,
        None,
        binding.clone(),
        (&id, &revision, "retry"),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(replay.data["replayed"], true);
    let result = apply(
        &fx.profile,
        Action::Uninstall,
        None,
        binding,
        (&id, &revision, "retry"),
        |_| Ok(()),
    );
    assert!(matches!(result, Err(err) if err.kind() == io::ErrorKind::AlreadyExists));
}

#[test]
fn installed_instructions_gate_unverified_binding_without_looking_up_shadow_command() {
    let fx = Fixture::new(&["mesh", "omp"]);
    let binding = fx.binding("missing");
    fx.apply(Action::Install, None, binding, "install");
    let skill = fs::read_to_string(fx.profile.home.join(".agents/skills/mesh/SKILL.md")).unwrap();
    let command = skill
        .split_once("```sh\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    let result = Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .env_clear()
        .env("PATH", &fx.profile.command_paths[0])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&result.stderr).contains("binding could not be verified"));
}

#[test]
fn packaged_skill_manifest_and_template_must_match_the_cli_build() {
    let fx = Fixture::new(&[]);
    let cli = fx.binding("one").cli;
    let resources = cli
        .ancestors()
        .nth(2)
        .unwrap()
        .join("Resources/skills/mesh");
    fs::create_dir_all(&resources).unwrap();
    fs::write(resources.join("SKILL.md"), TEMPLATE).unwrap();
    let manifest =
        json!({"schema": 1, "version": env!("CARGO_PKG_VERSION"), "sha256": digest(TEMPLATE)});
    fs::write(resources.join("manifest.json"), manifest.to_string()).unwrap();
    verify_skill_resources(&cli).unwrap();
    fs::write(resources.join("SKILL.md"), "changed skill").unwrap();
    assert!(verify_skill_resources(&cli).is_err());
}

#[test]
fn separate_harnesses_that_resolve_to_one_path_share_ownership() {
    let mut fx = Fixture::new(&["claude", "codex"]);
    fx.profile.claude_home = fx.profile.home.join(".agents");
    let binding = fx.binding("one");
    fx.apply(Action::Install, Some(Group::Claude), binding, "install");
    let store = fx.profile.storage(false).unwrap().unwrap();
    let state = read_state(Some(&store)).unwrap();
    assert_eq!(state.owned.len(), 1);
    let skill = &state.owned[&fx.profile.home.join(".agents/skills/mesh/SKILL.md")];
    assert!(skill.readers.iter().any(|reader| reader == "claude"));
    assert!(skill.readers.iter().any(|reader| reader == "codex"));
}

#[test]
fn preserves_existing_foreign_entry_without_a_mesh_skill_file() {
    let fx = Fixture::new(&["opencode"]);
    let foreign = fx.profile.home.join(".agents/skills/mesh");
    fs::create_dir_all(&foreign).unwrap();
    fs::write(foreign.join("notes"), "keep this").unwrap();
    let record = preview(&fx.profile, Action::Install, None, Some(fx.binding("one"))).unwrap();
    assert_eq!(record.data["blocking_code"], "skill_target_blocked");
    assert_eq!(
        fs::read_to_string(foreign.join("notes")).unwrap(),
        "keep this"
    );
    assert!(!foreign.join("SKILL.md").exists());
}

#[test]
fn interactive_restart_recovers_approved_request_from_private_receipt() {
    let fx = Fixture::new(&["codex"]);
    let binding = fx.binding("one");
    {
        let (id, revision) = fx.approval(Action::Install, None, &binding);
        let key = random_tag().unwrap();
        let calls = std::cell::Cell::new(0);
        let interrupted = apply_approved(
            &fx.profile,
            Action::Install,
            None,
            binding.clone(),
            ((&id, &revision, &key), true),
            |_| {
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(())
                }
            },
        );
        assert!(matches!(interrupted, Err(err) if err.kind() == io::ErrorKind::Interrupted));
    }
    let wrong = recover_interactive(&fx.profile, fx.binding("another"), |_| Ok(()));
    assert!(matches!(wrong, Err(err) if err.kind() == io::ErrorKind::AlreadyExists));
    let result = recover_interactive(&fx.profile, binding, |_| Ok(())).unwrap();
    assert_eq!(result.data["stage"], "skills_complete");
    assert!(
        fx.profile
            .home
            .join(".agents/skills/mesh/SKILL.md")
            .is_file()
    );
}

#[test]
fn single_reader_uninstall_requires_the_shared_group_and_preserves_its_copy() {
    let fx = Fixture::new(&["hermes", "codex"]);
    fs::create_dir(&fx.profile.hermes_home).unwrap();
    fs::write(
        fx.profile.hermes_home.join("config.yaml"),
        "skills:\n  external_dirs: ['~/.agents/skills']\n",
    )
    .unwrap();
    let binding = fx.binding("one");
    fx.apply(Action::Install, None, binding.clone(), "install");
    let skill = fx.profile.home.join(".agents/skills/mesh/SKILL.md");
    let original = fs::read(&skill).unwrap();
    let preview = preview(
        &fx.profile,
        Action::Uninstall,
        Some(Group::Hermes),
        Some(binding.clone()),
    )
    .unwrap();
    assert_eq!(preview.data["targets"][0]["state"], "shared_group_required");
    assert_eq!(
        preview.data["targets"][0]["owned_readers"],
        json!(["codex", "hermes"])
    );
    assert!(preview.data["preview_id"].is_null());
    assert_eq!(fs::read(&skill).unwrap(), original);
    fx.apply(
        Action::Uninstall,
        Some(Group::Shared),
        binding,
        "remove-shared",
    );
    assert!(!skill.exists());
}
