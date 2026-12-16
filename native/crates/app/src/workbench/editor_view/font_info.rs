//! fontInfo.ts `BareFontInfo._create` and fontInfoFromSettings.ts: the code editor's font family, size and line
//! height from `editor.fontFamily`, `editor.fontSize` and `editor.lineHeight`, scaled by the editor zoom, its
//! weight from `editor.fontWeight` and its OpenType features from `editor.fontLigatures`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use gpui::{FontFeatureTag, FontFeatures, FontWeight, Window, font};

use super::EDITOR_FONT;
use crate::editor::OpenEditor;
use crate::workbench::Workbench;
use crate::workbench::editor_options::{FONT_FAMILY, FONT_SIZE, FONT_WEIGHT, LINE_HEIGHT};

/// fontInfo.ts `GOLDEN_LINE_HEIGHT_RATIO`.
const GOLDEN_LINE_HEIGHT_RATIO: f32 = if cfg!(target_os = "macos") { 1.5 } else { 1.35 };
/// fontInfo.ts `MINIMUM_LINE_HEIGHT`.
const MINIMUM_LINE_HEIGHT: f32 = 8.;

/// The font a code editor draws its text with, the zoom applied.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(in crate::workbench) struct EditorFont {
    pub(in crate::workbench) family: &'static str,
    pub(in crate::workbench) weight: FontWeight,
    pub(in crate::workbench) size: f32,
    pub(in crate::workbench) line_height: f32,
}

impl Workbench {
    /// fontInfoFromSettings.ts `createBareFontInfoFromValidatedSettings` of `editor`'s options, with the editor zoom.
    pub(in crate::workbench) fn editor_font(&self, editor: &OpenEditor, window: &Window) -> EditorFont {
        let family = resolve_family(&self.editor_option(editor, &FONT_FAMILY), window);
        bare_font_info(family, self.editor_option(editor, &FONT_WEIGHT), self.editor_option(editor, &FONT_SIZE), self.editor_option(editor, &LINE_HEIGHT), self.editor_zoom.multiplier())
    }

    /// `editor_font` outside a code editor: no language override.
    pub(in crate::workbench) fn global_editor_font(&self, window: &Window) -> EditorFont {
        let family = resolve_family(&self.global_editor_option(&FONT_FAMILY), window);
        bare_font_info(family, self.global_editor_option(&FONT_WEIGHT), self.global_editor_option(&FONT_SIZE), self.global_editor_option(&LINE_HEIGHT), self.editor_zoom.multiplier())
    }

    /// `editor_font_info`'s size without its family lookup (a lock and the option's `String`): the em of the
    /// decorations, read once per inlay hint, color box or code lens.
    pub(in crate::workbench) fn editor_font_size(&self, editor: &OpenEditor) -> f32 {
        self.editor_option(editor, &FONT_SIZE) * self.editor_zoom.multiplier()
    }

    /// `editor_font_size` of the active code editor, else the configuration's.
    pub(in crate::workbench) fn active_editor_font_size(&self) -> f32 {
        self.active_editor_option(&FONT_SIZE) * self.editor_zoom.multiplier()
    }

    /// `editor_font`'s family where the editor's text resolved it, for the parts drawn inside it.
    pub(in crate::workbench) fn editor_font_family(&self, editor: &OpenEditor) -> &'static str {
        RESOLVED.lock().unwrap().get(&self.editor_option(editor, &FONT_FAMILY)).copied().unwrap_or(EDITOR_FONT)
    }

    /// `editor_font` as the editor's text resolved it: the font info of the widgets drawn over a code editor.
    pub(in crate::workbench) fn editor_font_info(&self, editor: &OpenEditor) -> EditorFont {
        bare_font_info(self.editor_font_family(editor), self.editor_option(editor, &FONT_WEIGHT), self.editor_option(editor, &FONT_SIZE), self.editor_option(editor, &LINE_HEIGHT), self.editor_zoom.multiplier())
    }

    /// `editor_font_info` of the active code editor, else `global_editor_font_info`.
    pub(in crate::workbench) fn active_editor_font_info(&self) -> EditorFont {
        match self.editors.active() {
            Some(editor) => self.editor_font_info(editor),
            None => self.global_editor_font_info(),
        }
    }

    /// `global_editor_font` as an editor resolved it, else in the port's editor font: the font info of the views
    /// that read the `editor` configuration (`createBareFontInfoFromRawSettings`).
    pub(in crate::workbench) fn global_editor_font_info(&self) -> EditorFont {
        let family = RESOLVED.lock().unwrap().get(&self.global_editor_option(&FONT_FAMILY)).copied().unwrap_or(EDITOR_FONT);
        bare_font_info(family, self.global_editor_option(&FONT_WEIGHT), self.global_editor_option(&FONT_SIZE), self.global_editor_option(&LINE_HEIGHT), self.editor_zoom.multiplier())
    }
}

