use crate::{
    panel::Panel,
    preview_config::{ConfigAvailability, PreviewConfig},
};
use block2::RcBlock;
use meshed_menu_bar::{
    display::{DisplayStream, PanelUpdate},
    menu::{StatusModel, TrayAttention},
    scheduled,
    status::{FeedSettings, FeedState, run_status_feed},
};
use objc2::{
    AllocAnyThread, MainThreadMarker, define_class, msg_send,
    rc::Retained,
    runtime::{NSObject, ProtocolObject},
    sel,
};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSApplicationDidChangeScreenParametersNotification,
    NSEventMask, NSImage, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSWindow,
    NSWindowDidResignKeyNotification, NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{
    NSArray, NSData, NSNotificationCenter, NSObjectProtocol, NSOperationQueue, NSSize, NSString,
    NSURL,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::Mutex,
};
use tauri::{ActivationPolicy, Manager, WindowEvent};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Observer {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}
impl Drop for Observer {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver((*self.observer).as_ref()) }
    }
}
thread_local! {
    static WAKE: RefCell<Option<Observer>> = const { RefCell::new(None) };
    static STATUS: RefCell<Option<NativeStatus>> = const { RefCell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    static DISPLAY: RefCell<DisplayStream> = RefCell::new(DisplayStream::default());
    static SUBSCRIBER: RefCell<Option<tauri::ipc::Channel<PanelUpdate>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "MeshStatusAction"]
    struct StatusAction;
    impl StatusAction {
        #[unsafe(method(toggle:))]
        fn toggle(&self, _sender: &objc2::runtime::AnyObject) {
            GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
            STATUS.with(|slot| {
                if let Some(status) = slot.borrow().as_ref()
                    && let Some(marker) = MainThreadMarker::new()
                    && let Some(button) = status.item.button(marker)
                    {
                    let opening = !status.panel.is_visible().unwrap_or(false);
                    if let Err(error) = status.panel.toggle(&button) {
                        eprintln!("Mesh panel toggle failed: {error}");
                    } else if opening {
                        DISPLAY.with(|display| send_update(display.borrow().opened()));
                    }
                }
            });
        }
    }
    unsafe impl NSObjectProtocol for StatusAction {}
);

struct NativeStatus {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    normal: Retained<NSImage>,
    attention: Retained<NSImage>,
    panel: Panel,
    // NSControl does not own its target. Keep it and the notification token
    // alive until the status item is removed on the main thread.
    _target: Retained<StatusAction>,
    _screen_observer: Observer,
    _focus_observer: Observer,
}
impl Drop for NativeStatus {
    fn drop(&mut self) {
        self.bar.removeStatusItem(&self.item);
    }
}
fn image(bytes: &[u8]) -> Result<Retained<NSImage>, &'static str> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))
        .ok_or("invalid status image")?;
    image.setSize(NSSize::new(22.0, 22.0));
    image.setTemplate(true);
    Ok(image)
}
fn install_wake(sender: mpsc::Sender<u64>) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let callback = RcBlock::new(move |_| {
        DISPLAY.with(|display| {
            let mut display = display.borrow_mut();
            if let Ok(permit) = sender.try_reserve() {
                let update = display.invalidate();
                permit.send(display.generation());
                drop(display);
                render_tray(&update.model);
                send_update(update);
            }
            // A full channel already contains a wake that has invalidated the display.
        });
    });
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &callback,
        )
    };
    WAKE.with(|slot| *slot.borrow_mut() = Some(Observer { center, observer }));
}
fn feed_settings(runtime: &std::path::Path, explicit: bool) -> FeedSettings {
    use meshed_client::StatusRole;
    let role = if explicit {
        StatusRole::for_explicit_runtime(runtime)
    } else {
        StatusRole::Observer
    };
    FeedSettings {
        socket: runtime.join("daemon.sock"),
        credential: runtime.join(match role {
            StatusRole::Observer => "observer.credential",
            StatusRole::LegacyAdmin => "admin.credential",
        }),
    }
}

