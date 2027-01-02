//! GitHub profile setup. Only the authenticated daemon verifies identities.
use super::*;
use clap::ValueEnum;
use meshed_core::backup::transport::remote_component;
use std::io::{self, BufRead, IsTerminal, Read, Write};

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    App,
    PrivateGh,
    Container,
    Ssh,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
enum ApiMethod {
    App,
    PrivateGh,
    Container,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub(crate) struct GithubSetup {
    /// Reusable destination ID
    #[arg(value_parser=repository_id)]
    name: String,
    /// Omit this option for guided setup on a terminal
    #[arg(long, value_enum)]
    method: Option<Method>,
    /// GitHub.com or a reviewed Enterprise Cloud host such as example.ghe.com
    #[arg(long, default_value = "github.com")]
    host: String,
    /// Use the App for API requests when Git uses SSH
    #[arg(long, value_parser = ["app"])]
    api_method: Option<String>,
    /// Lowercase SHA-256 digest of the dedicated ssh.key file
    #[arg(long)]
    key_id: Option<String>,
    /// Lowercase SHA-256 digest of the independently verified known_hosts file
    #[arg(long)]
    host_key: Option<String>,
    /// GitHub organization or login
    #[arg(long)]
    owner: Option<String>,
    /// Increase when replacing a signer, account, session or permission
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u64).range(1..))]
    generation: u64,
    /// Permit private repository creation. Existing storage only by default
    #[arg(long)]
    create: bool,
    /// Numeric ID from the GitHub App settings
    #[arg(long)]
    app_id: Option<u64>,
    /// Numeric installation ID for the selected owner
    #[arg(long)]
    installation_id: Option<u64>,
    /// SHA-256 reference of the protected App PEM. Never enter a key or token
    #[arg(long)]
    signer_id: Option<String>,
    /// Start a dedicated login in this local image pinned by SHA-256
    #[arg(long,conflicts_with_all=["session_id","account_id"])]
    image: Option<String>,
    /// Full container ID returned by mesh-identity login
    #[arg(long)]
    session_id: Option<String>,
    /// Numeric GitHub user ID for private gh or a dedicated container session
    #[arg(long)]
    account_id: Option<u64>,
    /// Save verified grant references to a new private file at this absolute path
    #[arg(long)]
    save_grant: Option<PathBuf>,
}

fn digest(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn ask(text: &str) -> Result<String, &'static str> {
    let mut line = String::new();
    eprint!("{text} ");
    io::stderr()
        .flush()
        .map_err(|_| "Cannot display the setup prompt.")?;
    io::stdin()
        .lock()
        .take(513)
        .read_line(&mut line)
        .map_err(|_| "Cannot read setup input.")?;
    if line.len() > 512 || line.trim().is_empty() {
        return Err("Setup cancelled.");
    }
    Ok(line.trim().into())
}

