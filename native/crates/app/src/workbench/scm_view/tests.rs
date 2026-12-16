use std::path::Path;
use std::sync::mpsc::Receiver;

use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};

use crate::host_sync::{HostMessage, HostSync};
use crate::workbench::Workbench;

fn workbench_in<'a>(name: &str, cx: &'a mut TestAppContext) -> (gpui::Entity<Workbench>, Receiver<HostMessage>, &'a mut VisualTestContext) {
    let app_root = Path::new(env!("VSCODE_SRC")).to_path_buf();
    let themes = exthost::scan::scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
    let theme = crate::theme::load_theme(&[themes], "Dark Modern").unwrap();
    let dir = std::env::temp_dir().join(format!("code-gpui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let settings = std::sync::Arc::new(std::sync::Mutex::new(config::service::Settings::load(config::registry::Registry::with_extensions(&[]), dir.join("User"), None)));
    let (workbench, cx) = cx.add_window_view(|_, cx| Workbench::new(theme, app_root.clone(), None, crate::languages::Languages::new(&[]), settings, HostSync::new(sender), cx));
    (workbench, receiver, cx)
}

fn register(handle: u64, root: &str) -> Vec<Value> {
    let input = json!({ "scheme": "vscode-scm", "path": format!("git/scm{handle}/input") });
    vec![json!(handle), Value::Null, json!("git"), json!("Git"), json!({ "scheme": "file", "path": root }), Value::Null, input]
}

/// The Repositories tree as `depth label`: `+` an expandable row, `/-` an expanded folder, `/+` a collapsed one,
/// `=` an artifact whose time is the row above's.
fn tree_rows(workbench: &Workbench) -> Vec<String> {
    use crate::workbench::scm_repositories_view::RepositoryRow;
    let plus = |expandable: bool| if expandable { " +" } else { "" };
    let rows = workbench.scm_repository_tree();
    rows.iter()
        .map(|row| match row {
            RepositoryRow::Repository { provider, depth, expandable } => format!("{depth} repo{}{}", provider.handle, plus(*expandable)),
            RepositoryRow::ArtifactGroup { group, expandable, .. } => format!("1 {}{}", group.name, plus(*expandable)),
            RepositoryRow::ArtifactFolder { label, depth, expanded, .. } => format!("{depth} {label}/{}", if *expanded { "-" } else { "+" }),
            RepositoryRow::Artifact { label, depth, hide_timestamp, .. } => format!("{depth} {label}{}", if *hide_timestamp { " =" } else { "" }),
        })
        .collect()
}

/// Answers the host calls waiting in `receiver`, one per method, and returns their arguments.
fn answer<const N: usize>(receiver: &Receiver<HostMessage>, answers: [(&str, Value); N]) -> [Vec<Value>; N] {
    let mut messages: Vec<HostMessage> = receiver.try_iter().collect();
    answers.map(|(method, value)| {
        let index = messages.iter().position(|message| message.method == method).unwrap_or_else(|| panic!("no {method}"));
        let message = messages.remove(index);
        message.reply.unwrap().send(Ok(value)).unwrap();
        message.args
    })
}

fn selections(receiver: &Receiver<HostMessage>) -> Vec<Value> {
    receiver.try_iter().filter(|message| message.method == "$setSelectedSourceControl").map(|message| message.args[0].clone()).collect()
}

#[gpui::test]
fn scm_repositories_focus_the_first_and_edit_the_focused_input(cx: &mut TestAppContext) {
    let (workbench, receiver, cx) = workbench_in("scm-repositories", cx);
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/zeta"), (1, "/w/alpha")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
    });
    let shown = |workbench: &Workbench| workbench.visible_scm_providers().iter().map(|provider| provider.handle).collect::<Vec<_>>();
    workbench.read_with(cx, |workbench, _| {
        assert_eq!(shown(workbench), [0, 1]);
        assert_eq!(workbench.scm.focused, Some(0));
    });
    assert_eq!(selections(&receiver), [json!(0)]);

    workbench.update_in(cx, |workbench, window, cx| {
        workbench.focus_scm_repository(Some(1));
        workbench.edit_scm_input(|input| input.set_value("message".into()), window, cx);
    });
    workbench.read_with(cx, |workbench, _| {
        assert_eq!(workbench.scm.model.provider(1).unwrap().input.value, "message");
        assert_eq!(workbench.scm.model.provider(0).unwrap().input.value, "");
        assert_eq!(workbench.active_scm_provider().unwrap().handle, 1);
    });
    assert_eq!(selections(&receiver), [json!(1)]);

    // scmViewService.ts `onDidRemoveRepository`: the first shown repository takes the focus.
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.handle_scm_request("$unregisterSourceControl", &[json!(1)], window, cx)));
    workbench.read_with(cx, |workbench, _| assert_eq!(workbench.scm.focused, Some(0)));
    assert_eq!(selections(&receiver), [json!(0)]);
}

#[gpui::test]
fn scm_repositories_sort_by_name(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-sort", cx);
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/zeta"), (1, "/w/alpha")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
        workbench.settings.lock().unwrap().update_value_derived("scm.repositories.sortOrder", Some(&json!("name"))).unwrap();
    });
    workbench.read_with(cx, |workbench, _| {
        let names: Vec<String> = workbench.visible_scm_providers().iter().map(|provider| workbench.scm_repository_name(provider)).collect();
        assert_eq!(names, ["alpha", "zeta"]);
    });
}