fn runtime_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    resolve_runtime(
        std::env::args_os().skip(1).collect(),
        std::env::var_os("MESH_MENU_BAR_PREVIEW_RUNTIME"),
        std::env::var_os("HOME"),
    )
}
fn resolve_runtime(
    args: Vec<std::ffi::OsString>,
    preview: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    match args.as_slice() {
        [] => match preview {
            Some(path) => {
                let path = PathBuf::from(path);
                if !path.is_absolute() {
                    return Err("preview runtime must be an absolute path".into());
                }
                Ok(path)
            }
            None => {
                let home = PathBuf::from(home.ok_or("HOME is unavailable")?);
                let current = home.join(".local/share/mesh/runtime");
                match current.symlink_metadata() {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        Ok(home.join(".local/state/meshed"))
                    }
                    Err(e) => Err(e.into()),
                    Ok(_) => Ok(current),
                }
            }
        },
        [flag, path] if flag == "--runtime" => Ok(path.into()),
        _ => Err("usage: meshed-menu-bar [--runtime PATH | --check-assets]".into()),
    }
}

fn install_status(app: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let marker = MainThreadMarker::new().ok_or("not on main thread")?;
    let panel = Panel::new(app)?;
    let bar = NSStatusBar::systemStatusBar();
    let normal = image(include_bytes!("../icons/mesh.png"))?;
    let attention = image(include_bytes!("../icons/mesh-attention.png"))?;
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    let button = item.button(marker).ok_or("status button unavailable")?;
    button.setAccessibilityLabel(Some(&NSString::from_str("mesh")));
    button.setImage(Some(&normal));
    let target: Retained<StatusAction> = unsafe { msg_send![StatusAction::alloc(), init] };
    unsafe {
        button.setTarget(Some(&target));
        button.setAction(Some(sel!(toggle:)));
    }
    button.sendActionOn(NSEventMask::LeftMouseDown);
    let center = NSNotificationCenter::defaultCenter();
    let callback = RcBlock::new(move |_| {
        let deferred = RcBlock::new(move || {
            STATUS.with(|slot| {
                if let Some(status) = slot.borrow().as_ref()
                    && status.panel.is_visible().unwrap_or(false)
                {
                    let fitted = MainThreadMarker::new()
                        .and_then(|marker| status.item.button(marker))
                        .is_some_and(|button| status.panel.refit(&button).is_ok());
                    if !fitted {
                        let _ = status.panel.dismiss();
                    }
                }
            })
        });
        // Avoid borrowing STATUS during a synchronous AppKit callback.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&deferred) };
    });
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &callback,
        )
    };
    let native_window = app
        .get_webview_window("mesh-status")
        .ok_or("panel unavailable")?;
    // The pointer is owned by Tauri and remains valid while the panel exists.
    let native = unsafe { &*native_window.ns_window()?.cast::<NSWindow>() };
    let focus_app = app.clone();
    let focus_callback = RcBlock::new(move |_| defer_focus_loss(&focus_app));
    let focus_observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWindowDidResignKeyNotification),
            Some(native.as_ref()),
            None,
            &focus_callback,
        )
    };
    STATUS.with(|slot| {
        *slot.borrow_mut() = Some(NativeStatus {
            bar,
            item,
            normal,
            attention,
            panel,
            _target: target,
            _screen_observer: Observer {
                center: center.clone(),
                observer,
            },
            _focus_observer: Observer {
                center,
                observer: focus_observer,
            },
        })
    });
    Ok(())
}
fn send_update(update: PanelUpdate) {
    SUBSCRIBER.with(|slot| {
        let mut subscriber = slot.borrow_mut();
        if subscriber
            .as_ref()
            .is_some_and(|channel| channel.send(update).is_err())
        {
            *subscriber = None;
        }
    });
}
fn render_tray(model: &StatusModel) {
    STATUS.with(|slot| {
        if let Some(status) = slot.borrow().as_ref()
            && let Some(marker) = MainThreadMarker::new()
            && let Some(button) = status.item.button(marker)
        {
            button.setAccessibilityLabel(Some(&NSString::from_str(match model.tray_attention {
                TrayAttention::LastKnown if model.scheduled => {
                    "mesh, scheduled reports unavailable"
                }
                TrayAttention::None if model.scheduled => "mesh, scheduled sync reports",
                TrayAttention::None if !model.connected => "mesh, status unavailable",
                TrayAttention::None => "mesh, sync status",
                TrayAttention::Current => "mesh, needs attention",
                TrayAttention::LastKnown => "mesh, last known status needs attention",
            })));
            button.setImage(Some(if model.tray_attention != TrayAttention::None {
                &status.attention
            } else {
                &status.normal
            }));
        }
    });
}
fn defer_focus_loss(app: &tauri::AppHandle) {
    let generation = GENERATION.with(Cell::get);
    let app = app.clone();
    let callback = RcBlock::new(move || {
        if GENERATION.with(Cell::get) != generation {
            return;
        }
        if let Some(window) = app.get_webview_window("mesh-status")
            && !window.is_focused().unwrap_or(false)
        {
            STATUS.with(|slot| {
                if let Some(status) = slot.borrow().as_ref() {
                    let _ = status.panel.dismiss();
                }
            });
        }
    });
    // Enqueue after the current event so a status-button action can consume
    // the focus loss by advancing the generation.
    // The block captures a sendable handle and runs on the main queue.
    unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&callback) };
}
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let context = tauri::generate_context!();
    // The archive smoke test must never open AppKit or touch the user's runtime.
    if std::env::args_os().skip(1).eq(["--check-assets"]) {
        if tauri::is_dev() {
            return Err("package requires the Tauri custom protocol".into());
        }
        for path in [
            "index.html",
            "assets/index.css",
            "assets/panel.js",
            "assets/icon.svg",
        ] {
            if context
                .assets()
                .get(&path.into())
                .is_none_or(|asset| asset.is_empty())
            {
                return Err(format!("missing embedded asset {path}").into());
            }
        }
        println!("Mesh {}", context.package_info().version);
        return Ok(());
    }
    enum Source {
        Scheduled(PathBuf),
        Daemon(FeedSettings),
    }
    let report = std::env::args_os().skip(1).eq(["--scheduled-status"]);
    let (source, config) = if cfg!(feature = "scheduled-logs") {
        if std::env::args_os().len() != 1 && !report {
            return Err("usage: meshed-menu-bar [--scheduled-status | --check-assets]".into());
        }
        let home = std::env::home_dir().ok_or("missing home")?.canonicalize()?;
        if report {
            let model = scheduled::read_status(&home, time::OffsetDateTime::now_utc());
            println!("{}", serde_json::to_string(&model)?);
            return Ok(());
        }
        DISPLAY.with(|display| {
            display
                .borrow_mut()
                .publish(&FeedState::Scheduled(scheduled::unavailable()))
        });
        (Source::Scheduled(home), PreviewConfig::hidden())
    } else {
        let mut runtime = runtime_path()?;
        let preview_runtime = std::env::var_os("MESH_MENU_BAR_PREVIEW_RUNTIME").map(PathBuf::from);
        let preview_registry =
            std::env::var_os("MESH_MENU_BAR_PREVIEW_REGISTRY").map(PathBuf::from);
        let explicit = std::env::args_os().len() > 1 || preview_runtime.is_some();
        let config = PreviewConfig::from_launch(
            &runtime,
            preview_runtime.as_deref(),
            preview_registry.as_deref(),
        );
        if config.availability() != ConfigAvailability::Hidden {
            runtime = preview_runtime.expect("visible config has paired runtime");
        }
        let settings = feed_settings(&runtime, explicit);
        (Source::Daemon(settings), config)
    };
    let cancel = CancellationToken::new();
    let (wake_tx, wake_rx) = mpsc::channel(1);
    let (state_tx, mut state_rx) = mpsc::channel(16);
    let cancel_exit = cancel.clone();
    tauri::Builder::default()
        .manage(Mutex::new(config))
        .activate_ignoring_other_apps(false)
        .invoke_handler(tauri::generate_handler![
            subscribe_status,
            dismiss_status,
            quit_mesh,
            fit_status,
            config_availability,
            reveal_config
        ])
        .on_window_event(|window, event| {
            if window.label() != "mesh-status" {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                STATUS.with(|slot| {
                    if let Some(status) = slot.borrow().as_ref() {
                        let _ = status.panel.dismiss();
                    }
                });
            }
        })
        .setup(move |app| {
            app.set_activation_policy(ActivationPolicy::Accessory);
            let handle = app.handle().clone();
            install_status(&handle)?;
            DISPLAY.with(|display| render_tray(&display.borrow().status().model));
            install_wake(wake_tx);
            let daemon = matches!(source, Source::Daemon(_));
            match source {
                Source::Scheduled(home) => {
                    tauri::async_runtime::spawn(scheduled::run(home, wake_rx, state_tx, cancel));
                }
                Source::Daemon(settings) => {
                    tauri::async_runtime::spawn(run_status_feed(
                        settings, wake_rx, state_tx, cancel,
                    ));
                }
            }
            tauri::async_runtime::spawn(async move {
                let mut first = daemon;
                while let Some(state) = state_rx.recv().await {
                    if first {
                        first = false;
                        // The display stream already contains this documented feed seed.
                        if matches!(&state.state, FeedState::Unavailable { last: None }) {
                            continue;
                        }
                        eprintln!(
                            "Mesh status feed did not start with the expected unavailable seed"
                        );
                    }
                    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
                    if handle
                        .run_on_main_thread(move || {
                            DISPLAY.with(|display| {
                                let Some(update) = display.borrow_mut().accept(&state) else {
                                    return;
                                };
                                render_tray(&update.model);
                                send_update(update);
                            });
                            let _ = ack_tx.send(());
                        })
                        .is_err()
                        || ack_rx.await.is_err()
                    {
                        break;
                    }
                }
            });
            Ok(())
        })
        .build(context)?
        .run(move |_app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                cancel_exit.cancel();
                STATUS.with(|slot| {
                    slot.borrow_mut().take();
                });
                WAKE.with(|slot| {
                    slot.borrow_mut().take();
                });
            }
        });
    Ok(())
}

