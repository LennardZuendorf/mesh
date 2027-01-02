//! Installation authority. The signing key never leaves protected storage.
use super::*;
use crate::isolation::{AppApiJob, AppApiRequest, Error as IsolationError};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

async fn github(
    host: &str,
    provider: &Provider,
    endpoint: &str,
    bearer: &str,
    generation: u64,
    payload: Option<&[u8]>,
) -> Result<Option<Value>, BackupError> {
    if !github_host(host) || !credentials::valid_token(bearer) || !endpoint.starts_with('/') {
        return Err(BackupError::Unverified);
    }
    // Linux retains its existing system transport. This route cannot be
    // selected by a failed package check or by profile configuration on macOS.
    #[cfg(target_os = "linux")]
    {
        #[cfg(test)]
        let system = provider.test_tools.is_none();
        #[cfg(not(test))]
        let system = true;
        if system {
            let mut cmd = crate::isolation::app_http_command(std::path::Path::new("/usr/bin/curl"));
            cmd.current_dir("/")
                .env("HOME", "/dev/null")
                .env("LC_ALL", "C");
            if let Some(body) = payload {
                cmd.arg("--data-binary")
                    .arg(std::str::from_utf8(body).map_err(|_| BackupError::Invalid)?);
            }
            cmd.arg(format!("https://api.{host}{endpoint}"));
            let auth = format!("Authorization: Bearer {bearer}\n");
            let output = run_bounded(cmd, TIMEOUT, Some(auth.as_bytes()), &provider.context())
                .await
                .map_err(|_| BackupError::Unavailable)?;
            return Provider::decode_response(&output, payload.is_some());
        }
    }
    let request = serde_json::to_vec(&AppApiJob {
        github_app_api: AppApiRequest {
            host: host.into(),
            endpoint: endpoint.into(),
            token: bearer.into(),
            generation,
            body: payload
                .map(std::str::from_utf8)
                .transpose()
                .map_err(|_| BackupError::Invalid)?
                .map(str::to_owned),
        },
    })
    .map_err(|_| BackupError::Invalid)?;
    let worker = crate::isolation::api_worker();
    #[cfg(test)]
    let worker = provider
        .test_tools
        .as_ref()
        .map_or(worker, |d| Ok(d.join("mesh-transfer")));
    let worker = worker.map_err(|error| match error {
        IsolationError::MissingPackage => BackupError::Unsupported,
        _ => BackupError::Unavailable,
    })?;
    let output = run_bounded(
        credentials::command(&worker),
        TIMEOUT,
        Some(&request),
        &provider.context(),
    )
    .await
    .map_err(|_| BackupError::Unavailable)?;
    if !output.status.success() {
        return Err(BackupError::Unavailable);
    }
    serde_json::from_slice(&output.stdout).map_err(|_| BackupError::Unverified)?
}

fn check_installation(
    p: &Profile,
    grant: &Grant,
    info: &Value,
) -> Result<(Profile, bool), BackupError> {
    let Some(GithubAuthority::App {
        app_id,
        installation_id,
        ..
    }) = grant.api
    else {
        return Err(BackupError::Invalid);
    };
    let account = &info["account"];
    let owner = numeric_id(account)?;
    if numeric_id(info)? != installation_id
        || info["app_id"] != app_id
        || info["target_id"] != owner
        || account["login"] != p.owner
        || info.get("suspended_at") != Some(&Value::Null)
    {
        return Err(BackupError::IdentityMismatch);
    }
    let org = match account["type"].as_str() {
        Some("Organization") => true,
        Some("User") if !grant.create => false,
        _ => return Err(BackupError::AccessDenied),
    };
    // Only the App-backed HTTPS route uses installation tokens for Git.
    // Check this before setup can approve a profile or create storage.
    if grant.git == GitIdentity::GithubHttps && info["permissions"]["contents"] != "write" {
        return Err(BackupError::AccessDenied);
    }
    if grant.create
        && (info["permissions"]["administration"] != "write"
            || info["repository_selection"] != "all")
    {
        return Err(BackupError::AccessDenied);
    }
    let mut out = p.clone();
    let Account::Github {
        user_id,
        owner_id,
        login,
        ..
    } = &mut out.account
    else {
        return Err(BackupError::Invalid);
    };
    let name = info["app_slug"]
        .as_str()
        .filter(|s| component(s))
        .ok_or(BackupError::Unverified)?;
    if (*user_id != 0 && *user_id != installation_id)
        || (*owner_id != 0 && *owner_id != owner)
        || (!login.is_empty() && login != name)
    {
        return Err(BackupError::IdentityMismatch);
    }
    *user_id = installation_id;
    *owner_id = owner;
    *login = name.to_owned();
    Ok((out, org))
}

// OpenSSL reads the exact verified key over its bounded stdin. Send the
// small public JWT challenge on a separate pipe. No path is reopened.
async fn sign_challenge(
    mut cmd: Command,
    key: &[u8],
    body: &str,
    ctx: &OperationContext,
) -> Result<Vec<u8>, BackupError> {
    use std::{io::Write, os::fd::AsRawFd};
    if body.len() > 512 {
        return Err(BackupError::Invalid);
    }
    let (reader, mut writer) = std::io::pipe().map_err(|_| BackupError::Unavailable)?;
    writer
        .write_all(body.as_bytes())
        .map_err(|_| BackupError::Unavailable)?;
    drop(writer);
    let fd = reader.as_raw_fd();
    if fd < 3 {
        return Err(BackupError::Unavailable);
    }
    cmd.args(["dgst", "-sha256", "-passin", "pass:", "-sign", "/dev/stdin"])
        .arg(format!("/dev/fd/{fd}"));
    // SAFETY: reader is owned by the closure. fcntl is async-signal-safe,
    // and only the signer child inherits this descriptor across exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    credentials::invoke(cmd, Some(key), ctx).await
}