/// scmRepositoryRenderer.ts: same-named repositories are told apart by labels.ts `shorten` of their parent folders.
#[gpui::test]
fn same_named_repositories_show_their_shortened_parent_folders(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-same-name", cx);
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/a/src/app"), (1, "/w/b/src/app"), (2, "/w/other")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
    });
    workbench.read_with(cx, |workbench, _| {
        let descriptions: Vec<_> = workbench.scm_repositories().iter().map(|provider| workbench.scm_repository_description(provider)).collect();
        let label = |path: &str| Some(path.replace('/', std::path::MAIN_SEPARATOR_STR));
        assert_eq!(descriptions, [label("/w/a/\u{2026}"), label("/w/b/\u{2026}"), None]);
    });
}

#[gpui::test]
fn scm_input_models_survive_the_release_of_host_models(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-input-model", cx);
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        workbench.release_host_models(cx);
        assert!(workbench.editors.model("vscode-scm", Path::new("git/scm0/input")).is_some());
    });
}

/// viewPaneContainer.ts `mergeViewWithContainerWhenSingleView`: Changes alone merges into the container; a history
/// provider adds the Graph pane, and the panes' collapsed state goes to `workbench.scm.views.state`.
#[gpui::test]
fn the_scm_container_lays_out_changes_and_graph_as_panes(cx: &mut TestAppContext) {
    use crate::workbench::view_panes::{PaneContainer, SCM_CHANGES_VIEW, SCM_HISTORY_VIEW};
    let (workbench, _receiver, cx) = workbench_in("scm-panes", cx);
    let ids = |workbench: &Workbench| workbench.panes(PaneContainer::Scm).view.as_ref().unwrap().ids().to_vec();
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        workbench.layout_view_panes(700., cx);
        assert_eq!(ids(workbench), [SCM_CHANGES_VIEW]);
        assert!(workbench.view_pane_expanded(PaneContainer::Scm, SCM_CHANGES_VIEW));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "hasHistoryProvider": true })], window, cx));
        workbench.layout_view_panes(700., cx);
        assert_eq!(ids(workbench), [SCM_CHANGES_VIEW, SCM_HISTORY_VIEW]);
        workbench.set_pane_expanded(PaneContainer::Scm, 1, false, cx);
        assert!(!workbench.view_pane_expanded(PaneContainer::Scm, SCM_HISTORY_VIEW));
    });
    let stored = workbench.read_with(cx, |workbench, _| workbench.workspace_storage.lock().unwrap().get("workbench.scm.views.state").map(str::to_owned)).unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(stored[SCM_HISTORY_VIEW]["collapsed"], json!(true));
    assert_eq!(stored[SCM_CHANGES_VIEW]["collapsed"], json!(false));
}

/// scmRepositoriesViewPane.ts: Repositories is hidden by default and `workbench.scm.repositories.focus` shows it above
/// Changes, with a child repository nested under its parent (`RepositoryTreeDataSource`).
#[gpui::test]
fn the_repositories_view_shows_on_focus_with_nested_repositories(cx: &mut TestAppContext) {
    use crate::workbench::view_panes::{PaneContainer, SCM_CHANGES_VIEW, SCM_REPOSITORIES_VIEW};
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-view", cx);
    let ids = |workbench: &Workbench| workbench.panes(PaneContainer::Scm).view.as_ref().unwrap().ids().to_vec();
    workbench.update_in(cx, |workbench, window, cx| {
        let mut child = register(2, "/w/zeta/sub");
        child[1] = json!(0);
        for args in [register(0, "/w/zeta"), register(1, "/w/alpha"), child] {
            drop(workbench.handle_scm_request("$registerSourceControl", &args, window, cx));
        }
        workbench.layout_view_panes(700., cx);
        assert_eq!(ids(workbench), [SCM_CHANGES_VIEW]);
        drop(workbench.execute_command("workbench.scm.repositories.focus", vec![], window, cx));
        workbench.layout_view_panes(700., cx);
        assert_eq!(ids(workbench), [SCM_REPOSITORIES_VIEW, SCM_CHANGES_VIEW]);
        assert!(workbench.scm.repositories.focus.is_focused(window));
        assert_eq!(tree_rows(workbench), ["0 repo0 +", "1 repo2", "0 repo1"]);
    });
}

