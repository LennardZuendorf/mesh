#[cfg(target_os = "macos")]
#[tokio::main(flavor = "current_thread")]
async fn main() {
    if std::env::args_os().len() != 1 || meshed_daemon::isolation::worker().await.is_err() {
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    std::process::exit(1);
}
