use std::{
    ffi::CString,
    fs::File,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigAvailability {
    Hidden,
    Available,
    Unavailable,
}
#[derive(Debug)]
pub struct ConfigUnavailable;

pub struct PreviewConfig {
    path: Option<PathBuf>,
    availability: ConfigAvailability,
}

impl PreviewConfig {
    pub fn hidden() -> Self {
        Self {
            path: None,
            availability: ConfigAvailability::Hidden,
        }
    }
    pub fn from_launch(
        runtime: &Path,
        preview_runtime: Option<&Path>,
        preview_registry: Option<&Path>,
    ) -> Self {
        let (Some(pair_runtime), Some(registry)) = (preview_runtime, preview_registry) else {
            return Self::hidden();
        };
        if !canonical_directory(pair_runtime)
            || std::fs::canonicalize(runtime).ok().as_deref() != Some(pair_runtime)
        {
            return Self::hidden();
        }
        let valid = validate_registry(registry, unsafe { libc::geteuid() });
        Self {
            path: Some(registry.to_owned()),
            availability: if valid {
                ConfigAvailability::Available
            } else {
                ConfigAvailability::Unavailable
            },
        }
    }
    pub fn availability(&self) -> ConfigAvailability {
        self.availability
    }
    pub fn reveal(&mut self, handoff: impl FnOnce(&Path)) -> Result<(), ConfigUnavailable> {
        if self.availability != ConfigAvailability::Available {
            return Err(ConfigUnavailable);
        }
        let path = self.path.as_deref().ok_or(ConfigUnavailable)?;
        if !validate_registry(path, unsafe { libc::geteuid() }) {
            self.availability = ConfigAvailability::Unavailable;
            return Err(ConfigUnavailable);
        }
        handoff(path);
        Ok(())
    }
}

// Open each component relative to an already verified directory descriptor. Reject
// lexical aliases as well as symlinks, so the authorized path is canonical.
fn open_path(path: &Path, leaf_directory: bool) -> Option<(File, Option<File>)> {
    if !path.is_absolute() {
        return None;
    }
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let names: Vec<_> = components
        .map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect::<Option<_>>()?;
    if names.is_empty()
        || path.as_os_str()
            != Path::new("/")
                .join(names.iter().collect::<PathBuf>())
                .as_os_str()
    {
        return None;
    }
    let root = CString::new("/").ok()?;
    let fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return None;
    }
    let mut current = unsafe { File::from_raw_fd(fd) };
    for (index, name) in names.iter().enumerate() {
        let last = index + 1 == names.len();
        let name = CString::new(name.as_bytes()).ok()?;
        let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        if !last || leaf_directory {
            flags |= libc::O_DIRECTORY;
        }
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return None;
        }
        let next = unsafe { File::from_raw_fd(fd) };
        if last {
            return Some((next, Some(current)));
        }
        current = next;
    }
    None
}
fn canonical_directory(path: &Path) -> bool {
    open_path(path, true).is_some()
        && std::fs::canonicalize(path)
            .ok()
            .is_some_and(|p| p.as_os_str() == path.as_os_str())
}
fn validate_registry(path: &Path, uid: u32) -> bool {
    let Some((file, Some(parent))) = open_path(path, false) else {
        return false;
    };
    let (Ok(file), Ok(parent)) = (file.metadata(), parent.metadata()) else {
        return false;
    };
    std::fs::canonicalize(path)
        .ok()
        .is_some_and(|p| p.as_os_str() == path.as_os_str())
        && parent.is_dir()
        && parent.uid() == uid
        && parent.mode() & 0o7777 == 0o700
        && file.is_file()
        && file.uid() == uid
        && file.mode() & 0o7777 == 0o600
        && file.nlink() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    struct Fixture {
        _temp: tempfile::TempDir,
        runtime: PathBuf,
        registry: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let runtime = root.join("runtime");
            let dir = root.join("config");
            fs::create_dir(&runtime).unwrap();
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
            let registry = dir.join("registry #.toml");
            fs::write(&registry, b"private").unwrap();
            fs::set_permissions(&registry, fs::Permissions::from_mode(0o600)).unwrap();
            Self {
                _temp: temp,
                runtime,
                registry,
            }
        }
        fn config(&self) -> PreviewConfig {
            PreviewConfig::from_launch(&self.runtime, Some(&self.runtime), Some(&self.registry))
        }
    }
    #[test]
    fn preview_pair_authorizes_only_matching_runtime() {
        let f = Fixture::new();
        assert_eq!(
            PreviewConfig::from_launch(&f.runtime, None, None).availability(),
            ConfigAvailability::Hidden
        );
        assert_eq!(
            PreviewConfig::from_launch(&f.runtime, Some(&f.runtime), None).availability(),
            ConfigAvailability::Hidden
        );
        assert_eq!(
            PreviewConfig::from_launch(&f.runtime, None, Some(&f.registry)).availability(),
            ConfigAvailability::Hidden
        );
        assert_eq!(
            PreviewConfig::from_launch(Path::new("/"), Some(&f.runtime), Some(&f.registry))
                .availability(),
            ConfigAvailability::Hidden
        );
        let mut c = f.config();
        assert_eq!(c.availability(), ConfigAvailability::Available);
        c.reveal(|p| assert_eq!(p, f.registry)).unwrap();
    }
    #[test]
    fn rejects_unsafe_registry_objects() {
        let f = Fixture::new();
        let uid = unsafe { libc::geteuid() };
        assert!(!validate_registry(&f.registry, uid.wrapping_add(1)));
        let check = |path: &Path| {
            let mut c = PreviewConfig::from_launch(&f.runtime, Some(&f.runtime), Some(path));
            let mut called = false;
            assert_eq!(c.availability(), ConfigAvailability::Unavailable);
            assert!(c.reveal(|_| called = true).is_err());
            assert!(!called);
        };
        check(&f.registry.with_file_name("REGISTRY #.TOML"));
        check(Path::new("relative"));
        check(&f.registry.with_file_name("missing"));
        let link = f.registry.with_file_name("link");
        symlink(&f.registry, &link).unwrap();
        check(&link);
        let parent_link = f.registry.parent().unwrap().with_file_name("config-link");
        symlink(f.registry.parent().unwrap(), &parent_link).unwrap();
        check(&parent_link.join(f.registry.file_name().unwrap()));
        let hard = f.registry.with_file_name("hard");
        fs::hard_link(&f.registry, &hard).unwrap();
        check(&f.registry);
        fs::remove_file(hard).unwrap();
        check(f.registry.parent().unwrap());
        fs::set_permissions(&f.registry, fs::Permissions::from_mode(0o644)).unwrap();
        check(&f.registry);
        fs::set_permissions(&f.registry, fs::Permissions::from_mode(0o0)).unwrap();
        check(&f.registry);
        fs::set_permissions(&f.registry, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(
            f.registry.parent().unwrap(),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        check(&f.registry);
    }
    #[test]
    fn reveal_revalidates_and_accepts_a_safe_atomic_replacement() {
        let f = Fixture::new();
        let mut c = f.config();
        c.reveal(|p| assert_eq!(p, f.registry)).unwrap();
        let replacement = f.registry.with_file_name("replacement");
        fs::write(&replacement, b"new").unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(&replacement, &f.registry).unwrap();
        let mut calls = Vec::new();
        c.reveal(|p| calls.push(p.to_owned())).unwrap();
        assert_eq!(calls, vec![f.registry.clone()]);
        fs::remove_file(&f.registry).unwrap();
        symlink("missing", &f.registry).unwrap();
        assert!(c.reveal(|_| panic!("unsafe handoff")).is_err());
        assert_eq!(c.availability(), ConfigAvailability::Unavailable);
        fs::remove_file(&f.registry).unwrap();
        fs::write(&f.registry, b"repaired").unwrap();
        fs::set_permissions(&f.registry, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(c.reveal(|_| panic!("handoff after failure")).is_err());
        let f = Fixture::new();
        let mut c = f.config();
        fs::set_permissions(&f.registry, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(c.reveal(|_| panic!("unsafe handoff")).is_err());
        let f = Fixture::new();
        let mut c = f.config();
        let parent = f.registry.parent().unwrap();
        let moved = parent.with_file_name("moved");
        fs::rename(parent, &moved).unwrap();
        symlink(&moved, parent).unwrap();
        assert!(c.reveal(|_| panic!("unsafe handoff")).is_err());
    }
}
