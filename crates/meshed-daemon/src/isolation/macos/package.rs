use super::{Error, OUTER_TOOLS, TRANSFER_APP, WORKER, inside};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) const TOOLS: &[&str] = &["curl", "gh", "git", "git-remote-https", "ssh", "ssh-keygen"];
const PRODUCT: &[&str] = &["mesh", "meshed", "meshed-daemon", "mesh-identity"];
const GRANT: &str = "Contents/Helpers/MeshGrant.app/Contents/MacOS/mesh-grant";
const INNER_TOOLS: &str = "Contents/Helpers/MeshTransfer.app/Contents/Helpers/MeshTools";
const MANIFEST: &str = "Contents/Resources/mesh-tools.plist";
const INHERIT: &[&str] = &[
    "com.apple.security.app-sandbox",
    "com.apple.security.inherit",
];
const TRANSFER: &[&str] = &[
    "com.apple.security.app-sandbox",
    "com.apple.security.network.client",
];
const SELECTED_FILES: &[&str] = &[
    "com.apple.security.app-sandbox",
    "com.apple.security.files.user-selected.read-write",
    "com.apple.security.files.bookmarks.app-scope",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    manifest_version: u32,
    app_version: String,
    daemon_version: String,
    worker_version: String,
    product: BTreeMap<String, String>,
    worker: String,
    grant: String,
    push_guard: String,
    third_party: BTreeMap<String, Dependency>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Dependency {
    origin: String,
    version: String,
    update_owner: String,
    source_sha256: String,
    license_sha256: String,
    local_sha256: String,
    transfer_sha256: String,
}

fn system_tool(path: &str) -> Command {
    let mut command = Command::new(path);
    command.env_clear().current_dir("/").stderr(Stdio::null());
    command
}

fn run(mut command: Command, input: Option<&[u8]>) -> Result<Vec<u8>, Error> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped());
    let mut child = {
        let _guard = meshed_core::git::process_exec_lock().map_err(|_| Error::Unavailable)?;
        command.spawn().map_err(|_| Error::Unavailable)?
    };
    if let Some(input) = input {
        let mut stdin = child.stdin.take().ok_or(Error::Unavailable)?;
        let write = stdin.write_all(input);
        drop(stdin);
        // Reap the tool even if it rejected the input and closed its pipe.
        if write.is_err() {
            let _ = child.wait();
            return Err(Error::Invalid);
        }
    }
    let result = child.wait_with_output().map_err(|_| Error::Unavailable)?;
    if !result.status.success() {
        return Err(Error::Invalid);
    }
    Ok(result.stdout)
}

fn plist_json(bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut plutil = system_tool("/usr/bin/plutil");
    plutil.args(["-convert", "json", "-o", "-", "--", "-"]);
    run(plutil, Some(bytes))
}

fn check_entitlements(path: &Path, expected: &[&str]) -> Result<(), Error> {
    let mut codesign = system_tool("/usr/bin/codesign");
    codesign
        .args(["-d", "--xml", "--entitlements", "-"])
        .arg(path);
    let data = run(codesign, None)?;
    if !(1..=16_384).contains(&data.len()) {
        return Err(Error::Invalid);
    }
    let entitlements: BTreeMap<String, bool> =
        serde_json::from_slice(&plist_json(&data)?).map_err(|_| Error::Invalid)?;
    if entitlements.len() != expected.len()
        || expected
            .iter()
            .any(|key| entitlements.get(*key) != Some(&true))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn is_sha256(pin: &str) -> bool {
    pin.len() == 64
        && pin
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut result, "{byte:02x}").expect("formatting into String");
    }
    result
}

fn check_digest(path: PathBuf, pin: &str, executable: bool) -> Result<PathBuf, Error> {
    let path = inside(path)?;
    if !is_sha256(pin) {
        return Err(Error::Invalid);
    }
    if executable {
        let filename =
            std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::Invalid)?;
        if unsafe { libc::access(filename.as_ptr(), libc::X_OK) } != 0 {
            return Err(Error::Invalid);
        }
    }
    let mut file = meshed_core::config::open_regular(&path).map_err(|_| Error::Invalid)?;
    let original = file.metadata().map_err(|_| Error::Invalid)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|_| Error::Invalid)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let current = fs::symlink_metadata(&path).map_err(|_| Error::Invalid)?;
    if (
        original.dev(),
        original.ino(),
        original.ctime(),
        original.ctime_nsec(),
    ) != (
        current.dev(),
        current.ino(),
        current.ctime(),
        current.ctime_nsec(),
    ) || hex_digest(&digest.finalize()) != pin
    {
        return Err(Error::Invalid);
    }
    Ok(path)
}