#[cfg(test)]
impl Workbench {
    /// For tests that measure in the editor's font: macOS's default Menlo 12px with 18px lines, on every platform
    /// (elsewhere upstream's default is 14px at a 1.35 ratio). `editor.lineHeight` 1.5 is a multiple of the size, so
    /// a test that changes `editor.fontSize` gets the same line height everywhere.
    pub(in crate::workbench) fn pin_editor_font(&mut self) {
        // `default_settings` has no user folder to write to: settings of a folder of the test's own.
        if !self.settings.lock().unwrap().user_home().exists() {
            let home = std::env::temp_dir().join(format!("code-gpui-{}-{}", crate::test_name(), std::process::id()));
            std::fs::create_dir_all(&home).unwrap();
            *self.settings.lock().unwrap() = config::service::Settings::load(config::registry::Registry::with_extensions(&[]), home, None);
        }
        self.update_setting("editor.fontFamily", serde_json::json!(EDITOR_FONT));
        self.update_setting("editor.fontSize", serde_json::json!(12));
        self.update_setting("editor.lineHeight", serde_json::json!(1.5));
        assert_eq!(self.global_editor_option(&LINE_HEIGHT), 1.5, "the settings take the pinned font");
    }
}

pub(in crate::workbench) fn bare_font_info(family: &'static str, weight: FontWeight, font_size: f32, line_height: f32, zoom: f32) -> EditorFont {
    let line_height = match line_height {
        0. => GOLDEN_LINE_HEIGHT_RATIO * font_size,
        height if height < MINIMUM_LINE_HEIGHT => height * font_size,
        height => height,
    };
    let line_height = line_height.round().max(MINIMUM_LINE_HEIGHT);
    EditorFont { family, weight, size: font_size * zoom, line_height: (line_height * zoom).trunc() }
}

/// A generic `monospace`, first installed wins: the Linux and Windows text systems match only installed family
/// names (rscode#269). Chromium's own: fontconfig's `monospace` on Linux, Consolas on Windows.
const MONOSPACE_FAMILIES: &[&str] = if cfg!(target_os = "linux") {
    LINUX_MONOSPACE_FAMILIES
} else if cfg!(target_os = "windows") {
    &["Consolas", "Courier New"]
} else {
    &[EDITOR_FONT]
};
const LINUX_MONOSPACE_FAMILIES: &[&str] = &["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "Ubuntu Mono", "Droid Sans Mono"];

/// The CSS `font-family` list's families in order, unquoted; the generic name `monospace` expanded to the `monospace` families.
fn font_family_candidates<'a>(list: &'a str, monospace: &'a [&'a str]) -> impl Iterator<Item = &'a str> {
    list.split(',').map(|name| name.trim().trim_matches(|quote| quote == '"' || quote == '\'').trim()).filter(|name| !name.is_empty()).flat_map(move |name| {
        let (expansion, own): (&[&str], _) = if name.eq_ignore_ascii_case("monospace") { (monospace, None) } else { (&[], Some(name)) };
        expansion.iter().copied().chain(own)
    })
}

/// Each `font-family` list resolved (`editor.fontFamily`, `terminal.integrated.fontFamily`), to its family.
static RESOLVED: LazyLock<Mutex<HashMap<String, &'static str>>> = LazyLock::new(Default::default);

/// The first family of `list` the platform has, as the browser picks it, else `first_installed`'s fallback. Each list
/// is resolved once; a family lives as long as the process, one per installed family at most.
pub(in crate::workbench) fn resolve_family(list: &str, window: &Window) -> &'static str {
    if let Some(family) = RESOLVED.lock().unwrap().get(list) {
        return family;
    }
    let text_system = window.text_system();
    let installed = |name: &str| {
        let font_id = text_system.resolve_font(&font(name.to_string()));
        text_system.get_font_for_id(font_id).is_some_and(|font| font.family == name)
    };
    // Every macOS ships Menlo: no lookup. Elsewhere it is probed like any other family.
    let family = first_installed(list, MONOSPACE_FAMILIES, |name| (cfg!(target_os = "macos") && name == EDITOR_FONT) || installed(name));
    let family = intern(family);
    RESOLVED.lock().unwrap().insert(list.to_string(), family);
    family
}

