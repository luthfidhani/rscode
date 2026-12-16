//! Electron's `NativeWindowMac::SetSimpleFullScreen` and `SetFullScreenable` (shell/browser/native_window_mac.mm) on a
//! window's NSWindow.

use gpui::Window;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationPresentationOptions, NSScreen, NSWindowCollectionBehavior, NSWindowStyleMask};
use objc2_foundation::NSRect;

/// What simple full screen changed, put back when it ends.
pub struct Saved {
    frame: NSRect,
    style_mask: NSWindowStyleMask,
    movable: bool,
    presentation: NSApplicationPresentationOptions,
}

/// `SetFullScreenable(false)`: no Space of its own; AppKit needs the auxiliary flag to stop the green button's full
/// screen.
pub fn prepare(window: &Window) {
    let Some(ns_window) = crate::dialog::app_kit_window(window) else { return };
    let behavior = ns_window.collectionBehavior();
    ns_window.setCollectionBehavior(NSWindowCollectionBehavior((behavior.0 & !NSWindowCollectionBehavior::FullScreenPrimary.0) | NSWindowCollectionBehavior::FullScreenAuxiliary.0));
}

/// `SetSimpleFullScreen(true)`: the menu bar and the Dock hide until the pointer reaches them, and the window, without
/// its title bar and not resizable, minimizable or movable, covers its screen.
pub fn enter(window: &Window) -> Option<Saved> {
    let ns_window = crate::dialog::app_kit_window(window)?;
    let mtm = MainThreadMarker::new().expect("GPUI windows live on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    let screen = ns_window.screen().or_else(|| NSScreen::mainScreen(mtm))?;
    let saved = Saved { frame: ns_window.frame(), style_mask: ns_window.styleMask(), movable: ns_window.isMovable(), presentation: app.currentSystemPresentationOptions() };
    app.setPresentationOptions(NSApplicationPresentationOptions(NSApplicationPresentationOptions::AutoHideDock.0 | NSApplicationPresentationOptions::AutoHideMenuBar.0));
    let fixed = NSWindowStyleMask::Titled.0 | NSWindowStyleMask::Resizable.0 | NSWindowStyleMask::Miniaturizable.0;
    ns_window.setStyleMask(NSWindowStyleMask(saved.style_mask.0 & !fixed));
    ns_window.setMovable(false);
    ns_window.setFrame_display_animate(screen.frame(), true, true);
    Some(saved)
}

/// `SetSimpleFullScreen(false)`: the frame, the presentation options and the style mask from before.
pub fn leave(window: &Window, saved: Saved) {
    if let Some(ns_window) = crate::dialog::app_kit_window(window) {
        ns_window.setFrame_display_animate(saved.frame, true, true);
        ns_window.setStyleMask(saved.style_mask);
        ns_window.setMovable(saved.movable);
    }
    closed(saved);
}

/// The presentation options from before, for a window that is gone.
pub fn closed(saved: Saved) {
    let mtm = MainThreadMarker::new().expect("GPUI windows live on the main thread");
    NSApplication::sharedApplication(mtm).setPresentationOptions(saved.presentation);
}
