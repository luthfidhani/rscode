use serde_json::json;

use super::*;
use std::path::Path;
use std::sync::{Arc, Mutex};

use config::registry::Registry;
use config::service::Settings;
use exthost::scan::scan_extension;
use gpui::{TestAppContext, VisualTestContext};

use crate::host_sync::HostSync;
use crate::languages::Languages;
use crate::theme::load_theme;

fn settings_editor_window(cx: &mut TestAppContext) -> (gpui::Entity<Workbench>, &mut VisualTestContext) {
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let themes = scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
    let theme = load_theme(&[themes], "Dark Modern").unwrap();
    let dir = std::env::temp_dir().join(format!("code-gpui-settings-editor-{}-{}", std::process::id(), crate::test_name()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("User")).unwrap();
    let settings = Arc::new(Mutex::new(Settings::load(Registry::with_extensions(&[]), dir.join("User"), None)));
    let (workbench, cx) = cx.add_window_view(|_, cx| {
        let mut workbench = Workbench::new(theme, app_root.clone(), None, Languages::new(&[]), settings, HostSync::new(std::sync::mpsc::channel().0), cx);
        workbench.load_keybindings(crate::keybindings::default_keybindings(&[]), dir.join("User/keybindings.json"));
        workbench
    });
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("workbench.action.openSettings2", Vec::new(), window, cx)));
    cx.run_until_parked();
    (workbench, cx)
}

/// listView.ts measures a dynamic row with `offsetHeight`: the next row starts a whole pixel count below.
#[gpui::test]
fn rows_advance_by_their_rounded_heights(cx: &mut TestAppContext) {
    let (_workbench, cx) = settings_editor_window(cx);
    let [first, second] = ["setting-item-1", "setting-item-2"].map(|name| cx.debug_bounds(name).unwrap());
    assert_eq!(second.origin.y - first.origin.y, first.size.height.round());
}

/// The search box is a code editor with simpleEditorOptions.ts's `cursorBlinking`: "solid" keeps its caret through the
/// off half of the blink, where a native input's caret hides.
#[gpui::test]
fn a_solid_cursor_blinking_keeps_the_search_caret(cx: &mut TestAppContext) {
    let (workbench, cx) = settings_editor_window(cx);
    let carets = workbench.update(cx, |workbench, _| {
        workbench.update_user_setting("editor.cursorBlinking", json!("solid"));
        let off_phase = std::time::Duration::from_millis(600);
        (workbench.input_caret_on(InputId::SettingsSearch, off_phase), workbench.input_caret_on(InputId::Find, off_phase))
    });
    assert_eq!(carets, (true, false));
}

#[gpui::test]
fn typed_at_opens_the_search_suggestions_and_enter_inserts_the_selected_one(cx: &mut TestAppContext) {
    let (workbench, cx) = settings_editor_window(cx);
    let search = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| workbench.settings_editor.search.value.clone());
    let suggest_open = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| workbench.settings_editor.suggest.is_some());
    cx.simulate_input("font ");
    assert!(!suggest_open(&workbench, cx));
    cx.simulate_input("@");
    assert_eq!(search(&workbench, cx), "font @");
    assert!(suggest_open(&workbench, cx));
    cx.simulate_keystrokes("down enter");
    assert_eq!(search(&workbench, cx), "font @feature:chat ");
    assert!(!suggest_open(&workbench, cx), "accepting does not reopen the widget");

    for char in ["@", "x", "y", "z"] {
        cx.simulate_input(char);
    }
    assert!(!suggest_open(&workbench, cx), "no suggestion matches the word");
    cx.simulate_keystrokes("backspace backspace backspace");
    assert!(!suggest_open(&workbench, cx), "deleting back to the trigger does not reopen it");
    cx.simulate_input(":");
    assert!(suggest_open(&workbench, cx));
    cx.simulate_keystrokes("escape");
    assert!(!suggest_open(&workbench, cx));
    assert_eq!(search(&workbench, cx), "font @feature:chat @:", "escape closes the widget before it clears the search");
}

