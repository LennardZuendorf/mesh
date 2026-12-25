//! A disposable gh executable with one response map and request ledger per context.
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub fn script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

pub fn install(dir: &Path) -> PathBuf {
    let path = dir.join("gh");
    script(
        &path,
        r#"#!/usr/bin/python3
import json, os, pathlib, sys
args = sys.argv[1:]
context = pathlib.Path(os.environ["GH_CONFIG_DIR"])
assert args[0] == "api" and "--include" in args
host = args[args.index("--hostname")+1]
method = args[args.index("--method")+1]
endpoint, = [v for v in args if v.startswith('/')]
forbidden = ("GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN",
             "GH_HOST", "GH_DEBUG", "DEBUG", "GIT_DIR", "GIT_CONFIG_COUNT", "GH_REPO", "GIT_TRACE")
entry = dict(host=host, method=method, endpoint=endpoint,
             overrides=any(v in os.environ for v in forbidden),
             prompts=os.environ.get("GH_PROMPT_DISABLED") != "1")
if method == "POST":
    assert args[args.index("--input")+1] == "-"
    body = json.load(sys.stdin)
    assert set(body) == {"name","private","auto_init"}
    entry["body"] = body
with (context / "ledger").open("a") as out:
    print(json.dumps(entry),file=out)
key = method + ' ' + endpoint
replies = json.loads((context / "replies").read_text())
marker = context / "post-seen"
if method == 'POST':
    marker.touch()
if key not in replies and key.startswith('GET /repos/alex/mesh-') and 'GET /repos/alex/mesh-*' in replies:
    key = 'GET /repos/alex/mesh-*'
if marker.exists() and 'AFTER ' + key in replies:
    key = 'AFTER ' + key
code, body = replies.get(key, (404, {})) if method == 'GET' and 'per_page=' in endpoint else replies[key]
if code == 0:
    sys.exit(1)
print("HTTP/2.0 %s Response\r\nContent-Type: application/json\r\n\r\n" % code, end="")
print(json.dumps(body))
if code >= 400:
    print("diagnostic-canary", file=sys.stderr)
    sys.exit(1)
"#,
    );
    path
}

pub fn respond(dir: &Path, endpoint: &str, status: u16, body: Value) {
    let path = dir.join("replies");
    let mut replies: Value = fs::read(&path)
        .ok()
        .map(|b| serde_json::from_slice(&b).unwrap())
        .unwrap_or(json!({}));
    replies[endpoint] = json!([status, body]);
    fs::write(path, replies.to_string()).unwrap();
}

pub fn requests(dir: &Path) -> Vec<Value> {
    fs::read_to_string(dir.join("ledger"))
        .unwrap_or_default()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

pub fn storage() -> tempfile::TempDir {
    let dir = super::short_tempdir();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

pub fn bare(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    let output = std::process::Command::new("/usr/bin/git")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["init", "-q", "--bare"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

pub fn ssh(dir: &Path) {
    script(
        &dir.join("ssh"),
        r#"#!/usr/bin/python3
import os,sys,pathlib
root = pathlib.Path(__file__).parent
command = sys.argv[-1].split(' ')[0]
assert command in ['git-upload-pack','git-receive-pack']
with (root/'transport').open('a') as f:
    print('push' if command == 'git-receive-pack' else 'read', file=f)
os.execv('/usr/bin/git',['git',command[4:],str(root/'remote.git')])
"#,
    )
}
