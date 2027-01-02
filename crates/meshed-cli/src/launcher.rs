//! An optional PATH entry bound to a verified, versioned Mesh package.
use crate::skills::{self, Binding, Pin, Profile};
use serde::{Deserialize, Serialize};
use std::env;
use std::ffi::CStr;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &CStr = c"mesh";
const STATE: &CStr = c"launcher.json";
const STAGE: &CStr = c".mesh-launcher-pending";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Launcher {
    directory: PathBuf,
    parents: Vec<Pin>,
    binding: Binding,
    bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Transition {
    before: Option<Launcher>,
    after: Option<Launcher>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Handoff(Option<Transition>);

impl Handoff {
    pub(super) fn path(&self) -> Option<PathBuf> {
        self.0
            .as_ref()
            .and_then(|change| change.before.as_ref())
            .map(|launcher| launcher.directory.join("mesh"))
    }

    pub(super) fn review(
        profile: &Profile,
        storage: Option<&File>,
        old: &Binding,
        new: &Binding,
    ) -> io::Result<Self> {
        let state = read_state(storage)?;
        if state.pending.is_some() {
            return Err(invalid());
        }
        let Some(before) = state.active else {
            return Ok(Self::default());
        };
        if before.binding != *old {
            return Err(invalid());
        }
        old.check_receipt(storage.ok_or_else(invalid)?)?;
        let mut after = before.clone();
        after.binding = new.clone();
        after.bytes = new.launcher(profile)?;
        let change = Transition {
            before: Some(before),
            after: Some(after),
        };
        let dir = pinned(profile, &change)?;
        if read_launcher(&dir, NAME)?.as_ref() != change.before.as_ref().map(|item| &item.bytes)
            || read_launcher(&dir, STAGE)?.is_some()
        {
            return Err(invalid());
        }
        check_handoff_resolution(profile, &change)?;
        Ok(Self(Some(change)))
    }

    pub(super) fn validate(&self, profile: &Profile, storage: Option<&File>) -> io::Result<()> {
        let state = read_state(storage)?;
        if state.pending.is_some() {
            return Err(invalid());
        }
        let Some(change) = &self.0 else {
            return if state.active.is_none() {
                Ok(())
            } else {
                Err(invalid())
            };
        };
        let active = state.active.as_ref().ok_or_else(invalid)?;
        let dir = pinned(profile, change)?;
        let current = read_launcher(&dir, NAME)?;
        if (state.active != change.before && state.active != change.after)
            || (current.as_ref() != change.before.as_ref().map(|item| &item.bytes)
                && current.as_ref() != change.after.as_ref().map(|item| &item.bytes))
        {
            return Err(invalid());
        }
        active.binding.check_receipt(storage.ok_or_else(invalid)?)?;
        check_handoff_resolution(profile, change)
    }

    pub(super) fn apply(&self, profile: &Profile, storage: &File) -> io::Result<()> {
        self.validate(profile, Some(storage))?;
        let Some(change) = &self.0 else { return Ok(()) };
        let after = change.after.as_ref().ok_or_else(invalid)?;
        after.binding.install_receipt(storage)?;
        let dir = pinned(profile, change)?;
        publish(
            &dir,
            change.before.as_ref().map(|item| &item.bytes),
            Some(&after.bytes),
        )?;
        pinned(profile, change)?;
        check_handoff_resolution(profile, change)?;
        let mut state = read_state(Some(storage))?;
        if state.active != change.after {
            state.previous = state.active;
            state.active = change.after.clone();
            skills::save_json(storage, STATE, &state)?;
        }
        Ok(())
    }

    pub(super) fn validate_applied(&self, profile: &Profile, storage: &File) -> io::Result<()> {
        let Some(change) = &self.0 else {
            return self.validate(profile, Some(storage));
        };
        let state = read_state(Some(storage))?;
        let after = change.after.as_ref().ok_or_else(invalid)?;
        let dir = pinned(profile, change)?;
        if state.pending.is_some()
            || state.active.as_ref() != Some(after)
            || read_launcher(&dir, NAME)?.as_ref() != Some(&after.bytes)
            || read_launcher(&dir, STAGE)?.is_some()
        {
            return Err(invalid());
        }
        after.binding.check_receipt(storage)?;
        check_handoff_resolution(profile, change)
    }
}

fn check_handoff_resolution(profile: &Profile, change: &Transition) -> io::Result<()> {
    let before = change.before.as_ref().ok_or_else(invalid)?;
    if !first_path(&profile.command_paths, &before.directory) {
        return Err(invalid());
    }
    verify_resolution(
        profile,
        &profile.command_paths,
        &before.directory.join("mesh"),
    )
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    active: Option<Launcher>,
    previous: Option<Launcher>,
    pending: Option<Transition>,
}

enum Action {
    Install,
    Remove,
    Restore,
}

pub(crate) fn can_manage_stopped() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let inspect = || -> io::Result<()> {
        let profile = Profile::current()?;
        let package = crate::package::verified_cli().map_err(io::Error::other)?;
        let binding = Binding::from_package(package)?;
        crate::handoff::check_binding_route(&profile, &binding)
    };
    inspect().is_ok()
}

pub(crate) fn wizard() -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(());
    }
    let package = match crate::package::verified_cli() {
        Ok(package) => package,
        Err(message) => {
            eprintln!("{message}");
            return Ok(());
        }
    };
    match wizard_with_package(&package) {
        Ok(true) => {}
        Ok(false) => print_absolute(&package),
        Err(message) => {
            eprintln!("{message}");
            print_absolute(&package);
        }
    }
    Ok(())
}