/// settingsWidgets.ts rows use `setupDelayedHover`: Cmd+K Cmd+I on the focused row shows its hover focused, without
/// trapFocus, so Tab hides it and Escape leaves the focus nowhere. The command runs directly: modalEditorPart.ts
/// keeps its key from a modal editor unless `workbench.editor.useModal` is `all`.
#[gpui::test]
fn show_hover_on_a_focused_list_row_shows_its_delayed_hover(cx: &mut TestAppContext) {
    let (workbench, cx) = settings_editor_window(cx);
    cx.simulate_input("files.exclude");
    cx.executor().advance_clock(SEARCH_DELAY);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, window, cx| {
        let index = workbench.settings_editor.model.settings.iter().position(|setting| setting.key == "files.exclude").expect("the setting");
        workbench.focus_list_widget(index, window, cx);
    });
    cx.run_until_parked();
    let state = |cx: &mut VisualTestContext| workbench.update_in(cx, |workbench, window, _| (workbench.hovers.shown_text().map(str::to_owned), workbench.workbench_hover_focus.is_focused(window)));
    let show_hover = |cx: &mut VisualTestContext| workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command("workbench.action.showHover", Vec::new(), window, cx)));
    show_hover(cx);
    assert_eq!(state(cx), (Some("Exclude files matching `**/.git`".to_owned()), true));
    cx.simulate_keystrokes("tab");
    assert_eq!(state(cx), (None, false), "no trapFocus: Tab hides the hover");
    workbench.update_in(cx, |workbench, window, cx| window.focus(&workbench.settings_editor.list.focus.clone(), cx));
    show_hover(cx);
    cx.simulate_keystrokes("escape");
    assert_eq!(state(cx), (None, false));
    assert!(workbench.update_in(cx, |_, window, cx| window.focused(cx).is_none()), "no lastFocusedElementBeforeOpen without trapFocus");
}

/// selectBoxCustom.ts `onPointerUp` on an option of the open list: the click selects it, applies the value and closes
/// the list; the setting rows under the list do not take the mouse-down.
#[gpui::test]
fn clicking_an_enum_option_applies_it_and_closes_the_list(cx: &mut TestAppContext) {
    let (workbench, cx) = settings_editor_window(cx);
    cx.simulate_input("cursorStyle");
    cx.executor().advance_clock(SEARCH_DELAY);
    cx.run_until_parked();
    let select = cx.debug_bounds("setting-enum-editor.cursorStyle").expect("the select box");
    cx.simulate_click(select.center(), gpui::Modifiers::none());
    let block = cx.debug_bounds("setting-enum-option-block").expect("the open list's Block option");
    cx.simulate_click(block.center(), gpui::Modifiers::none());
    let (value, dropdown) = workbench.read_with(cx, |workbench, _| {
        let editor = &workbench.settings_editor;
        let index = editor.model.index_of("editor.cursorStyle").expect("the setting");
        (editor.inspections[index].value.clone(), editor.dropdown)
    });
    assert_eq!((value, dropdown), (json!("block"), None));
}

/// selectBoxCustom.ts `selectList.onMouseOver` focuses the option under the mouse; the open list covers the rows
/// below it, which do not take the hover.
#[gpui::test]
fn hovering_an_enum_option_highlights_it_and_not_the_rows_below(cx: &mut TestAppContext) {
    let (workbench, cx) = settings_editor_window(cx);
    cx.simulate_input("cursorStyle");
    cx.executor().advance_clock(SEARCH_DELAY);
    cx.run_until_parked();
    let select = cx.debug_bounds("setting-enum-editor.cursorStyle").expect("the select box");
    cx.simulate_click(select.center(), gpui::Modifiers::none());
    let last = cx.debug_bounds("setting-enum-option-underline-thin").expect("the open list's last option");
    cx.simulate_mouse_move(last.center(), None, gpui::Modifiers::none());
    let (dropdown, hovered, index) = workbench.read_with(cx, |workbench, _| {
        let editor = &workbench.settings_editor;
        (editor.dropdown, editor.hovered, editor.model.index_of("editor.cursorStyle").expect("the setting"))
    });
    assert_eq!(dropdown, Some(5), "the hovered option is the highlighted one");
    assert!(hovered.is_none_or(|hovered| hovered == index), "no row under the list is hovered, got {hovered:?}");
}