fn check_source(window: &tauri::Webview) -> Result<(), String> {
    if window.label() == "mesh-status" {
        Ok(())
    } else {
        Err("invalid window".into())
    }
}

async fn on_main<F>(app: tauri::AppHandle, action: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = tx.send(action());
    })
    .map_err(|e| e.to_string())?;
    rx.await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn config_availability(
    window: tauri::Webview,
    config: tauri::State<'_, Mutex<PreviewConfig>>,
) -> Result<&'static str, String> {
    check_source(&window)?;
    let config = config.lock().map_err(|_| "config unavailable")?;
    Ok(match config.availability() {
        ConfigAvailability::Hidden => "hidden",
        ConfigAvailability::Available => "available",
        ConfigAvailability::Unavailable => "unavailable",
    })
}

fn empty_body(body: &tauri::ipc::InvokeBody) -> bool {
    matches!(body, tauri::ipc::InvokeBody::Json(value) if value.as_object().is_some_and(|object| object.is_empty()))
}

#[tauri::command]
async fn reveal_config(
    window: tauri::Webview,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    check_source(&window)?;
    if !empty_body(request.body()) {
        return Err("invalid request".into());
    }
    let app = window.app_handle().clone();
    let state_app = app.clone();
    on_main(app, move || {
        let state = state_app.state::<Mutex<PreviewConfig>>();
        let mut config = state.lock().map_err(|_| "config unavailable")?;
        let mut handed_off = false;
        config
            .reveal(|path| {
                if let Some(url) = NSURL::from_file_path(path) {
                    NSWorkspace::sharedWorkspace()
                        .activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
                    handed_off = true;
                }
            })
            .map_err(|_| "config unavailable")?;
        if handed_off {
            Ok(())
        } else {
            Err("config unavailable".into())
        }
    })
    .await
    .map_err(|_| "config unavailable".into())
}