/// abstractTree.ts and modernUI padding.css: the Repositories rows sit 4px in from the pane, a selected nested
/// repository's parent draws its indent guide, and scmRepositoryRenderer.ts `connectPrimaryMenu` puts the menu's
/// actions outside `inline` behind the row's "...".
#[gpui::test]
fn the_repositories_rows_draw_inset_guides_and_more_actions(cx: &mut TestAppContext) {
    use crate::menus::{Entry, MenuAction, MenuId, MenuItem};
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-guides", cx);
    cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(768.)));
    workbench.update_in(cx, |workbench, window, cx| {
        let mut child = register(1, "/w/zeta/sub");
        child[1] = json!(0);
        for args in [register(0, "/w/zeta"), child] {
            drop(workbench.handle_scm_request("$registerSourceControl", &args, window, cx));
        }
        let entry = Entry::Command { id: "git.fetch".into(), precondition: None, toggled: None, alt: None };
        workbench.menus.push(MenuItem { menu: MenuId::ScmSourceControlInline, entry, title: "Fetch".into(), group: "1_more".into(), order: 0., when: None });
        drop(workbench.execute_command("workbench.view.scm", vec![], window, cx));
        workbench.set_part_hidden(crate::workbench::layout::Part::SideBar, false, cx);
        drop(workbench.execute_command("workbench.scm.repositories.focus", vec![], window, cx));
        workbench.click_scm_tree_row("repo:1", Default::default());
    });
    cx.run_until_parked();
    let body = cx.debug_bounds("scm-repositories").expect("the Repositories view draws");
    let guide = cx.debug_bounds("tree-guide").expect("the selected child's parent draws its guide");
    assert_eq!(f32::from(guide.origin.x - body.origin.x), 4. + 16.);
    let more = cx.debug_bounds("scm-repository-more-ScmSourceControlInline-1").expect("the row draws its \"...\"");
    assert_eq!(f32::from(body.origin.x + body.size.width - (more.origin.x + more.size.width)), 4. + 4.);
    cx.simulate_mouse_down(more.center(), gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.run_until_parked();
    workbench.read_with(cx, |workbench, _| {
        let menu = workbench.context_menu.as_ref().expect("the \"...\" opens");
        assert!(matches!(&menu.levels[0].actions[..], [MenuAction::Command { id, .. }] if id == "git.fetch"), "{:?}", menu.levels[0].actions);
        assert_eq!(menu.args, [json!({ "$mid": 5, "handle": 1 })]);
    });
}

/// scmInputLayout.test.ts "root controls have symmetric insets without flattening nested controls" (#350697): with no
/// repository rows, the input sits 8px in from its row on both sides; the row sits 4px in from the view.
#[gpui::test]
fn a_root_scm_input_has_symmetric_insets(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-input-insets", cx);
    cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(768.)));
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/zeta"), window, cx));
        drop(workbench.execute_command("workbench.view.scm", vec![], window, cx));
        workbench.set_part_hidden(crate::workbench::layout::Part::SideBar, false, cx);
    });
    cx.run_until_parked();
    let list = cx.debug_bounds("scm-list").expect("the view draws its list");
    let input = cx.debug_bounds("scm-input-field-0").expect("the view draws the input");
    assert_eq!(f32::from(input.origin.x - list.origin.x), 4. + 8.);
    assert_eq!(f32::from(list.origin.x + list.size.width - (input.origin.x + input.size.width)), 4. + 8.);
}

/// scmInput.ts and scmViewPane.ts `InputRenderer` (#618): the input editor types and pastes line breaks, and its field
/// grows with its lines, 20px each (`scm.inputFontSize` 13 times 1.5) with 2px padding and the 1px border, from
/// `scm.inputMinLineCount` up to `scm.inputMaxLineCount` lines.
#[gpui::test]
fn the_scm_input_takes_line_breaks_and_grows_with_its_lines(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-input-lines", cx);
    cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(768.)));
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/zeta"), window, cx));
        drop(workbench.execute_command("workbench.view.scm", vec![], window, cx));
        workbench.set_part_hidden(crate::workbench::layout::Part::SideBar, false, cx);
        workbench.focus_scm_input(window, cx);
    });
    cx.run_until_parked();
    let field_height = |lines: f32| lines * 20. + 4. + 2.;
    let drawn = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        f32::from(cx.debug_bounds("scm-input-field-0").expect("the view draws the input").size.height)
    };
    let value = |workbench: &gpui::Entity<Workbench>, cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| workbench.scm.model.provider(0).unwrap().input.value.clone());
    assert_eq!(drawn(cx), field_height(1.));

    cx.simulate_input("subject");
    cx.simulate_keystrokes("enter shift-enter");
    cx.simulate_input("body");
    assert_eq!(value(&workbench, cx), "subject\n\nbody");
    assert_eq!(drawn(cx), field_height(3.));

    cx.write_to_clipboard(gpui::ClipboardItem::new_string("\r\nline 4".into()));
    workbench.update_in(cx, |workbench, window, cx| drop(workbench.input_text_command("editor.action.clipboardPasteAction", window, cx)));
    assert_eq!(value(&workbench, cx), "subject\n\nbody\nline 4");
    assert_eq!(drawn(cx), field_height(4.));

    let twelve = (1..=12).map(|line| line.to_string()).collect::<Vec<_>>().join("\n");
    workbench.update_in(cx, |workbench, window, cx| workbench.edit_scm_input(|input| input.set_value(twelve), window, cx));
    assert_eq!(drawn(cx), field_height(10.));
    workbench.update_in(cx, |workbench, window, cx| {
        workbench.update_user_setting("scm.inputMaxLineCount", json!(3));
        workbench.edit_scm_input(|input| input.set_value(String::new()), window, cx);
        workbench.update_user_setting("scm.inputMinLineCount", json!(2));
        cx.notify();
    });
    assert_eq!(drawn(cx), field_height(2.));
}

