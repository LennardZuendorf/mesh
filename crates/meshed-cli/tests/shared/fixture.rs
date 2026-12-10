use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

pub fn assert_status(out: &Output, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn assert_overlap(out: &str) {
    let lower = out.to_lowercase();
    assert!(
        lower.contains("overlap")
            || lower.lines().any(|line| line
                .split_once("staged")
                .is_some_and(|(_, rest)| rest.contains("unstaged"))),
        "{out}"
    );
}

pub fn hook(path: &Path, script: &str) {
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

pub fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

pub fn files_under(root: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, entries: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            entries.push(path.strip_prefix(root).unwrap().to_owned());
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, entries);
            }
        }
    }
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries.sort();
    entries
}

pub struct Fixture {
    _temp: tempfile::TempDir,
    pub dir: PathBuf,
    pub repo: PathBuf,
    pub config: Value,
}

impl Fixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let repo = dir.join("work");
        fs::create_dir(dir.join("home")).unwrap();
        fs::create_dir(&repo).unwrap();
        let mut f = Self {
            _temp: temp,
            dir,
            repo,
            config: Value::Null,
        };
        f.git(&f.repo, &["init", "-b", "main"]);
        f.configure_writer(&f.repo);
        fs::write(f.repo.join(".gitignore"), ".env\nignored/\n").unwrap();
        fs::write(f.repo.join("tracked.txt"), "before\n").unwrap();
        fs::write(f.repo.join("delete.txt"), "delete me\n").unwrap();
        f.git(&f.repo, &["add", "."]);
        f.git(&f.repo, &["commit", "-m", "chore: initial"]);
        let mut remotes = Vec::new();
        for name in ["origin", "mirror"] {
            let remote = f.dir.join(format!("{name}.git"));
            f.git(
                &f.dir,
                &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
            );
            f.git(&f.repo, &["remote", "add", name, remote.to_str().unwrap()]);
            f.git(&f.repo, &["push", name, "main"]);
            remotes.push(json!({"name": name, "url": remote}));
        }
        f.config = json!({"version":1,"repos":[{"id":"brain","path":f.repo,"branch":"main","commitMessage":"chore(sync): save changes","remotes":remotes}]});
        f.save();
        f
    }

    pub fn configure_writer(&self, repo: &Path) {
        for (k, v) in [
            ("user.name", "Fixture"),
            ("user.email", "fixture@example.test"),
            ("commit.gpgsign", "false"),
            ("gc.auto", "0"),
            ("maintenance.auto", "false"),
        ] {
            self.git(repo, &["config", k, v]);
        }
    }

    pub fn save(&self) {
        fs::write(
            self.dir.join("repos.json"),
            serde_json::to_vec(&self.config).unwrap(),
        )
        .unwrap();
    }

    fn command(&self, program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("HOME", self.dir.join("home"))
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(&self.dir);
        cmd
    }

    pub fn git_output(&self, repo: &Path, args: &[&str]) -> Output {
        self.command("/usr/bin/git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap()
    }

    pub fn git(&self, repo: &Path, args: &[&str]) -> String {
        let out = self.git_output(repo, args);
        assert_status(&out, 0);
        text(&out.stdout)
            .strip_suffix('\n')
            .unwrap_or(text(&out.stdout))
            .to_owned()
    }

    pub fn head(&self) -> String {
        self.git(&self.repo, &["rev-parse", "HEAD"])
    }
    pub fn remote_head(&self, name: &str) -> String {
        self.git(
            &self.dir.join(format!("{name}.git")),
            &["rev-parse", "main"],
        )
    }
    pub fn remote_heads(&self) -> [String; 2] {
        [self.remote_head("origin"), self.remote_head("mirror")]
    }
    pub fn all_equal(&self) {
        let head = self.head();
        assert_eq!(self.remote_heads(), [head.clone(), head]);
    }

    pub fn writer(&self, name: &str) -> PathBuf {
        let clone = tempfile::Builder::new()
            .prefix("writer-")
            .tempdir_in(&self.dir)
            .unwrap()
            .keep();
        let remote = self.dir.join(format!("{name}.git"));
        self.git(
            &self.dir,
            &["clone", remote.to_str().unwrap(), clone.to_str().unwrap()],
        );
        self.configure_writer(&clone);
        clone
    }

    pub fn advance(&self, name: &str, files: &[(&str, &str)]) -> String {
        let clone = self.writer(name);
        for &(name, content) in files {
            let path = clone.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        self.git(&clone, &["add", "."]);
        self.git(&clone, &["commit", "-m", &format!("chore: remote {name}")]);
        self.git(&clone, &["push", "origin", "main"]);
        self.git(&clone, &["rev-parse", "HEAD"])
    }

    pub fn invoke(&self, args: &[&str]) -> Output {
        self.invoke_env(args, &[])
    }
    pub fn invoke_env(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let mut command = self.command(env!("CARGO_BIN_EXE_meshed"));
        command
            .arg("--config")
            .arg(self.dir.join("repos.json"))
            .arg("--state-dir")
            .arg(self.dir.join("state"))
            .arg("--log-dir")
            .arg(self.dir.join("logs"))
            .args(args)
            .envs(env.iter().copied());
        // Files prevent descendants inheriting a pipe from blocking the test at EOF.
        let mut stdout = tempfile::tempfile_in(&self.dir).unwrap();
        let mut stderr = tempfile::tempfile_in(&self.dir).unwrap();
        command
            .stdin(Stdio::null())
            .stdout(stdout.try_clone().unwrap())
            .stderr(stderr.try_clone().unwrap())
            .process_group(0);
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if Instant::now() >= deadline {
                // Meshed handles SIGTERM by cancelling and reaping its active Git process group.
                let pgid = -(child.id() as i32);
                unsafe {
                    libc::kill(pgid, libc::SIGTERM);
                }
                let grace = Instant::now() + Duration::from_secs(2);
                while child.try_wait().unwrap().is_none() {
                    if Instant::now() >= grace {
                        unsafe {
                            libc::kill(pgid, libc::SIGKILL);
                        }
                        child.wait().unwrap();
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                panic!("meshed {args:?} exceeded the test timeout");
            }
            thread::sleep(Duration::from_millis(10));
        };
        let read = |file: &mut fs::File| {
            file.seek(SeekFrom::Start(0)).unwrap();
            let mut b = Vec::new();
            file.read_to_end(&mut b).unwrap();
            b
        };
        Output {
            status,
            stdout: read(&mut stdout),
            stderr: read(&mut stderr),
        }
    }
}
