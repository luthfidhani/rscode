//! windowActions.ts `BaseZoomAction` and platform/window/electron-browser/window.ts `applyZoom`: View: Zoom In,
//! Zoom Out and Reset Zoom scale the whole window, as Chromium's page zoom does. A window follows
//! `window.zoomLevel` until Zoom In or Zoom Out gives it a level of its own; with `window.zoomPerWindow` off, every
//! window follows the setting instead.

use config::configuration::Overrides;
use gpui::{Context, Window};
use serde_json::json;

use super::Workbench;
use crate::commands::Outcome;
use crate::windows_state::{MAX_ZOOM_LEVEL, MIN_ZOOM_LEVEL, zoom_level_to_factor};

impl Workbench {
    pub(crate) fn register_window_zoom_commands(&mut self) {
        self.commands.register("workbench.action.zoomIn", |workbench, _, window, cx| {
            workbench.zoom_step(1., window, cx);
            Outcome::done()
        });
        self.commands.register("workbench.action.zoomOut", |workbench, _, window, cx| {
            workbench.zoom_step(-1., window, cx);
            Outcome::done()
        });
        self.commands.register("workbench.action.zoomReset", |workbench, _, window, cx| {
            workbench.zoom_reset(window, cx);
            Outcome::done()
        });
    }

    /// `window.zoomPerWindow`, on unless the setting is exactly `false`.
    fn zoom_per_window(&self) -> bool {
        self.settings.lock().unwrap().get_value(Some("window.zoomPerWindow"), &Overrides::default()) != Some(json!(false))
    }

    /// The `window.zoomLevel` setting: the level a window follows until it has one of its own.
    pub(crate) fn configured_zoom_level(&self) -> f64 {
        crate::windows_state::configured_zoom_level(&self.settings.lock().unwrap())
    }

    /// The level an editor window opens at: the setting while `window.zoomPerWindow` is off, else none (zoom 1).
    pub(crate) fn editor_window_zoom_level(&self) -> Option<f64> {
        (!self.zoom_per_window()).then(|| self.configured_zoom_level())
    }

    /// The level this window shows: its own, else the setting.
    pub(crate) fn current_zoom_level(&self) -> f64 {
        self.zoom_level.unwrap_or_else(|| self.configured_zoom_level())
    }

    fn zoom_step(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) {
        // shortcut: a key in an editor window reaches its owner's workbench, but editor windows keep no zoom
        // level of their own yet; upgrade when editorparts.state carries one per part.
        if window.root::<Workbench>().flatten().is_none() {
            return;
        }
        let level = (self.current_zoom_level() + delta).round();
        if !(MIN_ZOOM_LEVEL..=MAX_ZOOM_LEVEL).contains(&level) {
            return;
        }
        if self.zoom_per_window() {
            self.zoom_level = Some(level);
            window.set_zoom_factor(zoom_level_to_factor(level));
            cx.notify();
        } else {
            self.apply_zoom_to_all_windows(level, window, cx);
        }
    }