/// scmViewService.ts: a click selects one repository, Cmd+click adds one in `multiple` mode, `single` mode keeps the
/// first shown, and `toggleRepositoryVisibility` in `single` mode swaps the shown repository.
#[gpui::test]
fn the_repositories_selection_is_what_changes_shows(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-selection", cx);
    let shown = |workbench: &Workbench| workbench.visible_scm_providers().iter().map(|provider| provider.handle).collect::<Vec<_>>();
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/zeta"), (1, "/w/alpha"), (2, "/w/beta")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
        assert_eq!(shown(workbench), [0, 1, 2]);
        workbench.click_scm_tree_row("repo:1", Default::default());
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![1], Some(1)));
        workbench.click_scm_tree_row("repo:2", gpui::Modifiers { platform: true, ..Default::default() });
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![1, 2], Some(2)));
        drop(workbench.execute_command("workbench.scm.action.repositories.setSelectionMode.single", vec![], window, cx));
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![1], Some(1)));
        drop(workbench.execute_command("workbench.scm.action.toggleRepositoryVisibility.scm0", vec![], window, cx));
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![0], Some(0)));
        drop(workbench.execute_command("workbench.scm.action.repositories.setSelectionMode.multiple", vec![], window, cx));
        assert_eq!(shown(workbench), [0, 1, 2]);
    });
}

/// listWidget.ts and listCommands.ts on the Repositories tree: Shift+click selects the range from the anchor and
/// keeps the selection outside the anchor's run; the arrows move the focus, Enter selects, Shift+Up extends the
/// selection and Cmd+A selects every row, each selection the shown repositories.
#[gpui::test]
fn the_repositories_tree_takes_shift_clicks_and_keys(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-keys", cx);
    let shown = |workbench: &Workbench| workbench.visible_scm_providers().iter().map(|provider| provider.handle).collect::<Vec<_>>();
    let cmd = gpui::Modifiers { platform: true, ..Default::default() };
    let shift = gpui::Modifiers { shift: true, ..Default::default() };
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/zeta"), (1, "/w/alpha"), (2, "/w/beta"), (3, "/w/gamma")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
        workbench.click_scm_tree_row("repo:0", Default::default());
        workbench.click_scm_tree_row("repo:3", cmd);
        workbench.click_scm_tree_row("repo:1", shift);
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![0, 1, 2, 3], Some(1)));
        workbench.click_scm_tree_row("repo:1", Default::default());
        window.focus(&workbench.scm.repositories.focus.clone(), cx);
        let mut run = |workbench: &mut Workbench, id: &str| assert!(matches!(workbench.execute_command(id, vec![], window, cx), crate::commands::Outcome::Ready(Ok(_))), "{id}");
        run(workbench, "list.focusDown");
        assert_eq!((shown(workbench), workbench.scm.repositories.focused.as_deref()), (vec![1], Some("repo:2")));
        run(workbench, "list.select");
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![2], Some(2)));
        run(workbench, "list.expandSelectionUp");
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![1, 2], Some(1)));
        run(workbench, "list.focusLast");
        run(workbench, "list.selectAll");
        assert_eq!(shown(workbench), [0, 1, 2, 3]);
    });
}

/// listCommands.ts `list.toggleSelection` and `list.clear` (Escape) on the Repositories tree change its selection, not
/// the shown repositories; `updateTreeSelection` selects the shown ones again once they change.
#[gpui::test]
fn escape_and_toggle_selection_leave_the_shown_repositories(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-repositories-clear", cx);
    let shown = |workbench: &Workbench| workbench.visible_scm_providers().iter().map(|provider| provider.handle).collect::<Vec<_>>();
    let drawn = |workbench: &Workbench| ["repo:0", "repo:1", "repo:2"].into_iter().filter(|id| workbench.scm_tree_row_selected(id)).collect::<Vec<_>>();
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/alpha"), (1, "/w/beta"), (2, "/w/gamma")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
        workbench.click_scm_tree_row("repo:0", Default::default());
        window.focus(&workbench.scm.repositories.focus.clone(), cx);
        let mut run = |workbench: &mut Workbench, id: &str| assert!(matches!(workbench.execute_command(id, vec![], window, cx), crate::commands::Outcome::Ready(Ok(_))), "{id}");
        run(workbench, "list.focusDown");
        run(workbench, "list.toggleSelection");
        assert_eq!((shown(workbench), drawn(workbench)), (vec![0], vec!["repo:0", "repo:1"]));
        run(workbench, "list.clear");
        assert_eq!((shown(workbench), drawn(workbench)), (vec![0], vec![]));
        workbench.click_scm_tree_row("repo:2", Default::default());
        workbench.set_visible_scm_repositories(vec![1]);
        assert_eq!((shown(workbench), drawn(workbench)), (vec![1], vec!["repo:1"]));
    });
}

