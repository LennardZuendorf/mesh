//! Passive inventory of the two standard package locations. No app is launched.
use serde_json::{Value, json};
use std::path::Path;

pub(crate) fn inspect(home: &Path) -> Value {
    #[cfg(target_os = "macos")]
    return inventory(
        Path::new("/Applications"),
        &home.join("Applications"),
        running_count(),
    );
    #[cfg(not(target_os = "macos"))]
    {
        let _ = home;
        json!({"copies":[],"running_count":null,"duplicate":false})
    }
}

#[cfg(target_os = "macos")]
fn running_count() -> Option<u64> {
    // sys/proc_info.h. Ask only for the current user's process names, never argv.
    const PROC_UID_ONLY: u32 = 4;
    let mut ids = vec![0i32; 8192];
    let capacity = std::mem::size_of_val(ids.as_slice()) as i32;
    // SAFETY: the writable buffer holds capacity bytes and lives through this call.
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_UID_ONLY,
            libc::geteuid(),
            ids.as_mut_ptr().cast(),
            capacity,
        )
    };
    if bytes <= 0 || bytes >= capacity {
        return None;
    }
    let mut count = 0;
    for &pid in &ids[..bytes as usize / size_of::<i32>()] {
        let mut name = [0u8; 256];
        // SAFETY: libproc writes at most the supplied buffer size.
        let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
        if len > 0 && name.get(..len as usize) == Some(b"meshed-menu-bar") {
            count += 1;
        }
    }
    Some(count)
}

#[cfg(any(test, target_os = "macos"))]
fn inventory(system: &Path, user: &Path, running: Option<u64>) -> Value {
    let copies: Vec<_> = [("system", system), ("user", user)]
        .into_iter()
        .filter_map(|(location, root)| copy(location, root))
        .collect();
    let duplicate = copies.len() > 1 || running.is_some_and(|n| n > 1);
    json!({"copies":copies,"running_count":running,"duplicate":duplicate})
}

#[cfg(any(test, target_os = "macos"))]
fn copy(location: &str, root: &Path) -> Option<Value> {
    use std::{fs, io::Read, os::unix::fs::OpenOptionsExt};
    let contents = root.join("Mesh.app/Contents");
    let path = contents.join("Info.plist");
    let executable = contents.join("MacOS/meshed-menu-bar");
    if path.canonicalize().ok()? != path
        || executable.canonicalize().ok()? != executable
        || !executable.is_file()
    {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut xml = String::new();
    if file.take(65537).read_to_string(&mut xml).ok()? > 65536 {
        return None;
    }
    // Recognize only the flat XML string fields emitted by packaging/macos/build.py.
    let field = |key: &str| {
        let (_, rest) = xml.split_once(&format!("<key>{key}</key>"))?;
        Some(
            rest.trim_start()
                .strip_prefix("<string>")?
                .split_once("</string>")?
                .0,
        )
    };
    if field("CFBundleIdentifier")? != "com.meshed.status"
        || field("CFBundleExecutable")? != "meshed-menu-bar"
    {
        return None;
    }
    let package = field("MeshPackageVersion");
    let version = package
        .or_else(|| field("CFBundleShortVersionString"))
        .filter(|v| valid_version(v));
    // Only the standard app uses its bundle version as the source version.
    let source = field("MeshSourceVersion")
        .or(version.filter(|_| package.is_none()))
        .filter(|v| valid_version(v));
    Some(json!({"location":location,"version":version,"source_version":source}))
}

#[cfg(any(test, target_os = "macos"))]
fn valid_version(value: &str) -> bool {
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let base = match value.split_once("-beta.") {
        Some((base, n)) if numeric(n) => base,
        _ => value,
    };
    value.len() <= 32 && base.split('.').count() == 3 && base.split('.').all(numeric)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn bundle(root: &Path, package: &str) {
        fixture(
            root,
            &format!(
                r#"<key>MeshPackageVersion</key><string>{package}</string>
<key>MeshSourceVersion</key><string>0.3.2</string>"#
            ),
        );
    }

    fn fixture(root: &Path, extra: &str) {
        let dir = root.join("Mesh.app/Contents");
        fs::create_dir_all(dir.join("MacOS")).unwrap();
        fs::write(dir.join("MacOS/meshed-menu-bar"), b"never execute this").unwrap();
        fs::write(
            dir.join("Info.plist"),
            format!(
                r#"<plist><dict>
<key>CFBundleExecutable</key>
<string>meshed-menu-bar</string>
<key>CFBundleIdentifier</key><string>com.meshed.status</string>
<key>CFBundleShortVersionString</key><string>0.2.2</string>
{extra}
</dict></plist>"#
            ),
        )
        .unwrap();
    }
    #[test]
    fn outdated_standard_app_reports_its_bundle_version_for_doctor() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let system = base.join("system");
        let user = base.join("user");
        fixture(&system, "");
        fixture(
            &user,
            "<key>MeshPackageVersion</key><string>0.2.2-beta.5</string>",
        );
        let output = inventory(&system, &user, None);
        let source = &output["copies"][0]["source_version"];
        assert_eq!(source, "0.2.2");
        assert_ne!(source, env!("CARGO_PKG_VERSION"));
        assert!(output["copies"][1]["source_version"].is_null());
    }

    #[test]
    fn distinguishes_installed_and_running_duplicates_without_paths() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let system = base.join("system");
        let user = base.join("private-user");
        bundle(&system, "0.2.2-beta.5");
        let one = inventory(&system, &user, None);
        assert!(one["running_count"].is_null());
        assert_eq!(one["duplicate"], false);
        assert_eq!(one["copies"][0]["version"], "0.2.2-beta.5");
        assert_eq!(one["copies"][0]["source_version"], "0.3.2");
        assert_eq!(inventory(&system, &user, Some(2))["duplicate"], true);
        bundle(&user, "0.2.1");
        let two = inventory(&system, &user, Some(1));
        assert_eq!(two["duplicate"], true);
        assert_eq!(two["copies"][1]["location"], "user");
        assert!(!two.to_string().contains("private-user"));
    }
    #[test]
    fn rejects_redirects_and_never_echoes_untrusted_versions() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let system = base.join("system");
        let user = base.join("user");
        bundle(&system, "private.name@example.org");
        symlink(&system, &user).unwrap();
        let output = inventory(&system, &user, Some(0));
        assert_eq!(output["copies"].as_array().unwrap().len(), 1);
        assert!(output["copies"][0]["version"].is_null());
        assert!(!output.to_string().contains("private.name"));
        fs::write(
            system.join("Mesh.app/Contents/Info.plist"),
            vec![b'a'; 65537],
        )
        .unwrap();
        assert_eq!(inventory(&system, &user, None)["copies"], json!([]));
    }
}