/// settingsTree.ts `selectBox.setEnabled(!hasPolicyValue)`: Focus Setting Control and Space leave a policy setting's
/// select closed; the policy indicator's hover action "View policy settings" puts `@hasPolicy` before the query.
#[gpui::test]
fn a_policy_setting_disables_its_select_and_its_hover_applies_the_policy_filter(cx: &mut TestAppContext) {
    let (workbench, cx) = settings_editor_window(cx);
    workbench.update(cx, |workbench, cx| {
        let before = workbench.model_creation_options();
        let change = workbench.settings.lock().unwrap().set_policy_values([("UpdateMode".to_string(), json!("none"))].into());
        workbench.configuration_changed(&change, before, cx);
    });
    cx.simulate_input("update.mode");
    cx.executor().advance_clock(SEARCH_DELAY);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, window, cx| {
        let editor = &workbench.settings_editor;
        let index = editor.model.settings.iter().position(|setting| setting.key == "update.mode").expect("the setting");
        let row = editor.rows.iter().position(|row| matches!(row, Row::Setting(setting, _) if *setting == index));
        workbench.focus_settings_tree(row, window, cx);
        workbench.focus_setting_control(window, cx);
        let space = gpui::KeyDownEvent { keystroke: gpui::Keystroke::parse("space").unwrap(), is_held: false, prefer_character_input: false };
        workbench.setting_control_key(&space, window, cx);
    });
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.settings_editor.dropdown), None, "a disabled select stays closed");
    let indicator = cx.debug_bounds("setting-policy-update.mode").expect("the policy indicator");
    cx.simulate_mouse_move(indicator.center(), None, gpui::Modifiers::none());
    cx.executor().advance_clock(Duration::from_millis(1500));
    cx.run_until_parked();
    let shown = workbench.read_with(cx, |workbench, _| workbench.hovers.shown_text().map(str::to_owned));
    assert_eq!(shown.as_deref(), Some("This setting is managed by your organization and its actual value cannot be changed."));
    let action = cx.debug_bounds("hover-policy-action").expect("the hover's action");
    cx.simulate_mouse_move(action.center(), None, gpui::Modifiers::none());
    cx.simulate_click(action.center(), gpui::Modifiers::none());
    cx.executor().advance_clock(SEARCH_DELAY);
    cx.run_until_parked();
    assert_eq!(workbench.read_with(cx, |workbench, _| workbench.settings_editor.search.value.clone()), "@hasPolicy update.mode");
}

#[test]
fn filter_toggles_add_and_remove_their_word() {
    assert_eq!(apply_filter_action("", "modifiedSettingsSearch"), "@modified");
    assert_eq!(apply_filter_action("editor", "modifiedSettingsSearch"), "editor @modified");
    assert_eq!(apply_filter_action("editor @modified", "modifiedSettingsSearch"), "editor");
    assert_eq!(apply_filter_action("editor ", "extSettingsSearch"), "editor @ext:");
}

#[test]
fn stable_preview_and_experimental_exclude_each_other() {
    assert_eq!(apply_filter_action("font @tag:preview", "stableSettingsSearch"), "font @stable");
    assert_eq!(apply_filter_action("@stable", "experimentalSettingsSearch"), "@tag:experimental");
}

