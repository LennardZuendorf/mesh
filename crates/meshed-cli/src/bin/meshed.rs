#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    meshed_cli::start(env!("CARGO_BIN_NAME")).await
}