fn print_absolute(package: &Path) {
    println!(
        "Use the verified absolute command {}.",
        skills::quote(&package.to_string_lossy())
    );
}

fn wizard_with_package(package: &Path) -> Result<bool, String> {
    let unavailable = || {
        "A verified signed Mesh package and a canonical home are required for an owned launcher."
            .to_owned()
    };
    let profile = Profile::current().map_err(|_| unavailable())?;
    let binding = Binding::from_package(package.into()).map_err(|_| unavailable())?;
    crate::handoff::check_binding_route(&profile, &binding).map_err(|_| {
        "The managed job belongs to another package or has an interrupted handoff. Review the handoff before changing the launcher.".to_owned()
    })?;
    let paths = &profile.command_paths;
    let state = read_state(profile.storage(false).map_err(|_| location())?.as_ref())
        .map_err(|_| location())?;
    if let Some(pending) = state.pending {
        println!(
            "An interrupted Mesh launcher change is recorded at {}.",
            directory(&pending)?.join("mesh").display()
        );
        if read("Resume the approved launcher change? [y/N] ")?.as_str() == "y" {
            return apply_from_wizard(&profile, paths, pending, &binding);
        }
        return Ok(false);
    }
    let action = match read("Launcher [install/remove/restore/skip] (skip): ")?.as_str() {
        "install" => Action::Install,
        "remove" => Action::Remove,
        "restore" => Action::Restore,
        _ => return Ok(false),
    };
    let change = preview(&profile, paths, &state, action, &binding).map_err(|_| location())?;
    let Some(change) = change else {
        if let Some(active) = &state.active {
            println!(
                "A fresh shell resolved {}.",
                active.directory.join("mesh").display()
            );
            return Ok(true);
        }
        println!("There is no owned launcher to remove.");
        return Ok(false);
    };
    let path = directory(&change)?.join("mesh");
    if let Some(after) = &change.after {
        println!("Publish the verified launcher at {}.", path.display());
        println!("The launcher will use {}.", after.binding.cli.display());
    } else {
        println!("Remove the owned launcher at {}.", path.display());
    }
    if read("Approve this launcher change? [y/N] ")?.as_str() == "y" {
        return apply_from_wizard(&profile, paths, change, &binding);
    }
    Ok(false)
}

fn apply_from_wizard(
    profile: &Profile,
    paths: &[PathBuf],
    change: Transition,
    binding: &Binding,
) -> Result<bool, String> {
    let published = change
        .after
        .as_ref()
        .map(|launcher| launcher.directory.join("mesh"));
    apply(profile, paths, change, binding, |binding| {
        binding.verify()?;
        crate::handoff::check_binding_route(profile, binding)
    })
    .map_err(|_| location())?;
    if let Some(path) = published {
        verify_resolution(profile, paths, &path).map_err(|_| {
            "The owned launcher was published, but a fresh shell did not resolve it.".to_owned()
        })?;
        println!("A fresh shell resolved {}.", path.display());
        Ok(true)
    } else {
        println!("The owned Mesh launcher was removed.");
        Ok(false)
    }
}