#[tauri::command]
async fn subscribe_status(
    window: tauri::Webview,
    channel: tauri::ipc::Channel<PanelUpdate>,
) -> Result<(), String> {
    check_source(&window)?;
    on_main(window.app_handle().clone(), move || {
        DISPLAY.with(|display| {
            let visible = STATUS.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .is_some_and(|status| status.panel.is_visible().unwrap_or(false))
            });
            let display = display.borrow();
            channel
                .send(if visible {
                    display.opened()
                } else {
                    display.status()
                })
                .map_err(|e| e.to_string())?;
            SUBSCRIBER.with(|slot| *slot.borrow_mut() = Some(channel));
            Ok(())
        })
    })
    .await
}
#[tauri::command]
async fn dismiss_status(window: tauri::Webview) -> Result<(), String> {
    check_source(&window)?;
    on_main(window.app_handle().clone(), || {
        STATUS.with(|slot| {
            let slot = slot.borrow();
            let status = slot.as_ref().ok_or("panel unavailable".to_string())?;
            let focused = status.panel.is_focused().map_err(|e| e.to_string())?;
            status.panel.dismiss().map_err(|e| e.to_string())?;
            if focused
                && let Some(marker) = MainThreadMarker::new()
                && NSApplication::sharedApplication(marker).isActive()
                && let Some(button) = status.item.button(marker)
            {
                button.setAccessibilityFocused(true);
            }
            Ok(())
        })
    })
    .await
}
#[tauri::command]
async fn fit_status(window: tauri::Webview, content_height: f64) -> Result<(), String> {
    check_source(&window)?;
    if !content_height.is_finite() || content_height <= 0.0 {
        return Err("invalid height".into());
    }
    on_main(window.app_handle().clone(), move || {
        STATUS.with(|slot| {
            let slot = slot.borrow();
            let status = slot.as_ref().ok_or("panel unavailable".to_string())?;
            let marker = MainThreadMarker::new().ok_or("not on main thread".to_string())?;
            let button = status
                .item
                .button(marker)
                .ok_or("status button unavailable".to_string())?;
            status
                .panel
                .fit(&button, content_height)
                .map_err(|e| e.to_string())
        })
    })
    .await
}
#[tauri::command]
async fn quit_mesh(window: tauri::Webview) -> Result<(), String> {
    check_source(&window)?;
    let app = window.app_handle().clone();
    let exit_app = app.clone();
    on_main(app, move || {
        exit_app.exit(0);
        Ok(())
    })
    .await
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn reveal_body_must_be_empty_json_object() {
        use tauri::ipc::InvokeBody;
        assert!(empty_body(&InvokeBody::Json(serde_json::json!({}))));
        assert!(!empty_body(&InvokeBody::Json(
            serde_json::json!({"path": "/tmp/a"})
        )));
        assert!(!empty_body(&InvokeBody::Json(serde_json::json!(null))));
        assert!(!empty_body(&InvokeBody::Raw(vec![])));
    }

    #[test]
    fn native_url_preserves_punctuation() {
        let path = std::path::Path::new("/tmp/config space #?%.toml");
        let url = NSURL::from_file_path(path).unwrap();
        assert_eq!(url.to_file_path().unwrap(), path);
    }

    #[test]
    fn default_runtime_prefers_mesh_init_and_never_uses_admin() {
        let home = tempfile::tempdir().unwrap();
        let runtime = home.path().join(".local/share/mesh/runtime");
        let old = home.path().join(".local/state/meshed");
        std::fs::create_dir_all(&old).unwrap();
        let default_path = || resolve_runtime(vec![], None, Some(home.path().into())).unwrap();
        assert_eq!(default_path(), old);
        std::fs::write(old.join("admin.credential"), [0; 32]).unwrap();
        assert_eq!(
            feed_settings(&old, false).credential,
            old.join("observer.credential")
        );
        assert_eq!(
            feed_settings(&old, true).credential,
            old.join("admin.credential")
        );
        std::fs::create_dir_all(&runtime).unwrap();
        assert_eq!(default_path(), runtime);
        std::fs::write(runtime.join("admin.credential"), [0; 32]).unwrap();
        let observer = runtime.join("observer.credential");
        std::fs::write(&observer, [1; 32]).unwrap();
        let pinned = feed_settings(&runtime, true);
        std::fs::remove_file(&observer).unwrap();
        assert_eq!(pinned.credential, observer);
        std::os::unix::fs::symlink("missing", &observer).unwrap();
        assert_eq!(feed_settings(&runtime, true).credential, observer);
    }

    #[test]
    fn preview_runtime_requires_absolute_path_and_cli_wins() {
        let none = Vec::<OsString>::new();
        assert_eq!(
            resolve_runtime(
                none.clone(),
                Some("/tmp/preview".into()),
                Some("/home/user".into())
            )
            .unwrap(),
            PathBuf::from("/tmp/preview")
        );
        assert!(resolve_runtime(none.clone(), Some("".into()), Some("/home/user".into())).is_err());
        assert!(
            resolve_runtime(
                none.clone(),
                Some("relative".into()),
                Some("/home/user".into())
            )
            .is_err()
        );
        assert_eq!(
            resolve_runtime(
                vec!["--runtime".into(), "/tmp/cli".into()],
                Some("relative".into()),
                None
            )
            .unwrap(),
            PathBuf::from("/tmp/cli")
        );
        assert_eq!(
            resolve_runtime(none, None, Some("/home/user".into())).unwrap(),
            PathBuf::from("/home/user/.local/state/meshed")
        );
    }
}
