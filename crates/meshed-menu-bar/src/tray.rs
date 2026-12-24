use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
};

use block2::RcBlock;
use meshed_menu_bar::{
    menu::{MenuModel, project_menu},
    status::{FeedSettings, FeedState, run_status_feed},
};
use muda::ContextMenu;
use objc2::{AnyThread, MainThreadMarker, rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{
    NSAccessibility, NSImage, NSMenu, NSMenuDidBeginTrackingNotification,
    NSMenuDidEndTrackingNotification, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
    NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{NSData, NSNotificationCenter, NSObjectProtocol, NSSize, NSString};
use tauri::ActivationPolicy;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

struct WakeObserver {
    center: Retained<NSNotificationCenter>,
    observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}
impl Drop for WakeObserver {
    fn drop(&mut self) {
        unsafe { self.center.removeObserver((*self.observer).as_ref()) }
    }
}
thread_local! {
    static WAKE: RefCell<Option<WakeObserver>> = const { RefCell::new(None) };
    static STATUS: RefCell<Option<NativeStatus>> = const { RefCell::new(None) };
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<Option<(MenuModel, oneshot::Sender<()>)>> = const { RefCell::new(None) };
}

fn install_wake(sender: mpsc::Sender<()>) {
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let callback = RcBlock::new(move |_| {
        let _ = sender.try_send(());
    });
    // The workspace center retains the block and its observer until removal.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            None,
            &callback,
        )
    };
    WAKE.with(|slot| *slot.borrow_mut() = Some(WakeObserver { center, observer }));
}

fn runtime_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (None, None, None) => Ok(PathBuf::from(
            std::env::var_os("HOME").ok_or("HOME is unavailable")?,
        )
        .join(".local/state/meshed")),
        (Some(flag), Some(path), None) if flag == "--runtime" => Ok(path.into()),
        _ => Err("usage: meshed-menu-bar [--runtime PATH]".into()),
    }
}

struct NativeStatus {
    bar: Retained<NSStatusBar>,
    item: Retained<NSStatusItem>,
    normal: Retained<NSImage>,
    attention: Retained<NSImage>,
    menu: Option<muda::Menu>,
    observers: Vec<WakeObserver>,
}