fn verify_resolution(profile: &Profile, paths: &[PathBuf], expected: &Path) -> io::Result<()> {
    let search = env::join_paths(paths).map_err(io::Error::other)?;
    let result = Command::new("/bin/sh")
        .args(["-c", "command -v mesh"])
        .env_clear()
        .env("PATH", search)
        .env("HOME", &profile.home)
        .current_dir(&profile.home)
        .output()?;
    if !result.status.success()
        || result.stdout.strip_suffix(b"\n") != Some(expected.as_os_str().as_bytes())
    {
        return Err(invalid());
    }
    Ok(())
}

fn read(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|error| error.to_string())?;
    Ok(answer.trim().to_ascii_lowercase())
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn location() -> String {
    "The launcher path is unavailable, has changed, or is shadowed on PATH.".to_owned()
}

fn directory(change: &Transition) -> Result<&Path, String> {
    change
        .before
        .as_ref()
        .or(change.after.as_ref())
        .map(|item| item.directory.as_path())
        .ok_or_else(location)
}

fn read_state(storage: Option<&File>) -> io::Result<State> {
    match storage
        .map(|dir| skills::entry_bytes(dir, STATE, true))
        .transpose()?
        .flatten()
    {
        Some(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        None => Ok(State::default()),
    }
}

pub(super) fn owned_cli(storage: Option<&File>) -> io::Result<Option<PathBuf>> {
    owned_binding(storage)?
        .map(Binding::verified_cli)
        .transpose()
}

pub(super) fn owned_binding(storage: Option<&File>) -> io::Result<Option<Binding>> {
    let state = read_state(storage)?;
    if state.pending.is_some() {
        return Err(invalid());
    }
    let Some(active) = state.active else {
        return Ok(None);
    };
    active.binding.check_receipt(storage.ok_or_else(invalid)?)?;
    Ok(Some(active.binding))
}

fn first_path(paths: &[PathBuf], chosen: &Path) -> bool {
    for entry in paths {
        if entry == chosen {
            return true;
        }
        // A relative or empty entry resolves against the shell's working
        // directory. It cannot safely precede the verified launcher.
        if !entry.is_absolute()
            || !entry
                .join("mesh")
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return false;
        }
    }
    false
}

fn preview(
    profile: &Profile,
    paths: &[PathBuf],
    state: &State,
    action: Action,
    binding: &Binding,
) -> io::Result<Option<Transition>> {
    let owned = &state.active;
    let after = match action {
        Action::Install => {
            let folder = owned
                .as_ref()
                .map(|old| old.directory.as_path())
                .or_else(|| {
                    paths
                        .iter()
                        .find(|path| {
                            path.as_path() != profile.home
                                && profile
                                    .walk(path, false)
                                    .is_ok_and(|(_, opened)| opened.is_some())
                        })
                        .map(PathBuf::as_path)
                })
                .ok_or_else(invalid)?;
            let (parents, dir) = profile.walk(folder, false)?;
            if dir.is_none() || !first_path(paths, folder) {
                return Err(invalid());
            }
            Some(Launcher {
                directory: folder.into(),
                parents,
                binding: binding.clone(),
                bytes: binding.launcher(profile)?,
            })
        }
        Action::Remove => None,
        Action::Restore => Some(state.previous.clone().ok_or_else(invalid)?),
    };
    let change = Transition {
        before: owned.clone(),
        after,
    };
    if change.before.is_none() && change.after.is_none() {
        return Ok(None);
    }
    let dir = pinned(profile, &change)?;
    if read_launcher(&dir, NAME)?.as_ref() != change.before.as_ref().map(|old| &old.bytes) {
        return Err(invalid());
    }
    if let Some(item) = &change.after
        && !first_path(paths, &item.directory)
    {
        return Err(invalid());
    }
    if change.before == change.after {
        let active = change.before.as_ref().ok_or_else(invalid)?;
        verify_resolution(profile, paths, &active.directory.join("mesh"))?;
        return Ok(None);
    }
    Ok(Some(change))
}

fn pinned(profile: &Profile, change: &Transition) -> io::Result<File> {
    let declared = change
        .before
        .as_ref()
        .or(change.after.as_ref())
        .ok_or_else(invalid)?;
    let (observed, dir) = profile.walk(&declared.directory, false)?;
    if observed != declared.parents
        || change
            .after
            .as_ref()
            .is_some_and(|after| after.parents != observed || after.directory != declared.directory)
    {
        return Err(invalid());
    }
    dir.ok_or_else(invalid)
}

