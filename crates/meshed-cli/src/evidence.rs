//! Terminal v1 observations only. Never read this journal to recover a run.
use meshed_client::scheduled::failure_code;
use meshed_core::{OperationContext, SyncReport};
use serde::Serialize;
use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::unix::{
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsFd,
    },
    path::Path,
};

#[derive(Serialize, Default)]
struct Destination {
    fetch: Option<&'static str>,
    push_accepted: Option<bool>,
    delivery: Option<&'static str>,
    verified_at_ms: Option<i64>,
}

#[derive(Serialize, Default)]
pub(crate) struct Observation {
    origin: Destination,
    mirror: Destination,
    #[serde(skip)]
    problem: Option<&'static str>,
}

fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

impl Observation {
    // One callback per writer event, including any multiline Git diagnostics.
    // Never persist raw event text or interpret continuation lines as events.
    pub fn record(&mut self, line: &str) {
        let Some((_, event)) = line.split_once(": ") else {
            return;
        };
        let destination = if let Some(action) = event.strip_prefix("origin ") {
            (&mut self.origin, action)
        } else if let Some(action) = event.strip_prefix("mirror ") {
            (&mut self.mirror, action)
        } else {
            if event.starts_with("FAILED:") {
                self.problem = Some(failure_code(event, "execution_failed"));
            }
            return;
        };
        let (target, action) = destination;
        if action.starts_with("fetch OK ") {
            target.fetch = Some("fetched");
        } else if action.starts_with("fetch FAILED:") {
            target.fetch = Some(failure_code(action, "fetch_failed"));
        } else if action.starts_with("OK ") && action.ends_with(" verified") {
            target.push_accepted = Some(true);
            target.delivery = Some("verified");
            target.verified_at_ms = Some(now_ms());
        } else if action.starts_with("FAILED:") {
            let code = failure_code(action, "delivery_failed");
            target.push_accepted = Some(code == "verification_failed");
            target.delivery = Some(code);
        }
        // Both fetches run even if the first fails. Neither push may start.
        match (self.origin.fetch, self.mirror.fetch) {
            (Some("fetched"), Some("fetched")) => {}
            (Some("fetched"), Some(_)) => self.origin.delivery = Some("skipped_required_fetch"),
            (Some(_), Some("fetched")) => self.mirror.delivery = Some("skipped_required_fetch"),
            _ => {}
        }
    }

    pub fn outcome(&self, result: &Result<SyncReport, String>) -> &'static str {
        match result {
            Ok(SyncReport::Published { .. }) => "verified",
            Ok(SyncReport::Skipped) => "repository_lock_occupied",
            Ok(SyncReport::DryRun { .. }) => "dry_run",
            _ if [self.origin.delivery, self.mirror.delivery].contains(&Some("verified")) => {
                "partial"
            }
            _ => self.problem.unwrap_or("failed"),
        }
    }
}

pub struct Journal<'a> {
    dir: &'a Path,
    context: &'a OperationContext,
    revision: Option<String>,
    dry: bool,
}

impl<'a> Journal<'a> {
    pub fn new(dir: &'a Path, context: &'a OperationContext, dry: bool) -> Self {
        Self {
            dir,
            context,
            revision: None,
            dry,
        }
    }
    pub fn bind(&mut self, raw: &[u8]) {
        self.revision = Some(meshed_client::scheduled::config_revision(raw));
    }
    pub fn record(
        &self,
        source: Option<&str>,
        outcome: &'static str,
        destinations: Option<&Observation>,
    ) {
        if self.dry {
            return;
        }
        let stdout = std::io::stdout();
        let scheduled = self
            .dir
            .join("scheduler.log")
            .symlink_metadata()
            .is_ok_and(|m| {
                // Compare the actual output file, not just the configured log directory.
                m.is_file()
                    && stdout
                        .as_fd()
                        .try_clone_to_owned()
                        .and_then(|fd| std::fs::File::from(fd).metadata())
                        .is_ok_and(|s| m.dev() == s.dev() && m.ino() == s.ino())
            });
        if scheduled
            && let (Some(source), Some(obs), Some(revision)) =
                (source, destinations, self.revision.as_deref())
        {
            for (name, target) in [("origin", &obs.origin), ("mirror", &obs.mirror)] {
                if target.delivery == Some("verified")
                    && let Some(at) = target.verified_at_ms
                {
                    // Optional evidence failures must not invalidate Git delivery.
                    let _ = save_verification(self.dir, source, name, revision, at);
                }
            }
        }
        let receipt = serde_json::json!({
            "schema":"mesh.run.v1", "run_id":self.context.operation_id.0,
            "writer_version":env!("CARGO_PKG_VERSION"),"observed_at_ms":now_ms(),
            "scheduled_output":scheduled,"config_revision":self.revision,
            "source":source, "identity_generation":null, "outcome":outcome,"destinations":destinations,
        });
        let mut line = receipt.to_string();
        line.push('\n');
        // LaunchAgent stderr signals execution failure. A missing optional
        // receipt is instead visible as latest_receipt: null in status.
        if append(self.dir, line.as_bytes()).is_err() && !scheduled {
            eprintln!("Mesh run evidence unavailable");
        }
    }
}

fn append(dir: &Path, line: &[u8]) -> io::Result<()> {
    let path = dir.join("mesh-runs.jsonl");
    let mut options = OpenOptions::new();
    options
        .read(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600);
    let mut file = match options.create_new(true).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let file = options.create_new(false).open(&path)?;
            let m = file.metadata()?;
            if !m.is_file()
                || m.uid() != unsafe { libc::geteuid() }
                || m.nlink() != 1
                || m.mode() & 0o777 != 0o600
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let mut buf = [0; 4096];
            let n = file.read_at(&mut buf, 0)?;
            let first = buf[..n].split(|b| *b == b'\n').next().unwrap_or_default();
            if !serde_json::from_slice::<serde_json::Value>(first)
                .is_ok_and(|r| r["schema"] == "mesh.run.v1")
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            file
        }
        Err(e) => return Err(e),
    };
    file.write_all(line)
}

// The global runner lease serializes replacement. Never replace unrelated files.
fn save_verification(
    dir: &Path,
    source: &str,
    target: &str,
    revision: &str,
    at_ms: i64,
) -> io::Result<()> {
    use meshed_client::scheduled::{LastVerification, verification_key, verification_path};
    let key = verification_key(source, target);
    let path = verification_path(dir, &key);
    let exists = match path.symlink_metadata() {
        Ok(m) => {
            if !m.is_file()
                || m.nlink() != 1
                || m.uid() != unsafe { libc::geteuid() }
                || m.mode() & 0o777 != 0o600
                || m.len() > 512
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let bytes = meshed_core::config::read_regular_bounded(&path, 512)?;
            let previous: LastVerification = serde_json::from_slice(&bytes)?;
            if previous.mesh_verified_v1 != key {
                return Err(io::ErrorKind::InvalidData.into());
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(
        &mut tmp,
        &LastVerification {
            mesh_verified_v1: key,
            config_revision: revision.to_owned(),
            at_ms,
        },
    )?;
    tmp.as_file().sync_all()?;
    if exists {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}
