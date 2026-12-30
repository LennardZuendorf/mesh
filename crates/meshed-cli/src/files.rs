//! Version browsing, recovery records and file restores.
use crate::{
    args::{Action, Connection},
    backup::action,
    output::{Failure, Record},
};
use clap::{Args, Subcommand};
use meshed_protocol::{RelativePath, RootId, TargetId, backup::*};
use serde_json::Value;
use std::{ffi::OsString, path::PathBuf};

#[derive(Args)]
pub(crate) struct Read {
    /// Source ID from mesh backup list
    source: String,
    /// Use this verified destination ID instead of local history
    #[arg(long)]
    target: Option<String>,
    /// Full version ID, defaults to the latest at the selected location
    #[arg(long)]
    version: Option<String>,
    /// Limit to one relative file or directory
    #[arg(long)]
    path: Option<PathBuf>,
    #[command(flatten)]
    connection: Connection,
}
impl Read {
    fn split(self) -> (Connection, Selection) {
        (
            self.connection,
            Selection {
                source: RootId(self.source),
                target: self.target.map(TargetId),
                version: self.version,
                path: self
                    .path
                    .map(|p| RelativePath::from_bytes(p.as_os_str().as_encoded_bytes())),
            },
        )
    }
}
#[derive(Subcommand)]
pub(crate) enum Files {
    /// Show held and excluded files from the latest local capture
    Issues {
        /// Source ID from mesh backup list
        source: String,
        /// Continue the same capture at the next page
        #[arg(long)]
        cursor: Option<String>,
        #[command(flatten)]
        connection: Connection,
    },
    /// List file versions at a selected location
    History {
        #[command(flatten)]
        read: Read,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Compare the selected version with a second revision
    Compare {
        #[command(flatten)]
        read: Read,
        #[arg(long)]
        other: String,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Restore into a new directory, or preview an in-place restore
    Restore {
        #[command(flatten)]
        read: Read,
        #[arg(
            long,
            required_unless_present = "in_place",
            conflicts_with = "in_place"
        )]
        to: Option<String>,
        /// Required with --to. Retry only with the same key and arguments
        #[arg(long, required_unless_present = "in_place", requires = "to", conflicts_with = "in_place", value_parser=crate::args::retry_key)]
        key: Option<String>,
        #[arg(long)]
        in_place: bool,
        /// Continue the same in-place restore preview
        #[arg(long, requires = "in_place")]
        cursor: Option<String>,
    },
    /// Apply a reviewed in-place restore, preserving displaced files
    RestoreApply {
        #[arg(long, required = true)]
        in_place: bool,
        #[arg(long)]
        preview: String,
        #[arg(long)]
        revision: u64,
        #[arg(long,value_parser=crate::args::retry_key)]
        key: String,
        #[command(flatten)]
        connection: Connection,
    },
    /// Keep a private recovery record or use one after losing the device
    #[command(subcommand)]
    Recovery(Recovery),
}
#[derive(Subcommand)]
pub(crate) enum Recovery {
    /// Export one record to a new private file
    Export {
        source: String,
        #[arg(long)]
        target: String,
        #[arg(long)]
        file: String,
        /// Retry only with the same key and arguments
        #[arg(long, value_parser=crate::args::retry_key)]
        key: String,
        #[command(flatten)]
        connection: Connection,
    },
    /// Show recorded identity and verification without contacting a server
    Inspect {
        record: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Verify the named location and extract to a new, unmonitored directory
    Extract {
        /// Saved recovery record. Without one select a Mesh branch explicitly
        #[arg(required_unless_present = "branch")]
        record: Option<PathBuf>,
        /// Exact branch refs/heads/mesh-device or refs/heads/main
        #[arg(long, conflicts_with = "record", requires = "allow_unknown")]
        branch: Option<String>,
        /// Mesh grant references for this machine. Required for remote extraction
        #[arg(long)]
        grant_file: Option<PathBuf>,
        /// Private parent directory of identities/ for an App signer or SSH key
        #[arg(long, requires = "grant_file")]
        identity_root: Option<PathBuf>,
        /// Mesh profile ID when recovering without a record. Defaults to recovery
        #[arg(long, requires_all=["branch","grant_file"])]
        profile: Option<String>,
        /// Reviewed generic HTTPS or SSH account when recovering without a record
        #[arg(long, requires = "branch")]
        account: Option<String>,
        /// Exact repository URL or absolute local storage path
        #[arg(long)]
        location: String,
        #[arg(long)]
        to: PathBuf,
        /// Canonical writer state to check. Repeat for every writer, including paused sources
        #[arg(
            long,
            required_unless_present = "no_local_writer",
            conflicts_with = "no_local_writer"
        )]
        writer_state: Vec<PathBuf>,
        /// Confirm this computer has no local Mesh writers or enrolled sources
        #[arg(long)]
        no_local_writer: bool,
        /// Accept unknown provenance only for this extraction
        #[arg(long)]
        allow_unknown: bool,
        #[arg(long)]
        json: bool,
    },
}
impl Files {
    pub(crate) fn into_action(self) -> Result<(Connection, Action), &'static str> {
        let mut key = None;
        let (connection, cmd) = match self {
            Self::Issues {
                source,
                cursor,
                connection,
            } => (
                connection,
                FileCommand::Issues {
                    source: RootId(source),
                    cursor,
                },
            ),
            Self::History { read, cursor } => {
                let (c, selection) = read.split();
                (c, FileCommand::History { selection, cursor })
            }
            Self::Compare {
                read,
                other,
                cursor,
            } => {
                let (c, selection) = read.split();
                (
                    c,
                    FileCommand::Compare {
                        selection,
                        other,
                        cursor,
                    },
                )
            }
            Self::Restore {
                read,
                to,
                key: retry,
                cursor,
                ..
            } => {
                let (c, selection) = read.split();
                (
                    c,
                    if let Some(directory) = to {
                        key = Some(retry.ok_or("Supply --key with --to.")?);
                        FileCommand::Extract {
                            selection,
                            directory,
                        }
                    } else if let Some(cursor) = cursor {
                        FileCommand::RestorePage { selection, cursor }
                    } else {
                        FileCommand::PreviewRestore(selection)
                    },
                )
            }
            Self::RestoreApply {
                preview,
                revision,
                key: k,
                ..
            } if preview.is_empty() || k.is_empty() || revision == u64::MAX => {
                return Err("Use a valid restore preview, revision and retry key.");
            }
            Self::RestoreApply {
                connection,
                preview,
                revision,
                key: k,
                ..
            } => {
                key = Some(k);
                (
                    connection,
                    FileCommand::ApplyRestore(Confirmation {
                        category: None,
                        preview_id: preview,
                        expected_revision: meshed_protocol::Revision(revision),
                        access: false,
                        history: false,
                    }),
                )
            }
            Self::Recovery(Recovery::Export {
                source,
                target,
                file,
                key: retry,
                connection,
            }) => {
                key = Some(retry);
                (
                    connection,
                    FileCommand::Export {
                        source: RootId(source),
                        target: TargetId(target),
                        file,
                    },
                )
            }
            Self::Recovery(Recovery::Inspect { record, json }) => {
                return Ok(standalone(vec![record.into_os_string()], json));
            }
            Self::Recovery(Recovery::Extract {
                record,
                branch,
                grant_file,
                identity_root,
                profile,
                account,
                location,
                to,
                writer_state,
                no_local_writer,
                allow_unknown,
                json,
            }) => {
                let mut args = match (record, branch) {
                    (Some(record), None) => vec![record.into_os_string()],
                    (None, Some(branch)) => vec![OsString::from("--branch"), branch.into()],
                    _ => return Err("Choose a record or a device branch."),
                };
                args.extend([
                    "--extract".into(),
                    to.into_os_string(),
                    "--location".into(),
                    location.into(),
                ]);
                for (flag, path) in [
                    ("--grant-file", grant_file),
                    ("--identity-root", identity_root),
                ] {
                    if let Some(path) = path {
                        args.extend([OsString::from(flag), path.into_os_string()]);
                    }
                }
                for (flag, value) in [("--profile", profile), ("--account", account)] {
                    if let Some(value) = value {
                        args.extend([OsString::from(flag), value.into()]);
                    }
                }
                for state in writer_state {
                    args.extend(["--writer-state".into(), state.into_os_string()]);
                }
                if no_local_writer {
                    args.push("--no-local-writer".into());
                }
                if allow_unknown {
                    args.push("--allow-unknown".into());
                }
                return Ok(standalone(args, json));
            }
        };
        Ok((
            connection,
            action(BackupCommand::Files(Box::new(cmd)), key, 300),
        ))
    }
}
fn standalone(args: Vec<OsString>, json: bool) -> (Connection, Action) {
    (
        Connection {
            runtime: PathBuf::new(),
            json,
        },
        Action::Recovery(args),
    )
}