fn apply(
    profile: &Profile,
    paths: &[PathBuf],
    change: Transition,
    binding: &Binding,
    verify: impl Fn(&Binding) -> io::Result<()>,
) -> io::Result<()> {
    let store = profile.storage(true)?.ok_or_else(invalid)?;
    let _exclusion = skills::lock(&store)?;
    verify(binding)?;
    let dir = pinned(profile, &change)?;
    if let Some(after) = &change.after {
        if !first_path(paths, &after.directory) || !binding.same_team(&after.binding) {
            return Err(invalid());
        }
        verify(&after.binding)?;
    }
    let mut state = read_state(Some(&store))?;
    let before = change.before.as_ref().map(|old| &old.bytes);
    let after = change.after.as_ref().map(|new| &new.bytes);
    match state.pending.as_ref() {
        Some(pending) if *pending == change => {}
        Some(_) => return Err(invalid()),
        None => {
            if state.active != change.before
                || read_launcher(&dir, NAME)?.as_ref() != before
                || read_launcher(&dir, STAGE)?.is_some()
            {
                return Err(invalid());
            }
            state.pending = Some(change.clone());
            skills::save_json(&store, STATE, &state)?;
        }
    }
    if let Some(after) = &change.after {
        after.binding.install_receipt(&store)?;
    }
    let pinned_dir = pinned(profile, &change)?;
    if let Some(after) = &change.after
        && !first_path(paths, &after.directory)
    {
        return Err(invalid());
    }
    publish(&pinned_dir, before, after)?;
    pinned(profile, &change)?;
    state.previous = state.active;
    state.active = change.after;
    state.pending = None;
    skills::save_json(&store, STATE, &state)
}

fn read_launcher(dir: &File, name: &CStr) -> io::Result<Option<Vec<u8>>> {
    let file = match skills::open_at(dir, name, libc::O_RDONLY, 0) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o700 {
        return Err(invalid());
    }
    meshed_core::config::read_bounded(file, 64 * 1024).map(Some)
}

fn publish(dir: &File, before: Option<&Vec<u8>>, after: Option<&Vec<u8>>) -> io::Result<()> {
    let current = read_launcher(dir, NAME)?;
    let staged = read_launcher(dir, STAGE)?;
    if current.as_ref() == after {
        if staged.is_some() {
            if staged.as_ref() != before {
                return Err(invalid());
            }
            skills::unlink_at(dir, STAGE)?;
        }
        return Ok(());
    }
    if current.as_ref() != before || (staged.is_some() && staged.as_ref() != after) {
        return Err(invalid());
    }
    if let Some(bytes) = after
        && staged.is_none()
    {
        let temp = std::ffi::CString::new(format!(".mesh-launcher-{}", skills::random_tag()?))?;
        let mut file = skills::open_at(
            dir,
            &temp,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o700,
        )?;
        file.write_all(bytes)?;
        file.sync_all()?;
        skills::move_at(dir, &temp, STAGE, false)?;
    }
    match (before, after) {
        (None, Some(_)) => skills::move_at(dir, STAGE, NAME, false),
        (Some(_), after) => {
            if after.is_some() {
                skills::move_at(dir, STAGE, NAME, true)?;
            } else {
                skills::move_at(dir, NAME, STAGE, false)?;
            }
            match read_launcher(dir, STAGE) {
                Ok(displaced) if displaced.as_ref() == before => skills::unlink_at(dir, STAGE),
                _ => {
                    let _ = skills::move_at(dir, STAGE, NAME, after.is_some());
                    Err(invalid())
                }
            }
        }
        (None, None) => Ok(()),
    }
}

