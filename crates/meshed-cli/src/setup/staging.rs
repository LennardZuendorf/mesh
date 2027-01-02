//! Copy the invoking release into a new version directory. No active route
//! points here until the separate handoff has been reviewed and approved.
use super::*;
use crate::handoff;
use std::fs;

fn stage(
    root: &Path,
    version: &str,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let dst = root.join(version);
    if !matches!(dst.symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let tmp = tempfile::Builder::new()
        .prefix(".mesh-stage-")
        .tempdir_in(root)?;
    prepare(&tmp.path().join("Mesh.app"))?;
    install::move_exclusive(tmp.path(), &dst)?;
    let _ = tmp.keep();
    fs::File::open(root)?.sync_all()?;
    Ok(dst.join("Mesh.app"))
}

fn refused() -> Failure {
    Failure::new(
        3,
        "package_staging_blocked",
        "Mesh could not verify a new versioned installation.",
        "Keep all current routes in place. Check the signed candidate, existing owner and destination. If the version already exists, inspect its absolute preview before continuing.",
    )
}

fn reviewed_routes(installed: &Value) -> bool {
    match installed["ownership"].as_str() {
        Some("absent") => true,
        Some("local" | "managed") => installed["bindings"]["state"] == "verified",
        _ => false,
    }
}

fn fresh(issued: u64, current: u64) -> bool {
    current
        .checked_sub(issued)
        .is_some_and(|elapsed| elapsed < 900)
}

fn approved_stage(
    root: &Path,
    version: &str,
    plan: &Value,
    started: u64,
    mut clock: impl FnMut() -> io::Result<u64>,
    copy: impl FnOnce(&Path, u64) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let issued = if plan["stage"] == "initialize" {
        plan["expires_at_unix"]
            .as_u64()
            .and_then(|end| end.checked_sub(900))
            .ok_or(io::ErrorKind::InvalidData)?
    } else {
        started
    };
    if !fresh(issued, clock()?) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    stage(root, version, |path| {
        copy(path, issued)?;
        if !fresh(issued, clock()?) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(())
    })
}

pub(super) async fn wizard(home: &Path) -> Result<Record, Failure> {
    let exe = crate::package::verified_cli().map_err(|_| refused())?;
    if !package_available(&exe) {
        return Err(refused());
    }
    let app = exe.ancestors().nth(3).ok_or_else(refused)?;
    let candidate =
        handoff::package(&exe.with_file_name("meshed-daemon")).map_err(|_| refused())?;
    let root = Path::new("/Applications");
    let dst = root.join(&candidate.version).join("Mesh.app");
    let started = now()?;
    let plan = inspect(home).await?;
    require_reviewable(&plan)?;
    let installed = &plan.data["inventory"]["installed"];
    if !reviewed_routes(installed) {
        return Err(refused());
    }
    match installed["ownership"].as_str() {
        Some("local")
            if matches!(plan.data["stage"].as_str(), Some("setup" | "initialize"))
                && plan.data["socket_present"] == false =>
        {
            let path = Path::new(installed["daemon"].as_str().ok_or_else(refused)?);
            let old = handoff::package(path).map_err(|_| refused())?;
            if !old.compatible_upgrade(&candidate) {
                return Err(refused());
            }
        }
        Some("managed") => {
            let path = Path::new(installed["daemon"].as_str().ok_or_else(refused)?);
            let old = handoff::package(path).map_err(|_| refused())?;
            if !old.compatible_upgrade(&candidate)
                || !path.starts_with(root)
                || (plan.data["socket_present"] == true) != installed["pid"].is_u64()
                || installed["pid"].as_u64() != plan.data["inventory"]["owner_pid"].as_u64()
            {
                return Err(refused());
            }
        }
        Some("absent")
            if plan.data["stage"] == "initialize" && !present(&root.join("Mesh.app")) => {}
        _ => return Err(refused()),
    }
    if plan.data["other_owner"] != false
        || present(dst.parent().ok_or_else(refused)?)
        || handoff::pending_at(&home.join(".local/share/mesh")).map_err(|_| refused())?
    {
        return Err(refused());
    }
    eprintln!(
        "{}\nSource {}\nNew package {}",
        plan.human,
        app.display(),
        dst.display()
    );
    if !confirm(
        "Stage this signed package and run only its passive preview? Approval expires after 15 minutes.",
    )? {
        return Ok(plan);
    }
    let profile = crate::skills::Profile::current().map_err(|_| refused())?;
    let storage = profile.storage(false).map_err(|_| refused())?;
    let exclusion = storage
        .as_ref()
        .map(crate::skills::lock)
        .transpose()
        .map_err(|_| refused())?;
    let place = approved_stage(
        root,
        &candidate.version,
        &plan.data,
        started,
        || now().map_err(|_| io::ErrorKind::InvalidData.into()),
        |copy, issued| {
            if !Command::new("/usr/bin/ditto")
                .env_clear()
                .arg(app)
                .arg(copy)
                .status()?
                .success()
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let copied = handoff::package(&copy.join("Contents/MacOS/meshed-daemon"))?;
            if !candidate.same_build(&copied)
                || !Command::new("/usr/sbin/spctl")
                    .env_clear()
                    .args(["--assess", "--type", "execute"])
                    .arg(copy)
                    .status()?
                    .success()
                || preview_at(home, issued)
                    .map_err(|_| io::ErrorKind::InvalidData)?
                    .data["preview_id"]
                    != plan.data["preview_id"]
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        },
    )
    .map_err(|_| refused())?;
    drop(exclusion);
    let cli = place.join("Contents/MacOS/mesh");
    let staged = handoff::package(&cli.with_file_name("meshed-daemon")).map_err(|_| refused())?;
    if !candidate.same_build(&staged)
        || !Command::new(&cli)
            .args(["install", "--preview", "--json"])
            .status()
            .is_ok_and(|s| s.success())
    {
        return Err(refused());
    }
    Ok(Record {
        kind: "package_staged",
        exit: 0,
        data: json!({"cli":cli,"started":false}),
        human: format!("Staged {}. Active routes are unchanged.", place.display()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_staging_approval_expires_before_publication() {
        let root = tempfile::tempdir().unwrap();
        for (plan, start) in [
            (json!({"stage":"initialize","expires_at_unix":1000}), 99),
            (json!({"stage":"setup"}), 100),
            (json!({"stage":"review_owner"}), 100),
        ] {
            for (begin, end) in [(99, 999), (1000, 1001), (999, 1000), (999, 1001)] {
                let mut times = [begin, end].into_iter();
                let mut copied = false;
                let result = approved_stage(
                    root.path(),
                    "1.2.3",
                    &plan,
                    start,
                    || Ok(times.next().unwrap()),
                    |p, issued| {
                        assert_eq!(issued, 100);
                        copied = true;
                        fs::create_dir(p)
                    },
                );
                assert_eq!(copied, begin == 999);
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
                assert!(!root.path().join("1.2.3").exists());
            }
            let valid = tempfile::tempdir().unwrap();
            assert!(
                approved_stage(
                    valid.path(),
                    "1.2.3",
                    &plan,
                    start,
                    || Ok(999),
                    |p, _| fs::create_dir(p)
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn skills_only_installation_owns_a_route_before_runtime_initialization() {
        use crate::skills::{Binding, Profile};
        let tmp = tempfile::tempdir().unwrap();
        let profile = Profile::new(tmp.path().canonicalize().unwrap()).unwrap();
        let kit = Binding {
            cli: profile.home.join("0.3.2/Mesh.app/Contents/MacOS/mesh"),
            sha256: "a".repeat(64),
            version: "0.3.2".into(),
            team: "A1B2C3D4E5".into(),
            uid: unsafe { libc::geteuid() },
        };
        crate::skills::fixture_owned(&profile, &kit);
        assert!(!profile.home.join(".local/share/mesh").exists());
        let storage = profile.storage(false).unwrap().unwrap();
        let receipt = crate::skills::owned_binding(Some(&storage))
            .unwrap()
            .unwrap();
        assert_eq!(
            local_package(None, Some(&receipt.cli), &profile.home.join("absent")).unwrap(),
            Some(kit.cli.with_file_name("meshed-daemon"))
        );
        for kind in ["local", "managed"] {
            assert!(reviewed_routes(
                &json!({"ownership":kind,"bindings":{"state":"verified"}})
            ));
            assert!(!reviewed_routes(
                &json!({"ownership":kind,"bindings":{"state":"pending_or_unverified"}})
            ));
        }
        // An unsigned fixture must not become eligible for staging.
        assert!(crate::skills::owned_cli(Some(&storage)).is_err());
    }
    #[test]
    fn declining_login_preserves_local_package_and_routes_while_staging() {
        let home = tempfile::tempdir().unwrap();
        let old = home.path().join("Mesh.app");
        let cli = old.join("Contents/MacOS/mesh");
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::write(&cli, "prior").unwrap();
        let pinned = cli.with_file_name("meshed-daemon");
        for (launcher, skill) in [
            (None, None),
            (Some(cli.as_path()), None),
            (None, Some(cli.as_path())),
            (Some(cli.as_path()), Some(cli.as_path())),
        ] {
            assert_eq!(
                local_package(launcher, skill, &old).unwrap().as_ref(),
                Some(&pinned)
            );
        }
        let staged = stage(home.path(), "1.2.3", |p| fs::create_dir(p)).unwrap();
        let other = staged.join("Contents/MacOS/mesh");
        assert!(local_package(Some(&cli), Some(&other), &old).is_err());
        assert_eq!(fs::read(&cli).unwrap(), b"prior");
        assert!(!home.path().join("Library/LaunchAgents").exists());
    }
    #[test]
    fn interrupted_and_competing_placements_never_replace_a_release() {
        let root = tempfile::tempdir().unwrap();
        let dst = root.path().join("1.2.3");
        assert!(
            stage(root.path(), "1.2.3", |p| {
                fs::create_dir(p)?;
                Err(io::ErrorKind::Interrupted.into())
            })
            .is_err()
        );
        assert!(!dst.exists());
        assert!(
            stage(root.path(), "1.2.3", |p| {
                fs::create_dir(p)?;
                fs::create_dir(&dst)
            })
            .is_err()
        );
        assert!(!dst.join("Mesh.app").exists());
        assert!(stage(root.path(), "1.2.3", |_| panic!("occupied")).is_err());
        let installed = stage(root.path(), "1.2.4", |p| fs::create_dir(p)).unwrap();
        assert!(installed.is_dir());
    }
}