#[test]
fn filter_menu_checks_the_toggles_in_the_query() {
    let checked: Vec<String> = filter_menu_actions("@modified @tag:advanced")
        .into_iter()
        .filter_map(|action| match action {
            MenuAction::Command { id, checked: true, .. } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(checked, ["modifiedSettingsSearch", "advancedSettingsSearch"]);
}

#[test]
fn typed_values_are_validated_by_the_schema_before_they_parse() {
    let integer = json!({ "type": "integer", "minimum": 1 });
    assert_eq!(parse_typed_value(&integer, ValueType::Integer, " 12 "), Ok(json!(12)));
    assert_eq!(parse_typed_value(&integer, ValueType::Integer, "1.5"), Err("Value must be an integer.".to_string()));
    assert_eq!(parse_typed_value(&integer, ValueType::Integer, "0"), Err("Value must be greater than or equal to 1.".to_string()));
    assert_eq!(parse_typed_value(&json!({ "type": "number" }), ValueType::Number, "1.5"), Ok(json!(1.5)));
    assert_eq!(parse_typed_value(&json!({ "type": ["number", "null"] }), ValueType::NullableNumber, ""), Ok(json!(null)));
    assert_eq!(parse_typed_value(&json!({ "type": "string" }), ValueType::String, " a "), Ok(json!(" a ")));
    assert_eq!(parse_typed_value(&json!({ "type": "string", "maxLength": 1 }), ValueType::String, "ab"), Err("Value must be 1 or fewer characters long.".to_string()));
}

#[test]
fn setting_as_json_indents_by_two_spaces() {
    assert_eq!(setting_as_json("editor.fontSize", &json!(14)), "\"editor.fontSize\": 14");
    assert_eq!(setting_as_json("files.exclude", &json!({ "**/.git": true })), "\"files.exclude\": {\n  \"**/.git\": true\n}");
}

#[gpui::test]
fn dragging_the_toc_sash_resizes_the_toc_and_stores_its_width(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px};
    let (workbench, cx) = settings_editor_window(cx);
    let stored = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| {
        workbench.read_with(cx, |workbench, _| workbench.profile_storage.lock().unwrap().get(SPLIT_VIEW_WIDTH_KEY).map(|raw| raw.to_string()))
    };
    let toc_width = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| workbench.settings_editor.split.as_ref().unwrap().sizes()[0]);
    assert_eq!(toc_width(&workbench, cx), TOC_RESET_WIDTH);
    assert_eq!(stored(&workbench, cx), None);

    let sash = cx.debug_bounds("settings-sash").unwrap().center();
    cx.simulate_mouse_down(sash, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(sash + point(px(60.), px(0.)), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(sash + point(px(60.), px(0.)), MouseButton::Left, Modifiers::none());
    assert_eq!(toc_width(&workbench, cx), TOC_RESET_WIDTH + 60.);
    assert_eq!(stored(&workbench, cx).as_deref(), Some("260"));

    let sash = cx.debug_bounds("settings-sash").unwrap().center();
    cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: sash, modifiers: Modifiers::none(), click_count: 2, first_mouse: false });
    cx.simulate_event(MouseUpEvent { button: MouseButton::Left, position: sash, modifiers: Modifiers::none(), click_count: 2 });
    assert_eq!(toc_width(&workbench, cx), TOC_RESET_WIDTH, "a double click resets the TOC width");
    assert_eq!(stored(&workbench, cx).as_deref(), Some("200"));

    workbench.update_in(cx, |workbench, window, cx| {
        workbench.profile_storage.lock().unwrap().set(SPLIT_VIEW_WIDTH_KEY, "150".to_string());
        drop(workbench.execute_command("workbench.action.closeModalEditor", Vec::new(), window, cx));
    });
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.execute_command("workbench.action.openSettings2", Vec::new(), window, cx));
    });
    cx.run_until_parked();
    assert_eq!(toc_width(&workbench, cx), 150., "reopening starts at the stored width");
}