async fn signed(
    provider: &Provider,
    p: &Profile,
    grant: &Grant,
) -> Result<(String, u64, Profile, bool), BackupError> {
    let Some(GithubAuthority::App {
        app_id,
        installation_id,
        ref signer_id,
    }) = grant.api
    else {
        return Err(BackupError::Invalid);
    };
    let key = credentials::directory(&provider.identity_root, p, grant)?.join("app.pem");
    let key = credentials::pin(&key, signer_id)?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = json!({"iat":now-60,"exp":now+300,"iss":app_id});
    let body = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
    let signer = PathBuf::from("/usr/bin/openssl");
    #[cfg(test)]
    let signer = provider
        .test_tools
        .as_ref()
        .map_or(signer, |d| d.join("openssl"));
    let signature = sign_challenge(
        credentials::command(&signer),
        &key,
        &body,
        &provider.context(),
    )
    .await?;
    if !(256..=1024).contains(&signature.len()) {
        return Err(BackupError::SignInRequired);
    }
    let jwt = format!("{body}.{}", URL_SAFE_NO_PAD.encode(signature));
    let identity = github(
        &p.host,
        provider,
        &format!("/app/installations/{installation_id}"),
        &jwt,
        grant.generation,
        None,
    )
    .await?
    .ok_or(BackupError::AccessDenied)?;
    let (pinned, org) = check_installation(p, grant, &identity)?;
    Ok((jwt, installation_id, pinned, org))
}
pub(super) async fn discover(
    provider: &Provider,
    p: &Profile,
    grant: &Grant,
) -> Result<(Profile, Option<Value>), BackupError> {
    let (_, _, pinned, org) = signed(provider, p, grant).await?;
    let organization = if org {
        let data = request(
            provider,
            &pinned,
            grant,
            &format!("/orgs/{}", p.owner),
            None,
        )
        .await?
        .ok_or(BackupError::AccessDenied)?;
        let Account::Github { owner_id, .. } = pinned.account else {
            return Err(BackupError::Invalid);
        };
        if numeric_id(&data)? != owner_id || data["login"] != p.owner {
            return Err(BackupError::IdentityMismatch);
        }
        Some(data)
    } else {
        None
    };
    Ok((pinned, organization))
}

fn checked_token(response: &Value, repo: Option<u64>) -> Result<String, BackupError> {
    let expiry = response["expires_at"]
        .as_str()
        .and_then(|v| OffsetDateTime::parse(v, &Rfc3339).ok())
        .ok_or(BackupError::Unverified)?;
    let ttl = (expiry - OffsetDateTime::now_utc()).whole_seconds();
    if !(30..=3660).contains(&ttl) {
        return Err(BackupError::SignInRequired);
    }
    if let Some(id) = repo
        && (response["permissions"]["contents"] != "write"
            || response["permissions"]
                .as_object()
                .is_none_or(|permissions| {
                    permissions.iter().any(|(name, access)| {
                        name != "contents" && !(name == "metadata" && access == "read")
                    })
                })
            || response["repositories"]
                .as_array()
                .is_none_or(|rows| rows.len() != 1 || rows[0]["id"] != id))
    {
        return Err(BackupError::AccessDenied);
    }
    response["token"]
        .as_str()
        .filter(|v| credentials::valid_token(v))
        .map(str::to_owned)
        .ok_or(BackupError::Unverified)
}

async fn token(
    provider: &Provider,
    p: &Profile,
    grant: &Grant,
    body: Value,
    repo: Option<u64>,
) -> Result<String, BackupError> {
    let (jwt, id, _, _) = signed(provider, p, grant).await?;
    let response = github(
        &p.host,
        provider,
        &format!("/app/installations/{id}/access_tokens"),
        &jwt,
        grant.generation,
        Some(body.to_string().as_bytes()),
    )
    .await?
    .ok_or(BackupError::AccessDenied)?;
    let actual = response["permissions"]
        .as_object()
        .ok_or(BackupError::Unverified)?;
    let requested = body["permissions"]
        .as_object()
        .ok_or(BackupError::Invalid)?;
    if actual.iter().any(|(name, access)| {
        !(name == "metadata" && access == "read") && requested.get(name) != Some(access)
    }) || requested
        .iter()
        .any(|(name, access)| actual.get(name) != Some(access))
    {
        return Err(BackupError::AccessDenied);
    }
    checked_token(&response, repo)
}

pub(super) async fn git_token(
    provider: &Provider,
    p: &Profile,
    grant: &Grant,
    id: u64,
) -> Result<String, BackupError> {
    token(
        provider,
        p,
        grant,
        json!({"repository_ids":[id],"permissions":{"contents":"write"}}),
        Some(id),
    )
    .await
}

pub(super) async fn request(
    provider: &Provider,
    p: &Profile,
    grant: &Grant,
    endpoint: &str,
    input: Option<&[u8]>,
) -> Result<Option<Value>, BackupError> {
    let permissions = if input.is_some() {
        if !grant.create || endpoint != format!("/orgs/{}/repos", p.owner) {
            return Err(BackupError::AccessDenied);
        }
        json!({"administration":"write"})
    } else if endpoint.starts_with("/orgs/") {
        json!({"members":"read"})
    } else {
        json!({"metadata":"read"})
    };
    let auth = token(provider, p, grant, json!({"permissions":permissions}), None).await?;
    github(&p.host, provider, endpoint, &auth, grant.generation, input).await
}

#[cfg(test)]
#[path = "../../tests/provider/app.rs"]
mod tests;
