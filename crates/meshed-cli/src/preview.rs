//! Local validation and display for the two read-only registry previews.
use meshed_core::{
    Repository,
    config::{read_bounded, read_regular_bounded, validate_config},
    targets::{targets_from_v1, validate_checkpoint_namespace, validate_target_fields},
};
use meshed_protocol::{CommandResultV1, CommandV1, MAX_FRAME_SIZE, RepoId, Revision, StrictValue};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, fmt::Write, io, path::Path};

const CONFIG_LIMIT: usize = 1024 * 1024;
const INVALID_CONFIG: &str =
    "Expected a valid version 1 configuration containing the selected repository";
const INVALID_TARGET: &str = "Check each destination ID, URL, target_ref and checkpoint_namespace, including disabled destinations";
const INVALID_REPLY: &str = "The daemon returned an invalid or mismatched preview";

fn input(path: &Path, limit: usize) -> Result<Value, &'static str> {
    let bytes = if path == Path::new("-") {
        read_bounded(io::stdin().lock(), limit)
    } else {
        read_regular_bounded(path, limit)
    }
    .map_err(|error| match error.kind() {
        io::ErrorKind::InvalidData if limit == CONFIG_LIMIT => "Enrollment input exceeds 1 MiB",
        io::ErrorKind::InvalidData => "Destination input exceeds 2 MiB",
        io::ErrorKind::InvalidInput => "Preview input must be a regular file or - for stdin",
        _ if error.raw_os_error() == Some(libc::ELOOP) => "Preview input cannot be a symbolic link",
        _ => "Cannot read preview input. Check the file path and permissions",
    })?;
    serde_json::from_slice::<StrictValue>(&bytes)
        .map(|v| v.0)
        .map_err(|_| "Expected one JSON document with unique keys")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: String,
    url: String,
    enabled: bool,
    target_ref: String,
    checkpoint_namespace: String,
}

fn safe_text(s: &str) -> bool {
    !s.chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn validate(targets: &[Target]) -> Result<(), &'static str> {
    if !(1..=32).contains(&targets.len()) || !targets.iter().any(|t| t.enabled) {
        return Err("Supply 1 to 32 ordered destinations with at least one enabled");
    }
    let mut ids = HashSet::new();
    for t in targets {
        if !ids.insert(&t.id) {
            return Err("Destination IDs must be unique");
        }
        validate_target_fields(&t.id, &t.url, &t.target_ref).map_err(|_| INVALID_TARGET)?;
        validate_checkpoint_namespace(&t.checkpoint_namespace).map_err(|_| INVALID_TARGET)?;
        if !safe_text(&t.url)
            || !safe_text(&t.target_ref)
            || !safe_text(&t.checkpoint_namespace)
            || (!t.url.starts_with('/') && t.url.contains(['?', '#']))
        {
            return Err(INVALID_TARGET);
        }
    }
    Ok(())
}

fn proposed(repo: &Repository) -> Result<Vec<Target>, &'static str> {
    if !repo.path.to_str().is_some_and(safe_text) {
        return Err("The repository path must not contain control characters");
    }
    let targets: Vec<_> = targets_from_v1(repo)
        .map_err(|_| INVALID_CONFIG)?
        .into_iter()
        .map(|t| Target {
            id: t.id,
            url: t.url,
            enabled: true,
            target_ref: t.target_ref,
            checkpoint_namespace: "refs/meshed/checkpoints".into(),
        })
        .collect();
    validate(&targets)?;
    Ok(targets)
}

pub fn enrollment(id: &str, path: &Path) -> Result<CommandV1, &'static str> {
    let mut document = input(path, CONFIG_LIMIT)?;
    let config = validate_config(document.clone()).map_err(|_| INVALID_CONFIG)?;
    let selected = config
        .repos
        .iter()
        .find(|r| r.id == id)
        .ok_or(INVALID_CONFIG)?;
    proposed(selected)?;
    // Preserve the original top-level options, but no unrelated repository crosses IPC.
    document["repos"]
        .as_array_mut()
        .ok_or(INVALID_CONFIG)?
        .retain(|r| r["id"] == id);
    if serde_json::to_vec(&document)
        .map_err(|_| INVALID_CONFIG)?
        .len()
        > CONFIG_LIMIT
    {
        return Err("Serialized enrollment configuration exceeds 1 MiB");
    }
    Ok(CommandV1::PreviewEnrollment {
        config: json!({"id":id,"config":document}),
    })
}

fn parse_targets(value: &Value) -> Result<Vec<Target>, &'static str> {
    // serde also decodes a struct from positional arrays. The wire contract requires objects.
    let rows = value.as_array().ok_or(INVALID_TARGET)?;
    if rows.len() > 32 || !rows.iter().all(Value::is_object) {
        return Err("Supply up to 32 destination objects");
    }
    let targets = Vec::<Target>::deserialize(value).map_err(|_| INVALID_TARGET)?;
    validate(&targets)?;
    Ok(targets)
}

pub fn destinations(id: &str, revision: u64, path: &Path) -> Result<CommandV1, &'static str> {
    let targets = input(path, MAX_FRAME_SIZE)?;
    parse_targets(&targets)?;
    Ok(CommandV1::PreviewTargets {
        repo_id: RepoId(id.to_owned()),
        expected_revision: Revision(revision),
        targets,
    })
}

// Exclude SSH user information from display. Only validated URLs reach this function.
fn endpoint(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next().unwrap_or_default();
        if let Some((user, _)) = authority.rsplit_once('@') {
            return format!("ssh://{}", &rest[user.len() + 1..]);
        }
    } else if !url.starts_with('/')
        && !url.starts_with("https://")
        && let Some((_, rest)) = url.split_once('@')
    {
        return rest.to_owned();
    }
    url.to_owned()
}

