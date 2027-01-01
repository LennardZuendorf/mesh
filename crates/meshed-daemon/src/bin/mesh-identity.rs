use meshed_daemon::provider;
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--version" => println!("mesh-identity {}", env!("CARGO_PKG_VERSION")),
        [action] if action == "get" => {
            if provider::credential_operation().await.is_err() {
                println!("quit=true");
                return ExitCode::FAILURE;
            }
        }
        [action] if action == "store" || action == "erase" => {}
        [action, state]
            if matches!(action.as_str(), "ssh-prepare" | "ssh-public" | "ssh-verify") =>
        {
            let reply = match provider::ssh_setup(action, std::path::Path::new(state)).await {
                Ok(data) => serde_json::json!({"ok": data}),
                Err(error) => serde_json::json!({"error": error}),
            };
            println!("{reply}");
        }
        [action, state] if action == "private-gh-login" => {
            let reply = match provider::private_gh_setup(std::path::Path::new(state)).await {
                Ok(data) => serde_json::json!({"ok": data}),
                Err(error) => serde_json::json!({"error": error}),
            };
            println!("{reply}");
        }
        [action, profile, generation, image] if action == "guided-login" => {
            if let Err(err) = provider::guided_login(profile, generation, image).await {
                eprintln!("Dedicated GitHub login failed ({err:?}).");
                return ExitCode::FAILURE;
            }
        }
        [action, profile, generation, image] if action == "login" => {
            match provider::login(profile, generation, image).await {
                Ok((session_id, account_id)) => println!(
                    "{}",
                    serde_json::json!({"container":{"session_id":session_id,"account_id":account_id}})
                ),
                Err(err) => {
                    eprintln!("Dedicated GitHub login failed ({err:?}).");
                    return ExitCode::FAILURE;
                }
            }
        }
        _ => {
            eprintln!(
                "Usage: mesh-identity login PROFILE GENERATION IMAGE@sha256:DIGEST\nStart a dedicated GitHub.com session in the local container runtime. Use a reviewed image with gh and a private keyring. Reauthorize if it stops."
            );
            return ExitCode::from(u8::from(
                !matches!(args.as_slice(),[a] if a=="--help"||a=="-h"),
            ));
        }
    }
    ExitCode::SUCCESS
}