fn field(value: &Value) -> Result<String, Failure> {
    Ok(value
        .as_str()
        .ok_or_else(Failure::protocol)?
        .chars()
        .flat_map(char::escape_debug)
        .collect())
}

fn version(v: &Value) -> Result<String, Failure> {
    use time::OffsetDateTime;
    let commit = if v["pending"].is_string() {
        format!("Pending save {}", field(&v["pending"])?)
    } else {
        field(&v["commit"])?
    };
    let timestamp = v["time"].as_i64().ok_or_else(Failure::protocol)?;
    let saved = OffsetDateTime::from_unix_timestamp(timestamp).map_err(|_| Failure::protocol())?;
    let age = crate::status::age(saved, OffsetDateTime::now_utc());
    Ok(format!("{commit} · {} {}", saved.date(), age)
        .trim_end()
        .to_owned())
}

fn display_path(entry: &Value) -> Result<String, Failure> {
    let path: RelativePath =
        serde_json::from_value(entry["path"].clone()).map_err(|_| Failure::protocol())?;
    Ok(match path {
        RelativePath::Utf8 { path } => path.chars().flat_map(char::escape_debug).collect(),
        RelativePath::UnixBytes { base64 } => format!("[base64 {}]", base64.escape_debug()),
    })
}

fn changes(lines: &mut Vec<String>, rows: &Value) -> Result<(), Failure> {
    for entry in rows.as_array().ok_or_else(Failure::protocol)? {
        let path = display_path(entry)?;
        let binary = if entry["binary"] == true {
            " · binary"
        } else {
            ""
        };
        lines.push(format!("  {} · {path}{binary}", field(&entry["change"])?));
    }
    Ok(())
}