#[cfg(test)]
pub(super) fn fixture_owned(profile: &Profile, binding: &Binding) -> PathBuf {
    let store = profile.storage(true).unwrap().unwrap();
    binding.install_receipt(&store).unwrap();
    let directory = profile.home.join("bin");
    std::fs::create_dir(&directory).unwrap();
    let parents = profile.walk(&directory, false).unwrap().0;
    let bytes = binding.launcher(profile).unwrap();
    let file = directory.join("mesh");
    std::fs::write(&file, &bytes).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
    skills::save_json(
        &store,
        STATE,
        &State {
            active: Some(Launcher {
                directory,
                parents,
                bytes,
                binding: binding.clone(),
            }),
            ..State::default()
        },
    )
    .unwrap();
    file
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn binding(profile: &Profile, version: &str) -> Binding {
        Binding {
            cli: profile
                .home
                .join(version)
                .join("Mesh.app/Contents/MacOS/mesh"),
            sha256: "e".repeat(64),
            version: version.into(),
            team: "A1B2C3D4E5".into(),
            // SAFETY: geteuid has no preconditions.
            uid: unsafe { libc::geteuid() },
        }
    }

    fn perform(profile: &Profile, paths: &[PathBuf], action: Action, binding: &Binding) {
        let storage = profile.storage(false).unwrap();
        let state = read_state(storage.as_ref()).unwrap();
        let decision = preview(profile, paths, &state, action, binding)
            .unwrap()
            .unwrap();
        apply(profile, paths, decision, binding, |_| Ok(())).unwrap();
    }

    #[test]
    fn launcher_preview_is_passive_and_requires_an_existing_user_path_without_shadow() {
        let home = tempfile::tempdir().unwrap();
        let profile = Profile::new(home.path().canonicalize().unwrap()).unwrap();
        let package = binding(&profile, "one");
        let empty = profile.home.join("empty");
        assert!(
            preview(
                &profile,
                std::slice::from_ref(&empty),
                &State::default(),
                Action::Install,
                &package
            )
            .is_err()
        );
        let shadow = profile.home.join("shadow");
        fs::create_dir(&shadow).unwrap();
        fs::write(shadow.join("mesh"), "foreign").unwrap();
        assert!(
            preview(
                &profile,
                &[shadow, empty],
                &State::default(),
                Action::Install,
                &package
            )
            .is_err()
        );
        assert!(!profile.home.join(".mesh-skill-install").exists());
    }

    #[test]
    fn fresh_shell_resolves_the_owned_launcher_and_refuses_a_moved_package() {
        let home = tempfile::tempdir().unwrap();
        let profile = Profile::new(home.path().canonicalize().unwrap()).unwrap();
        let bin = profile.home.join("bin");
        fs::create_dir(&bin).unwrap();
        let binding = binding(&profile, "missing");
        perform(
            &profile,
            std::slice::from_ref(&bin),
            Action::Install,
            &binding,
        );
        verify_resolution(&profile, std::slice::from_ref(&bin), &bin.join("mesh")).unwrap();
        let other = profile.home.join("different-bin");
        fs::create_dir(&other).unwrap();
        let path = other.join("mesh");
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(verify_resolution(&profile, &[other, bin.clone()], &bin.join("mesh")).is_err());
        let result = std::process::Command::new(bin.join("mesh"))
            .env_clear()
            .arg("--version")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(3));
        assert!(String::from_utf8_lossy(&result.stderr).contains("binding could not be verified"));
    }

    #[test]
    fn managed_handoff_detects_shadowing_before_and_after_a_launcher_switch() {
        let temp = tempfile::tempdir().unwrap();
        let mut profile = Profile::new(temp.path().canonicalize().unwrap()).unwrap();
        let earlier = profile.home.join("earlier");
        fs::create_dir(&earlier).unwrap();
        profile.command_paths = vec![earlier.clone(), profile.home.join("bin")];
        let old = binding(&profile, "0.3.2");
        let new = binding(&profile, "0.3.3");
        let launcher = fixture_owned(&profile, &old);
        let original = fs::read(&launcher).unwrap();
        let storage = profile.storage(false).unwrap().unwrap();
        let review = Handoff::review(&profile, Some(&storage), &old, &new).unwrap();
        let foreign = earlier.join("mesh");
        let marker = earlier.join("called");
        let shadow = || {
            fs::write(
                &foreign,
                format!(
                    "#!/bin/sh\n/usr/bin/touch {}\n",
                    skills::quote(marker.to_str().unwrap())
                ),
            )
            .unwrap();
            fs::set_permissions(&foreign, fs::Permissions::from_mode(0o700)).unwrap();
        };
        shadow();
        assert!(Handoff::review(&profile, Some(&storage), &old, &new).is_err());
        assert!(review.validate(&profile, Some(&storage)).is_err());
        assert!(review.apply(&profile, &storage).is_err());
        assert_eq!(fs::read(&launcher).unwrap(), original);
        assert!(new.check_receipt(&storage).is_err());

        fs::remove_file(&foreign).unwrap();
        // Simulate an interruption after the launcher was exchanged but
        // before the handoff recorded the active binding.
        let change = review.0.as_ref().unwrap();
        let dir = pinned(&profile, change).unwrap();
        let new_bytes = &change.after.as_ref().unwrap().bytes;
        publish(&dir, Some(&original), Some(new_bytes)).unwrap();
        shadow();
        assert!(review.apply(&profile, &storage).is_err());
        assert_eq!(owned_binding(Some(&storage)).unwrap(), Some(old.clone()));
        assert_eq!(fs::read(&launcher).unwrap(), *new_bytes);

        fs::remove_file(&foreign).unwrap();
        review.apply(&profile, &storage).unwrap();
        review.validate_applied(&profile, &storage).unwrap();
        let rollback = Handoff::review(&profile, Some(&storage), &new, &old).unwrap();
        shadow();
        assert!(review.validate_applied(&profile, &storage).is_err());
        assert!(rollback.apply(&profile, &storage).is_err());
        fs::remove_file(&foreign).unwrap();
        rollback.apply(&profile, &storage).unwrap();
        rollback.validate_applied(&profile, &storage).unwrap();
        assert_eq!(fs::read(&launcher).unwrap(), original);
        assert!(!marker.exists());
    }

    #[test]
    fn launcher_removal_and_restore_preserve_edited_copies() {
        let home = tempfile::tempdir().unwrap();
        let profile = Profile::new(home.path().canonicalize().unwrap()).unwrap();
        let bin = profile.home.join("bin");
        fs::create_dir(&bin).unwrap();
        let paths = [bin.clone()];
        let one = binding(&profile, "one");
        let two = binding(&profile, "two");
        perform(&profile, &paths, Action::Install, &one);
        let command = bin.join("mesh");
        let original = fs::read(&command).unwrap();
        assert_eq!(
            fs::metadata(&command).unwrap().permissions().mode() & 0o777,
            0o700
        );
        perform(&profile, &paths, Action::Install, &two);
        assert_ne!(fs::read(&command).unwrap(), original);
        perform(&profile, &paths, Action::Restore, &two);
        assert_eq!(fs::read(&command).unwrap(), original);
        fs::write(&command, "user edits").unwrap();
        let store = profile.storage(false).unwrap();
        let state = read_state(store.as_ref()).unwrap();
        assert!(preview(&profile, &paths, &state, Action::Remove, &two).is_err());
        assert_eq!(fs::read_to_string(&command).unwrap(), "user edits");
        fs::write(&command, original).unwrap();
        perform(&profile, &paths, Action::Remove, &two);
        assert!(!command.exists());
    }
}