/// scmRepositoriesViewPane.ts: turning explorer mode on expands a lone repository, so does `didFinishLoadingRepositories`
/// without a stored view state, and `scm.repositoriesViewState` brings back the expanded rows with their children.
#[gpui::test]
fn explorer_mode_expands_a_lone_repository_and_restores_expanded_rows(cx: &mut TestAppContext) {
    let (workbench, receiver, cx) = workbench_in("scm-repositories-view-state", cx);
    let groups = json!([{ "id": "branches", "name": "Branches" }]);
    let set = |workbench: &mut Workbench, key: &str, value: Value, cx: &mut gpui::Context<Workbench>| {
        let before = workbench.model_creation_options();
        let change = workbench.settings.lock().unwrap().update_value(key, Some(&value), config::service::Target::User, None, &[]).unwrap();
        workbench.configuration_changed(&change, before, cx);
    };
    workbench.update_in(cx, |workbench, window, cx| {
        set(workbench, "scm.repositories.selectionMode", json!("single"), cx);
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "hasArtifactProvider": true })], window, cx));
        set(workbench, "scm.repositories.explorer", json!(true), cx);
    });
    answer(&receiver, [("$provideArtifactGroups", groups.clone())]);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, _, cx| {
        assert_eq!(tree_rows(workbench), ["0 repo0 +", "1 Branches +"]);
        workbench.toggle_scm_artifact_row(0, Some("branches".into()), "artifactGroup:0/branches".into(), cx);
    });
    answer(&receiver, [("$provideArtifacts", json!([{ "id": "main", "name": "main" }]))]);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, window, cx| {
        workbench.store_scm_repositories_view_state();
        drop(workbench.handle_scm_request("$unregisterSourceControl", &[json!(0)], window, cx));
        workbench.scm.repositories = crate::workbench::scm_repositories_view::RepositoriesView::new(cx);
        workbench.restore_scm_repositories_view_state();
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "hasArtifactProvider": true })], window, cx));
    });
    answer(&receiver, [("$provideArtifactGroups", groups.clone())]);
    cx.run_until_parked();
    answer(&receiver, [("$provideArtifacts", json!([{ "id": "main", "name": "main" }]))]);
    cx.run_until_parked();
    workbench.read_with(cx, |workbench, _| assert_eq!(tree_rows(workbench), ["0 repo0 +", "1 Branches +", "2 main"]));
}

/// scmViewService.ts `eventuallyFinishLoading`: 5 s after the last repository came, the autorun expands a lone one.
#[gpui::test]
fn a_lone_repository_expands_once_repositories_finish_loading(cx: &mut TestAppContext) {
    let (workbench, receiver, cx) = workbench_in("scm-repositories-finish-loading", cx);
    let groups = json!([{ "id": "branches", "name": "Branches" }]);
    let set = |workbench: &mut Workbench, key: &str, value: Value, cx: &mut gpui::Context<Workbench>| {
        let before = workbench.model_creation_options();
        let change = workbench.settings.lock().unwrap().update_value(key, Some(&value), config::service::Target::User, None, &[]).unwrap();
        workbench.configuration_changed(&change, before, cx);
    };
    workbench.update_in(cx, |workbench, window, cx| {
        set(workbench, "scm.repositories.selectionMode", json!("single"), cx);
        set(workbench, "scm.repositories.explorer", json!(true), cx);
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "hasArtifactProvider": true })], window, cx));
    });
    cx.executor().advance_clock(std::time::Duration::from_secs(4));
    assert!(receiver.try_iter().all(|message| message.method != "$provideArtifactGroups"));
    cx.executor().advance_clock(std::time::Duration::from_secs(1));
    answer(&receiver, [("$provideArtifactGroups", groups)]);
}

/// scmViewService.ts `scm:view:visibleRepositories`: stored once repositories finish loading, it picks the shown
/// repositories of the next ones until they finish loading again; a repository it lacks shows them all.
#[gpui::test]
fn the_shown_repositories_come_back_with_their_sort_key(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-visible-repositories", cx);
    let shown = |workbench: &Workbench| workbench.visible_scm_providers().iter().map(|provider| provider.handle).collect::<Vec<_>>();
    let roots = [(0, "/w/alpha"), (1, "/w/beta"), (2, "/w/gamma")];
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in roots {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
        workbench.click_scm_tree_row("repo:1", Default::default());
        drop(workbench.execute_command("workbench.scm.action.repositories.setSortKey.name", vec![], window, cx));
    });
    cx.executor().advance_clock(std::time::Duration::from_secs(5));
    workbench.update_in(cx, |workbench, window, cx| {
        workbench.scm_extension_host_stopping();
        let stored: Value = serde_json::from_str(workbench.workspace_storage.lock().unwrap().get("scm:view:visibleRepositories").unwrap()).unwrap();
        assert_eq!(stored, json!({ "all": ["git:Git:file:///w/alpha", "git:Git:file:///w/beta", "git:Git:file:///w/gamma"], "visible": [1], "sortKey": "name" }));
        workbench.scm.model = Default::default();
        workbench.scm.sort_key = None;
        workbench.scm.previous_state = None;
        workbench.restore_scm_view_state();
        assert_eq!(workbench.scm_repository_sort_key(), "name");
        for (handle, root) in roots.map(|(handle, root)| (handle + 10, root)) {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
        assert_eq!((shown(workbench), workbench.scm.focused), (vec![11], Some(11)));
        drop(workbench.handle_scm_request("$registerSourceControl", &register(13, "/w/delta"), window, cx));
        assert_eq!(shown(workbench), [10, 11, 13, 12], "by name: alpha, beta, delta, gamma");
    });
}