fn projected_targets(expected: &[Target], response: &Value) -> Result<Vec<Value>, &'static str> {
    let received = response
        .as_array()
        .filter(|a| a.len() == expected.len())
        .ok_or(INVALID_REPLY)?;
    expected
        .iter()
        .zip(received)
        .map(|(t, row)| {
            if row["id"] != t.id
                || row["enabled"] != t.enabled
                || row["url"] != t.url
                || row["ref"] != t.target_ref
                || row["checkpoint_namespace"] != t.checkpoint_namespace
            {
                return Err(INVALID_REPLY);
            }
            Ok(json!({
                "id": t.id,
                "enabled": t.enabled,
                "endpoint": endpoint(&t.url),
                "ref": t.target_ref,
                "checkpoint_namespace": t.checkpoint_namespace,
            }))
        })
        .collect()
}

fn observations(targets: &[Target], response: &Value) -> Result<Vec<Value>, &'static str> {
    let rows = response
        .as_array()
        .filter(|a| a.len() == targets.len())
        .ok_or(INVALID_REPLY)?;
    targets
        .iter()
        .zip(rows)
        .map(|(target, row)| {
            let sha = row["sha"].as_str().ok_or(INVALID_REPLY)?;
            if row["target_id"] != target.id
                || !matches!(sha.len(), 40 | 64)
                || !sha.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err(INVALID_REPLY);
            }
            Ok(json!({"target_id":target.id,"sha":sha}))
        })
        .collect()
}

pub fn project(command: &CommandV1, result: CommandResultV1) -> Result<Value, &'static str> {
    let (id, value, targets, repo, effect) = match (command, result) {
        (
            CommandV1::PreviewTargets {
                repo_id,
                expected_revision,
                targets,
            },
            CommandResultV1::Targets(value),
        ) if value["revision"].as_u64() == Some(expected_revision.0) => (
            repo_id.0.as_str(),
            value,
            parse_targets(targets)?,
            None,
            "replace_targets",
        ),
        (CommandV1::PreviewEnrollment { config }, CommandResultV1::Enrollment(value)) => {
            let id = config["id"].as_str().ok_or(INVALID_CONFIG)?;
            let repo = validate_config(config["config"].clone())
                .map_err(|_| INVALID_CONFIG)?
                .repos
                .into_iter()
                .find(|r| r.id == id)
                .ok_or(INVALID_CONFIG)?;
            (
                id,
                value,
                proposed(&repo)?,
                Some(repo),
                "create_paused_repository",
            )
        }
        _ => return Err(INVALID_REPLY),
    };
    let details = &value["details"];
    let preview = value["preview_id"].as_str().ok_or(INVALID_REPLY)?;
    let revision = value["revision"].as_u64().ok_or(INVALID_REPLY)?;
    if preview.len() != 32
        || !preview
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || value["write_capability_verified"] != false
        || details["repository_id"] != id
        || details["effects"] != json!([effect])
    {
        return Err(INVALID_REPLY);
    }
    let mut data = json!({
        "preview_id": preview,
        "revision": revision.to_string(),
        "repository_id": id,
        "write_capability_verified": false,
        "effects": [effect],
        "targets": projected_targets(&targets, &details["targets"])?,
    });
    if let Some(repo) = repo {
        let source = details["source"].as_str().ok_or(INVALID_REPLY)?;
        if !Path::new(source).is_absolute()
            || (repo.path != Path::new(source)
                && !repo
                    .path
                    .canonicalize()
                    .is_ok_and(|p| p == Path::new(source)))
            || source.len() > 4096
            || !safe_text(source)
            || details["rollback"] != "automatic rollback is unavailable"
        {
            return Err(INVALID_REPLY);
        }
        data["source"] = json!(source);
        data["input_branch"] = json!(repo.branch);
        data["input_groups"] = json!(repo.groups.iter().map(|g| &g.path).collect::<Vec<_>>());
        data["paused"] = json!(true);
        data["automatic_rollback_available"] = json!(false);
        data["advertised"] = json!(observations(&targets, &details["advertised"])?);
    }
    Ok(data)
}

/// Render only the validated projection above.
pub fn human(data: &Value) -> String {
    let mut output = format!(
        "Preview {} for {} at revision {}\n",
        data["preview_id"].as_str().unwrap(),
        data["repository_id"].as_str().unwrap(),
        data["revision"].as_str().unwrap()
    );
    if let Some(source) = data["source"].as_str() {
        writeln!(
            output,
            "Would create a paused repository from {source}. Automatic rollback is unavailable."
        )
        .unwrap();
        writeln!(
            output,
            "Input branch {} and group paths {}",
            data["input_branch"], data["input_groups"]
        )
        .unwrap();
        writeln!(
            output,
            "Advertised tips are observations only. Apply revalidates without pinning them."
        )
        .unwrap();
        for row in data["advertised"].as_array().unwrap() {
            writeln!(
                output,
                "  {}  {}",
                row["target_id"].as_str().unwrap(),
                row["sha"].as_str().unwrap()
            )
            .unwrap();
        }
    } else {
        writeln!(output, "Would replace all destinations in the order shown.").unwrap();
    }
    writeln!(output, "  ID  State  Endpoint  Ref  Checkpoint namespace").unwrap();
    for target in data["targets"].as_array().unwrap() {
        writeln!(
            output,
            "  {}  {}  {}  {}  {}",
            target["id"].as_str().unwrap(),
            if target["enabled"] == true {
                "enabled"
            } else {
                "disabled"
            },
            target["endpoint"].as_str().unwrap(),
            target["ref"].as_str().unwrap(),
            target["checkpoint_namespace"].as_str().unwrap()
        )
        .unwrap();
    }
    output.push_str("Write capability is unverified. No configuration changes made.");
    output
}