    fn zoom_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // shortcut: as `zoom_step`, editor windows have no zoom level of their own yet.
        if window.root::<Workbench>().flatten().is_none() {
            return;
        }
        if self.zoom_per_window() {
            self.zoom_level = None;
            window.set_zoom_factor(zoom_level_to_factor(self.configured_zoom_level()));
            cx.notify();
        } else {
            self.apply_zoom_to_all_windows(0., window, cx);
        }
    }

    /// `applyZoom(level, ApplyZoomTarget.ALL_WINDOWS)`: the setting changes and every window follows it.
    fn apply_zoom_to_all_windows(&mut self, level: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.update_user_setting("window.zoomLevel", json!(level));
        let factor = zoom_level_to_factor(level);
        let current = window.window_handle();
        self.zoom_level = None;
        for handle in cx.windows() {
            if handle == current {
                continue;
            }
            if let Some(workbench) = handle.downcast::<Workbench>() {
                let _ = workbench.update(cx, |workbench, window, cx| {
                    workbench.zoom_level = None;
                    window.set_zoom_factor(factor);
                    cx.notify();
                });
            } else {
                let _ = handle.update(cx, |_, window, _| window.set_zoom_factor(factor));
            }
        }
        window.set_zoom_factor(factor);
        cx.notify();
    }

    /// `windowImpl.ts` `onConfigurationUpdated`: a changed `window.zoomLevel`, or `window.zoomPerWindow` turning
    /// off, zooms the windows that follow the setting. Deferred, because this runs inside the workbench's update.
    pub(super) fn apply_configured_zoom(&mut self, cx: &mut Context<Self>) {
        let level = self.configured_zoom_level();
        let per_window = self.zoom_per_window();
        let factor = zoom_level_to_factor(level);
        cx.defer(move |cx| {
            for handle in cx.windows() {
                if let Some(workbench) = handle.downcast::<Workbench>() {
                    let _ = workbench.update(cx, |workbench, window, cx| {
                        if per_window && workbench.zoom_level.is_some() {
                            return;
                        }
                        workbench.zoom_level = None;
                        window.set_zoom_factor(factor);
                        cx.notify();
                    });
                } else if !per_window {
                    let _ = handle.update(cx, |_, window, _| window.set_zoom_factor(factor));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use config::registry::Registry;
    use config::service::Settings;
    use gpui::{TestAppContext, VisualTestContext};

    use crate::host_sync::HostSync;
    use crate::languages::Languages;
    use crate::theme::load_theme;
    use crate::workbench::Workbench;

    fn workbench(cx: &mut TestAppContext) -> (gpui::Entity<Workbench>, &mut VisualTestContext) {
        let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
        let themes = exthost::scan::scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
        let theme = load_theme(&[themes], "Dark Modern").unwrap();
        let dir = std::env::temp_dir().join(format!("rscode-window-zoom-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("User")).unwrap();
        let settings = Arc::new(Mutex::new(Settings::load(Registry::with_extensions(&[]), dir.join("User"), None)));
        let host = HostSync::new(std::sync::mpsc::channel().0);
        let (workbench, cx) = cx.add_window_view(|_, cx| Workbench::new(theme, app_root, None, Languages::new(&[]), settings, host, cx));
        cx.run_until_parked();
        (workbench, cx)
    }

    fn run(workbench: &gpui::Entity<Workbench>, id: &str, cx: &mut VisualTestContext) {
        workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command(id, Vec::new(), window, cx)));
        cx.run_until_parked();
    }

    fn zoom(cx: &mut VisualTestContext, workbench: &gpui::Entity<Workbench>) -> (f64, f32) {
        let level = workbench.read_with(cx, |workbench, _| workbench.current_zoom_level());
        let factor = cx.update(|window, _| window.zoom_factor());
        (level, factor)
    }

    #[gpui::test]
    fn zoom_in_scales_the_window_and_reset_follows_the_setting(cx: &mut TestAppContext) {
        let (workbench, cx) = workbench(cx);
        assert_eq!(zoom(cx, &workbench), (0., 1.));

        run(&workbench, "workbench.action.zoomIn", cx);
        let (level, factor) = zoom(cx, &workbench);
        assert_eq!(level, 1.);
        assert!((factor - 1.2).abs() < 1e-5, "each level is 20% larger, got {factor}");

        run(&workbench, "workbench.action.zoomOut", cx);
        assert_eq!(zoom(cx, &workbench), (0., 1.));

        run(&workbench, "workbench.action.zoomIn", cx);
        run(&workbench, "workbench.action.zoomReset", cx);
        assert_eq!(zoom(cx, &workbench), (0., 1.), "Reset Zoom returns the window to the window.zoomLevel setting");
    }

    /// Platform input reaches a window through the callback GPUI's `reentrant_window` registers, which replaces the
    /// one `Window::new` registers: a zoomed window must still get pointer positions in its own pixels.
    #[gpui::test]
    fn a_zoomed_window_gets_pointer_positions_in_its_own_pixels(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        use gpui::{InteractiveElement as _, IntoElement, MouseButton, Point, Pixels, Render, Styled as _, div, point, px};

        struct Clicks(Rc<Cell<Option<Point<Pixels>>>>);
        impl Render for Clicks {
            fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let clicked = self.0.clone();
                div().size_full().on_mouse_down(MouseButton::Left, move |event, _, _| clicked.set(Some(event.position)))
            }
        }

        let clicked = Rc::new(Cell::new(None));
        let (_, cx) = cx.add_window_view({
            let clicked = clicked.clone();
            |_, _| Clicks(clicked)
        });
        cx.update(|window, _| window.set_zoom_factor(2.0));
        cx.run_until_parked();

        cx.simulate_mouse_down(point(px(100.), px(60.)), MouseButton::Left, Default::default());

        assert_eq!(clicked.get(), Some(point(px(50.), px(30.))), "the platform's position, divided by the zoom factor");
    }
}