/// The first family of `list` that `installed` accepts, then of `monospace` (a list naming no installed font stays
/// monospaced, as terminal's `getFont` appends `monospace`), else the port's editor font.
fn first_installed<'a>(list: &'a str, monospace: &'a [&'a str], installed: impl Fn(&str) -> bool) -> &'a str {
    font_family_candidates(list, monospace).chain(monospace.iter().copied()).find(|name| installed(name)).unwrap_or(EDITOR_FONT)
}

fn intern(family: &str) -> &'static str {
    static FAMILIES: LazyLock<Mutex<Vec<&'static str>>> = LazyLock::new(Default::default);
    let mut families = FAMILIES.lock().unwrap();
    if let Some(interned) = families.iter().find(|interned| **interned == family) {
        return interned;
    }
    let interned: &'static str = Box::leak(family.to_owned().into_boxed_str());
    families.push(interned);
    interned
}

/// editorOptions.ts `EditorFontLigatures.OFF`: `editor.fontLigatures` unset, `false` or empty.
pub(in crate::workbench) const FONT_LIGATURES_OFF: &str = r#""liga" off, "calt" off"#;
/// editorOptions.ts `EditorFontLigatures.ON`: `editor.fontLigatures` `true`.
pub(in crate::workbench) const FONT_LIGATURES_ON: &str = r#""liga" on, "calt" on"#;

/// `editor.fontLigatures` as fontInfo.ts `fontFeatureSettings` takes it, the CSS `font-feature-settings` of the
/// editor's text (`normal | [<string> [<integer [0,∞]> | on | off]?]#`), as the OpenType features GPUI shapes with: a
/// tag is 4 printable ASCII characters, its value 1 when left out, and of a tag given twice the last counts. `normal`,
/// and a value the property rejects, leave the font's own features (CSS drops the declaration). Parsed once per value;
/// `EditorFontLigatures.OFF` and `ON`, the value of every editor that leaves the setting a boolean, without a lock or a
/// hash, as the text area reads it on each frame (docs/performance.md, rule 3).
pub(in crate::workbench) fn font_feature_settings(settings: &str) -> FontFeatures {
    static OFF: LazyLock<FontFeatures> = LazyLock::new(|| features(parse_font_feature_settings(FONT_LIGATURES_OFF).unwrap_or_default()));
    static ON: LazyLock<FontFeatures> = LazyLock::new(|| features(parse_font_feature_settings(FONT_LIGATURES_ON).unwrap_or_default()));
    static PARSED: LazyLock<Mutex<HashMap<String, FontFeatures>>> = LazyLock::new(Mutex::default);
    match settings {
        FONT_LIGATURES_OFF => return OFF.clone(),
        FONT_LIGATURES_ON => return ON.clone(),
        _ => {}
    }
    let mut parsed = PARSED.lock().unwrap();
    if let Some(features) = parsed.get(settings) {
        return features.clone();
    }
    let features = features(parse_font_feature_settings(settings).unwrap_or_default());
    parsed.insert(settings.to_owned(), features.clone());
    features
}

fn parse_font_feature_settings(settings: &str) -> Option<Vec<(String, u32)>> {
    let mut rest = settings.trim();
    let mut features: Vec<(String, u32)> = Vec::new();
    if rest.eq_ignore_ascii_case("normal") {
        return Some(features);
    }
    loop {
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let close = rest[1..].find(quote)? + 1;
        let tag = &rest[1..close];
        if tag.len() != 4 || !tag.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            return None;
        }
        rest = &rest[close + 1..];
        let (value, next) = rest.split_once(',').map_or((rest, None), |(value, next)| (value, Some(next)));
        let value = match value.trim() {
            "" => 1,
            value if value.eq_ignore_ascii_case("on") => 1,
            value if value.eq_ignore_ascii_case("off") => 0,
            value => value.parse().ok()?,
        };
        features.retain(|(other, _)| other != tag);
        features.push((tag.to_owned(), value));
        match next {
            Some(next) => rest = next.trim_start(),
            None => return Some(features),
        }
    }
}

#[cfg(test)]
mod tests;

/// GPUI's feature list from parsed `font-feature-settings` pairs; a tag that is not four ASCII letters or digits is dropped.
fn features(parsed: Vec<(String, u32)>) -> FontFeatures {
    FontFeatures::new(parsed.into_iter().filter_map(|(tag, value)| Some((FontFeatureTag::new(<[u8; 4]>::try_from(tag.as_bytes()).ok()?)?, value))))
}