fn dependency_name(name: &str) -> bool {
    TOOLS.contains(&name)
        || name
            .strip_prefix("lib")
            .and_then(|v| v.strip_suffix(".dylib"))
            .is_some_and(|v| {
                !v.is_empty()
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            })
}

pub(super) fn verify(app: &Path) -> Result<(), Error> {
    if app.canonicalize().map_err(|_| Error::Invalid)? != app {
        return Err(Error::Invalid);
    }
    let mut codesign = system_tool("/usr/bin/codesign");
    codesign.args(["--verify", "--deep", "--strict"]).arg(app);
    run(codesign, None)?;

    let path = inside(app.join(MANIFEST))?;
    let data = meshed_core::config::read_regular_bounded(&path, super::MAX_HEADER)
        .map_err(|_| Error::Invalid)?;
    let manifest: Manifest =
        serde_json::from_slice(&plist_json(&data)?).map_err(|_| Error::Invalid)?;
    let version = env!("CARGO_PKG_VERSION");
    if manifest.manifest_version != 1
        || manifest.app_version != version
        || manifest.daemon_version != version
        || manifest.worker_version != version
        || manifest.product.len() != PRODUCT.len()
        || TOOLS
            .iter()
            .any(|name| !manifest.third_party.contains_key(*name))
    {
        return Err(Error::Invalid);
    }

    let worker = check_digest(app.join(TRANSFER_APP).join(WORKER), &manifest.worker, true)?;
    let grant = check_digest(app.join(GRANT), &manifest.grant, true)?;
    let guard = check_digest(
        app.join(INNER_TOOLS).join("pre-push"),
        &manifest.push_guard,
        true,
    )?;
    let mut executables = vec![worker.clone(), grant.clone(), guard.clone()];
    for name in PRODUCT {
        let pin = manifest.product.get(*name).ok_or(Error::Invalid)?;
        executables.push(check_digest(
            app.join("Contents/MacOS").join(name),
            pin,
            true,
        )?);
    }
    let mut children = vec![guard];
    for (name, dependency) in &manifest.third_party {
        if !dependency_name(name)
            || !dependency.origin.starts_with("https://")
            || dependency.version.trim().is_empty()
            || dependency.update_owner.trim().is_empty()
            || !is_sha256(&dependency.source_sha256)
        {
            return Err(Error::Invalid);
        }
        let code = TOOLS.contains(&name.as_str());
        executables.push(check_digest(
            app.join(OUTER_TOOLS).join(name),
            &dependency.local_sha256,
            code,
        )?);
        let child = check_digest(
            app.join(INNER_TOOLS).join(name),
            &dependency.transfer_sha256,
            code,
        )?;
        if code {
            children.push(child.clone());
        }
        executables.push(child);
        check_digest(
            app.join("Contents/Resources/ToolLicenses")
                .join(format!("{name}.txt")),
            &dependency.license_sha256,
            false,
        )?;
    }
    let mut codesign = system_tool("/usr/bin/codesign");
    codesign.args(["--verify", "--strict"]).args(executables);
    run(codesign, None)?;
    check_entitlements(&worker, TRANSFER)?;
    check_entitlements(&grant, SELECTED_FILES)?;
    for child in children {
        check_entitlements(&child, INHERIT)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write_plist(path: &Path, value: serde_json::Value) {
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        let mut plutil = system_tool("/usr/bin/plutil");
        plutil.args(["-convert", "xml1", "--"]).arg(path);
        run(plutil, None).unwrap();
    }

    fn install_executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy("/usr/bin/true", path).unwrap();
    }

    fn sign(path: &Path, identifier: &str, entitlement_file: Option<&str>) {
        let mut codesign = system_tool("/usr/bin/codesign");
        codesign.args([
            "--force",
            "--sign",
            "-",
            "--timestamp=none",
            "--identifier",
            identifier,
        ]);
        if let Some(file) = entitlement_file {
            codesign.arg("--entitlements").arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../packaging/macos")
                    .join(file),
            );
        }
        codesign.arg(path);
        run(codesign, None).unwrap();
    }

    fn app_info(app: &Path, executable: &str) {
        write_plist(
            &app.join("Contents/Info.plist"),
            json!({
                "CFBundleIdentifier": format!("com.meshed.fixture.{executable}"),
                "CFBundlePackageType": "APPL",
                "CFBundleExecutable": executable,
            }),
        );
    }

    fn digest(path: &Path) -> String {
        hex_digest(&Sha256::digest(fs::read(path).unwrap()))
    }

    #[test]
    fn runtime_refuses_a_resigned_tool_or_worker_with_the_wrong_entitlements() {
        let directory = tempfile::tempdir().unwrap();
        let app = directory.path().canonicalize().unwrap().join("Mesh.app");
        let main = app.join("Contents/MacOS/mesh");
        let worker_app = app.join(TRANSFER_APP);
        let worker = worker_app.join(WORKER);
        let grant = app.join(GRANT);
        let grant_app = grant.ancestors().nth(3).unwrap();
        let guard = app.join(INNER_TOOLS).join("pre-push");
        for path in [&main, &worker, &grant, &guard] {
            install_executable(path);
        }
        app_info(&app, "mesh");
        app_info(&worker_app, "mesh-transfer");
        app_info(grant_app, "mesh-grant");
        sign(grant_app, "com.meshed.grant", Some("grant.entitlements"));
        sign(&guard, "com.meshed.pre-push", Some("inherit.entitlements"));
        // The real app's outer signature signs a separate main executable.
        // Keep that signature separate from the product digests in this fixture too.
        let app_code = main.with_file_name("mesh-menu");
        install_executable(&app_code);
        app_info(&app, "mesh-menu");
        let mut product = BTreeMap::new();
        for name in PRODUCT {
            let path = main.with_file_name(name);
            install_executable(&path);
            sign(&path, &format!("com.meshed.{name}"), None);
            product.insert(*name, digest(&path));
        }
        let licenses = app.join("Contents/Resources/ToolLicenses");
        fs::create_dir_all(&licenses).unwrap();
        let mut third_party = BTreeMap::new();
        for name in TOOLS {
            let local = app.join(OUTER_TOOLS).join(name);
            let inner = app.join(INNER_TOOLS).join(name);
            install_executable(&local);
            install_executable(&inner);
            sign(&local, &format!("com.meshed.local.{name}"), None);
            sign(
                &inner,
                &format!("com.meshed.transfer.{name}"),
                Some("inherit.entitlements"),
            );
            let license = licenses.join(format!("{name}.txt"));
            fs::write(&license, name).unwrap();
            third_party.insert(
                *name,
                json!({
                    "origin": "https://example.invalid",
                    "version": "fixture",
                    "updateOwner": "fixture",
                    "sourceSha256": "0".repeat(64),
                    "licenseSha256": digest(&license),
                    "localSha256": digest(&local),
                    "transferSha256": digest(&inner),
                }),
            );
        }
        let version = env!("CARGO_PKG_VERSION");
        let manifest = || {
            json!({
                "manifestVersion": 1,
                "appVersion": version,
                "daemonVersion": version,
                "workerVersion": version,
                "product": product,
                "worker": digest(&worker),
                "grant": digest(&grant),
                "pushGuard": digest(&guard),
                "thirdParty": third_party,
            })
        };
        sign(
            &worker_app,
            "com.meshed.transfer",
            Some("transfer.entitlements"),
        );
        write_plist(&app.join(MANIFEST), manifest());
        sign(&app, "com.meshed.fixture", None);
        assert_eq!(verify(&app), Ok(()));

        sign(
            &worker_app,
            "com.meshed.transfer",
            Some("grant.entitlements"),
        );
        write_plist(&app.join(MANIFEST), manifest());
        sign(&app, "com.meshed.fixture", None);
        assert_eq!(verify(&app), Err(Error::Invalid));

        sign(
            &app.join(INNER_TOOLS).join("curl"),
            "com.meshed.changed",
            Some("inherit.entitlements"),
        );
        sign(
            &worker_app,
            "com.meshed.transfer",
            Some("transfer.entitlements"),
        );
        write_plist(&app.join(MANIFEST), manifest());
        sign(&app, "com.meshed.fixture", None);
        assert_eq!(verify(&app), Err(Error::Invalid));
    }
}
