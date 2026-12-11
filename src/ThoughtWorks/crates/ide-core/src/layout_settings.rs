//! Window › Layouts: named workbench arrangements the user saves and switches
//! between, and the one new projects open with. Global only (`[layouts]` in the
//! user's `settings.toml`); the frontend decides what an arrangement shows.

use crate::settings::NavigationBarPosition;
use serde::{Deserialize, Deserializer, Serialize};
use specta::Type;
use std::collections::{BTreeMap, HashSet};

fn default_true() -> bool {
    true
}

fn default_file_type_rules() -> Vec<LayoutFileTypeRule> {
    vec![LayoutFileTypeRule {
        id: "builtin.flow-canvas-files".to_owned(),
        extensions: vec![".flow".to_owned(), ".excalidraw".to_owned()],
        layout_id: "builtin.flow-canvas".to_owned(),
        enabled: true,
    }]
}

/// Auto-switch rule mapping file extensions (e.g. `.flow`, `.excalidraw`) to a layout id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct LayoutFileTypeRule {
    pub id: String,
    pub extensions: Vec<String>,
    pub layout_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for LayoutFileTypeRule {
    fn default() -> Self {
        Self { id: String::new(), extensions: Vec::new(), layout_id: String::new(), enabled: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct LayoutSettings {
    /// Saved layouts, in menu order. An entry that doesn't parse (or repeats an
    /// `id`) is dropped instead of invalidating the whole settings file.
    #[serde(deserialize_with = "lenient_layouts")]
    #[specta(type = Vec<SavedLayout>)]
    pub saved: Vec<SavedLayout>,
    /// `id` of the layout new projects open with and Restore Default Layout
    /// restores; empty = the built-in layout.
    pub default_layout: String,
    /// Automatically switch layout when opening a file matching `file_type_rules`.
    #[serde(default = "default_true")]
    pub auto_switch_by_file_type: bool,
    /// File extension → layout auto-switch rules.
    #[serde(default = "default_file_type_rules", deserialize_with = "lenient_file_type_rules")]
    #[specta(type = Vec<LayoutFileTypeRule>)]
    pub file_type_rules: Vec<LayoutFileTypeRule>,
}

impl Default for LayoutSettings {
    fn default() -> Self {
        Self {
            saved: Vec::new(),
            default_layout: String::new(),
            auto_switch_by_file_type: true,
            file_type_rules: default_file_type_rules(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedLayout {
    /// Stable identity: a rename keeps `default_layout` pointing at the layout.
    pub id: String,
    pub name: String,
    pub tool_windows: ToolWindowArrangement,
    /// Window chrome the layout restores; absent = left as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub chrome: Option<LayoutChrome>,
}

/// The tool windows of a layout: which one each area shows, area sizes, and
/// the windows the user moved or took off the stripes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolWindowArrangement {
    /// Area (`left`, `left-split`, `bottom`, …) → the tool window it shows; empty areas are left out.
    pub visible: BTreeMap<String, String>,
    /// Side (`left`, `bottom`, `right`) → width or height in px.
    pub sizes: BTreeMap<String, u32>,
    /// Side → the primary area's share while both of its areas show.
    pub splits: BTreeMap<String, f64>,
    /// Tool window id → where the user docked it.
    pub placements: BTreeMap<String, LayoutPlacement>,
    /// Tool window id → whether its stripe button shows (the user's choice).
    pub stripe_buttons: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LayoutPlacement {
    pub anchor: LayoutAnchor,
    /// In the side's split area; absent = the window's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub split: Option<bool>,
    /// Position on the stripe; absent = the window's own order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub order: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum LayoutAnchor {
    Left,
    Bottom,
    Right,
}

/// The parts of View › Appearance a layout switches with its tool windows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
#[serde(default, rename_all = "camelCase")]
pub struct LayoutChrome {
    pub show_main_toolbar: bool,
    pub show_status_bar: bool,
    pub show_tool_window_bars: bool,
    pub navigation_bar: NavigationBarPosition,
}

impl Default for LayoutChrome {
    /// The defaults of the matching `AppearanceSettings` fields.
    fn default() -> Self {
        Self {
            show_main_toolbar: true,
            show_status_bar: true,
            show_tool_window_bars: true,
            navigation_bar: NavigationBarPosition::default(),
        }
    }
}

/// [`LayoutSettings::saved`]: the entries that parse, with a name and an `id` not seen before.
fn lenient_layouts<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<SavedLayout>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    let Some(items) = value.as_array() else { return Ok(Vec::new()) };
    let mut ids = HashSet::new();
    Ok(items
        .iter()
        .filter_map(|item| serde_json::from_value::<SavedLayout>(item.clone()).ok())
        .filter(|l| !l.id.is_empty() && !l.name.trim().is_empty() && ids.insert(l.id.clone()))
        .collect())
}

/// [`LayoutSettings::file_type_rules`]: drops malformed entries, normalizes extensions.
fn lenient_file_type_rules<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<LayoutFileTypeRule>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    let Some(items) = value.as_array() else { return Ok(default_file_type_rules()) };
    let mut ids = HashSet::new();
    Ok(items
        .iter()
        .filter_map(|item| serde_json::from_value::<LayoutFileTypeRule>(item.clone()).ok())
        .filter_map(|mut rule| {
            if rule.id.is_empty() || rule.layout_id.is_empty() || !ids.insert(rule.id.clone()) {
                return None;
            }
            rule.extensions = rule
                .extensions
                .into_iter()
                .map(|ext| ext.trim().to_ascii_lowercase())
                .filter(|ext| !ext.is_empty())
                .map(|ext| if ext.starts_with('.') { ext } else { format!(".{ext}") })
                .collect();
            Some(rule)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_valid_layouts_and_drops_broken_or_repeated_ones() {
        let settings: LayoutSettings = serde_json::from_value(json!({
            "saved": [
                {"id": "a", "name": "Review", "toolWindows": {"visible": {"left": "project"}, "sizes": {"left": 300}}},
                {"id": "b", "name": "Broken", "toolWindows": {"sizes": {"left": "wide"}}},
                {"id": "", "name": "No id"},
                {"id": "c", "name": "  "},
                {"id": "a", "name": "Same id"},
                {"id": "d", "name": "Focus", "chrome": {"showStatusBar": false, "navigationBar": "hidden"}},
            ],
            "defaultLayout": "d",
        }))
        .unwrap();
        let names: Vec<_> = settings.saved.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Review", "Focus"]);
        assert_eq!(settings.saved[0].tool_windows.sizes["left"], 300);
        assert_eq!(settings.saved[0].chrome, None);
        let chrome = settings.saved[1].chrome.as_ref().unwrap();
        assert!(!chrome.show_status_bar && chrome.show_main_toolbar);
        assert_eq!(chrome.navigation_bar, NavigationBarPosition::Hidden);
        assert_eq!(settings.default_layout, "d");
    }

    #[test]
    fn a_saved_list_of_the_wrong_type_reads_as_empty() {
        let settings: LayoutSettings = serde_json::from_value(json!({"saved": "nope"})).unwrap();
        assert!(settings.saved.is_empty());
    }
}