/// scmViewService.ts `onDidAddRepository` 1.148.0: a repository found after loading finished (a submodule) that the
/// stored state hid stays hidden; one it does not know shows.
#[gpui::test]
fn a_repository_found_after_loading_keeps_its_stored_hidden_state(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-late-repository", cx);
    let shown = |workbench: &Workbench| workbench.visible_scm_providers().iter().map(|provider| provider.handle).collect::<Vec<_>>();
    workbench.update_in(cx, |workbench, window, cx| {
        let stored = json!({ "all": ["git:Git:file:///w/alpha", "git:Git:file:///w/beta", "git:Git:file:///w/alpha/sub"], "visible": [0, 1] });
        workbench.workspace_storage.lock().unwrap().set("scm:view:visibleRepositories", stored.to_string());
        workbench.restore_scm_view_state();
        for (handle, root) in [(0, "/w/alpha"), (1, "/w/beta")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
        }
    });
    cx.executor().advance_clock(std::time::Duration::from_secs(5));
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_scm_request("$registerSourceControl", &register(2, "/w/alpha/sub"), window, cx));
        assert_eq!(shown(workbench), [0, 1]);
        drop(workbench.handle_scm_request("$registerSourceControl", &register(3, "/w/gamma"), window, cx));
        assert_eq!(shown(workbench), [0, 1, 3]);
    });
}

/// scmRepositoriesViewPane.ts `RepositoryTreeDataSource` in explorer mode: a repository expands into its artifact groups
/// and a group with folders into a `ResourceTree` of its artifacts, single-child folders compressed; MainThreadSCM
/// `$onDidChangeArtifacts` asks the expanded repository and groups again.
#[gpui::test]
fn explorer_mode_lists_artifact_groups_and_refreshes_them(cx: &mut TestAppContext) {
    let (workbench, receiver, cx) = workbench_in("scm-repositories-artifacts", cx);
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.execute_command("workbench.scm.action.repositories.setSelectionMode.single", vec![], window, cx));
        workbench.update_setting("scm.repositories.explorer", json!(true));
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "hasArtifactProvider": true })], window, cx));
        assert_eq!(tree_rows(workbench), ["0 repo0 +"]);
        workbench.toggle_scm_artifact_row(0, None, "repo:0".into(), cx);
    });
    let groups = json!([{ "id": "branches", "name": "Branches", "supportsFolders": true }, { "id": "tags", "name": "Tags" }]);
    assert_eq!(answer(&receiver, [("$provideArtifactGroups", groups.clone())]), [[json!(0)]]);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, _, cx| {
        assert_eq!(tree_rows(workbench), ["0 repo0 +", "1 Branches +", "1 Tags +"]);
        workbench.toggle_scm_artifact_row(0, Some("branches".into()), "artifactGroup:0/branches".into(), cx);
    });
    let artifact = |name: &str, timestamp: i64| json!({ "id": name, "name": name, "timestamp": timestamp });
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let day = 24 * 60 * 60 * 1000;
    let branches = json!([artifact("main", now), artifact("feature/login/ui", now - 3 * day), artifact("feature/login/api", now - 3 * day), artifact("release/v1/rc", now - 3 * day), artifact("feature/login", now)]);
    assert_eq!(answer(&receiver, [("$provideArtifacts", branches)]), [[json!(0), json!("branches")]]);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, window, cx| {
        workbench.toggle_scm_artifact_row(0, None, "artifactFolder:0/branches/feature".into(), cx);
        assert_eq!(tree_rows(workbench), ["0 repo0 +", "1 Branches +", "2 main", "2 feature/-", "3 login/+", "2 release/v1/+", "1 Tags +"]);
        workbench.toggle_scm_artifact_row(0, None, "artifactFolder:0/branches/feature/login".into(), cx);
        assert_eq!(tree_rows(workbench)[4..7], ["3 login/-", "4 ui", "4 api ="]);
        drop(workbench.handle_scm_request("$onDidChangeArtifacts", &[json!(0), json!(["branches"])], window, cx));
    });
    // resourceTree.test.ts: removing the last children of feature/login leaves its own artifact.
    let asked = answer(&receiver, [("$provideArtifactGroups", groups), ("$provideArtifacts", json!([artifact("feature/login", now)]))]);
    assert_eq!(asked, [vec![json!(0)], vec![json!(0), json!("branches")]]);
    cx.run_until_parked();
    workbench.read_with(cx, |workbench, _| assert_eq!(tree_rows(workbench), ["0 repo0 +", "1 Branches +", "2 feature/-", "3 login", "1 Tags +"]));
}

/// scm.css hides a duplicate timestamp's border for both the focused row and the selected row.
#[gpui::test]
fn duplicate_timestamp_bar_follows_focus_and_selection(cx: &mut TestAppContext) {
    let (workbench, receiver, cx) = workbench_in("scm-timestamp-bar", cx);
    cx.simulate_resize(gpui::size(gpui::px(1024.), gpui::px(768.)));
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.execute_command("workbench.scm.action.repositories.setSelectionMode.single", vec![], window, cx));
        workbench.update_setting("scm.repositories.explorer", json!(true));
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "hasArtifactProvider": true })], window, cx));
        drop(workbench.execute_command("workbench.view.scm", vec![], window, cx));
        workbench.set_part_hidden(crate::workbench::layout::Part::SideBar, false, cx);
        drop(workbench.execute_command("workbench.scm.repositories.focus", vec![], window, cx));
        workbench.toggle_scm_artifact_row(0, None, "repo:0".into(), cx);
    });
    answer(&receiver, [("$provideArtifactGroups", json!([{ "id": "tags", "name": "Tags" }]))]);
    cx.run_until_parked();
    workbench.update_in(cx, |workbench, _, cx| workbench.toggle_scm_artifact_row(0, Some("tags".into()), "artifactGroup:0/tags".into(), cx));
    answer(&receiver, [("$provideArtifacts", json!([{ "id": "a", "name": "a", "timestamp": 1000 }, { "id": "b", "name": "b", "timestamp": 1000 }]))]);
    cx.run_until_parked();
    let bar = "scm-duplicate-timestamp-bar";
    assert!(cx.debug_bounds(bar).is_some());
    let a = "artifact:0/tags/a";
    let b = "artifact:0/tags/b";
    for (selected, focused, visible) in [(a, b, false), (b, a, false), (b, b, false), (a, a, true)] {
        workbench.update_in(cx, |workbench, _, cx| {
            workbench.click_scm_tree_row(selected, Default::default());
            assert!(workbench.scm_tree_row_selected(selected));
            workbench.scm.repositories.focused = Some(focused.into());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds(bar).is_some(), visible, "selected {selected}, focused {focused}");
    }
}

