use std::cell::Cell;

use objc2_app_kit::{NSColor, NSStatusBarButton, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

const WIDTH: f64 = 416.0;
const HEIGHT: f64 = 420.0;

// AppKit coordinates are points with the origin at the bottom left, including
// negative origins on secondary displays.
fn panel_frame(anchor: NSRect, visible: NSRect, height: f64) -> NSRect {
    let width = WIDTH.min(visible.size.width.max(0.0));
    let top = anchor.origin.y.min(visible.origin.y + visible.size.height);
    let height = height.max(0.0).min((top - visible.origin.y).max(0.0));
    let x = (anchor.origin.x + anchor.size.width / 2.0 - width / 2.0).clamp(
        visible.origin.x,
        visible.origin.x + visible.size.width - width,
    );
    NSRect::new(NSPoint::new(x, top - height), NSSize::new(width, height))
}

pub struct Panel {
    window: WebviewWindow,
    content_height: Cell<f64>,
}

impl Panel {
    pub fn new(app: &tauri::AppHandle) -> tauri::Result<Self> {
        let window =
            WebviewWindowBuilder::new(app, "mesh-status", WebviewUrl::App("index.html".into()))
                .on_navigation(|url| {
                    matches!(url.as_str(), "tauri://localhost" | "tauri://localhost/")
                })
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .title("mesh sync status")
                .visible(false)
                .focused(false)
                .focusable(true)
                .decorations(false)
                .resizable(false)
                .shadow(true)
                .skip_taskbar(true)
                .inner_size(WIDTH, HEIGHT)
                .build()?;
        // The window remains transparent only at the clipped corners; the web
        // content itself paints an opaque background. AppKit retains its shadow.
        let native = unsafe { &*window.ns_window()?.cast::<NSWindow>() };
        native.setOpaque(false);
        native.setBackgroundColor(Some(&NSColor::clearColor()));
        let content = native.contentView().ok_or(tauri::Error::WindowNotFound)?;
        content.setWantsLayer(true);
        let layer = content.layer().ok_or(tauri::Error::WindowNotFound)?;
        layer.setCornerRadius(12.0);
        layer.setMasksToBounds(true);
        Ok(Self {
            window,
            content_height: Cell::new(HEIGHT),
        })
    }

    pub fn is_visible(&self) -> tauri::Result<bool> {
        self.window.is_visible()
    }

    pub fn toggle(&self, button: &NSStatusBarButton) -> tauri::Result<()> {
        if self.window.is_visible()? {
            self.dismiss()
        } else {
            self.refit(button)?;
            self.window.show()?;
            if let Err(error) = self.window.set_focus() {
                let _ = self.dismiss();
                return Err(error);
            }
            Ok(())
        }
    }

    pub fn is_focused(&self) -> tauri::Result<bool> {
        self.window.is_focused()
    }

    pub fn dismiss(&self) -> tauri::Result<()> {
        self.window.hide()
    }

    pub fn fit(&self, button: &NSStatusBarButton, content_height: f64) -> tauri::Result<()> {
        if self.content_height.get() == content_height {
            return Ok(());
        }
        let visible = self.is_visible()?;
        let previous = self.content_height.replace(content_height);
        if visible && let Err(error) = self.refit(button) {
            self.content_height.set(previous);
            return Err(error);
        }
        Ok(())
    }

    pub fn refit(&self, button: &NSStatusBarButton) -> tauri::Result<()> {
        let button_window = button.window().ok_or(tauri::Error::WindowNotFound)?;
        let screen = button_window.screen().ok_or(tauri::Error::WindowNotFound)?;
        let anchor =
            button_window.convertRectToScreen(button.convertRect_toView(button.bounds(), None));
        let frame = panel_frame(anchor, screen.visibleFrame(), self.content_height.get());
        if frame.size.width <= 0.0 || frame.size.height <= 0.0 {
            return Err(tauri::Error::WindowNotFound);
        }
        // Tauri guarantees this pointer belongs to the window and it is only
        // accessed on the AppKit main thread.
        let window = unsafe { &*self.window.ns_window()?.cast::<NSWindow>() };
        window.setFrame_display(frame, true);
        window.setFrameOrigin(frame.origin);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    #[test]
    fn panel_fits_content_below_the_same_top_edge() {
        let visible = rect(0.0, 0.0, 1440.0, 900.0);
        let anchor = rect(700.0, 875.0, 22.0, 25.0);

        for requested_height in [160.0, 560.0, 2000.0] {
            let frame = panel_frame(anchor, visible, requested_height);
            assert_eq!(frame.size.width, 416.0);
            assert_eq!(frame.size.height, requested_height.min(anchor.origin.y));
            assert_eq!(frame.origin.y + frame.size.height, anchor.origin.y);
        }
    }

    #[test]
    fn panel_frame_centers_and_clamps_in_screen_points() {
        let visible = rect(-1440.5, 800.25, 1440.5, 900.5);
        let anchor = rect(-850.25, 1680.5, 30.5, 22.0);
        let frame = panel_frame(anchor, visible, 420.25);
        assert_eq!(
            frame.origin.x + frame.size.width / 2.0,
            anchor.origin.x + anchor.size.width / 2.0
        );
        assert_eq!(frame.origin.y + frame.size.height, anchor.origin.y);
        let edge = panel_frame(rect(-10.0, 1680.5, 10.0, 20.0), visible, 420.0);
        assert_eq!(
            edge.origin.x + edge.size.width,
            visible.origin.x + visible.size.width
        );
        let small = rect(-500.25, 1100.5, 220.5, 100.25);
        let anchor = rect(-300.0, 1180.75, 12.0, 20.0);
        let fitted = panel_frame(anchor, small, 1000.0);
        assert!(fitted.size.width <= small.size.width && fitted.size.height <= small.size.height);
        assert!(fitted.origin.y + fitted.size.height <= anchor.origin.y);
        assert!(fitted.origin.y >= small.origin.y);
    }
}
