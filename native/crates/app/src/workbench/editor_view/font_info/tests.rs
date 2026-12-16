use super::*;

/// fontInfo.ts `BareFontInfo._create`: 0 is the golden ratio of the font size, under 8 a multiple of it, rounded and
/// at least 8; the zoom scales the size and the line height, which `FontInfo` truncates.
#[test]
fn the_line_height_follows_the_font_size_like_upstream() {
    let golden = if cfg!(target_os = "macos") { 1.5 } else { 1.35 };
    assert_eq!(bare_font_info(EDITOR_FONT, gpui::FontWeight::NORMAL, 12., 0., 1.), EditorFont { family: EDITOR_FONT, weight: gpui::FontWeight::NORMAL, size: 12., line_height: (12. * golden as f32).round() });
    assert_eq!(bare_font_info(EDITOR_FONT, gpui::FontWeight::NORMAL, 13.5, 1.6, 1.).line_height, 22.);
    assert_eq!(bare_font_info(EDITOR_FONT, gpui::FontWeight::NORMAL, 12., 30., 1.).line_height, 30.);
    assert_eq!(bare_font_info(EDITOR_FONT, gpui::FontWeight::NORMAL, 6., 1., 1.).line_height, 8.);
    let zoomed = bare_font_info(EDITOR_FONT, gpui::FontWeight::NORMAL, 12., 18., 1.1);
    assert!((zoomed.size - 13.2).abs() < 1e-4);
    assert_eq!(zoomed.line_height, 19.);
}

/// A CSS `font-family` list: its families in order, quotes and blanks dropped, a case-insensitive `monospace`
/// expanded to the platform's monospace families.
#[test]
fn a_font_family_list_is_split_like_css() {
    let families: Vec<_> = font_family_candidates(" 'JetBrains Mono', \"Fira Code\",, MonoSpace ", MONOSPACE_FAMILIES).collect();
    assert_eq!(families[..2], ["JetBrains Mono", "Fira Code"]);
    assert_eq!(families[2..], *MONOSPACE_FAMILIES);
}

/// rscode#269: Linux's default `'Droid Sans Mono', monospace` without Droid Sans Mono resolved to Menlo, which
/// Linux lacks, so the editor drew in GPUI's proportional fallback. Runs the Linux families on every OS.
#[test]
fn monospace_takes_the_first_installed_family_else_menlo() {
    let liberation_only = |name: &str| name == "Liberation Mono";
    assert_eq!(first_installed("'Droid Sans Mono', monospace", LINUX_MONOSPACE_FAMILIES, liberation_only), "Liberation Mono");
    assert_eq!(first_installed("'No Such Font'", LINUX_MONOSPACE_FAMILIES, liberation_only), "Liberation Mono", "every list ends in monospace");
    assert_eq!(first_installed("'No Such Font', monospace", LINUX_MONOSPACE_FAMILIES, |_| false), EDITOR_FONT);
}