/// activity.test.ts: `scm.countBadge` `all` sums every repository, not only the selected ones (#350088).
#[gpui::test]
fn the_count_badge_all_sums_every_repository(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-count-badge", cx);
    workbench.update_in(cx, |workbench, window, cx| {
        for (handle, root) in [(0, "/w/a"), (1, "/w/b")] {
            drop(workbench.handle_scm_request("$registerSourceControl", &register(handle, root), window, cx));
            drop(workbench.handle_scm_request("$updateSourceControl", &[json!(handle), json!({ "count": handle + 2 })], window, cx));
        }
        workbench.scm.visible = vec![0];
    });
    workbench.read_with(cx, |workbench, _| assert_eq!(workbench.scm_badge(), 5));
}

/// scmViewPane.ts `revealActiveEditorResource` (`scm.autoReveal`): the active editor's resource is selected, from the
/// last group that lists it; a staged change's diff matches its `multiDiffEditorModifiedUri` (#349972) and an editor
/// change expands the collapsed group; the view shown again keeps a collapsed group collapsed (#351225).
#[gpui::test]
fn the_active_editor_reveals_its_scm_resource(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-auto-reveal", cx);
    let root = std::env::temp_dir().join(format!("rscode-scm-auto-reveal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for name in ["a.txt", "b.txt", "staged.txt"] {
        std::fs::write(root.join(name), name).unwrap();
    }
    let uri = |name: &str| json!({ "scheme": "file", "path": root.join(name).to_string_lossy() });
    let raw = |handle: u64, name: &str, modified: Value| json!([handle, uri(name), [null, null], "Modified", false, false, "", null, null, modified]);
    let request = |cx: &mut VisualTestContext, method: &str, args: Vec<Value>| workbench.update_in(cx, |workbench, window, cx| drop(workbench.handle_scm_request(method, &args, window, cx)));
    request(cx, "$registerSourceControl", register(0, &root.to_string_lossy()));
    let groups = json!([[1, "index", "Staged Changes", {}, false], [2, "workingTree", "Changes", {}, false]]);
    request(cx, "$registerGroups", vec![json!(0), groups, json!([[1, [[0, 0, [raw(1, "a.txt", uri("staged.txt"))]]]], [2, [[0, 0, [raw(2, "b.txt", Value::Null), raw(3, "a.txt", Value::Null)]]]]])]);
    // The view drawn in one frame reveals in the next.
    let draw = |cx: &mut VisualTestContext| {
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update(|window, cx| drop(window.draw(cx)));
        }
    };
    let run = |cx: &mut VisualTestContext, id: &str, args: Vec<Value>| workbench.update_in(cx, |workbench, window, cx| drop(workbench.execute_command(id, args, window, cx)));
    let state = |cx: &mut VisualTestContext| workbench.read_with(cx, |workbench, _| (workbench.scm.selected, workbench.scm.collapsed.contains(&(0, 1))));
    run(cx, "workbench.view.scm", Vec::new());
    draw(cx);

    workbench.update_in(cx, |workbench, window, cx| workbench.open_file(root.join("a.txt"), true, window, cx));
    draw(cx);
    assert_eq!(state(cx), (Some((0, 2, Some(3))), false), "the last group that lists the file");

    workbench.update(cx, |workbench, _| _ = workbench.scm.collapsed.insert((0, 1)));
    run(cx, "_workbench.diff", vec![uri("a.txt"), uri("staged.txt"), json!("a.txt (Index)")]);
    draw(cx);
    assert_eq!(state(cx), (Some((0, 1, Some(1))), false), "the staged diff's resource, its group expanded");

    workbench.update(cx, |workbench, _| {
        workbench.scm.collapsed.insert((0, 1));
        workbench.scm.selected = None;
    });
    run(cx, "workbench.view.explorer", Vec::new());
    draw(cx);
    run(cx, "workbench.view.scm", Vec::new());
    draw(cx);
    assert_eq!(state(cx), (None, true), "shown again, the collapsed group stays collapsed");
    std::fs::remove_dir_all(root).unwrap();
}