impl GithubSetup {
    // Read interactive input before the CLI intercepts signals. A closed
    // terminal or Ctrl-C cannot authorize either a login or a mutation.
    pub(super) fn prepare(self, json: bool) -> Result<Self, &'static str> {
        if !github_host(&self.host) {
            return Err(
                "Use github.com or a lowercase Enterprise Cloud host such as example.ghe.com.",
            );
        }
        if self.method.is_some() {
            return Ok(self);
        }
        if json || !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err("Supply --method or use a terminal for guided setup.");
        }
        self.guided(ask)
    }

    fn guided(
        mut self,
        mut ask: impl FnMut(&str) -> Result<String, &'static str>,
    ) -> Result<Self, &'static str> {
        eprintln!(
            "{} setup · existing private repositories by default.\nUse public IDs only. Never paste passwords, private keys or tokens.",
            self.host
        );
        if self.owner.is_none() {
            self.owner = Some(ask("GitHub owner or organization?")?)
        }
        let choices = if self.host == "github.com" {
            "Choose GitHub App, private GitHub CLI, dedicated SSH or an existing container route [app/private-gh/ssh/container]"
        } else {
            "Choose GitHub App, private GitHub CLI or dedicated SSH [app/private-gh/ssh]"
        };
        let method = match ask(choices)?.as_str() {
            "app" => Method::App,
            "private-gh" => Method::PrivateGh,
            "container" if self.host == "github.com" => Method::Container,
            "ssh" => Method::Ssh,
            _ => return Err("Choose a listed GitHub method."),
        };
        self.method = Some(method);
        let authority = match method {
            Method::App => ApiMethod::App,
            Method::PrivateGh => ApiMethod::PrivateGh,
            Method::Container => ApiMethod::Container,
            Method::Ssh => {
                eprintln!(
                    "Use mesh identity ssh prepare, public and verify to stage and check a dedicated key. Prefer a repository deploy key. An account key inherits the account's repository access. Use the reviewed GitHub App for API access."
                );
                self.key_id = Some(ask("SHA-256 digest of ssh.key?")?);
                self.host_key = Some(ask("SHA-256 digest of known_hosts?")?);
                self.api_method = Some("app".into());
                ApiMethod::App
            }
        };
        let id = |value: String| value.parse::<u64>().map_err(|_| "Expected a numeric ID.");
        match authority {
            ApiMethod::App => {
                eprintln!(
                    "Install your App for the selected owner. Grant metadata read and organization members read where needed. App delivery over HTTPS also requires contents read/write."
                );
                eprintln!(
                    "Keep the signer under WRITER_STATE/identities/{}/{}/app.pem in private directories with file mode 0600.",
                    self.name, self.generation
                );
                self.app_id = Some(id(ask("App ID?")?)?);
                self.installation_id = Some(id(ask("Installation ID?")?)?);
                self.signer_id = Some(ask("SHA-256 reference of the signer file?")?);
            }
            ApiMethod::PrivateGh => {
                eprintln!(
                    "First use mesh identity gh login for this profile, host, owner and generation with a token issued for Mesh."
                );
                self.account_id = Some(id(ask("GitHub account ID?")?)?);
            }
            ApiMethod::Container => {
                eprintln!(
                    "Authorize only a dedicated GitHub account. GitHub CLI may request access to other repositories visible to this account."
                );
                match ask("Start a separate login or reuse a dedicated session? [login/session]")?
                    .as_str()
                {
                    "login" => {
                        self.image = Some(ask(
                            "Reviewed local image with gh and a private keyring (name@sha256:digest)?",
                        )?)
                    }
                    "session" => {
                        self.session_id = Some(ask("Full container ID?")?);
                        self.account_id = Some(id(ask("GitHub account ID?")?)?);
                    }
                    _ => return Err("Choose login or session."),
                }
            }
        }
        if !self.create {
            if authority == ApiMethod::App {
                eprintln!(
                    "Creating repositories requires repository administration write and installation on all repositories in the organization."
                );
            }
            self.create = match ask("Allow creation of private repositories? [yes/no]")?.as_str() {
                "yes" => true,
                "no" => false,
                _ => return Err("Choose yes or no."),
            };
        }
        Ok(self)
    }

    async fn login(
        &self,
        image: &str,
        helper_child: &mut Option<tokio::process::Child>,
    ) -> Result<GithubAuthority, Failure> {
        use std::{os::unix::fs::MetadataExt, process::Stdio};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
        let failed = || {
            Failure::new(
                5,
                "login_failed",
                "Could not verify the dedicated login.",
                "Check the local runtime, pinned image and private keyring. Run mesh destination setup again.",
            )
        };
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return Err(Failure::input("Start the dedicated login from a terminal."));
        }
        let helper = std::env::current_exe()
            .map_err(|_| failed())?
            .with_file_name("mesh-identity");
        let meta = helper.symlink_metadata().map_err(|_| failed())?;
        if !meta.is_file()
            || meta.mode() & 0o022 != 0
            || (meta.uid() != 0 && meta.uid() != unsafe { libc::geteuid() })
        {
            return Err(failed());
        }
        // The helper owns login cancellation, timeout and container cleanup.
        let child = helper_child.insert(
            tokio::process::Command::new(helper)
                .env_clear()
                .current_dir("/")
                .env("PATH", "/usr/bin:/bin")
                .args([
                    "guided-login",
                    &self.name,
                    &self.generation.to_string(),
                    image,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .map_err(|_| failed())?,
        );
        let mut data = Vec::new();
        // A single bounded line transfers the reference. The helper stays
        // alive until finish_login acknowledges delivery or cancels setup.
        let output = child.stdout.take().ok_or_else(failed)?;
        BufReader::new(output.take(1025))
            .read_until(b'\n', &mut data)
            .await
            .map_err(|_| failed())?;
        if data.last() != Some(&b'\n') || data.len() > 1024 {
            return Err(failed());
        }
        match serde_json::from_slice(&data).map_err(|_| failed())? {
            GithubAuthority::Container {
                session_id,
                account_id,
            } if digest(&session_id) && account_id > 0 => Ok(GithubAuthority::Container {
                session_id,
                account_id,
            }),
            _ => Err(failed()),
        }
    }

    pub(super) async fn command(
        &self,
        helper_child: &mut Option<tokio::process::Child>,
    ) -> Result<CommandV1, Failure> {
        let owner = self
            .owner
            .as_ref()
            .filter(|s| remote_component(s))
            .ok_or_else(|| Failure::input("Choose a GitHub owner."))?;
        let app = (self.app_id, self.installation_id, self.signer_id.as_ref());
        let container = (
            self.account_id,
            self.session_id.as_ref(),
            self.image.as_deref(),
        );
        let (authority, git) = match (
            self.method,
            self.api_method.as_deref(),
            self.key_id.as_ref(),
            self.host_key.as_ref(),
        ) {
            (Some(Method::App), None, None, None) => (ApiMethod::App, GitIdentity::GithubHttps),
            (Some(Method::PrivateGh), None, None, None) => {
                (ApiMethod::PrivateGh, GitIdentity::GithubHttps)
            }
            (Some(Method::Container), None, None, None) => {
                if self.host != "github.com" {
                    return Err(Failure::input(
                        "Use a GitHub App for Enterprise Cloud API access.",
                    ));
                }
                (ApiMethod::Container, GitIdentity::GithubHttps)
            }
            (Some(Method::Ssh), Some("app"), Some(key), Some(host))
                if digest(key) && digest(host) =>
            {
                (
                    ApiMethod::App,
                    GitIdentity::Ssh {
                        key_id: key.clone(),
                        host_key: host.clone(),
                    },
                )
            }
            _ => {
                return Err(Failure::input(
                    "Only SSH requires --api-method app and both --key-id and --host-key as lowercase SHA-256 digests.",
                ));
            }
        };
        let api = match (authority, app, container) {
            (ApiMethod::PrivateGh, (None, None, None), (Some(account_id), None, None))
                if account_id > 0 =>
            {
                GithubAuthority::PrivateGh { account_id }
            }
            (
                ApiMethod::App,
                (Some(app_id), Some(installation_id), Some(signer_id)),
                (None, None, None),
            ) if app_id > 0 && installation_id > 0 && digest(signer_id) => GithubAuthority::App {
                app_id,
                installation_id,
                signer_id: signer_id.clone(),
            },
            (
                ApiMethod::Container,
                (None, None, None),
                (Some(account_id), Some(session_id), None),
            ) if account_id > 0 && digest(session_id) => GithubAuthority::Container {
                account_id,
                session_id: session_id.clone(),
            },
            (ApiMethod::Container, (None, None, None), (None, None, Some(image))) => {
                self.login(image, helper_child).await?
            }
            _ => {
                return Err(Failure::input(
                    "Supply App, installation and signer IDs, an account ID for private gh, or a dedicated container image or session reference.",
                ));
            }
        };
        let principal = match api {
            GithubAuthority::App {
                installation_id, ..
            } => installation_id,
            GithubAuthority::Container { account_id, .. }
            | GithubAuthority::PrivateGh { account_id } => account_id,
        };
        let profile = Profile {
            profile_id: ProfileId(self.name.clone()),
            label: self.name.clone(),
            revision: Revision(0),
            host: self.host.clone(),
            owner: owner.clone(),
            account: Account::Github {
                user_id: principal,
                owner_id: 0,
                login: String::new(),
                context: None,
            },
            transport: Transport::Isolated {
                grant: Grant {
                    generation: self.generation,
                    git,
                    api: Some(api),
                    create: self.create,
                },
            },
            byte_limit: GITHUB_FILE_LIMIT,
        };
        Ok(CommandV1::Backup(BackupCommand::Preview(Change::Profile(
            Box::new(profile),
        ))))
    }

    pub(super) fn review(
        &self,
        cmd: &BackupCommand,
        reply: BackupReply,
    ) -> Result<Record, Failure> {
        let (BackupCommand::Preview(Change::Profile(requested)), BackupReply::Preview(preview)) =
            (cmd, &reply)
        else {
            return Err(Failure::protocol());
        };
        let profile = preview
            .profiles
            .iter()
            .find(|p| p.profile_id == requested.profile_id)
            .ok_or_else(Failure::protocol)?;
        let (
            Account::Github {
                user_id,
                owner_id,
                login,
                context: None,
            },
            Account::Github {
                user_id: expected, ..
            },
            Transport::Isolated { grant },
        ) = (&profile.account, &requested.account, &profile.transport)
        else {
            return Err(Failure::protocol());
        };
        if expected != user_id
            || *owner_id == 0
            || !remote_component(login)
            || profile.revision.0 == 0
            || profile.host != requested.host
            || profile.owner != requested.owner
            || profile.transport != requested.transport
            || profile.byte_limit != requested.byte_limit
            || profile.label != requested.label
            || preview
                .profiles
                .iter()
                .filter(|p| p.profile_id == requested.profile_id)
                .count()
                != 1
        {
            return Err(Failure::protocol());
        }
        let (principal,method,mut permissions)=match grant.api{
            Some(GithubAuthority::App{app_id,..})=>(
                "installation",format!("GitHub App {app_id}"),
                "Read repository metadata and organization members where needed. Read and write contents in the selected repository.".to_string(),
            ),
            Some(GithubAuthority::PrivateGh{..})=>(
                "account","Private GitHub CLI".into(),
                "Access follows the scope of the dedicated Mesh credential.".to_string(),
            ),
            Some(GithubAuthority::Container{..})=>(
                "account","Dedicated container gh".into(),
                "Read owner and access metadata. Read and write repository contents. The CLI login may have wider account access.".to_string(),
            ),
            _=>return Err(Failure::protocol()),
        };
        let transport = if let GitIdentity::Ssh { key_id, host_key } = &grant.git {
            permissions = "API identity checks owner and access metadata. A dedicated SSH key handles Git reads and writes. Account keys inherit account access. Verify Git separately before enabling sync.".to_owned();
            format!("Dedicated SSH · key file SHA-256 {key_id} · known hosts SHA-256 {host_key}")
        } else {
            "HTTPS".to_owned()
        };
        let destination = if grant.create {
            if matches!(grant.api, Some(GithubAuthority::App { .. })) {
                permissions.push_str(" Creation requires repository administration write and installation on all repositories in this organization.");
            }
            format!(
                "{}/{} · allow new private mesh-<binding-id> repositories",
                profile.host, profile.owner
            )
        } else {
            format!(
                "{}/{} · existing private repositories only",
                profile.host, profile.owner
            )
        };
        let recovery = format!(
            "After the first verified sync, use mesh sync recovery export and store the record separately. To reconnect, run mesh destination setup {} --host {} --runtime DIR with a higher --generation and --save-grant FILE. Recovery extraction requires --grant-file. Use --identity-root for the protected App or SSH key storage, or for the original writer state associated with a private gh Keychain entry.",
            self.name, profile.host
        );
        let mut lines=vec![
            format!("{method} · verified {principal} {login} ({user_id})"),
            format!("Git transport · {transport}"),
            format!("Destination · {destination} · owner ID {owner_id}"),
            format!("Requested permissions · {permissions}"),
            "Backup commit author and committer · Mesh <mesh@localhost>".to_owned(),
            "Confirm each exact repository and its readers in mesh sync preview before enabling sync.".to_owned(),
            recovery.clone(),
        ];
        let mut setup = json!({
            "method":method,
            "host":profile.host,
            "transport":if matches!(grant.git,GitIdentity::Ssh{..}) {"ssh"} else {"https"},
            "principal_id":user_id.to_string(),
            "owner_id":owner_id.to_string(),
            "destination":destination,
            "permissions":permissions,
            "recovery":recovery,
            "grant":grant
        });
        let mut record = render(cmd, reply)?;
        if let Some(path) = &self.save_grant {
            let bytes =
                serde_json::to_vec_pretty(&setup["grant"]).map_err(|_| Failure::protocol())?;
            meshed_core::backup::restore::write_new_private_file(path,&bytes).map_err(|_|{
                Failure::input("Cannot save grant references. Use a new absolute file path in an existing private directory.")
            })?;
            lines.push(format!(
                "Saved grant references to {}",
                safe(&path.to_string_lossy())
            ));
        }
        revisions(&mut setup);
        record.data["setup"] = setup;
        record.human = format!("{}\n\n{}", lines.join("\n"), record.human);
        Ok(record)
    }
}

#[cfg(test)]
#[path = "../../tests/wizard/guided.rs"]
mod tests;
