//! Local persistence for GUI settings and recent build history.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::i18n::Lang;
use crate::model::DEFAULT_OUT_DIR;

pub const MAX_HISTORY_ITEMS: usize = 20;

/// Persistent user preferences stored at `<data_local>/fast-onepack/gui-settings.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiSettings {
    pub is_dark: bool,
    pub lang: Lang,
    pub cli_path: Option<String>,
    pub default_out_dir: String,
    pub sidebar_collapsed: bool,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            is_dark: false,
            lang: Lang::default(),
            cli_path: None,
            default_out_dir: DEFAULT_OUT_DIR.to_string(),
            sidebar_collapsed: false,
        }
    }
}

/// Summary row persisted for the `Recent Builds` list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildHistoryEntry {
    pub app_name: String,
    pub entry_file: String,
    pub mode: String,
    pub target: String,
    pub python: String,
    pub output_path: String,
    pub size_bytes: Option<u64>,
    pub elapsed_secs: f64,
    pub success: bool,
    pub verified: bool,
    pub timestamp_secs: u64,
}

fn data_dir() -> Option<PathBuf> {
    dirs::data_local_dir().map(|base| base.join("fast-onepack"))
}

fn settings_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("gui-settings.json"))
}

fn history_path() -> Option<PathBuf> {
    data_dir().map(|d| d.join("gui-history.json"))
}

pub fn load_settings() -> GuiSettings {
    let Some(path) = settings_path() else {
        return GuiSettings::default();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return GuiSettings::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_settings(settings: &GuiSettings) {
    let Some(path) = settings_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(settings) {
        let _ = fs::write(path, text);
    }
}

pub fn load_history() -> Vec<BuildHistoryEntry> {
    let Some(path) = history_path() else {
        return Vec::new();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut items: Vec<BuildHistoryEntry> = serde_json::from_str(&raw).unwrap_or_default();
    items.truncate(MAX_HISTORY_ITEMS);
    items
}

pub fn save_history(items: &[BuildHistoryEntry]) {
    let Some(path) = history_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let slice = &items[..items.len().min(MAX_HISTORY_ITEMS)];
    if let Ok(text) = serde_json::to_string_pretty(slice) {
        let _ = fs::write(path, text);
    }
}

pub fn push_history(items: &mut Vec<BuildHistoryEntry>, entry: BuildHistoryEntry) {
    items.insert(0, entry);
    items.truncate(MAX_HISTORY_ITEMS);
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format a Unix timestamp relative to `now_secs` for calm metadata rows.
pub fn format_relative_time(timestamp_secs: u64, now_secs: u64, lang: Lang) -> String {
    let delta = now_secs.saturating_sub(timestamp_secs);
    match lang {
        Lang::Zh => {
            if delta < 60 {
                "刚刚".to_string()
            } else if delta < 3600 {
                format!("{} 分钟前", delta / 60)
            } else if delta < 86_400 {
                format!("{} 小时前", delta / 3600)
            } else if delta < 172_800 {
                "昨天".to_string()
            } else {
                format!("{} 天前", delta / 86_400)
            }
        }
        Lang::En => {
            if delta < 60 {
                "just now".to_string()
            } else if delta < 3600 {
                format!("{}m ago", delta / 60)
            } else if delta < 86_400 {
                format!("{}h ago", delta / 3600)
            } else if delta < 172_800 {
                "yesterday".to_string()
            } else {
                format!("{}d ago", delta / 86_400)
            }
        }
    }
}

/// Measure output file size or bounded directory size for `onedir` builds.
pub fn path_size_bytes(path: &Path) -> Option<u64> {
    let meta = fs::metadata(path).ok()?;
    if meta.is_file() {
        return Some(meta.len());
    }
    if !meta.is_dir() {
        return None;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 10_000 {
                return Some(total);
            }
            let Ok(m) = entry.metadata() else {
                continue;
            };
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_to_light_and_round_trips() {
        let def = GuiSettings::default();
        assert!(!def.is_dark);
        assert_eq!(def.lang, Lang::Zh);
        assert_eq!(def.default_out_dir, "dist");
        assert!(!def.sidebar_collapsed);

        let custom = GuiSettings {
            is_dark: true,
            lang: Lang::En,
            cli_path: Some("C:/bin/fast-onepack.exe".to_string()),
            default_out_dir: "out".to_string(),
            sidebar_collapsed: true,
        };
        let json = serde_json::to_string(&custom).unwrap();
        let parsed: GuiSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, custom);
    }

    #[test]
    fn history_caps_at_max_items_and_prepends() {
        let mut items = Vec::new();
        for i in 0..25 {
            push_history(
                &mut items,
                BuildHistoryEntry {
                    app_name: format!("app-{i}"),
                    entry_file: "app.py".to_string(),
                    mode: "onefile".to_string(),
                    target: "x86_64-pc-windows-msvc".to_string(),
                    python: "3.12".to_string(),
                    output_path: format!("dist/app-{i}.exe"),
                    size_bytes: Some(1024 * (i as u64 + 1)),
                    elapsed_secs: 1.5,
                    success: true,
                    verified: true,
                    timestamp_secs: 100 + i as u64,
                },
            );
        }
        assert_eq!(items.len(), MAX_HISTORY_ITEMS);
        assert_eq!(items[0].app_name, "app-24");
        assert_eq!(items[19].app_name, "app-5");

        let json = serde_json::to_string(&items).unwrap();
        let parsed: Vec<BuildHistoryEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), MAX_HISTORY_ITEMS);
    }

    #[test]
    fn relative_time_formats_zh_and_en() {
        let now = 1_000_000;
        assert_eq!(format_relative_time(now - 10, now, Lang::Zh), "刚刚");
        assert_eq!(format_relative_time(now - 10, now, Lang::En), "just now");
        assert_eq!(format_relative_time(now - 180, now, Lang::Zh), "3 分钟前");
        assert_eq!(format_relative_time(now - 180, now, Lang::En), "3m ago");
        assert_eq!(format_relative_time(now - 7200, now, Lang::Zh), "2 小时前");
        assert_eq!(format_relative_time(now - 7200, now, Lang::En), "2h ago");
        assert_eq!(format_relative_time(now - 90_000, now, Lang::Zh), "昨天");
        assert_eq!(
            format_relative_time(now - 90_000, now, Lang::En),
            "yesterday"
        );
        assert_eq!(format_relative_time(now - 260_000, now, Lang::Zh), "3 天前");
        assert_eq!(format_relative_time(now - 260_000, now, Lang::En), "3d ago");
    }
}