pub(crate) fn render(mut data: Value) -> Result<Record, Failure> {
    let mut lines = Vec::new();
    if data["in_place"] == true {
        let selection = &data["selection"];
        lines.push(format!(
            "In-place restore preview · {} · {}",
            field(&selection["source"])?,
            selection["target"]
                .as_str()
                .unwrap_or("local")
                .escape_debug()
        ));
        lines.push(version(&data["version"])?);
        changes(&mut lines, &data["edits"])?;
        if let Some(next) = data["next"].as_str() {
            lines.push(format!(
                "Next page · repeat with --cursor {}",
                next.escape_debug()
            ));
        } else {
            lines.push(format!(r#"To apply, run mesh backup restore-apply --in-place --preview {} --revision {} --key "$KEY" --runtime "$RUNTIME""#,field(&data["preview_id"])?,data["revision"].as_u64().ok_or_else(Failure::protocol)?));
        }
    } else if let Some(result) = data.get("result") {
        lines.push(format!(
            "{} · {} · {}",
            field(&data["source"])?,
            field(&data["location"])?,
            version(&data["version"])?
        ));
        if let Some(restored) = result["restored"].as_u64() {
            lines.push(format!(
                "Restored {restored} files to {}",
                field(&result["directory"])?
            ));
        } else if let Some(held) = result["held"].as_u64() {
            let excluded = result["excluded"].as_u64().ok_or_else(Failure::protocol)?;
            lines.push(format!(
                "Latest capture · {held} held · {excluded} excluded"
            ));
            for entry in result["entries"].as_array().ok_or_else(Failure::protocol)? {
                let kind = if entry["held"].as_bool().ok_or_else(Failure::protocol)? {
                    "Held"
                } else {
                    "Excluded"
                };
                lines.push(format!(
                    "  {kind} · {} · {}",
                    field(&entry["reason"])?,
                    display_path(entry)?
                ));
            }
        } else if let Some(other) = result.get("other") {
            lines.push(format!("Compared with {}", version(other)?));
            changes(&mut lines, &result["entries"])?;
            if result["entries"].as_array().is_some_and(Vec::is_empty) {
                lines.push("No changes.".into());
            }
        } else {
            let entries = result["entries"].as_array().ok_or_else(Failure::protocol)?;
            lines.push(format!("{} matching versions", entries.len()));
            for entry in entries {
                lines.push(format!("  {}", version(entry)?));
            }
        }
        if let Some(next) = result["next"].as_str() {
            lines.push(format!(
                "Next page · repeat with --cursor {}",
                next.escape_debug()
            ));
        }
    } else if let Some(record) = data.get("record") {
        lines.push(format!(
            "Recovery record saved to {} · {}",
            field(record)?,
            field(&data["location"]["url"])?
        ));
        if data["verified"].is_null() {
            lines.push("No verified version recorded.".into());
        } else {
            lines.push(format!("Last verified · {}", version(&data["verified"])?));
        }
    } else if let Some(provenance) = data.get("provenance") {
        lines.push(format!(
            "{} · provenance {}",
            field(&data["location"]["url"])?,
            field(provenance)?
        ));
        if let Some(files) = data["files"].as_u64() {
            lines.push(format!(
                "Restored {files} files to {}",
                field(&data["directory"])?
            ));
        } else {
            lines.push(format!(
                "{} · owner {} · {}",
                field(&data["label"])?,
                field(&data["owner"])?,
                field(&data["branch"])?
            ));
            if let Some(id) = data["repository_id"].as_u64() {
                lines.push(format!("Repository ID {id}"));
            }
        }
        if !data["version"].is_null() {
            lines.push(version(&data["version"])?);
        } else {
            lines.push(
                "No verified version recorded. Check the location before using --allow-unknown."
                    .into(),
            );
        }
    } else {
        return Err(Failure::protocol());
    }
    crate::backup::revisions(&mut data);
    Ok(Record {
        kind: "files",
        human: lines.join("\n"),
        data,
        exit: 0,
    })
}

// The CLI can drop a pending recovery on interrupt. Ask the helper to
// unwind its own leases. An unreaped child still owns its process ID.
struct RecoveryChild(tokio::process::Child);
impl Drop for RecoveryChild {
    fn drop(&mut self) {
        if let Some(pid) = self.0.id() {
            // SAFETY: Child::id is None once wait has reaped this child.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    }
}

pub(crate) async fn recover(args: &[OsString]) -> Result<Record, Failure> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    let mut path = std::env::current_exe().map_err(|_| Failure::unavailable())?;
    path.set_file_name("meshed-daemon");
    // The helper owns the cooperative deadline. A hard timeout in
    // run_bounded would leave runner.lock behind during extraction.
    let mut child = RecoveryChild(
        tokio::process::Command::new(path)
            .arg("--recovery-record")
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| Failure::unavailable())?,
    );
    let mut stdout = Vec::new();
    const LIMIT: u64 = 16 * 1024 * 1024;
    child
        .0
        .stdout
        .take()
        .ok_or_else(Failure::unavailable)?
        .take(LIMIT + 1)
        .read_to_end(&mut stdout)
        .await
        .map_err(|_| Failure::unavailable())?;
    if stdout.len() as u64 > LIMIT {
        return Err(Failure::protocol());
    }
    let status = child.0.wait().await.map_err(|_| Failure::unavailable())?;
    if !status.success() {
        return Err(Failure::input(
            "Recovery stopped. Check the record, account, location, writer state and new output path.",
        ));
    }
    render(serde_json::from_slice(&stdout).map_err(|_| Failure::protocol())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pending_issues_report_the_capture_without_inventing_a_commit() {
        let version = "c".repeat(64);
        let report = render(json!({
            "source":"notes", "location":"local", "revision":1,
            "version":{"pending":version, "time":1600000000},
            "result":{"held":1,"excluded":0,"entries":[
                {"path":{"utf8":{"path":"draft"}},"reason":"oversized","held":true}
            ]}
        }))
        .unwrap();
        assert!(report.human.contains(&format!("Pending save {version}")));
        assert!(report.human.contains("Held · oversized · draft"));
        assert!(report.data["version"]["commit"].is_null());
    }

    #[test]
    fn large_file_revisions_and_recovery_ids_are_decimal_strings_after_rendering() {
        let id = 9_007_199_254_740_993_u64;
        let version = json!({"commit": "a".repeat(40), "time": 1600000000});
        let preview = render(json!({
            "in_place":true, "selection":{"source":"notes"}, "version":version,
            "edits":[], "preview_id":"approval", "revision":id
        }))
        .unwrap();
        assert_eq!(preview.data["revision"], id.to_string());
        assert!(preview.human.contains(&format!("--revision {id}")));

        let issues = render(json!({
            "source":"notes", "location":"local", "version":version, "revision":id,
            "result":{"held":2, "excluded":0, "entries":[]}
        }))
        .unwrap();
        assert_eq!(issues.data["revision"], id.to_string());
        assert_eq!(issues.data["version"]["time"], 1600000000);
        assert_eq!(issues.data["result"]["held"], 2);

        let recovery = render(json!({
            "provenance":"verified", "location":{"url":"https://github.com/alex/notes"},
            "label":"Notes", "owner":"alex", "branch":"refs/heads/mesh-device", "repository_id":id
        }))
        .unwrap();
        assert_eq!(recovery.data["repository_id"], id.to_string());
        assert!(recovery.human.contains(&format!("Repository ID {id}")));
    }
}