#[cfg(test)]
mod noop_drift {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn matching_launcher_receipt_rechecks_file_and_shell_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = Profile::new(tmp.path().canonicalize().unwrap()).unwrap();
        let bin = profile.home.join("bin");
        fs::create_dir(&bin).unwrap();
        let kit = Binding {
            cli: profile.home.join("Mesh.app/Contents/MacOS/mesh"),
            sha256: "a".repeat(64),
            version: "0.3.2".into(),
            team: "A1B2C3D4E5".into(),
            // SAFETY: geteuid has no preconditions.
            uid: unsafe { libc::geteuid() },
        };
        let paths = std::slice::from_ref(&bin);
        let change = preview(&profile, paths, &State::default(), Action::Install, &kit)
            .unwrap()
            .unwrap();
        apply(&profile, paths, change, &kit, |_| Ok(())).unwrap();
        let state = read_state(profile.storage(false).unwrap().as_ref()).unwrap();
        assert!(
            preview(&profile, paths, &state, Action::Install, &kit)
                .unwrap()
                .is_none()
        );
        let target = bin.join("mesh");
        fs::write(&target, "edited").unwrap();
        assert!(preview(&profile, paths, &state, Action::Install, &kit).is_err());
        fs::remove_file(&target).unwrap();
        assert!(preview(&profile, paths, &state, Action::Install, &kit).is_err());
        fs::write(&target, kit.launcher(&profile).unwrap()).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(preview(&profile, paths, &state, Action::Install, &kit).is_err());
    }
}
