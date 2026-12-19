//! Import-aware, `goblin` dependency-closure pruning for `PySide6` and `PyQt6`.
//!
//! Computes the transitive PE/ELF/Mach-O native library closure starting from the Qt submodules
//! actually imported by the application (plus essential platform/style/imageformat plugins),
//! dramatically reducing bundle size for typical `QtWidgets` desktop apps without risking
//! missing transitive `Qt6*.dll` / `libQt6*.so*` libraries.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::SiteAssetFile;
use crate::native::list_dynamic_deps;

/// Options controlling on-demand pruning of `PySide6` and `PyQt6` packages.
#[derive(Debug, Clone, Copy, Default)]
pub struct QtTrimOptions {
    /// Disable Qt module/plugin/asset pruning (keep full Qt package minus rule-excluded dev dirs).
    pub keep_all: bool,
    /// Retain `translations/*.qm` localization files even when pruning Qt.
    pub keep_translations: bool,
    /// Retain software OpenGL fallback (`opengl32sw.dll`) even if `QtOpenGL`/`QtQuick` is unused.
    pub keep_opengl_sw: bool,
}

/// Prune unreferenced `PySide6` or `PyQt6` native libraries, dev `.exe` tools, QML, ICU resources,
/// translations, and unused plugins from `assets_map`.
///
/// Returns `(removed_count, kept_count)` for logging.
pub fn prune_qt_assets(
    pkg: &str,
    visited_modules: &BTreeSet<String>,
    has_wildcard_import: bool,
    explicit_whole_pkg: bool,
    opts: QtTrimOptions,
    assets_map: &mut BTreeMap<String, SiteAssetFile>,
) -> (usize, usize) {
    let pkg_prefix = format!("{pkg}/");
    let pkg_prefix_lower = pkg_prefix.to_ascii_lowercase();

    // Always strip pure CLI dev tools (`qmlls.exe`, `assistant.exe`, `designer.exe`, etc.) in Qt root.
    let mut removed = 0usize;
    assets_map.retain(|rel, _| {
        let lower = rel.to_ascii_lowercase();
        if !lower.starts_with(&pkg_prefix_lower) {
            return true;
        }
        let rest = &lower[pkg_prefix_lower.len()..];
        if !rest.contains('/') && rest.ends_with(".exe") {
            removed += 1;
            return false;
        }
        true
    });

    if opts.keep_all || explicit_whole_pkg || has_wildcard_import {
        let kept = assets_map
            .keys()
            .filter(|k| k.to_ascii_lowercase().starts_with(&pkg_prefix_lower))
            .count();
        return (removed, kept);
    }

    // Collect directly imported Qt submodules like `QtCore`, `QtWidgets`, `QtSql`, ...
    let direct_mods = extract_qt_submodules(pkg, visited_modules);
    if direct_mods.is_empty() {
        let kept = assets_map
            .keys()
            .filter(|k| k.to_ascii_lowercase().starts_with(&pkg_prefix_lower))
            .count();
        return (removed, kept);
    }

    let seed_mods = expand_qt_wrapper_deps(&direct_mods);
    let has_gui = seed_mods.contains("qtgui")
        || seed_mods.contains("qtwidgets")
        || seed_mods.contains("qtquick");
    let has_qml = seed_mods.contains("qtqml") || seed_mods.contains("qtquick");
    let has_svg = seed_mods.contains("qtsvg") || seed_mods.contains("qtsvgwidgets");
    let has_network = seed_mods.contains("qtnetwork");
    let has_sql = seed_mods.contains("qtsql");
    let has_designer = seed_mods.contains("qtdesigner") || seed_mods.contains("qtuiloader");
    let has_multimedia = seed_mods.contains("qtmultimedia")
        || seed_mods.contains("qtmultimediawidgets")
        || seed_mods.contains("qtspatialaudio");
    let has_pdf = seed_mods.contains("qtpdf") || seed_mods.contains("qtpdfwidgets");
    let has_webengine = seed_mods.contains("qtwebenginecore")
        || seed_mods.contains("qtwebenginewidgets")
        || seed_mods.contains("qtwebenginequick");
    let has_opengl = seed_mods.contains("qtopengl") || seed_mods.contains("qtopenglwidgets");
    let keep_opengl_sw = opts.keep_opengl_sw || has_opengl || has_qml || has_webengine;
    let keep_resources = has_webengine || has_pdf;

    // Index all native binaries under `<pkg>/` (and `shiboken6/` if PySide6) by lowercase basename.
    let mut basename_index: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut all_pkg_keys: Vec<String> = Vec::new();
    for (rel, asset) in assets_map.iter() {
        let lower = rel.to_ascii_lowercase();
        let is_pkg = lower.starts_with(&pkg_prefix_lower);
        if is_pkg {
            all_pkg_keys.push(rel.clone());
        }
        if asset.is_native
            && (is_pkg || (pkg == "PySide6" && lower.starts_with("shiboken6/")))
            && let Some(fname) = lower.rsplit('/').next()
        {
            basename_index
                .entry(fname.to_string())
                .or_default()
                .push(rel.clone());
        }
    }

    let mut keep_keys: BTreeSet<String> = BTreeSet::new();
    let mut bfs_queue: VecDeque<String> = VecDeque::new();
    let enqueue = |key: &str,
                   keep_keys: &mut BTreeSet<String>,
                   bfs_queue: &mut VecDeque<String>,
                   assets_map: &BTreeMap<String, SiteAssetFile>| {
        if keep_keys.insert(key.to_string())
            && let Some(asset) = assets_map.get(key)
            && asset.is_native
        {
            bfs_queue.push_back(key.to_string());
        }
    };

    for rel in &all_pkg_keys {
        let lower = rel.to_ascii_lowercase();
        let rest = &lower[pkg_prefix_lower.len()..];
        let asset = &assets_map[rel];

        // Keep `qt.conf` and small non-binary metadata files directly in `<pkg>/` or `<pkg>/Qt6/`.
        if !asset.is_native && rest == "qt.conf" {
            keep_keys.insert(rel.clone());
            continue;
        }
        if let Some(sub_rest) = strip_qt_asset_prefix(rest, "translations/") {
            let _ = sub_rest;
            if opts.keep_translations {
                keep_keys.insert(rel.clone());
            }
            continue;
        }
        if let Some(_sub_rest) = strip_qt_asset_prefix(rest, "qml/") {
            if has_qml {
                enqueue(rel, &mut keep_keys, &mut bfs_queue, assets_map);
            }
            continue;
        }
        if let Some(_sub_rest) = strip_qt_asset_prefix(rest, "resources/") {
            if keep_resources {
                keep_keys.insert(rel.clone());
            }
            continue;
        }
        if let Some(plugin_rel) = strip_qt_asset_prefix(rest, "plugins/") {
            if should_keep_plugin(
                plugin_rel,
                has_gui,
                has_qml,
                has_svg,
                has_network,
                has_sql,
                has_designer,
                has_multimedia,
                has_pdf,
            ) {
                enqueue(rel, &mut keep_keys, &mut bfs_queue, assets_map);
            }
            continue;
        }

        // Top-level binding extensions (`PySide6/QtWidgets.pyd`, `PyQt6/QtWidgets.pyd`, `sip.pyd`, etc.).
        if asset.is_native && !rest.contains('/') {
            let fname = rest;
            let stem = fname.split('.').next().unwrap_or(fname);
            if seed_mods.contains(stem)
                || stem == "sip"
                || fname.starts_with("pyside6")
                || (has_qml && fname.starts_with("pyside6qml"))
                || is_msvc_runtime_dll(fname)
                || (keep_opengl_sw && fname == "opengl32sw.dll")
            {
                enqueue(rel, &mut keep_keys, &mut bfs_queue, assets_map);
            }
            continue;
        }

        // `PyQt6/Qt6/bin/` MSVC runtime DLLs + optional `opengl32sw.dll`.
        if let Some(bin_name) = strip_qt_asset_prefix(rest, "bin/")
            && asset.is_native
            && (is_msvc_runtime_dll(bin_name) || (keep_opengl_sw && bin_name == "opengl32sw.dll"))
        {
            enqueue(rel, &mut keep_keys, &mut bfs_queue, assets_map);
            continue;
        }

        // Keep `WebEngineProcess` helper binary when WebEngine is used.
        if has_webengine && rest.contains("qtwebengineprocess") {
            enqueue(rel, &mut keep_keys, &mut bfs_queue, assets_map);
        }
    }

    // Also include `shiboken6` runtime binaries as seeds when pruning `PySide6`.
    if pkg == "PySide6" {
        for (rel, asset) in assets_map.iter() {
            if asset.is_native && rel.to_ascii_lowercase().starts_with("shiboken6/") {
                bfs_queue.push_back(rel.clone());
            }
        }
    }

    // Transitive dynamic dependency closure using `goblin` PE/ELF/Mach-O inspection.
    let mut visited_bfs: BTreeSet<String> = bfs_queue.iter().cloned().collect();
    while let Some(cur_key) = bfs_queue.pop_front() {
        let Some(asset) = assets_map.get(&cur_key) else {
            continue;
        };
        for dep in list_dynamic_deps(&asset.source_path) {
            let dep_base = dep
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&dep)
                .to_ascii_lowercase();
            let mut matched_keys: Vec<String> =
                basename_index.get(&dep_base).cloned().unwrap_or_default();
            // Handle Linux soname symlinks like `libQt6Core.so.6` -> `libQt6Core.so.6.12.1`.
            if matched_keys.is_empty() && dep_base.contains(".so.") {
                let prefix = format!("{dep_base}.");
                for (name, keys) in &basename_index {
                    if name.starts_with(&prefix) {
                        matched_keys.extend(keys.iter().cloned());
                    }
                }
            }
            for mk in matched_keys {
                if mk.to_ascii_lowercase().starts_with(&pkg_prefix_lower) {
                    keep_keys.insert(mk.clone());
                }
                if visited_bfs.insert(mk.clone()) {
                    bfs_queue.push_back(mk);
                }
            }
        }
    }

    // Apply pruning strictly to entries under `<pkg>/`.
    let before = all_pkg_keys.len();
    assets_map.retain(|rel, _| {
        let lower = rel.to_ascii_lowercase();
        if !lower.starts_with(&pkg_prefix_lower) {
            return true;
        }
        keep_keys.contains(rel)
    });
    let after = assets_map
        .keys()
        .filter(|k| k.to_ascii_lowercase().starts_with(&pkg_prefix_lower))
        .count();
    removed += before.saturating_sub(after);
    (removed, after)
}