/// listView.ts renders only the rows in view: of 600 changes the first screen draws the first rows, a scroll to the
/// end the last ones in their place, and a reveal the selected one.
#[gpui::test]
fn the_changes_draw_only_the_rows_in_view(cx: &mut TestAppContext) {
    use crate::workbench::list_scroll::ListId;

    let (workbench, _receiver, cx) = workbench_in("scm-rows-in-view", cx);
    let resource = |handle: u64| json!([handle, { "scheme": "file", "path": format!("/w/repo/file{handle:03}.txt") }, [null, null], "Modified", false, false, "", null, null, null]);
    let resources: Vec<Value> = (1..=600).map(resource).collect();
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$registerGroups", &[json!(0), json!([[2, "workingTree", "Changes", {}, false]]), json!([[2, [[0, 0, resources]]]])], window, cx));
        drop(workbench.execute_command("workbench.view.scm", Vec::new(), window, cx));
    });
    let draw = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));
    };
    draw(cx);
    assert!(cx.debug_bounds("scm-resource-0-2-1").is_some());
    assert!(cx.debug_bounds("scm-resource-0-2-600").is_none(), "a row far below the view is not drawn");

    workbench.update(cx, |workbench, cx| workbench.set_list_scroll(ListId::Scrollable("scm-list"), gpui::point(0., 1e6), cx));
    draw(cx);
    let list = workbench.read_with(cx, |workbench, _| workbench.scrollable_handle("scm-list").bounds());
    let last = cx.debug_bounds("scm-resource-0-2-600").expect("the last row is drawn");
    assert!(cx.debug_bounds("scm-resource-0-2-1").is_none(), "a row scrolled out of view is not drawn");
    assert_eq!(last.bottom(), list.bottom(), "the rows out of view keep their height");

    workbench.update(cx, |workbench, cx| {
        workbench.set_list_scroll(ListId::Scrollable("scm-list"), gpui::point(0., 0.), cx);
        workbench.scm.selected = Some((0, 2, Some(300)));
        workbench.scm.reveal_selected.set(true);
        cx.notify();
    });
    draw(cx);
    draw(cx);
    assert!(cx.debug_bounds("scm-resource-0-2-300").is_some(), "the revealed row is drawn");
}

/// paneCompositePart.css: a compact Activity Bar tab keeps its badge while another view is active.
#[gpui::test]
fn the_horizontal_activity_bar_shows_scm_count_and_progress(cx: &mut TestAppContext) {
    use crate::workbench::layout::Part;
    use gpui::px;
    use std::time::Duration;

    let (workbench, _receiver, cx) = workbench_in("scm-activity-badge", cx);
    let badge = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| drop(window.draw(cx)));
        cx.debug_bounds("badge-workbench.view.scm")
    };
    workbench.update_in(cx, |workbench, window, cx| {
        workbench.update_setting("workbench.activityBar.location", json!("top"));
        workbench.set_part_hidden(Part::SideBar, false, cx);
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/repo"), window, cx));
        drop(workbench.handle_scm_request("$updateSourceControl", &[json!(0), json!({ "count": 24 })], window, cx));
    });
    let count = badge(cx).expect("Source Control shows the count with Explorer active");
    assert!(count.size.width > px(13.), "two digits");
    workbench.update_in(cx, |workbench, window, cx| {
        drop(workbench.execute_command("workbench.view.scm", Vec::new(), window, cx));
        workbench.start_activity_progress(1, &json!(3), None, None, window, cx);
    });
    assert_eq!(badge(cx).unwrap().size, count.size);
    cx.executor().advance_clock(Duration::from_millis(300));
    assert_eq!(badge(cx).unwrap().size, gpui::size(px(13.), px(13.)));
    workbench.update_in(cx, |workbench, window, cx| workbench.end_activity_progress(1, window, cx));
    cx.executor().advance_clock(Duration::from_millis(300));
    assert_eq!(badge(cx).unwrap().size, count.size);
    workbench.update(cx, |workbench, cx| {
        workbench.update_setting("workbench.activityBar.location", json!("bottom"));
        cx.notify();
    });
    let bottom = badge(cx).expect("the bottom bar shows the count too");
    assert!(bottom.origin.y > count.origin.y);
    workbench.update(cx, |workbench, cx| {
        workbench.update_setting("scm.countBadge", json!("off"));
        assert_eq!(workbench.scm_badge(), 0);
        cx.notify();
    });
    assert!(badge(cx).is_none());
}

#[gpui::test]
fn scm_input_keeps_gits_localized_hint_and_substitutes_the_configured_binding(cx: &mut TestAppContext) {
    let (workbench, _receiver, cx) = workbench_in("scm-hint", cx);
    let _pack = crate::nls::test_pack::set(json!({
        "vs/workbench/contrib/scm/browser/scm.contribution": { "scmChanges": "Zmiany" }
    }));
    workbench.update_in(cx, |workbench, window, cx| {
        let binding = crate::keybindings::Item::new(crate::keybindings::parse_keybinding("f8"), "scm.acceptInput", None, None, false);
        workbench.set_user_keybindings(vec![binding]);
        drop(workbench.handle_scm_request("$registerSourceControl", &register(0, "/w/Changes"), window, cx));
        drop(workbench.handle_scm_request("$setInputBoxPlaceholder", &[json!(0), json!("Wiadomość na Changes ({0})")], window, cx));
        let input = &workbench.active_scm_provider().unwrap().input;
        assert_eq!(workbench.scm_input_placeholder(&input.placeholder), "Wiadomość na Changes (F8)");
        assert_eq!(workbench.scm_input_placeholder("Changes"), "Changes");
    });
}
