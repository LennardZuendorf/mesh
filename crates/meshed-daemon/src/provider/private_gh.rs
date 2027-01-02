//! A Mesh-owned Keychain entry authorizes each bundled gh API process. No gh
//! authentication command runs, so gh cannot use a personal login or fall
//! back to writing a token into its configuration.
use super::identity_owner::{self, Admission, Mutation, Owner};
use super::*;
#[cfg(test)]
use std::os::unix::fs::PermissionsExt;

fn grant(p: &Profile) -> Result<&Grant, BackupError> {
    validate_input(p, true)?;
    let Transport::Isolated { grant } = &p.transport else {
        return Err(BackupError::Invalid);
    };
    if !matches!(
        (&grant.git, &grant.api),
        (
            GitIdentity::GithubHttps,
            Some(GithubAuthority::PrivateGh { .. })
        )
    ) {
        return Err(BackupError::Invalid);
    }
    Ok(grant)
}

fn scope(state: &Path, p: &Profile) -> Result<String, BackupError> {
    let identity = private_dir(state)?;
    let generation = grant(p)?.generation;
    Ok(format!(
        "com.meshed.private-gh.v1/{}/{}/{}/{}/{}/{}/{generation}",
        identity.uid(),
        identity.dev(),
        identity.ino(),
        p.host,
        p.profile_id.0,
        p.owner,
    ))
}

fn token_account(p: &Profile) -> Result<String, BackupError> {
    let Some(GithubAuthority::PrivateGh { account_id }) = grant(p)?.api else {
        return Err(BackupError::Invalid);
    };
    Ok(account_id.to_string())
}