fn extract_qt_submodules(pkg: &str, visited_modules: &BTreeSet<String>) -> BTreeSet<String> {
    let prefix = format!("{pkg}.");
    let mut out = BTreeSet::new();
    for mod_name in visited_modules {
        if let Some(rest) = mod_name.strip_prefix(&prefix) {
            let sub = rest.split('.').next().unwrap_or(rest).to_ascii_lowercase();
            if sub.starts_with("qt") {
                out.insert(sub);
            }
        }
    }
    out
}

fn expand_qt_wrapper_deps(direct: &BTreeSet<String>) -> BTreeSet<String> {
    let mut mods = direct.clone();
    loop {
        let mut added = Vec::new();
        for m in &mods {
            let deps: &[&str] = match m.as_str() {
                "qtwidgets" => &["qtgui", "qtcore"],
                "qtgui" => &["qtcore"],
                "qtquick" => &["qtqml", "qtgui", "qtnetwork", "qtcore", "qtopengl"],
                "qtquickwidgets" => &["qtquick", "qtwidgets", "qtqml", "qtgui", "qtcore"],
                "qtqml" => &["qtnetwork", "qtcore"],
                "qtprintsupport" => &["qtwidgets", "qtgui", "qtcore"],
                "qtsvgwidgets" => &["qtsvg", "qtwidgets", "qtgui", "qtcore"],
                "qtsvg" => &["qtgui", "qtcore"],
                "qtopenglwidgets" => &["qtopengl", "qtwidgets", "qtgui", "qtcore"],
                "qtopengl" => &["qtgui", "qtcore"],
                "qtmultimediawidgets" => &["qtmultimedia", "qtwidgets", "qtgui", "qtcore"],
                "qtwebenginewidgets" => &[
                    "qtwebenginecore",
                    "qtwidgets",
                    "qtgui",
                    "qtnetwork",
                    "qtquick",
                    "qtqml",
                    "qtprintsupport",
                    "qtcore",
                ],
                "qtpdfwidgets" => &["qtpdf", "qtwidgets", "qtgui", "qtcore"],
                _ => &[],
            };
            for &d in deps {
                if !mods.contains(d) {
                    added.push(d.to_string());
                }
            }
        }
        if added.is_empty() {
            break;
        }
        mods.extend(added);
    }
    mods
}

