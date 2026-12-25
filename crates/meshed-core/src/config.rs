use serde_json::Value;
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};
#[derive(Debug, Clone)]
pub struct Config {
    pub repos: Vec<Repository>,
    pub command_timeout_seconds: u64,
    pub ssh_auth_sock: Option<String>,
}
#[derive(Debug, Clone)]
pub struct Repository {
    pub id: String,
    pub path: PathBuf,
    pub branch: String,
    pub commit_message: String,
    pub remotes: Vec<Remote>,
    pub groups: Vec<Group>,
}
#[derive(Debug, Clone)]
pub struct Remote {
    pub name: String,
    pub url: String,
}
#[derive(Debug, Clone)]
pub struct Group {
    pub path: String,
    pub commit_message: String,
}
pub type ConfigError = String;
fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a regular file",
        ));
    }
    Ok(f)
}
/// Read through the first excess byte. File metadata can become stale mid-read.
pub fn read_bounded(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let count = limit.checked_add(1).ok_or(io::ErrorKind::InvalidInput)?;
    let mut bytes = Vec::new();
    reader.take(count as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Input exceeds byte limit",
        ));
    }
    Ok(bytes)
}
pub fn read_regular_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    read_bounded(open_regular(path)?, limit)
}
pub fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    open_regular(path)?.read_to_end(&mut b)?;
    Ok(b)
}
fn obj<'a>(
    v: &'a Value,
    allowed: &[&str],
    label: &str,
) -> Result<&'a serde_json::Map<String, Value>, String> {
    let o = v
        .as_object()
        .ok_or_else(|| format!("{label} must be an object"))?;
    for k in o.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(format!("Unknown {label} key: {k}"));
        }
    }
    Ok(o)
}
fn string<'a>(v: Option<&'a Value>, e: &str) -> Result<&'a str, String> {
    v.and_then(Value::as_str).ok_or_else(|| e.to_owned())
}
fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}
fn message(s: &str) -> bool {
    if s.encode_utf16().count() > 50 || s.contains(['\r', '\n']) {
        return false;
    }
    let Some((head, subject)) = s.split_once(": ") else {
        return false;
    };
    if subject.is_empty() {
        return false;
    }
    let head = head.strip_suffix('!').unwrap_or(head);
    let (kind, scope) = match head.split_once('(') {
        Some((a, b)) => (a, Some(b)),
        None => (head, None),
    };
    !kind.is_empty()
        && kind.chars().all(word)
        && scope.is_none_or(|x| {
            x.strip_suffix(')')
                .is_some_and(|x| !x.is_empty() && x.chars().all(|c| word(c) || c == '-'))
        })
}
pub(crate) fn lexical_normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::Normal(x) => out.push(x),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}
pub fn validate_config(v: Value) -> Result<Config, ConfigError> {
    let o = obj(
        &v,
        &["version", "repos", "commandTimeoutSeconds", "sshAuthSock"],
        "config",
    )?;
    let ssh = match o.get("sshAuthSock") {
        None => None,
        Some(v) => {
            let s = string(
                Some(v),
                "sshAuthSock must be an absolute socket path without line breaks",
            )?;
            if !Path::new(s).is_absolute() || s.contains(['\0', '\r', '\n']) {
                return Err(
                    "sshAuthSock must be an absolute socket path without line breaks".into(),
                );
            }
            Some(s.to_owned())
        }
    };
    let rs = o
        .get("repos")
        .and_then(Value::as_array)
        .filter(|r| !r.is_empty())
        .ok_or("Expected version 1 and nonempty repos array")?;
    if o.get("version").and_then(Value::as_f64) != Some(1.0) {
        return Err("Expected version 1 and nonempty repos array".into());
    }
    let timeout = match o.get("commandTimeoutSeconds") {
        None | Some(Value::Null) => 120,
        Some(v) => {
            let x = v
                .as_f64()
                .filter(|x| x.fract() == 0.0 && *x >= 1.0 && *x <= 300.0)
                .ok_or("commandTimeoutSeconds must be an integer from 1 to 300")?;
            x as u64
        }
    };
    let (mut ids, mut paths, mut repos) = (HashSet::new(), HashSet::new(), Vec::new());
    for r in rs {
        repos.push(parse_repo(r, &mut ids, &mut paths)?);
    }
    Ok(Config {
        repos,
        command_timeout_seconds: timeout,
        ssh_auth_sock: ssh,
    })
}
fn parse_repo(
    r: &Value,
    ids: &mut HashSet<String>,
    paths: &mut HashSet<PathBuf>,
) -> Result<Repository, ConfigError> {
    let r = obj(
        r,
        &["id", "path", "branch", "commitMessage", "remotes", "groups"],
        "repository",
    )?;
    let id = string(r.get("id"), "Repository IDs must be unique safe names")?;
    if !id
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        || !ids.insert(id.to_owned())
    {
        return Err("Repository IDs must be unique safe names".into());
    }
    let p = string(
        r.get("path"),
        "Repository paths must be unique absolute paths",
    )?;
    let path = PathBuf::from(p);
    if !path.is_absolute() || p.contains('\0') || !paths.insert(lexical_normalize_path(&path)) {
        return Err("Repository paths must be unique absolute paths".into());
    }
    let branch = string(r.get("branch"), "Invalid branch")?;
    if branch.is_empty() || branch.starts_with('-') || branch == "HEAD" {
        return Err("Invalid branch".into());
    }
    let m = string(r.get("commitMessage"), "Invalid commitMessage")?;
    if !message(m) {
        return Err(
            "commitMessage must be a Conventional Commit subject, at most 50 characters".into(),
        );
    }
    let rr = r
        .get("remotes")
        .and_then(Value::as_array)
        .filter(|x| x.len() == 2)
        .ok_or("Exactly origin and mirror remotes are required")?;
    if !["origin", "mirror"].iter().all(|name| {
        rr.iter()
            .any(|v| v.get("name").and_then(Value::as_str) == Some(name))
    }) {
        return Err("Exactly origin and mirror remotes are required".into());
    }
    let mut remotes = Vec::new();
    for x in rr {
        let x = obj(x, &["name", "url"], "remote")?;
        let name = string(x.get("name"), "Invalid remote name")?;
        let u = string(x.get("url"), "Invalid remote URL")?;
        let scp = u
            .split_once('@')
            .and_then(|(a, b)| b.split_once(':').map(|(b, _)| (a, b)))
            .is_some_and(|(a, b)| {
                !a.is_empty()
                    && !b.is_empty()
                    && a.chars()
                        .chain(b.chars())
                        .all(|c| word(c) || c == '.' || c == '-')
            });
        if u.contains(['\0', '\r', '\n'])
            || !(u.starts_with("https://") || u.starts_with("ssh://") || u.starts_with('/') || scp)
        {
            return Err("Remote URLs must use HTTPS, SSH, or an absolute local path".into());
        }
        if u.starts_with("https://") {
            let url = url::Url::parse(u).map_err(|e| e.to_string())?;
            if !url.username().is_empty() || url.password().is_some() {
                return Err("Do not put credentials in configuration".into());
            }
        }
        remotes.push(Remote {
            name: name.into(),
            url: u.into(),
        });
    }
    let gs = match r.get("groups") {
        None | Some(Value::Null) => &[][..],
        Some(v) => v.as_array().ok_or("groups must be an array")?.as_slice(),
    };
    let (mut groups, mut prefixes) = (Vec::new(), Vec::<String>::new());
    for g in gs {
        let g = obj(g, &["path", "commitMessage"], "group")?;
        let p = string(g.get("path"), "Invalid group path")?;
        if p.is_empty()
            || p.split('/').any(|x| {
                x.is_empty()
                    || x == "."
                    || x == ".."
                    || !x.chars().all(|c| word(c) || c == '.' || c == '-')
            })
        {
            return Err("Group path must be a relative directory without dot segments".into());
        }
        if prefixes
            .iter()
            .any(|x| x == p || x.starts_with(&format!("{p}/")) || p.starts_with(&format!("{x}/")))
        {
            return Err("Group paths must not overlap".into());
        }
        prefixes.push(p.into());
        let m = string(g.get("commitMessage"), "Invalid commitMessage")?;
        if !message(m) {
            return Err(
                "commitMessage must be a Conventional Commit subject, at most 50 characters".into(),
            );
        }
        groups.push(Group {
            path: p.into(),
            commit_message: m.into(),
        });
    }
    Ok(Repository {
        id: id.into(),
        path,
        branch: branch.into(),
        commit_message: m.into(),
        remotes,
        groups,
    })
}
pub fn render_launch_agent(
    executable: &Path,
    config_path: &Path,
    state_dir: &Path,
    log_dir: &Path,
    config: &Config,
) -> String {
    fn xml(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }
    let args = [
        executable.to_string_lossy().into_owned(),
        "--config".into(),
        config_path.to_string_lossy().into_owned(),
        "--state-dir".into(),
        state_dir.to_string_lossy().into_owned(),
        "--log-dir".into(),
        log_dir.to_string_lossy().into_owned(),
    ];
    let args = args
        .iter()
        .map(|a| format!("<string>{}</string>", xml(a)))
        .collect::<String>();
    let env=config.ssh_auth_sock.as_ref().map(|s|format!("<key>EnvironmentVariables</key><dict><key>SSH_AUTH_SOCK</key><string>{}</string></dict>\n",xml(s))).unwrap_or_default();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>com.lennarddib.repo-sync</string>\n<key>ProgramArguments</key><array>{args}</array>\n{env}<key>StartInterval</key><integer>900</integer>\n<key>RunAtLoad</key><true/>\n<key>ProcessType</key><string>Background</string>\n<key>StandardOutPath</key><string>{}</string>\n<key>StandardErrorPath</key><string>{}</string>\n</dict></plist>\n",
        xml(&log_dir.join("scheduler.log").to_string_lossy()),
        xml(&log_dir.join("scheduler-error.log").to_string_lossy())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    fn valid() -> Value {
        json!({"version":1,"repos":[{"id":"brain","path":"/tmp/work","branch":"main","commitMessage":"chore(sync): save changes","remotes":[{"name":"origin","url":"/tmp/a"},{"name":"mirror","url":"/tmp/b"}],"groups":[{"path":"a/b","commitMessage":"chore: save"}]}]})
    }
    #[test]
    fn rejects_unknown_key_before_writes() {
        let mut v = valid();
        v["extra"] = json!(true);
        assert!(validate_config(v).is_err());
    }
    #[test]
    fn strict_fixture_matrix() {
        assert_eq!(
            validate_config(valid()).unwrap().command_timeout_seconds,
            120
        );
        for (path, value) in [
            ("timeout", json!(0)),
            ("timeout", json!(301)),
            ("timeout", json!(1.5)),
            ("id", json!("Bad")),
            ("path", json!("relative")),
            ("path", json!("/tmp/bad\0path")),
            ("branch", json!("HEAD")),
            ("message", json!("bad")),
            ("url", json!("https://user:pass@example.com/x")),
            ("group", json!("../a")),
            ("ssh", json!(null)),
        ] {
            let mut v = valid();
            match path {
                "timeout" => v["commandTimeoutSeconds"] = value,
                "id" => v["repos"][0]["id"] = value,
                "path" => v["repos"][0]["path"] = value,
                "branch" => v["repos"][0]["branch"] = value,
                "message" => v["repos"][0]["commitMessage"] = value,
                "url" => v["repos"][0]["remotes"][0]["url"] = value,
                "group" => v["repos"][0]["groups"][0]["path"] = value,
                _ => v["sshAuthSock"] = value,
            };
            assert!(validate_config(v).is_err(), "{path}");
        }
        for n in [1, 300] {
            let mut v = valid();
            v["commandTimeoutSeconds"] = json!(n);
            assert_eq!(validate_config(v).unwrap().command_timeout_seconds, n);
        }
    }
    #[test]
    fn strict_allowlists_and_types() {
        for pointer in ["/", "/repos/0", "/repos/0/remotes/0", "/repos/0/groups/0"] {
            let mut v = valid();
            let target = if pointer == "/" {
                &mut v
            } else {
                v.pointer_mut(pointer).unwrap()
            };
            target
                .as_object_mut()
                .unwrap()
                .insert("unexpected".into(), json!(true));
            assert!(validate_config(v).unwrap_err().contains("Unknown"));
        }
        for pointer in ["/repos/0", "/repos/0/remotes/0", "/repos/0/groups/0"] {
            let mut v = valid();
            *v.pointer_mut(pointer).unwrap() = json!(null);
            assert!(validate_config(v).is_err());
        }
    }
    #[test]
    fn duplicates_and_defaults() {
        let mut v = valid();
        let mut repo = v["repos"][0].clone();
        repo["id"] = json!("other");
        repo["path"] = json!("/tmp/other/../work");
        v["repos"].as_array_mut().unwrap().push(repo);
        assert!(validate_config(v).is_err());
        let mut v = valid();
        v["repos"][0]["groups"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path":"a","commitMessage":"chore: save"}));
        assert!(validate_config(v).is_err());
        let mut v = valid();
        v["commandTimeoutSeconds"] = json!(null);
        v["repos"][0]["groups"] = json!(null);
        let c = validate_config(v).unwrap();
        assert_eq!(c.command_timeout_seconds, 120);
        assert!(c.repos[0].groups.is_empty());
        for number in ["1.0", "1e0"] {
            let mut v = valid();
            v["commandTimeoutSeconds"] = serde_json::from_str(number).unwrap();
            assert_eq!(validate_config(v).unwrap().command_timeout_seconds, 1);
        }
    }
    #[test]
    fn duplicate_ids_and_equal_groups_are_rejected() {
        let mut v = valid();
        let mut second = v["repos"][0].clone();
        second["id"] = json!("other");
        second["path"] = json!("/tmp/other");
        v["repos"].as_array_mut().unwrap().push(second);
        assert!(validate_config(v.clone()).is_ok());
        v["repos"][1]["id"] = json!("brain");
        assert!(validate_config(v).is_err());

        let mut v = valid();
        v["repos"][0]["groups"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path":"other", "commitMessage":"chore: save"}));
        assert!(validate_config(v.clone()).is_ok());
        v["repos"][0]["groups"][1]["path"] = json!("a/b");
        assert!(validate_config(v).is_err());
    }
    #[test]
    fn overlapping_groups_rejected_in_both_orders() {
        for (first, second) in [("a", "a/b"), ("a/b", "a")] {
            let mut v = valid();
            v["repos"][0]["groups"][0]["path"] = json!(first);
            v["repos"][0]["groups"]
                .as_array_mut()
                .unwrap()
                .push(json!({"path":"other", "commitMessage":"chore: save"}));
            assert!(validate_config(v.clone()).is_ok());
            v["repos"][0]["groups"][1]["path"] = json!(second);
            assert!(validate_config(v).is_err());
        }
    }
    #[test]
    fn subject_length_uses_utf16() {
        let mut v = valid();
        v["repos"][0]["commitMessage"] = json!(format!("x: {}", "😀".repeat(23)));
        assert!(validate_config(v.clone()).is_ok());
        v["repos"][0]["commitMessage"] = json!(format!("x: {}", "😀".repeat(24)));
        assert!(validate_config(v).is_err());
    }
}
