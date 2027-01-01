//! Exact-ref publication from a private, Mesh-controlled Git store.
use super::*;
use std::os::unix::fs::PermissionsExt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpectedRef<'a> {
    /// Caller has durably consumed a one-shot grant on an empty destination.
    Create,
    At(&'a str),
}

// Git supplies the old object ID from *this* receive-pack advertisement.
// Neither an earlier ls-remote nor fast-forward policy detects a rewind.
// Read data from a private file, never evaluate URL or ref text as shell.
const GUARD: &str = r#"#!/bin/sh
set -eu
dir=${0%/*}
IFS= read -r expected < "$dir/expected"
: > "$dir/started"
IFS= read -r update || exit 1
[ "$update" = "$expected" ] || exit 1
if IFS= read -r another; then exit 1; fi
: > "$dir/accepted"
"#;

impl Transport {
    /// Never expose a credential to local object checks or local ref writes.
    pub(super) async fn private_git(&self, args: &[&str]) -> Result<Vec<u8>, TransportError> {
        self.private_input(args, None).await
    }
    pub(super) async fn private_input(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        let env = [("GIT_DIR".into(), self.path.as_os_str().to_owned())];
        let out = ProcessGitRunner::isolated()
            .run(
                &self.path,
                &args.iter().map(OsString::from).collect::<Vec<_>>(),
                Duration::from_secs(120),
                input,
                &env,
                &self.context,
            )
            .await
            .map_err(|_| TransportError::Unavailable)?;
        if !out.status.success() {
            return Err(TransportError::Invalid);
        }
        Ok(out.stdout)
    }

    /// Keep observations and pending attempts reachable across compaction.
    /// The ref is content-addressed, so a failed journal update cannot replace
    /// the previous trusted object. Only the journal grants it authority.
    pub async fn pin(&self, commit: &str) -> Result<(), TransportError> {
        if !oid(commit) || self.private_git(&["cat-file", "-t", commit]).await? != b"commit\n" {
            return Err(TransportError::Invalid);
        }
        let name = format!("refs/mesh/pins/{commit}");
        self.private_git(&["update-ref", "--no-deref", &name, commit])
            .await?;
        Ok(())
    }

    pub async fn require_ancestor(&self, old: &str, new: &str) -> Result<(), TransportError> {
        if !oid(old) || !oid(new) {
            return Err(TransportError::Invalid);
        }
        self.private_git(&["merge-base", "--is-ancestor", old, new])
            .await
            .map(|_| ())
    }

    pub async fn require_related(&self, a: &str, b: &str) -> Result<(), TransportError> {
        if !oid(a) || !oid(b) {
            return Err(TransportError::Invalid);
        }
        self.private_git(&["merge-base", a, b]).await.map(|_| ())
    }

    /// An actual update must pass the hook. A no-op needs separate read-back.
    /// The ordinary receive-pack transaction also checks the old ID after
    /// advertisement. No force flag, additional refs, or implicit fallback.
    pub async fn push_exact(
        &self,
        t: &TransportTarget,
        commit: &str,
        expected: ExpectedRef<'_>,
    ) -> Result<(), TransportError> {
        t.check()?;
        if !oid(commit) || self.private_git(&["cat-file", "-t", commit]).await? != b"commit\n" {
            return Err(TransportError::Invalid);
        }
        let zero = "0".repeat(commit.len());
        let old = match expected {
            ExpectedRef::Create => zero.as_str(),
            ExpectedRef::At(id) if id != commit => {
                self.require_ancestor(id, commit).await?;
                id
            }
            ExpectedRef::At(_) => return Err(TransportError::Invalid),
        };
        if let Some(port) = &t.network {
            let revisions = match expected {
                ExpectedRef::Create => format!("{commit}\n"),
                ExpectedRef::At(id) => format!("{commit}\n^{id}\n"),
            };
            let pack = self
                .private_input(
                    &["pack-objects", "--revs", "--stdout"],
                    Some(revisions.as_bytes()),
                )
                .await?;
            let reply = port
                .exchange(
                    &t.url,
                    &t.device_ref,
                    Exchange::Publish {
                        old: match expected {
                            ExpectedRef::Create => None,
                            ExpectedRef::At(id) => Some(id.into()),
                        },
                        tip: commit.into(),
                        pack,
                    },
                )
                .await?;
            return if reply.tip.as_deref() == Some(commit) && reply.pack.is_empty() {
                Ok(())
            } else {
                Err(TransportError::Changed)
            };
        }
        let hooks = tempfile::Builder::new()
            .prefix("mesh-guard-")
            .tempdir_in(&self.path)
            .map_err(|_| TransportError::Unavailable)?;
        let dir = hooks.path();
        let script = dir.join("pre-push");
        let line = format!("{commit} {commit} {} {old}\n", t.device_ref);
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .and_then(|_| fs::write(dir.join("expected"), line))
            .and_then(|_| fs::write(&script, GUARD))
            .and_then(|_| fs::set_permissions(&script, fs::Permissions::from_mode(0o700)))
            .map_err(|_| TransportError::Unavailable)?;
        let mut guarded = t.clone();
        let mut hook_dir = OsString::from("core.hooksPath=");
        hook_dir.push(dir);
        guarded.args.extend(["-c".into(), hook_dir]);
        // Git may skip a non-executable hook. Refuse an unavailable or
        // no-exec private store before invoking the network command.
        let executable = std::ffi::CString::new(script.as_os_str().as_encoded_bytes())
            .map_err(|_| TransportError::Invalid)?;
        if unsafe { libc::access(executable.as_ptr(), libc::X_OK) } != 0 {
            return Err(TransportError::Invalid);
        }
        let result = self.push(&guarded, commit).await;
        if !dir.join("accepted").is_file() && (result.is_ok() || dir.join("started").is_file()) {
            return Err(TransportError::Changed);
        }
        result
    }
}