fn strip_qt_asset_prefix<'a>(rest_lower: &'a str, section: &str) -> Option<&'a str> {
    for base in ["", "qt/", "qt6/"] {
        let full = format!("{base}{section}");
        if let Some(stripped) = rest_lower.strip_prefix(&full) {
            return Some(stripped);
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn should_keep_plugin(
    plugin_rel: &str,
    has_gui: bool,
    has_qml: bool,
    has_svg: bool,
    has_network: bool,
    has_sql: bool,
    has_designer: bool,
    has_multimedia: bool,
    has_pdf: bool,
) -> bool {
    let (group, file) = plugin_rel.split_once('/').unwrap_or((plugin_rel, ""));
    match group {
        "platforms" => has_gui,
        "styles" | "generic" | "platformthemes" => has_gui,
        "imageformats" => {
            if !has_gui {
                return false;
            }
            if file.starts_with("qpdf") && !has_pdf {
                return false;
            }
            if file.starts_with("qsvg") && !has_svg {
                return false;
            }
            true
        }
        "iconengines" => has_svg,
        "tls" | "networkinformation" => has_network,
        "sqldrivers" => has_sql,
        "designer" => has_designer,
        "qmltooling" | "platforminputcontexts" => has_qml,
        "multimedia" => has_multimedia,
        "vectorimageformats" => has_svg || has_qml,
        _ => false,
    }
}

fn is_msvc_runtime_dll(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "vcruntime140.dll"
            | "vcruntime140_1.dll"
            | "msvcp140.dll"
            | "msvcp140_1.dll"
            | "msvcp140_2.dll"
            | "msvcp140_codecvt_ids.dll"
            | "concrt140.dll"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dummy_asset(rel: &str, is_native: bool) -> (String, SiteAssetFile) {
        (
            rel.to_string(),
            SiteAssetFile {
                source_path: PathBuf::from(rel),
                rel_path: rel.to_string(),
                is_native,
                executable: is_native,
            },
        )
    }

    #[test]
    fn prunes_unused_qt_tools_plugins_and_heavy_assets_for_widgets() {
        let mut assets: BTreeMap<String, SiteAssetFile> = [
            dummy_asset("PySide6/QtCore.pyd", true),
            dummy_asset("PySide6/QtGui.pyd", true),
            dummy_asset("PySide6/QtWidgets.pyd", true),
            dummy_asset("PySide6/QtQuick.pyd", true),
            dummy_asset("PySide6/pyside6.abi3.dll", true),
            dummy_asset("PySide6/msvcp140.dll", true),
            dummy_asset("PySide6/opengl32sw.dll", true),
            dummy_asset("PySide6/qmlls.exe", false),
            dummy_asset("PySide6/assistant.exe", false),
            dummy_asset("PySide6/qml/QtQuick/qmldir", false),
            dummy_asset("PySide6/resources/icudtl.dat", false),
            dummy_asset("PySide6/translations/qt_zh_CN.qm", false),
            dummy_asset("PySide6/plugins/platforms/qwindows.dll", true),
            dummy_asset("PySide6/plugins/styles/qmodernwindowsstyle.dll", true),
            dummy_asset("PySide6/plugins/imageformats/qpng.dll", true),
            dummy_asset("PySide6/plugins/imageformats/qpdf.dll", true),
            dummy_asset("PySide6/plugins/sqldrivers/qsqlite.dll", true),
            dummy_asset("PySide6/plugins/tls/qschannelbackend.dll", true),
            dummy_asset("shiboken6/shiboken6.abi3.dll", true),
        ]
        .into_iter()
        .collect();

        let visited: BTreeSet<String> = ["PySide6".into(), "PySide6.QtWidgets".into()]
            .into_iter()
            .collect();
        let (removed, _kept) = prune_qt_assets(
            "PySide6",
            &visited,
            false,
            false,
            QtTrimOptions::default(),
            &mut assets,
        );
        assert!(removed > 0);
        assert!(assets.contains_key("PySide6/QtCore.pyd"));
        assert!(assets.contains_key("PySide6/QtGui.pyd"));
        assert!(assets.contains_key("PySide6/QtWidgets.pyd"));
        assert!(assets.contains_key("PySide6/plugins/platforms/qwindows.dll"));
        assert!(assets.contains_key("PySide6/plugins/styles/qmodernwindowsstyle.dll"));
        assert!(assets.contains_key("PySide6/plugins/imageformats/qpng.dll"));
        assert!(assets.contains_key("PySide6/msvcp140.dll"));

        assert!(!assets.contains_key("PySide6/QtQuick.pyd"));
        assert!(!assets.contains_key("PySide6/opengl32sw.dll"));
        assert!(!assets.contains_key("PySide6/qmlls.exe"));
        assert!(!assets.contains_key("PySide6/assistant.exe"));
        assert!(!assets.contains_key("PySide6/qml/QtQuick/qmldir"));
        assert!(!assets.contains_key("PySide6/resources/icudtl.dat"));
        assert!(!assets.contains_key("PySide6/translations/qt_zh_CN.qm"));
        assert!(!assets.contains_key("PySide6/plugins/imageformats/qpdf.dll"));
        assert!(!assets.contains_key("PySide6/plugins/sqldrivers/qsqlite.dll"));
        assert!(!assets.contains_key("PySide6/plugins/tls/qschannelbackend.dll"));
    }

    #[test]
    fn keep_all_qt_retains_runtime_assets_but_still_drops_dev_exes() {
        let mut assets: BTreeMap<String, SiteAssetFile> = [
            dummy_asset("PySide6/qmlls.exe", false),
            dummy_asset("PySide6/opengl32sw.dll", true),
            dummy_asset("PySide6/translations/qt_en.qm", false),
        ]
        .into_iter()
        .collect();
        let visited: BTreeSet<String> = ["PySide6.QtWidgets".into()].into_iter().collect();
        prune_qt_assets(
            "PySide6",
            &visited,
            false,
            false,
            QtTrimOptions {
                keep_all: true,
                ..Default::default()
            },
            &mut assets,
        );
        assert!(!assets.contains_key("PySide6/qmlls.exe"));
        assert!(assets.contains_key("PySide6/opengl32sw.dll"));
        assert!(assets.contains_key("PySide6/translations/qt_en.qm"));
    }

    #[test]
    fn pyqt6_prefix_stripping_handles_qt6_layout() {
        assert_eq!(
            strip_qt_asset_prefix("qt6/plugins/platforms/qwindows.dll", "plugins/"),
            Some("platforms/qwindows.dll")
        );
        assert_eq!(
            strip_qt_asset_prefix("qt/plugins/platforms/libqxcb.so", "plugins/"),
            Some("platforms/libqxcb.so")
        );
        assert_eq!(
            strip_qt_asset_prefix("plugins/platforms/qwindows.dll", "plugins/"),
            Some("platforms/qwindows.dll")
        );
    }
}