/// textEditor.ts `updateEditorConfiguration`: the code editor measures and draws with the user's `editor.fontSize`,
/// `editor.fontFamily`, `editor.fontWeight` and `editor.lineHeight`, its language's block over them.
#[gpui::test]
fn the_code_editor_draws_with_the_configured_font(cx: &mut gpui::TestAppContext) {
    let app_root = std::path::Path::new(env!("VSCODE_SRC")).to_path_buf();
    let themes = exthost::scan::scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
    let theme = crate::theme::load_theme(&[themes], "Dark Modern").unwrap();
    let dir = std::env::temp_dir().join(format!("code-gpui-editor-font-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("User")).unwrap();
    let settings = r#"{ "editor.fontSize": 13.5, "editor.fontFamily": "'No Such Font', monospace", "editor.fontWeight": "bold", "[plaintext]": { "editor.lineHeight": 24, "editor.fontWeight": "300" } }"#;
    std::fs::write(dir.join("User/settings.json"), settings).unwrap();
    std::fs::write(dir.join("a.txt"), "a\n").unwrap();
    let settings = config::service::Settings::load(config::registry::Registry::with_extensions(&[]), dir.join("User"), None);
    let settings = std::sync::Arc::new(std::sync::Mutex::new(settings));
    let host = crate::host_sync::HostSync::new(std::sync::mpsc::channel().0);
    let (workbench, cx) = cx.add_window_view(|window, cx| {
        let mut workbench = Workbench::new(theme, app_root, None, crate::languages::Languages::new(&[]), settings, host, cx);
        workbench.open_file(dir.join("a.txt"), true, window, cx);
        workbench
    });
    cx.run_until_parked();
    // `GOLDEN_LINE_HEIGHT_RATIO` of 13.5: 20.25 on macOS, 18.225 elsewhere.
    let golden = if cfg!(target_os = "macos") { 20. } else { 18. };
    workbench.update_in(cx, |workbench, window, _| {
        let metrics = workbench.editor_metrics(workbench.editors.active().unwrap(), window);
        assert_eq!((metrics.font_size, metrics.line_height, metrics.font_weight), (13.5, 24., gpui::FontWeight(300.)));
        assert!(MONOSPACE_FAMILIES.contains(&metrics.font_family) || metrics.font_family == EDITOR_FONT, "{}", metrics.font_family);
        assert_eq!(workbench.global_editor_font(window), EditorFont { family: metrics.font_family, weight: gpui::FontWeight::BOLD, size: 13.5, line_height: golden });
        assert_eq!(workbench.global_editor_font_info().line_height, golden);
    });
    std::fs::remove_dir_all(dir).unwrap();
}

/// fontInfo.ts `fontFeatureSettings` is CSS `font-feature-settings`: each quoted 4-character tag with `on`, `off`, an
/// integer or nothing (1), the last of a tag winning; `normal` or a value CSS rejects keeps the font's own features.
#[test]
fn font_feature_settings_are_parsed_like_css() {
    let features = |settings: &str| font_feature_settings(settings).tag_value_list().iter().map(|(tag, value)| (tag.to_string(), *value)).collect::<Vec<_>>();
    let tags = |list: &[(&str, u32)]| list.iter().map(|(tag, value)| (tag.to_string(), *value)).collect::<Vec<_>>();
    assert_eq!(features(r#""liga" off, "calt" off"#), tags(&[("liga", 0), ("calt", 0)]));
    assert_eq!(features("'calt' off, 'cv01'"), tags(&[("calt", 0), ("cv01", 1)]));
    assert_eq!(features(" 'ss01' 2,'zero' ON , 'ss01' Off "), tags(&[("zero", 1), ("ss01", 0)]));
    assert_eq!(features("'a,bc', 'liga' 3"), tags(&[("liga", 3)]), "GPUI's tags are four ASCII letters or digits");
    for rejected in ["normal", "", "liga", "'liga' maybe", "'liga' -1", "'liga' 1.5", "'ligature' on", "'liga' on,", "'liga"] {
        assert_eq!(features(rejected), [], "{rejected:?}");
    }
}

/// rscode#421: editorOptions.ts `EditorFontLigatures`: the editor shapes its text with `editor.fontLigatures`, `liga`
/// and `calt` off by default and for `false`, on for `true`, a string as the CSS property, a `[lang]` block over it.
#[gpui::test]
fn editor_font_ligatures_resolves_like_upstream(cx: &mut gpui::TestAppContext) {
    use crate::workbench::editor_options::FONT_LIGATURES;
    let app_root = std::path::Path::new(env!("VSCODE_SRC")).to_path_buf();
    let themes = exthost::scan::scan_extension(&app_root.join("extensions/theme-defaults"), true).unwrap();
    let theme = crate::theme::load_theme(&[themes], "Dark Modern").unwrap();
    let dir = std::env::temp_dir().join(format!("code-gpui-font-ligatures-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("User")).unwrap();
    std::fs::write(dir.join("a.txt"), "a != b => c\n").unwrap();
    let settings = config::service::Settings::load(config::registry::Registry::with_extensions(&[]), dir.join("User"), None);
    let settings = std::sync::Arc::new(std::sync::Mutex::new(settings));
    let host = crate::host_sync::HostSync::new(std::sync::mpsc::channel().0);
    let (workbench, cx) = cx.add_window_view(|window, cx| {
        let mut workbench = Workbench::new(theme, app_root, None, crate::languages::Languages::new(&[]), settings, host, cx);
        workbench.open_file(dir.join("a.txt"), true, window, cx);
        workbench
    });
    cx.run_until_parked();
    let tags = |list: &[(&str, u32)]| list.iter().map(|(tag, value)| (tag.to_string(), *value)).collect::<Vec<_>>();
    let off = tags(&[("liga", 0), ("calt", 0)]);
    let on = tags(&[("liga", 1), ("calt", 1)]);
    let cases = [
        (None, off.clone()),
        (Some(serde_json::json!(false)), off.clone()),
        (Some(serde_json::json!("")), off.clone()),
        (Some(serde_json::json!(true)), on.clone()),
        (Some(serde_json::json!("true")), on),
        (Some(serde_json::json!("'calt' off, 'cv01'")), tags(&[("calt", 0), ("cv01", 1)])),
    ];
    for (setting, expected) in cases {
        workbench.update(cx, |workbench, _| {
            // Unset: the schema's default, `false`.
            if let Some(value) = &setting {
                workbench.update_setting("editor.fontLigatures", value.clone());
            }
            let editor = workbench.editors.active().unwrap();
            assert_eq!(workbench.editor_option(editor, &FONT_LIGATURES).tag_value_list().iter().map(|(tag, value)| (tag.to_string(), *value)).collect::<Vec<_>>(), expected, "{setting:?}");
        });
    }
    workbench.update(cx, |workbench, _| {
        workbench.update_setting("[plaintext]", serde_json::json!({ "editor.fontLigatures": "'ss02'" }));
        let editor = workbench.editors.active().unwrap();
        assert_eq!(workbench.editor_option(editor, &FONT_LIGATURES).tag_value_list().iter().map(|(tag, value)| (tag.to_string(), *value)).collect::<Vec<_>>(), tags(&[("ss02", 1)]), "the language's block wins");
        assert_eq!(workbench.global_editor_option(&FONT_LIGATURES).tag_value_list().iter().map(|(tag, value)| (tag.to_string(), *value)).collect::<Vec<_>>(), tags(&[("calt", 0), ("cv01", 1)]), "outside a code editor");
    });
    std::fs::remove_dir_all(dir).unwrap();
}
