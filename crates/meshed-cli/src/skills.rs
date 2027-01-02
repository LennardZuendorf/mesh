//! Passive harness inventory and approved placement of the packaged Mesh skill.
use crate::output::{Failure, Record, write_record};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const TEMPLATE: &str = include_str!("../../../skills/mesh/SKILL.md");
const VERIFY_SCRIPT: &str = r#"set -eu
cli={{MESH_CLI}}
bundle={{MESH_BUNDLE}}
receipt={{MESH_RECEIPT}}
receipt_dir=${receipt%/*}
expected_uid={{MESH_UID}}
canonical() {
    [ ! -L "$1" ] && [ "$(CDPATH= cd -P -- "${1%/*}" && pwd -P)" = "${1%/*}" ]
}
protected_ancestors() {
    ancestor=${1%/*}
    while [ -n "$ancestor" ]; do
        metadata=$(/usr/bin/stat -f '%u:%g:%Lp' "$ancestor") || return 1
        owner=${metadata%%:*}
        mode=${metadata##*:}
        [ "$owner" = 0 ] || [ "$owner" = "$expected_uid" ] || return 1
        if [ "$ancestor" != /Applications ] || [ "$metadata" != 0:80:775 ]; then
            [ "$(( (0$mode) & 022 ))" -eq 0 ] || return 1
        fi
        ancestor=${ancestor%/*}
    done
}
fail() { printf '%s\n' 'Mesh binding could not be verified. Repair the signed installation.' >&2; exit 3; }
[ "$(/usr/bin/id -u)" = "$expected_uid" ] || fail
canonical "$receipt" || fail
[ "$(/usr/bin/stat -f '%u:%Lp' "$receipt_dir")" = "$expected_uid:700" ] || fail
[ -f "$receipt" ] && [ "$(/usr/bin/stat -f '%u:%Lp:%l' "$receipt")" = "$expected_uid:600:1" ] || fail
receipt_sha=$(/usr/bin/shasum -a 256 < "$receipt") || fail
[ "${receipt_sha%% *}" = '{{MESH_RECEIPT_SHA256}}' ] || fail
canonical "$cli" && protected_ancestors "$cli" && [ -f "$cli" ] && [ -x "$cli" ] || fail
cli_uid=$(/usr/bin/stat -f '%u' "$cli") || fail
[ "$cli_uid" = 0 ] || [ "$cli_uid" = "$expected_uid" ] || fail
cli_mode=$(/usr/bin/stat -f '%Lp' "$cli") || fail
[ "$(( (0$cli_mode) & 022 ))" -eq 0 ] || fail
[ "$(/usr/bin/stat -f '%l' "$cli")" = 1 ] || fail
/usr/bin/codesign --verify --strict --deep {{MESH_REQUIREMENT}} "$bundle" || fail
cli_sha=$(/usr/bin/shasum -a 256 < "$cli") || fail
[ "${cli_sha%% *}" = '{{MESH_SHA256}}' ] || fail"#;
const SKILL: &CStr = c"SKILL.md";
const STATE: &CStr = c"state.json";
const MAX: usize = 1024 * 1024;
const HELP: &str = "mesh install --skills-only [install|rollback|uninstall] [--target claude|shared|hermes] --preview [--json]\nmesh install --skills-only [install|rollback|uninstall] [--target claude|shared|hermes] --preview ID --revision REV --idempotency-key KEY --approve [--json]";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Install,
    Rollback,
    Uninstall,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Group {
    Claude,
    Shared,
    Hermes,
}

type Approval<'a> = (&'a str, &'a str, &'a str);

pub(crate) fn entry(args: &[OsString]) -> Result<u8, String> {
    let json_mode = args.iter().any(|arg| arg == "--json");
    let bare: Vec<_> = args
        .iter()
        .filter(|arg| *arg != "--json")
        .map(|arg| arg.to_str().unwrap_or(""))
        .collect();
    if matches!(bare.as_slice(), ["--help" | "-h"]) && !json_mode {
        println!("{HELP}");
        return Ok(0);
    }
    let result = parse(&bare).and_then(|(action, group, approval)| {
        let profile = Profile::current().map_err(|_| unsafe_location())?;
        let verified = crate::package::verified_cli()
            .map_err(|_| package_failure())
            .and_then(|path| Binding::from_package(path).map_err(|_| package_failure()));
        if let Some(approval) = approval {
            let binding = verified?;
            apply(&profile, action, group, binding, approval, |binding| {
                verify_route(&profile, binding)
            })
            .map_err(failure)
        } else {
            preview(&profile, action, group, verified.ok()).map_err(failure)
        }
    });
    match result {
        Ok(record) => {
            write_record(&mut io::stdout().lock(), record, json_mode).map_err(|err| err.to_string())
        }
        Err(err) => Ok(err.report(json_mode)),
    }
}

pub(crate) fn wizard() -> Result<u8, String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return entry(&[]);
    }
    let profile = match Profile::current() {
        Ok(profile) => profile,
        Err(_) => return Ok(unsafe_location().report(false)),
    };
    let binding = crate::package::verified_cli()
        .ok()
        .and_then(|path| Binding::from_package(path).ok());
    let state = match profile
        .storage(false)
        .and_then(|store| read_state(store.as_ref()))
    {
        Ok(state) => state,
        Err(err) => return Ok(failure(err).report(false)),
    };
    if let Some(pending) = state
        .pending
        .as_ref()
        .filter(|pending| pending.saved.is_some())
    {
        let Some(binding) = binding else {
            return Ok(package_failure().report(false));
        };
        println!("An interrupted Mesh skill installation owns these paths:");
        for change in &pending.changes {
            println!("  {}", change.path.display());
        }
        if !confirm("Resume the approved Mesh skill installation? [y/N] ")? {
            return Ok(0);
        }
        return report_interactive(recover_interactive(&profile, binding, |binding| {
            verify_route(&profile, binding)
        }));
    }
    let record = match preview(&profile, Action::Install, None, binding.clone()) {
        Ok(record) => record,
        Err(err) => return Ok(failure(err).report(false)),
    };
    println!("{}", record.human);
    let Some((binding, id, revision)) = binding
        .zip(record.data["preview_id"].as_str())
        .zip(record.data["revision"].as_str())
        .map(|((binding, id), revision)| (binding, id, revision))
    else {
        return Ok(0);
    };
    if !confirm("Install the previewed Mesh skill? [y/N] ")? {
        return Ok(0);
    }
    let key = random_tag().map_err(|err| err.to_string())?;
    report_interactive(apply_approved(
        &profile,
        Action::Install,
        None,
        binding,
        ((id, revision, &key), true),
        |binding| verify_route(&profile, binding),
    ))
}

fn verify_route(profile: &Profile, binding: &Binding) -> io::Result<()> {
    binding.verify()?;
    crate::handoff::check_binding_route(profile, binding)
}

fn confirm(prompt: &str) -> Result<bool, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|err| err.to_string())?;
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|err| err.to_string())?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn report_interactive(result: io::Result<Record>) -> Result<u8, String> {
    match result {
        Ok(record) => {
            write_record(&mut io::stdout().lock(), record, false).map_err(|err| err.to_string())
        }
        Err(err) => Ok(failure(err).report(false)),
    }
}

fn recover_interactive(
    profile: &Profile,
    binding: Binding,
    verify: impl Fn(&Binding) -> io::Result<()>,
) -> io::Result<Record> {
    let state = read_state(profile.storage(false)?.as_ref())?;
    let saved = state
        .pending
        .and_then(|pending| pending.saved)
        .ok_or_else(invalid)?;
    apply_approved(
        profile,
        Action::Install,
        None,
        binding,
        ((&saved.id, &saved.revision, &saved.key), true),
        verify,
    )
}

fn parse<'a>(args: &[&'a str]) -> Result<(Action, Option<Group>, Option<Approval<'a>>), Failure> {
    let invalid = || Failure::input(HELP);
    let (action, rest) = match args {
        ["install", rest @ ..] => (Action::Install, rest),
        ["rollback", rest @ ..] => (Action::Rollback, rest),
        ["uninstall", rest @ ..] => (Action::Uninstall, rest),
        _ => (Action::Install, args),
    };
    let (target, rest) = match rest {
        ["--target", group, rest @ ..] => {
            let group = match *group {
                "claude" => Group::Claude,
                "shared" => Group::Shared,
                "hermes" => Group::Hermes,
                _ => return Err(invalid()),
            };
            (Some(group), rest)
        }
        _ => (None, rest),
    };
    let approval = match rest {
        [] | ["--preview"] => None,
        [
            "--preview",
            id,
            "--revision",
            revision,
            "--idempotency-key",
            key,
            "--approve",
        ] if !id.is_empty()
            && !revision.is_empty()
            && (1..=128).contains(&key.len())
            && !key.chars().any(char::is_control) =>
        {
            Some((*id, *revision, *key))
        }
        _ => return Err(invalid()),
    };
    Ok((action, target, approval))
}

fn unsafe_location() -> Failure {
    Failure::new(
        3,
        "unsafe_skill_location",
        "Mesh cannot use this skill location.",
        "Check the home and harness directories for ownership, permissions and links.",
    )
}
fn package_failure() -> Failure {
    Failure::new(
        3,
        "unverified_skill_package",
        "The Mesh package could not be verified.",
        "Repair the signed installation and preview the skill again.",
    )
}
fn failure(error: io::Error) -> Failure {
    match error.kind() {
        io::ErrorKind::TimedOut => Failure::new(
            3,
            "stale_skill_preview",
            "The skill preview expired or its inputs changed.",
            "Request a fresh skill preview.",
        ),
        io::ErrorKind::AlreadyExists => Failure::new(
            3,
            "skill_operation_conflict",
            "A different or interrupted skill operation owns this request.",
            "Retry the original approved request or inspect the owned skill and receipt.",
        ),
        io::ErrorKind::WouldBlock => Failure::new(
            3,
            "skill_installer_busy",
            "Another Mesh skill installer holds the exclusion.",
            "Retry the approved request when it finishes.",
        ),
        _ => unsafe_location(),
    }
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pin {
    dev: u64,
    ino: u64,
    mode: u32,
}

impl From<&Metadata> for Pin {
    fn from(meta: &Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            mode: meta.mode(),
        }
    }
}

pub(super) fn open_at(
    dir: &File,
    name: &CStr,
    options: libc::c_int,
    permissions: libc::mode_t,
) -> io::Result<File> {
    // SAFETY: The directory descriptor and name remain valid for the call.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            options | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            libc::c_uint::from(permissions),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor owned by this function.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn mkdir_at(dir: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: The directory descriptor and name remain valid for the call.
    if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        return Err(io::Error::last_os_error());
    }
    dir.sync_all()
}

pub(super) fn unlink_at(dir: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: The directory descriptor and name remain valid for the call.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    dir.sync_all()
}

pub(super) fn move_at(dir: &File, src: &CStr, dst: &CStr, exchange: bool) -> io::Result<()> {
    let fd: RawFd = dir.as_raw_fd();
    // SAFETY: Names and the open directory descriptor remain valid for the call.
    #[cfg(target_os = "macos")]
    let status = unsafe {
        libc::renameatx_np(
            fd,
            src.as_ptr(),
            fd,
            dst.as_ptr(),
            if exchange {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            },
        )
    };
    // SAFETY: Names and the open directory descriptor remain valid for the call.
    #[cfg(target_os = "linux")]
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            fd,
            src.as_ptr(),
            fd,
            dst.as_ptr(),
            if exchange {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        )
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let status = {
        let _ = (fd, src, dst, exchange);
        return Err(io::ErrorKind::Unsupported.into());
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    dir.sync_all()
}

fn safe_directory(meta: &Metadata, private: bool) -> bool {
    meta.is_dir()
        && meta.uid() == uid()
        && meta.mode() & 0o022 == 0
        && meta.mode() & 0o300 == 0o300
        && (!private || meta.mode() & 0o777 == 0o700)
}

fn owned_file(meta: &Metadata, private: bool) -> bool {
    meta.is_file()
        && meta.uid() == uid()
        && meta.nlink() == 1
        && meta.mode() & 0o022 == 0
        && (!private || meta.mode() & 0o777 == 0o600)
}

pub(super) fn entry_bytes(dir: &File, name: &CStr, private: bool) -> io::Result<Option<Vec<u8>>> {
    entry_bytes_bounded(dir, name, private, MAX)
}

pub(super) fn entry_bytes_bounded(
    dir: &File,
    name: &CStr,
    private: bool,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let file = match open_at(dir, name, libc::O_RDONLY, 0) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !owned_file(&file.metadata()?, private) {
        return Err(invalid());
    }
    meshed_core::config::read_bounded(file, max).map(Some)
}
fn write_new(dir: &File, name: &CStr, bytes: &[u8]) -> io::Result<()> {
    let mut file = open_at(
        dir,
        name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )?;
    file.write_all(bytes)?;
    file.sync_all()?;
    dir.sync_all()
}

pub(super) struct Profile {
    pub(super) home: PathBuf,
    root: File,
    pub(super) command_paths: Vec<PathBuf>,
    claude_home: PathBuf,
    hermes_home: PathBuf,
    detect_apps: bool,
}

impl Profile {
    pub(super) fn new(home: PathBuf) -> io::Result<Self> {
        if !valid_absolute(&home) || home.canonicalize()? != home {
            return Err(invalid());
        }
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&home)?;
        if !safe_directory(&root.metadata()?, false) {
            return Err(invalid());
        }
        let claude_home = home.join(".claude");
        let hermes_home = home.join(".hermes");
        Ok(Self {
            home,
            root,
            command_paths: vec![],
            claude_home,
            hermes_home,
            detect_apps: false,
        })
    }

    pub(super) fn current() -> io::Result<Self> {
        let mut profile = Self::new(env::var_os("HOME").ok_or_else(invalid)?.into())?;
        let home = &profile.home;
        profile.command_paths =
            env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
        if let Some(path) = env::var_os("CLAUDE_CONFIG_DIR") {
            profile.claude_home = profile.path(&path, home);
        }
        if let Some(path) = env::var_os("HERMES_HOME") {
            profile.hermes_home = profile.path(&path, home);
        }
        profile.detect_apps = true;
        Ok(profile)
    }

    pub(super) fn walk(&self, path: &Path, create: bool) -> io::Result<(Vec<Pin>, Option<File>)> {
        if !valid_absolute(path) {
            return Err(invalid());
        }
        let relative = path.strip_prefix(&self.home).map_err(|_| invalid())?;
        let home = Self::new(self.home.clone())?;
        if Pin::from(&home.root.metadata()?) != Pin::from(&self.root.metadata()?) {
            return Err(invalid());
        }
        let mut dir = self.root.try_clone()?;
        let mut pins = vec![Pin::from(&dir.metadata()?)];
        for part in relative {
            let name = CString::new(part.as_bytes())?;
            dir = match open_at(&dir, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0) {
                Err(err) if err.kind() == io::ErrorKind::NotFound && create => {
                    mkdir_at(&dir, &name)?;
                    open_at(&dir, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((pins, None)),
                result => result?,
            };
            let meta = dir.metadata()?;
            if !safe_directory(&meta, false) {
                return Err(invalid());
            }
            pins.push(Pin::from(&meta));
        }
        Ok((pins, Some(dir)))
    }

    pub(super) fn storage(&self, create: bool) -> io::Result<Option<File>> {
        let (_, directory) = self.walk(&self.home.join(".mesh-skill-install"), create)?;
        if let Some(directory) = &directory
            && !safe_directory(&directory.metadata()?, true)
        {
            return Err(invalid());
        }
        Ok(directory)
    }

    fn path(&self, path: &OsStr, relative: &Path) -> PathBuf {
        let path = Path::new(path);
        if let Ok(tail) = path.strip_prefix("~") {
            self.home.join(tail)
        } else {
            relative.join(path)
        }
    }
}

pub(super) fn valid_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        && path.to_str().is_some_and(|s| {
            !s.chars()
                .any(|ch| ch.is_control() || matches!(ch, '`' | '<' | '>'))
        })
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex(&Sha256::digest(bytes.as_ref()))
}
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02x}").expect("formatting into String");
    }
    result
}

fn binary_digest(path: &Path) -> io::Result<String> {
    if !valid_absolute(path) || path.canonicalize()? != path {
        return Err(invalid());
    }
    for ancestor in path.ancestors().skip(1) {
        let meta = ancestor.symlink_metadata()?;
        let applications = ancestor == Path::new("/Applications")
            && meta.uid() == 0
            && meta.gid() == 80
            && meta.mode() & 0o7777 == 0o775;
        if !meta.is_dir()
            || ![0, uid()].contains(&meta.uid())
            || (meta.mode() & 0o022 != 0 && !applications)
        {
            return Err(invalid());
        }
    }
    let mut file = meshed_core::config::open_regular(path)?;
    let meta = file.metadata()?;
    if ![0, uid()].contains(&meta.uid())
        || meta.nlink() != 1
        || meta.mode() & 0o022 != 0
        || meta.mode() & 0o111 == 0
    {
        return Err(invalid());
    }
    let mut sha = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        sha.update(&buffer[..read]);
    }
    let current = path.symlink_metadata()?;
    if (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
        != (
            current.dev(),
            current.ino(),
            current.ctime(),
            current.ctime_nsec(),
        )
    {
        return Err(invalid());
    }
    Ok(hex(&sha.finalize()))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Binding {
    pub(super) cli: PathBuf,
    pub(super) sha256: String,
    pub(super) version: String,
    pub(super) team: String,
    pub(super) uid: u32,
}

impl Binding {
    pub(super) fn from_package(cli: PathBuf) -> io::Result<Self> {
        let binding = Self::from_version(cli, env!("CARGO_PKG_VERSION"), None)?;
        if binding.packaged_template()? != TEMPLATE {
            return Err(invalid());
        }
        Ok(binding)
    }

    pub(super) fn from_version(
        cli: PathBuf,
        version: &str,
        trusted_team: Option<&str>,
    ) -> io::Result<Self> {
        let bundle = cli.ancestors().nth(3).ok_or_else(invalid)?;
        let output = codesign()
            .args(["-dv", "--verbose=4"])
            .arg(bundle)
            .output()?;
        if !output.status.success() {
            return Err(invalid());
        }
        let details = std::str::from_utf8(&output.stderr).map_err(|_| invalid())?;
        let team = details
            .lines()
            .find_map(|line| line.strip_prefix("TeamIdentifier="))
            .ok_or_else(invalid)?
            .to_owned();
        let binding = Self {
            sha256: binary_digest(&cli)?,
            cli,
            version: version.into(),
            team,
            uid: uid(),
        };
        if trusted_team.is_some_and(|team| team != binding.team) {
            return Err(invalid());
        }
        binding.verify()?;
        Ok(binding)
    }
    pub(super) fn same_team(&self, other: &Self) -> bool {
        self.team == other.team
    }
    fn requirement(&self) -> String {
        format!(
            "anchor apple generic and identifier \"com.meshed.status\" and certificate leaf[subject.OU] = \"{}\"",
            self.team
        )
    }
    pub(super) fn verify(&self) -> io::Result<()> {
        if self.team.len() != 10
            || !self
                .team
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            || self.uid != uid()
            || !self.cli.ends_with("Contents/MacOS/mesh")
            || binary_digest(&self.cli)? != self.sha256
        {
            return Err(invalid());
        }
        let bundle = self.cli.ancestors().nth(3).ok_or_else(invalid)?;
        let output = codesign()
            .args(["--verify", "--strict", "--deep"])
            .arg(format!("-R={}", self.requirement()))
            .arg(bundle)
            .output()?;
        if !output.status.success() || binary_digest(&self.cli)? != self.sha256 {
            return Err(invalid());
        }
        Ok(())
    }
    pub(super) fn verified_cli(self) -> io::Result<PathBuf> {
        self.verify()?;
        Ok(self.cli)
    }
    fn receipt_name(&self) -> io::Result<CString> {
        CString::new(format!(
            "binding-{}.json",
            digest(serde_json::to_vec(self)?)
        ))
        .map_err(|_| invalid())
    }
    pub(super) fn check_receipt(&self, storage: &File) -> io::Result<()> {
        let found = entry_bytes(storage, &self.receipt_name()?, true)?;
        if found.as_deref() != Some(&serde_json::to_vec(self)?) {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn install_receipt(&self, storage: &File) -> io::Result<()> {
        let name = self.receipt_name()?;
        let bytes = serde_json::to_vec(self)?;
        match entry_bytes(storage, &name, true)? {
            None => atomic_new(storage, &name, &bytes),
            Some(current) if current == bytes => Ok(()),
            _ => Err(invalid()),
        }
    }
    pub(super) fn packaged_template(&self) -> io::Result<String> {
        skill_template(&self.cli, &self.version)
    }

    fn body(&self, profile: &Profile) -> io::Result<Vec<u8>> {
        self.render_body(profile, TEMPLATE)
    }

    fn render_body(&self, profile: &Profile, template: &str) -> io::Result<Vec<u8>> {
        // The installed skill may be outside the signed bundle. Keep the
        // guide bound to this package, including paths with Markdown delimiters.
        let guide = self
            .cli
            .ancestors()
            .nth(2)
            .ok_or_else(invalid)?
            .join("Resources/skills/mesh/agents.md");
        let mut url = String::from("file://");
        for &byte in guide.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
                url.push(byte as char);
            } else {
                use std::fmt::Write;
                write!(url, "%{byte:02X}").expect("writing to a string");
            }
        }
        Ok(template
            .replace("](agents.md)", &format!("]({url})"))
            .replace("{{MESH_VERIFY}}", &self.verify_script(profile)?)
            .into_bytes())
    }

    pub(super) fn launcher(&self, profile: &Profile) -> io::Result<Vec<u8>> {
        let verify = self.verify_script(profile)?;
        Ok(format!("#!/bin/sh\n{verify}\nexec \"$cli\" \"$@\"\n").into_bytes())
    }

    fn verify_script(&self, profile: &Profile) -> io::Result<String> {
        let receipt = profile
            .home
            .join(".mesh-skill-install")
            .join(OsStr::from_bytes(self.receipt_name()?.to_bytes()));
        let mut body = VERIFY_SCRIPT.to_owned();
        for (marker, value) in [
            (
                "{{MESH_CLI}}",
                quote(self.cli.to_str().ok_or_else(invalid)?),
            ),
            (
                "{{MESH_BUNDLE}}",
                quote(
                    self.cli
                        .ancestors()
                        .nth(3)
                        .and_then(Path::to_str)
                        .ok_or_else(invalid)?,
                ),
            ),
            (
                "{{MESH_REQUIREMENT}}",
                quote(&format!("-R={}", self.requirement())),
            ),
            (
                "{{MESH_RECEIPT}}",
                quote(receipt.to_str().ok_or_else(invalid)?),
            ),
            ("{{MESH_RECEIPT_SHA256}}", digest(serde_json::to_vec(self)?)),
            ("{{MESH_SHA256}}", self.sha256.clone()),
            ("{{MESH_UID}}", self.uid.to_string()),
        ] {
            body = body.replace(marker, &value);
        }
        Ok(body)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillManifest {
    schema: u8,
    version: String,
    sha256: String,
}

fn skill_template(cli: &Path, version: &str) -> io::Result<String> {
    let resources = cli
        .ancestors()
        .nth(2)
        .ok_or_else(invalid)?
        .join("Resources/skills/mesh");
    if resources.canonicalize()? != resources {
        return Err(invalid());
    }
    let bytes = meshed_core::config::read_regular_bounded(&resources.join("SKILL.md"), MAX)?;
    let manifest =
        meshed_core::config::read_regular_bounded(&resources.join("manifest.json"), 4096)?;
    let manifest: SkillManifest = serde_json::from_slice(&manifest)?;
    if manifest.schema != 1 || manifest.version != version || manifest.sha256 != digest(&bytes) {
        return Err(invalid());
    }
    let template = String::from_utf8(bytes).map_err(|_| invalid())?;
    if template.matches("{{MESH_VERIFY}}").count() != 1 {
        return Err(invalid());
    }
    Ok(template)
}

pub(super) fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn codesign() -> Command {
    let mut command = Command::new("/usr/bin/codesign");
    command.env_clear().env("PATH", "/usr/bin:/bin");
    command
}

const SHARED: [&str; 4] = ["codex", "opencode", "droid", "omp"];

fn detected(command: &str, paths: &[PathBuf]) -> bool {
    paths.iter().filter(|path| path.is_absolute()).any(|path| {
        path.join(command)
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
    })
}

#[derive(Clone, Debug, Serialize)]
struct Target {
    group: Group,
    readers: Vec<&'static str>,
    possible_readers: Vec<&'static str>,
    path: Option<PathBuf>,
    issue: Option<&'static str>,
}

impl std::fmt::Debug for Group {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Claude => "claude",
            Self::Shared => "shared",
            Self::Hermes => "hermes",
        })
    }
}

fn targets(profile: &Profile) -> Vec<Target> {
    let mut discovery_paths = profile.command_paths.clone();
    if profile.detect_apps {
        discovery_paths.extend(
            [
                ".local/bin",
                ".npm-global/bin",
                ".bun/bin",
                ".hermes/hermes-agent/venv/bin",
            ]
            .map(|p| profile.home.join(p)),
        );
        discovery_paths.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    let found = |command: &str| {
        detected(command, &discovery_paths)
            || (profile.detect_apps
                && match command {
                    "claude" => ["Claude.app"].as_slice(),
                    "codex" => ["Codex.app"].as_slice(),
                    "opencode" => ["OpenCode.app", "OpenCode Desktop.app"].as_slice(),
                    "droid" => ["Factory.app", "Droid.app"].as_slice(),
                    _ => [].as_slice(),
                }
                .iter()
                .any(|app| {
                    let system = Path::new("/Applications").join(app);
                    let user = profile.home.join("Applications").join(app);
                    [system, user]
                        .iter()
                        .any(|path| path.join("Contents/Info.plist").is_file())
                }))
    };
    let claude_home = &profile.claude_home;
    let hermes_home = &profile.hermes_home;
    let shared = profile.home.join(".agents/skills");
    let mut targets = vec![
        Target {
            group: Group::Claude,
            readers: ["claude"].into_iter().filter(|x| found(x)).collect(),
            possible_readers: vec!["claude"],
            path: Some(claude_home.join("skills")),
            issue: None,
        },
        Target {
            group: Group::Shared,
            readers: SHARED.into_iter().filter(|x| found(x)).collect(),
            possible_readers: SHARED.to_vec(),
            path: Some(shared.clone()),
            issue: None,
        },
    ];
    if targets[0].path == targets[1].path {
        let claude = targets.remove(0);
        targets[0].readers.extend(claude.readers);
        targets[0].possible_readers.extend(claude.possible_readers);
    }
    if found("hermes") {
        match hermes_root(profile, hermes_home, &shared) {
            Ok(path) => {
                if let Some(target) = targets.iter_mut().find(|t| t.path.as_ref() == Some(&path)) {
                    target.readers.push("hermes");
                    target.possible_readers.push("hermes");
                } else {
                    targets.push(Target {
                        group: Group::Hermes,
                        readers: vec!["hermes"],
                        possible_readers: vec!["hermes"],
                        path: Some(path),
                        issue: None,
                    });
                }
            }
            Err(_) => targets.push(Target {
                group: Group::Hermes,
                readers: vec!["hermes"],
                possible_readers: vec!["hermes"],
                path: None,
                issue: Some("hermes_configuration_unverified"),
            }),
        }
    } else {
        targets.push(Target {
            group: Group::Hermes,
            readers: vec![],
            possible_readers: vec!["hermes"],
            path: Some(hermes_home.join("skills")),
            issue: None,
        });
    }
    targets
}

fn hermes_root(profile: &Profile, home: &Path, shared: &Path) -> io::Result<PathBuf> {
    use yaml_rust2::{Yaml, YamlLoader};
    let native = home.join("skills");
    let (_, root) = profile.walk(home, false)?;
    let Some(root) = root else { return Ok(native) };
    let Some(config) = entry_bytes(&root, c"config.yaml", false)? else {
        return Ok(native);
    };
    let docs = YamlLoader::load_from_str(std::str::from_utf8(&config).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    if docs.is_empty() || docs.as_slice() == [Yaml::Null] {
        return Ok(native);
    }
    let [doc] = docs.as_slice() else {
        return Err(invalid());
    };
    let config = doc.as_hash().ok_or_else(invalid)?;
    let Some(skills) = config.get(&Yaml::String("skills".into())) else {
        return Ok(native);
    };
    let config = skills.as_hash().ok_or_else(invalid)?;
    let resolve = |value: &Yaml| {
        let path = value.as_str().ok_or_else(invalid)?;
        let mut expanded = String::new();
        let mut rest = path;
        while let Some((head, tail)) = rest.split_once("${") {
            expanded.push_str(head);
            let (name, tail) = tail.split_once('}').ok_or_else(invalid)?;
            let value = env::var(name).map_err(|_| invalid())?;
            expanded.push_str(&value);
            rest = tail;
        }
        expanded.push_str(rest);
        if expanded.is_empty() {
            return Err(invalid());
        }
        let path = profile.path(OsStr::new(&expanded), home);
        if !valid_absolute(&path) {
            return Err(invalid());
        }
        Ok(path)
    };
    let create = config
        .get(&Yaml::String("create_dir".into()))
        .filter(|v| !v.is_null())
        .map(resolve)
        .transpose()?;
    let external = match config.get(&Yaml::String("external_dirs".into())) {
        Some(value) => value
            .as_vec()
            .ok_or_else(invalid)?
            .iter()
            .map(resolve)
            .collect::<io::Result<Vec<_>>>()?,
        None => vec![],
    };
    let mut existing = None;
    for root in &external {
        if profile
            .walk(root, false)
            .is_ok_and(|(_, opened)| opened.is_some())
        {
            existing = Some(root);
            break;
        }
    }
    let selected = create
        .as_ref()
        .or_else(|| external.iter().find(|root| root.as_path() == shared))
        .or(existing)
        .unwrap_or(&native);
    // An override must not shadow another configured copy of Mesh.
    for root in std::iter::once(&native)
        .chain(create.iter())
        .chain(&external)
    {
        if root == selected {
            continue;
        }
        let (_, duplicate) = profile.walk(&root.join("mesh"), false)?;
        if let Some(dir) = duplicate
            && entry_bytes(&dir, SKILL, true)?.is_some()
        {
            return Err(invalid());
        }
    }
    Ok(selected.clone())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Artifact {
    binding: Binding,
    body: Vec<u8>,
    sha256: String,
}

impl Artifact {
    fn new(binding: &Binding, profile: &Profile) -> io::Result<Self> {
        let body = binding.body(profile)?;
        Ok(Self {
            binding: binding.clone(),
            sha256: digest(&body),
            body,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Owned {
    group: Group,
    current: Artifact,
    previous: Option<Artifact>,
    readers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Change {
    path: PathBuf,
    group: Group,
    before: Option<Owned>,
    after: Option<Owned>,
    parents: Vec<Pin>,
}

const HANDOFF_STAGE: &CStr = c".mesh-stage-managed-handoff";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Handoff(Vec<Change>);

impl Handoff {
    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(|change| change.path.as_path())
    }

    pub(super) fn review(
        profile: &Profile,
        storage: Option<&File>,
        old: &Binding,
        new: &Binding,
        template: &str,
    ) -> io::Result<Self> {
        let state = read_state(storage)?;
        if state.pending.is_some() {
            return Err(invalid());
        }
        let mut changes = Vec::new();
        for (path, owned) in state.owned {
            let storage = storage.ok_or_else(invalid)?;
            if owned.current.binding != *old || path.file_name() != Some("SKILL.md".as_ref()) {
                return Err(invalid());
            }
            old.check_receipt(storage)?;
            let (parents, dir) = profile.walk(path.parent().ok_or_else(invalid)?, false)?;
            let dir = dir.ok_or_else(invalid)?;
            if entry_bytes(&dir, SKILL, true)?.as_ref() != Some(&owned.current.body)
                || entry_bytes(&dir, HANDOFF_STAGE, true)?.is_some()
            {
                return Err(invalid());
            }
            let mut after = owned.clone();
            after.previous = Some(owned.current.clone());
            let body = new.render_body(profile, template)?;
            after.current = Artifact {
                binding: new.clone(),
                sha256: digest(&body),
                body,
            };
            changes.push(Change {
                path,
                group: owned.group,
                before: Some(owned),
                after: Some(after),
                parents,
            });
        }
        Ok(Self(changes))
    }

    pub(super) fn validate(&self, profile: &Profile, storage: Option<&File>) -> io::Result<()> {
        let state = read_state(storage)?;
        if state.pending.is_some() || state.owned.len() != self.0.len() {
            return Err(invalid());
        }
        for change in &self.0 {
            let before = change.before.as_ref().ok_or_else(invalid)?;
            let after = change.after.as_ref().ok_or_else(invalid)?;
            let owned = state.owned.get(&change.path).ok_or_else(invalid)?;
            let (parents, dir) = profile.walk(change.path.parent().ok_or_else(invalid)?, false)?;
            if parents != change.parents || (owned != before && owned != after) {
                return Err(invalid());
            }
            let dir = dir.ok_or_else(invalid)?;
            let current = entry_bytes(&dir, SKILL, true)?;
            let stage = entry_bytes(&dir, HANDOFF_STAGE, true)?;
            let retained_matches =
                |bytes: &Vec<u8>| bytes == &before.current.body || bytes == &after.current.body;
            if !current.as_ref().is_some_and(retained_matches)
                || stage.as_ref().is_some_and(|bytes| !retained_matches(bytes))
            {
                return Err(invalid());
            }
            owned
                .current
                .binding
                .check_receipt(storage.ok_or_else(invalid)?)?;
        }
        Ok(())
    }

    pub(super) fn apply(&self, profile: &Profile, storage: &File) -> io::Result<()> {
        self.validate(profile, Some(storage))?;
        if self.0.is_empty() {
            return Ok(());
        }
        let mut state = read_state(Some(storage))?;
        for change in &self.0 {
            let after = change.after.as_ref().ok_or_else(invalid)?;
            after.current.binding.install_receipt(storage)?;
            publish(profile, change, HANDOFF_STAGE)?;
            state.owned.insert(change.path.clone(), after.clone());
        }
        save_state(storage, &state)
    }

    pub(super) fn validate_applied(&self, profile: &Profile, storage: &File) -> io::Result<()> {
        let state = read_state(Some(storage))?;
        if state.pending.is_some() || state.owned.len() != self.0.len() {
            return Err(invalid());
        }
        for change in &self.0 {
            let after = change.after.as_ref().ok_or_else(invalid)?;
            let (parents, dir) = profile.walk(change.path.parent().ok_or_else(invalid)?, false)?;
            let dir = dir.ok_or_else(invalid)?;
            if parents != change.parents
                || state.owned.get(&change.path) != Some(after)
                || entry_bytes(&dir, SKILL, true)?.as_ref() != Some(&after.current.body)
                || entry_bytes(&dir, HANDOFF_STAGE, true)?.is_some()
            {
                return Err(invalid());
            }
            after.current.binding.check_receipt(storage)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct Pending {
    request: String,
    key: String,
    changes: Vec<Change>,
    saved: Option<SavedApproval>,
}

#[derive(Serialize, Deserialize)]
struct SavedApproval {
    id: String,
    revision: String,
    key: String,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    owned: BTreeMap<PathBuf, Owned>,
    completed: BTreeMap<String, String>,
    pending: Option<Pending>,
}

fn read_state(dir: Option<&File>) -> io::Result<State> {
    match dir
        .map(|dir| entry_bytes(dir, STATE, true))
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
    let mut current = None;
    for owned in state.owned.into_values() {
        let binding = owned.current.binding;
        if current.as_ref().is_some_and(|loaded| *loaded != binding) {
            return Err(invalid());
        }
        binding.check_receipt(storage.ok_or_else(invalid)?)?;
        current = Some(binding);
    }
    Ok(current)
}

fn save_state(dir: &File, state: &State) -> io::Result<()> {
    save_json(dir, STATE, state)
}

pub(super) fn save_json(dir: &File, name: &CStr, value: &impl Serialize) -> io::Result<()> {
    // Use a random exclusive file. A process interruption can leave an inert file
    // in the private directory, but never a partially published state document.
    let staged = CString::new(format!("state-stage-{}", random_tag()?))?;
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX {
        return Err(invalid());
    }
    write_new(dir, &staged, &bytes)?;
    // SAFETY: Names and the open directory descriptor remain valid for the call.
    if unsafe {
        libc::renameat(
            dir.as_raw_fd(),
            staged.as_ptr(),
            dir.as_raw_fd(),
            name.as_ptr(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    dir.sync_all()
}

pub(super) fn random_tag() -> io::Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(digest(bytes))
}

pub(super) fn lock(dir: &File) -> io::Result<File> {
    let file = open_at(dir, c"lock", libc::O_RDWR | libc::O_CREAT, 0o600)?;
    if !owned_file(&file.metadata()?, true) {
        return Err(invalid());
    }
    // SAFETY: file owns the live lock descriptor. Closing releases only this lock.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[derive(Serialize)]
struct Outcome {
    target: Target,
    paths_to_create: Vec<PathBuf>,
    owned_readers: Vec<String>,
    state: &'static str,
    files_present: bool,
    discovery_verified: bool,
    command_verified: bool,
}

struct Plan {
    revision: String,
    changes: Vec<Change>,
    outcomes: Vec<Outcome>,
    blocked: bool,
}

fn plan(
    profile: &Profile,
    state: &State,
    action: Action,
    group: Option<Group>,
    binding: Option<&Binding>,
    inventory_only: bool,
) -> io::Result<Plan> {
    let mut targets = targets(profile);
    if action != Action::Install {
        for (path, owned) in &state.owned {
            let path = path.parent().and_then(Path::parent).ok_or_else(invalid)?;
            if !targets.iter().any(|t| t.path.as_deref() == Some(path)) {
                targets.push(Target {
                    group: owned.group,
                    readers: vec![],
                    possible_readers: vec![],
                    path: Some(path.into()),
                    issue: None,
                });
            }
        }
    }
    let mut changes = vec![];
    let mut outcomes = vec![];
    let mut blocked = false;
    for target in targets.into_iter().filter(|target| {
        group.is_none_or(|group| {
            target.group == group
                || (group == Group::Hermes && target.readers.contains(&"hermes"))
                || (group == Group::Claude && target.possible_readers.contains(&"claude"))
        })
    }) {
        let mut outcome = Outcome {
            target,
            paths_to_create: vec![],
            owned_readers: vec![],
            state: "absent",
            files_present: false,
            discovery_verified: false,
            command_verified: false,
        };
        if let Some(issue) = outcome.target.issue {
            outcome.state = issue;
            blocked = true;
        } else if let Some(root) = &outcome.target.path {
            let parent = root.join("mesh");
            let path = parent.join("SKILL.md");
            let before = state.owned.get(&path).cloned();
            if let Some(owned) = &before {
                outcome.owned_readers = owned.readers.clone();
            }
            if !outcome.target.readers.is_empty() || before.is_some() {
                let scanned = profile.walk(&parent, false).and_then(|(pins, dir)| {
                    let bytes = dir
                        .as_ref()
                        .map(|dir| entry_bytes(dir, SKILL, true))
                        .transpose()?
                        .flatten();
                    if action == Action::Install
                        && before.is_none()
                        && bytes.is_none()
                        && (dir.is_some() && std::fs::read_dir(&parent)?.next().is_some()
                            || std::fs::symlink_metadata(root.join("mesh.md")).is_ok())
                    {
                        return Err(invalid());
                    }
                    Ok((pins, bytes))
                });
                match scanned {
                    Ok((pins, bytes)) => {
                        outcome.files_present = bytes.is_some();
                        if action == Action::Uninstall
                            && let Some(requested) = group
                            && let Some(owned) = &before
                            && requested != Group::Shared
                            && (requested != outcome.target.group || requested != owned.group)
                        {
                            outcome.state = "shared_group_required";
                            blocked = true;
                            outcomes.push(outcome);
                            continue;
                        }
                        let owned = before.as_ref().map(|owned| &owned.current.body);
                        if bytes.as_ref() != owned
                            || before.as_ref().is_some_and(|owned| {
                                bytes
                                    .as_ref()
                                    .is_some_and(|bytes| digest(bytes) != owned.current.sha256)
                            })
                        {
                            outcome.state = if before.is_some() {
                                "edited_or_missing"
                            } else {
                                "foreign_skill"
                            };
                            blocked = true;
                        } else {
                            outcome.state = if before.is_some() {
                                "installed"
                            } else {
                                "available"
                            };
                            let after = match action {
                                Action::Install if !outcome.target.readers.is_empty() => {
                                    if let Some(binding) = binding {
                                        let current = Artifact::new(binding, profile)?;
                                        let previous = before.as_ref().and_then(|old| {
                                            if old.current == current {
                                                old.previous.clone()
                                            } else {
                                                Some(old.current.clone())
                                            }
                                        });
                                        let mut readers = outcome
                                            .target
                                            .readers
                                            .iter()
                                            .map(|reader| (*reader).to_owned())
                                            .chain(outcome.owned_readers.iter().cloned())
                                            .collect::<Vec<_>>();
                                        readers.sort_unstable();
                                        readers.dedup();
                                        Some(Owned {
                                            group: outcome.target.group,
                                            current,
                                            previous,
                                            readers,
                                        })
                                    } else {
                                        before.clone()
                                    }
                                }
                                Action::Install => before.clone(),
                                Action::Rollback => before.clone().and_then(|old| {
                                    old.previous.map(|current| Owned {
                                        current,
                                        previous: Some(old.current),
                                        ..old
                                    })
                                }),
                                Action::Uninstall => None,
                            };
                            if !inventory_only
                                && action == Action::Rollback
                                && before.is_some()
                                && after.is_none()
                            {
                                outcome.state = "no_prior_owned_skill";
                                blocked = true;
                            } else if !inventory_only && after != before {
                                if after.is_some() && bytes.is_none() {
                                    let mut creation = parent.clone();
                                    let missing = parent
                                        .strip_prefix(&profile.home)
                                        .map_err(|_| invalid())?
                                        .components()
                                        .count()
                                        + 1
                                        - pins.len();
                                    for _ in 0..missing {
                                        outcome.paths_to_create.push(creation.clone());
                                        creation.pop();
                                    }
                                    outcome.paths_to_create.reverse();
                                }
                                outcome.state = match action {
                                    Action::Uninstall => "remove",
                                    Action::Rollback => "restore",
                                    Action::Install if bytes.is_some() => "update",
                                    Action::Install => "install",
                                };
                                changes.push(Change {
                                    path,
                                    group: outcome.target.group,
                                    before,
                                    after,
                                    parents: pins,
                                });
                            }
                        }
                    }
                    Err(_) => {
                        outcome.state = "unsafe_location";
                        blocked = true;
                    }
                }
            }
        }
        outcomes.push(outcome);
    }
    let revision = digest(serde_json::to_vec(&(
        uid(),
        &profile.home,
        action,
        group,
        binding,
        &outcomes,
        &changes,
    ))?);
    Ok(Plan {
        revision,
        changes,
        outcomes,
        blocked,
    })
}

pub(crate) fn inventory() -> Value {
    let inspection = || {
        let profile = Profile::current()?;
        let state = read_state(profile.storage(false)?.as_ref())?;
        let plan = plan(&profile, &state, Action::Install, None, None, true)?;
        Ok::<_, io::Error>(
            json!({"state": "inspected", "targets": plan.outcomes, "interrupted": state.pending.is_some()}),
        )
    };
    inspection().unwrap_or_else(|_| json!({"state": "unavailable"}))
}

fn now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(io::Error::other)
}

fn preview_id(expires: u64, revision: &str) -> String {
    format!("{expires}.{}", digest(format!("{expires}:{revision}")))
}

fn preview(
    profile: &Profile,
    action: Action,
    group: Option<Group>,
    binding: Option<Binding>,
) -> io::Result<Record> {
    let state = read_state(profile.storage(false)?.as_ref())?;
    let plan = plan(profile, &state, action, group, binding.as_ref(), false)?;
    let expires = now()? + 600;
    let blocking = if state.pending.is_some() {
        Some("interrupted_skill_operation")
    } else if plan.blocked {
        Some("skill_target_blocked")
    } else if binding.is_none() {
        Some("unverified_skill_package")
    } else {
        None
    };
    let preview = blocking
        .is_none()
        .then(|| preview_id(expires, &plan.revision));
    let mut human =
        String::from("Mesh skill preview. Fresh session discovery and command use are unverified.");
    for outcome in &plan.outcomes {
        use std::fmt::Write as _;
        let _ = write!(
            human,
            "\n{:?}: {} ({})",
            outcome.target.group,
            outcome.state,
            outcome.target.possible_readers.join(", ")
        );
        if let Some(path) = &outcome.target.path {
            let _ = write!(human, " {}", path.join("mesh/SKILL.md").display());
        }
        for directory in &outcome.paths_to_create {
            let _ = write!(human, "\n  Create {}", directory.display());
        }
    }
    use std::fmt::Write as _;
    if let Some(preview) = &preview {
        let _ = write!(
            human,
            "\nTo approve, repeat the same action and target with --preview {preview} --revision {} --idempotency-key KEY --approve.",
            plan.revision
        );
    } else if let Some(blocking) = blocking {
        let _ = write!(
            human,
            "\nBlocked ({blocking}). Inspect the affected harness and signed package."
        );
    }
    Ok(Record {
        kind: "install",
        data: json!({"stage": "skills_preview", "action": action, "targets": plan.outcomes, "preview_id": preview, "revision": plan.revision, "expires_at_unix": preview.as_ref().map(|_| expires), "blocking_code": blocking, "next_action": if preview.is_some() { "approve_or_skip" } else { "inspect_skill_installation" }}),
        human,
        exit: 0,
    })
}

fn apply(
    profile: &Profile,
    action: Action,
    group: Option<Group>,
    binding: Binding,
    approval: Approval<'_>,
    verify: impl Fn(&Binding) -> io::Result<()>,
) -> io::Result<Record> {
    apply_approved(profile, action, group, binding, (approval, false), verify)
}

fn apply_approved(
    profile: &Profile,
    action: Action,
    group: Option<Group>,
    binding: Binding,
    ((id, revision, key), interactive): (Approval<'_>, bool),
    verify: impl Fn(&Binding) -> io::Result<()>,
) -> io::Result<Record> {
    let stale = || io::Error::from(io::ErrorKind::TimedOut);
    let conflict = || io::Error::from(io::ErrorKind::AlreadyExists);
    let expires: u64 = id
        .split_once('.')
        .and_then(|(expires, _)| expires.parse().ok())
        .ok_or_else(stale)?;
    if preview_id(expires, revision) != id {
        return Err(stale());
    }
    let saved = interactive.then(|| SavedApproval {
        id: id.into(),
        revision: revision.into(),
        key: key.into(),
    });
    let key = digest(key);
    let request = digest(serde_json::to_vec(&(
        action, group, id, revision, &binding,
    ))?);
    let validate = |state: &State| -> io::Result<Plan> {
        if expires < now()? || expires > now()? + 600 {
            return Err(stale());
        }
        let current = plan(profile, state, action, group, Some(&binding), false)?;
        if current.revision != revision || current.blocked {
            return Err(stale());
        }
        Ok(current)
    };
    let initial = read_state(profile.storage(false)?.as_ref())?;
    if initial.pending.is_none() && !initial.completed.contains_key(&key) {
        validate(&initial)?;
    }
    let storage = profile.storage(true)?.ok_or_else(invalid)?;
    let _exclusion = lock(&storage)?;
    let mut state = read_state(Some(&storage))?;
    if let Some(done) = state.completed.get(&key) {
        if done != &request {
            return Err(conflict());
        }
        return Ok(completed(action, true));
    }
    let changes = match &state.pending {
        Some(pending) if pending.key == key && pending.request == request => {
            pending.changes.clone()
        }
        Some(_) => return Err(conflict()),
        None => {
            let plan = validate(&state)?;
            verify(&binding)?;
            for target in &plan.changes {
                if let Some(after) = &target.after {
                    if after.current.binding.team != binding.team {
                        return Err(invalid());
                    }
                    if after.current.binding != binding {
                        verify(&after.current.binding)?;
                    }
                }
            }
            state.pending = Some(Pending {
                request: request.clone(),
                key: key.clone(),
                changes: plan.changes.clone(),
                saved,
            });
            save_state(&storage, &state)?;
            plan.changes
        }
    };
    let stage = CString::new(format!(".mesh-stage-{key}"))?;
    verify(&binding)?;
    for change in &changes {
        if let Some(after) = &change.after {
            if after.current.binding.team != binding.team {
                return Err(invalid());
            }
            verify(&after.current.binding)?;
            after.current.binding.install_receipt(&storage)?;
        }
        publish(profile, change, &stage)?;
    }
    for change in changes {
        if let Some(after) = change.after {
            state.owned.insert(change.path, after);
        } else {
            state.owned.remove(&change.path);
        }
    }
    state.completed.insert(key, request);
    state.pending = None;
    save_state(&storage, &state)?;
    Ok(completed(action, false))
}

fn completed(action: Action, replayed: bool) -> Record {
    Record { kind: "install", data: json!({"stage": "skills_complete", "action": action, "replayed": replayed, "discovery_verified": false, "command_verified": false}), human: "Mesh skill operation completed. Fresh session discovery and command use are unverified.".into(), exit: 0 }
}

fn atomic_new(dir: &File, name: &CStr, bytes: &[u8]) -> io::Result<()> {
    let temp = CString::new(format!(".mesh-write-{}", random_tag()?))?;
    write_new(dir, &temp, bytes)?;
    let result = move_at(dir, &temp, name, false);
    if result.is_err() {
        let _ = unlink_at(dir, &temp);
    }
    result
}

fn publish(profile: &Profile, change: &Change, stage: &CStr) -> io::Result<()> {
    let parent = change.path.parent().ok_or_else(invalid)?;
    let (observed, _) = profile.walk(parent, false)?;
    if !observed.starts_with(&change.parents) {
        return Err(invalid());
    }
    let (pins, dir) = profile.walk(parent, change.after.is_some())?;
    if !pins.starts_with(&change.parents) {
        return Err(invalid());
    }
    let dir = dir.ok_or_else(invalid)?;
    let current = entry_bytes(&dir, SKILL, true)?;
    let staged = entry_bytes(&dir, stage, true)?;
    let before = change.before.as_ref().map(|old| &old.current.body);
    let after = change.after.as_ref().map(|new| &new.current.body);
    if current.as_ref() == after {
        // The operation may have reached disk before its final state write.
        if staged.is_some() {
            if staged.as_ref() != before && staged.as_ref() != after {
                return Err(invalid());
            }
            unlink_at(&dir, stage)?;
        }
        return Ok(());
    }
    if current.as_ref() != before || (staged.is_some() && staged.as_ref() != after) {
        return Err(invalid());
    }
    if let Some(bytes) = after
        && staged.is_none()
    {
        atomic_new(&dir, stage, bytes)?;
    }
    let (observed, _) = profile.walk(parent, false)?;
    if observed != pins {
        return Err(invalid());
    }
    match (before, after) {
        (None, Some(_)) => move_at(&dir, stage, SKILL, false)?,
        (Some(_), next) => {
            if next.is_some() {
                move_at(&dir, stage, SKILL, true)?;
            } else {
                move_at(&dir, SKILL, stage, false)?;
            }
            match entry_bytes(&dir, stage, true) {
                Ok(displaced) if displaced.as_ref() == before => unlink_at(&dir, stage)?,
                _ => {
                    // A racing replacement belongs to its writer. If reversing
                    // fails, keep both names for the interrupted operation.
                    let _ = move_at(&dir, stage, SKILL, next.is_some());
                    return Err(invalid());
                }
            }
        }
        (None, None) => {}
    }
    let (observed, _) = profile.walk(parent, false)?;
    if observed != pins || entry_bytes(&dir, SKILL, true)?.as_ref() != after {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn fixture_owned(profile: &Profile, binding: &Binding) -> PathBuf {
    let storage = profile.storage(true).unwrap().unwrap();
    binding.install_receipt(&storage).unwrap();
    let path = profile.home.join(".agents/skills/mesh/SKILL.md");
    let (_, parent) = profile.walk(path.parent().unwrap(), true).unwrap();
    let current = Artifact::new(binding, profile).unwrap();
    write_new(&parent.unwrap(), SKILL, &current.body).unwrap();
    save_state(
        &storage,
        &State {
            owned: BTreeMap::from([(
                path.clone(),
                Owned {
                    group: Group::Shared,
                    current,
                    previous: None,
                    readers: vec![String::from("Codex")],
                },
            )]),
            ..State::default()
        },
    )
    .unwrap();
    path
}

#[cfg(test)]
fn verify_skill_resources(cli: &Path) -> io::Result<()> {
    if skill_template(cli, env!("CARGO_PKG_VERSION"))? != TEMPLATE {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;