impl Drop for NativeStatus {
    fn drop(&mut self) {
        self.item.setMenu(None);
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

fn install_status() -> Result<(), &'static str> {
    let marker = MainThreadMarker::new().ok_or("not on main thread")?;
    let bar = NSStatusBar::systemStatusBar();
    let normal = image(include_bytes!("../icons/mesh.png"))?;
    let attention = image(include_bytes!("../icons/mesh-attention.png"))?;
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    let button = item.button(marker).ok_or("status button unavailable")?;
    button.setAccessibilityLabel(Some(&NSString::from_str("Mesh")));
    button.setImage(Some(&normal));
    STATUS.with(|slot| {
        *slot.borrow_mut() = Some(NativeStatus {
            bar,
            item,
            normal,
            attention,
            menu: None,
            observers: Vec::new(),
        })
    });
    Ok(())
}

fn label(text: &str) -> String {
    text.replace('&', "&&")
}

fn render_tray(
    app: &tauri::AppHandle,
    model: &MenuModel,
) -> Result<(), Box<dyn std::error::Error>> {
    let marker = MainThreadMarker::new().ok_or("not on main thread")?;
    let menu = muda::Menu::new();
    menu.append(&muda::MenuItem::new(label(&model.summary), false, None))?;
    for repo in &model.repositories {
        menu.append(&muda::PredefinedMenuItem::separator())?;
        menu.append(&muda::MenuItem::new(label(&repo.heading), false, None))?;
        for destination in &repo.destinations {
            menu.append(&muda::MenuItem::new(
                label(&format!("  {destination}")),
                false,
                None,
            ))?;
        }
    }
    menu.append(&muda::PredefinedMenuItem::separator())?;
    menu.append(&muda::MenuItem::with_id("quit", "Quit Mesh", true, None))?;
    // Muda owns this pointer; retain the Menu while AppKit displays it.
    let native =
        unsafe { menu.ns_menu().cast::<NSMenu>().as_ref() }.ok_or("native menu unavailable")?;
    let center = NSNotificationCenter::defaultCenter();
    let begin = RcBlock::new(move |_| TRACKING.with(|tracking| tracking.set(true)));
    let app = app.clone();
    let end = RcBlock::new(move |_| {
        TRACKING.with(|tracking| tracking.set(false));
        let app = app.clone();
        // Tauri executes main-thread calls inline from this callback. Dispatch from its
        // async runtime instead so the tracking notification has fully returned first.
        tauri::async_runtime::spawn(async move {
            let dispatch = app.clone();
            if app
                .run_on_main_thread(move || flush_pending(&dispatch))
                .is_err()
            {
                eprintln!("Mesh menu update could not be dispatched");
            }
        });
    });
    // Both callbacks are sendable; AppKit posts these menu notifications on the main thread.
    let observers = unsafe {
        vec![
            WakeObserver {
                center: center.clone(),
                observer: center.addObserverForName_object_queue_usingBlock(
                    Some(NSMenuDidBeginTrackingNotification),
                    Some(native.as_ref()),
                    None,
                    &begin,
                ),
            },
            WakeObserver {
                center: center.clone(),
                observer: center.addObserverForName_object_queue_usingBlock(
                    Some(NSMenuDidEndTrackingNotification),
                    Some(native.as_ref()),
                    None,
                    &end,
                ),
            },
        ]
    };
    STATUS.with(|slot| -> Result<(), Box<dyn std::error::Error>> {
        let mut slot = slot.borrow_mut();
        let status = slot.as_mut().ok_or("status item unavailable")?;
        let button = status
            .item
            .button(marker)
            .ok_or("status button unavailable")?;
        let image = if model.attention {
            &status.attention
        } else {
            &status.normal
        };
        button.setImage(Some(image));
        status.item.setMenu(Some(native));
        status.menu = Some(menu);
        status.observers = observers;
        Ok(())
    })
}

fn queue_render(app: &tauri::AppHandle, model: MenuModel, done: oneshot::Sender<()>) {
    if TRACKING.with(Cell::get) {
        PENDING.with(|slot| {
            // The async consumer waits for this acknowledgement before reading another model.
            assert!(slot.borrow().is_none(), "only one render can be pending");
            *slot.borrow_mut() = Some((model, done));
        });
    } else {
        if let Err(error) = render_tray(app, &model) {
            eprintln!("Mesh menu update failed: {error}");
        }
        let _ = done.send(());
    }
}

fn flush_pending(app: &tauri::AppHandle) {
    if TRACKING.with(Cell::get) {
        return;
    }
    let pending = PENDING.with(|slot| slot.borrow_mut().take());
    if let Some((model, done)) = pending {
        queue_render(app, model, done);
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = runtime_path()?;
    let settings = FeedSettings {
        socket: runtime.join("daemon.sock"),
        credential: runtime.join("admin.credential"),
    };
    let cancel = CancellationToken::new();
    let cancel_quit = cancel.clone();
    let (wake_tx, wake_rx) = mpsc::channel(1);
    let (state_tx, mut state_rx) = mpsc::channel(16);
    let cancel_exit = cancel.clone();
    tauri::Builder::default()
        .on_menu_event(move |app, event| {
            if event.id().as_ref() == "quit" {
                cancel_quit.cancel();
                app.exit(0);
            }
        })
        .setup(move |app| {
            app.set_activation_policy(ActivationPolicy::Accessory);
            let handle = app.handle().clone();
            install_status()?;
            render_tray(
                &handle,
                &project_menu(&FeedState::Unavailable { last: None }),
            )?;
            install_wake(wake_tx);
            tauri::async_runtime::spawn(run_status_feed(settings, wake_rx, state_tx, cancel));
            tauri::async_runtime::spawn(async move {
                while let Some(state) = state_rx.recv().await {
                    let model = project_menu(&state);
                    let (done_tx, done_rx) = oneshot::channel();
                    let app = handle.clone();
                    if handle
                        .run_on_main_thread(move || queue_render(&app, model, done_tx))
                        .is_err()
                    {
                        break;
                    }
                    if done_rx.await.is_err() {
                        break;
                    }
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())?
        .run(move |_app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                cancel_exit.cancel();
                PENDING.with(|slot| {
                    slot.borrow_mut().take();
                });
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