fn bundle_tool() -> Result<PathBuf, BackupError> {
    crate::isolation::bundled_tool("gh").map_err(|error| match error {
        crate::isolation::Error::MissingPackage => BackupError::Unsupported,
        _ => BackupError::Unavailable,
    })
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn command(gh: &Path, dir: &Path, token: &str) -> Command {
    let mut cmd = credentials::command(gh);
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("GH_CONFIG_DIR", dir)
        .env("GH_TOKEN", token)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_PAGER", "cat")
        .env("NO_COLOR", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

#[cfg(test)]
fn temp(state: &Path) -> Result<tempfile::TempDir, BackupError> {
    private_dir(state)?;
    tempfile::Builder::new()
        .prefix(".mesh-gh-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(state)
        .map_err(|_| BackupError::Io)
}

async fn gh_request(
    provider: &Provider,
    p: &Profile,
    token: &str,
    endpoint: &str,
    input: Option<&[u8]>,
) -> Result<Option<Value>, BackupError> {
    let request = serde_json::to_vec(&serde_json::json!({"github_api":{
        "host":p.host, "endpoint":endpoint, "token":token, "generation":grant(p)?.generation,
        "body":input.map(|bytes| std::str::from_utf8(bytes).map_err(|_|BackupError::Invalid)).transpose()?
    }})).map_err(|_|BackupError::Invalid)?;
    let worker = crate::isolation::api_worker().map_err(|_| BackupError::Unsupported)?;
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

fn check_account(p: &Profile, user: &Value) -> Result<(), BackupError> {
    let Account::Github { user_id, login, .. } = &p.account else {
        return Err(BackupError::Invalid);
    };
    if numeric_id(user)? != *user_id || (!login.is_empty() && user["login"] != *login) {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(())
}

pub(super) async fn request(
    provider: &Provider,
    p: &Profile,
    g: &Grant,
    endpoint: &str,
    input: Option<&[u8]>,
) -> Result<Option<Value>, BackupError> {
    if input.is_some() && !g.create {
        return Err(BackupError::AccessDenied);
    }
    let token = keychain::read(&scope(&provider.identity_root, p)?, &token_account(p)?)?;
    gh_request(provider, p, &token, endpoint, input).await
}

pub(super) async fn git_token(provider: &Provider, p: &Profile) -> Result<String, BackupError> {
    let token = keychain::read(&scope(&provider.identity_root, p)?, &token_account(p)?)?;
    let user = gh_request(provider, p, &token, "/user", None)
        .await?
        .ok_or(BackupError::Unverified)?;
    check_account(p, &user)?;
    Ok(token)
}

pub async fn private_gh_setup(state: &Path) -> Result<Value, BackupError> {
    const ACTION: &str = "private-gh-login";
    let identity_owner::Request {
        setup: p,
        approval,
        key,
        revision,
        import_fd,
        session,
    } = identity_owner::read_request::<Profile>()?;
    let mut owner = Owner::connect(state, session).await?;
    let scope = scope(state, &p)?;
    validate_profile(&p)?;
    let Account::Github { login: account, .. } = &p.account else {
        return Err(BackupError::Invalid);
    };
    let generation = grant(&p)?.generation;
    match (approval, key, revision, import_fd) {
        (None, None, None, None) => {
            bundle_tool()?;
            let (preview, expires) = owner.preview(ACTION, &p)?;
            Ok(serde_json::json!({
                "stage": "preview", "preview": preview, "revision": owner.revision(),
                "expires_at": expires, "host": p.host, "login": account,
                "generation": generation, "owner": p.owner, "setup": p,
            }))
        }
        (Some(approval), Some(key), Some(revision), Some(fd)) => {
            let material = identity_owner::import(fd)?;
            let token = credentials::token_line(material.clone())?;
            let admission = Mutation::admit(
                &mut owner,
                state,
                ACTION,
                &p,
                (&approval, revision),
                &key,
                Some(&material),
            )
            .await?;
            let mut mutation = match admission {
                Admission::Replay(result) => return Ok(result),
                Admission::Apply(mutation) => mutation,
            };
            let token_account = token_account(&p)?;
            let result = serde_json::json!({
                "stage": "identity_ready", "host": p.host, "login": account,
                "owner": p.owner, "generation": generation, "profile": p,
            });
            bundle_tool()?;
            if mutation.credential_verified()
                && keychain::read(&scope, &token_account).is_ok_and(|saved| saved == token)
            {
                return mutation.complete(result);
            }
            mutation.authorize(&mut owner, state).await?;
            let provider = Provider::new(state);
            let user = gh_request(&provider, &p, &token, "/user", None)
                .await?
                .ok_or(BackupError::Unverified)?;
            check_account(&p, &user)?;
            if p.owner == *account {
                let Account::Github {
                    user_id, owner_id, ..
                } = p.account
                else {
                    return Err(BackupError::Invalid);
                };
                if user_id != owner_id {
                    return Err(BackupError::IdentityMismatch);
                }
            } else {
                let owner = gh_request(&provider, &p, &token, &format!("/orgs/{}", p.owner), None)
                    .await?
                    .ok_or(BackupError::Unverified)?;
                let Account::Github { owner_id, .. } = p.account else {
                    return Err(BackupError::Invalid);
                };
                if owner["login"] != p.owner || numeric_id(&owner)? != owner_id {
                    return Err(BackupError::IdentityMismatch);
                }
            }
            mutation.authorize(&mut owner, state).await?;
            mutation.record_credential_verification()?;
            keychain::store(&scope, &token_account, &token)?;
            mutation.complete(result)
        }
        _ => Err(BackupError::Invalid),
    }
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::*;
    use std::{
        ffi::{CString, c_void},
        os::unix::ffi::OsStrExt,
        ptr, slice,
    };

    type Reference = *const c_void;

    // Match SecKeychainAttribute and SecKeychainAttributeList from SecBase.h.
    #[repr(C)]
    struct Attribute {
        tag: u32,
        len: u32,
        data: *const u8,
    }

    #[repr(C)]
    struct Attributes {
        count: u32,
        attrs: *const Attribute,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            allocator: Reference,
            bytes: *const libc::c_char,
            encoding: u32,
        ) -> Reference;
        fn CFArrayCreate(
            allocator: Reference,
            values: *const Reference,
            count: isize,
            callbacks: Reference,
        ) -> Reference;
        fn CFRelease(value: Reference);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecTrustedApplicationCreateFromPath(
            path: *const libc::c_char,
            app: *mut Reference,
        ) -> i32;
        fn SecAccessCreate(label: Reference, trusted: Reference, access: *mut Reference) -> i32;
        fn SecKeychainItemCreateFromContent(
            class: u32,
            attributes: *mut Attributes,
            password_len: u32,
            password: *const u8,
            keychain: Reference,
            access: Reference,
            item: *mut Reference,
        ) -> i32;
        fn SecKeychainFindGenericPassword(
            keychain: *const c_void,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            password_len: *mut u32,
            password: *mut *mut c_void,
            item: *mut *mut c_void,
        ) -> i32;
        fn SecKeychainItemFreeContent(attributes: *const c_void, data: *mut c_void) -> i32;
    }

    pub(super) fn read(scope: &str, account: &str) -> Result<String, BackupError> {
        let mut len = 0;
        let mut secret = ptr::null_mut();
        let status = unsafe {
            SecKeychainFindGenericPassword(
                ptr::null(),
                scope.len() as u32,
                scope.as_ptr(),
                account.len() as u32,
                account.as_ptr(),
                &mut len,
                &mut secret,
                ptr::null_mut(),
            )
        };
        if status != 0 || secret.is_null() {
            return Err(BackupError::SignInRequired);
        }
        let value = if (1..=8192).contains(&len) {
            let bytes = unsafe { slice::from_raw_parts(secret.cast::<u8>(), len as usize) };
            credentials::token_line(bytes.to_vec())
        } else {
            Err(BackupError::Unverified)
        };
        unsafe { SecKeychainItemFreeContent(ptr::null(), secret) };
        value
    }

    struct Owned(Reference);

    impl Owned {
        fn checked(value: Reference) -> Result<Self, BackupError> {
            if value.is_null() {
                Err(BackupError::SignInRequired)
            } else {
                Ok(Self(value))
            }
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) };
        }
    }

    fn trusted(path: &Path) -> Result<Owned, BackupError> {
        if path.canonicalize().ok().as_deref() != Some(path) || !path.is_file() {
            return Err(BackupError::UnsafePath);
        }
        let name = CString::new(path.as_os_str().as_bytes()).map_err(|_| BackupError::Invalid)?;
        let mut application = ptr::null();
        let status =
            unsafe { SecTrustedApplicationCreateFromPath(name.as_ptr(), &mut application) };
        if status != 0 {
            return Err(BackupError::SignInRequired);
        }
        Owned::checked(application)
    }

    pub(super) fn store(scope: &str, account: &str, token: &str) -> Result<(), BackupError> {
        // The helper and daemon have distinct signed code identities. Grant
        // access to those two verified executables at item creation.
        bundle_tool()?;
        let exe = std::env::current_exe().map_err(|_| BackupError::Unavailable)?;
        let helper = trusted(&exe)?;
        let daemon = trusted(&exe.with_file_name("meshed-daemon"))?;
        let list = [helper.0, daemon.0];
        let trusted = Owned::checked(unsafe {
            CFArrayCreate(ptr::null(), list.as_ptr(), list.len() as isize, ptr::null())
        })?;
        let label = Owned::checked(unsafe {
            CFStringCreateWithCString(
                ptr::null(),
                c"Mesh private GitHub credential".as_ptr(),
                0x0800_0100,
            )
        })?;
        let mut access = ptr::null();
        if unsafe { SecAccessCreate(label.0, trusted.0, &mut access) } != 0 {
            return Err(BackupError::SignInRequired);
        }
        let access = Owned::checked(access)?;
        let attrs = [
            Attribute {
                tag: u32::from_be_bytes(*b"svce"),
                len: scope.len() as u32,
                data: scope.as_ptr(),
            },
            Attribute {
                tag: u32::from_be_bytes(*b"acct"),
                len: account.len() as u32,
                data: account.as_ptr(),
            },
        ];
        let mut list = Attributes {
            count: attrs.len() as u32,
            attrs: attrs.as_ptr(),
        };
        let status = unsafe {
            SecKeychainItemCreateFromContent(
                u32::from_be_bytes(*b"genp"),
                &mut list,
                token.len() as u32,
                token.as_ptr(),
                ptr::null(),
                access.0,
                ptr::null_mut(),
            )
        };
        match status {
            0 => Ok(()),
            // Same approved input may be replayed after the caller lost the
            // reply. A different token requires a fresh reviewed generation.
            -25299 if read(scope, account).is_ok_and(|saved| saved == token) => Ok(()),
            -25299 => Err(BackupError::Conflict),
            _ => Err(BackupError::SignInRequired),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod keychain {
    use super::*;
    pub(super) fn read(_: &str, _: &str) -> Result<String, BackupError> {
        Err(BackupError::Unsupported)
    }

    pub(super) fn store(_: &str, _: &str, _: &str) -> Result<(), BackupError> {
        Err(BackupError::Unsupported)
    }
}

#[cfg(test)]
#[path = "../../tests/provider/private_gh_setup.rs"]
mod tests;
