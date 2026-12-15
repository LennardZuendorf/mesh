#[cfg(target_os = "macos")]
mod panel;
#[cfg(any(target_os = "macos", test))]
mod preview_config;
#[cfg(target_os = "macos")]
mod tray;

#[cfg(target_os = "macos")]
fn main() {
    if let Err(error) = tray::run() {
        eprintln!("Mesh could not start: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("Mesh menu bar is available on macOS only");
}
