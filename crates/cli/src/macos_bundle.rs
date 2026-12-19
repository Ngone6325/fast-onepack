//! macOS `.app` bundle generator for windowed/GUI applications.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Metadata used when generating `Contents/Info.plist` for a macOS `.app` bundle.
pub struct MacosBundleSpec<'a> {
    pub app_name: &'a str,
    pub bundle_id: Option<&'a str>,
    pub version: &'a str,
    pub icon_path: Option<&'a Path>,
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Produce a valid reverse-DNS bundle identifier from an app name.
pub fn default_bundle_id(app_name: &str) -> String {
    let sanitized: String = app_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        "com.fastonepack.app".to_string()
    } else {
        format!("com.fastonepack.{trimmed}")
    }
}

/// Render `Contents/Info.plist` XML for a macOS application bundle.
pub fn render_info_plist(spec: &MacosBundleSpec<'_>, icon_file: Option<&str>) -> String {
    let bundle_id = spec
        .bundle_id
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_bundle_id(spec.app_name));
    let version = if spec.version.trim().is_empty() {
        "0.1.0"
    } else {
        spec.version.trim()
    };
    let icon_entry = icon_file
        .map(|f| {
            format!(
                "    <key>CFBundleIconFile</key>\n    <string>{}</string>\n",
                xml_escape(f)
            )
        })
        .unwrap_or_default();

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>{name}</string>
    <key>CFBundleDisplayName</key>
    <string>{name}</string>
    <key>CFBundleIdentifier</key>
    <string>{bundle_id}</string>
    <key>CFBundleExecutable</key>
    <string>{name}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
{icon_entry}    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
"#,
        name = xml_escape(spec.app_name),
        bundle_id = xml_escape(&bundle_id),
        version = xml_escape(version),
    )
}

/// Create `<out_dir>/<app_name>.app/Contents/{MacOS,Resources,Info.plist}` and return the
/// `(app_bundle_dir, macos_dir)` paths where the binary (and `onedir` runtime/site) belong.
pub fn prepare_macos_app_bundle(
    out_dir: &Path,
    spec: &MacosBundleSpec<'_>,
) -> Result<(PathBuf, PathBuf)> {
    let app_dir = out_dir.join(format!("{}.app", spec.app_name));
    if app_dir.exists() {
        fs::remove_dir_all(&app_dir)?;
    }
    let contents = app_dir.join("Contents");
    let macos_dir = contents.join("MacOS");
    let resources_dir = contents.join("Resources");
    fs::create_dir_all(&macos_dir)?;
    fs::create_dir_all(&resources_dir)?;

    let mut copied_icon: Option<String> = None;
    if let Some(icon_src) = spec.icon_path {
        let is_icns = icon_src
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("icns"));
        if is_icns {
            let fname = icon_src
                .file_name()
                .and_then(|n| n.to_str())
                .with_context(|| format!("invalid icon file name: {}", icon_src.display()))?;
            fs::copy(icon_src, resources_dir.join(fname))
                .with_context(|| format!("failed to copy icon {}", icon_src.display()))?;
            copied_icon = Some(fname.to_string());
        } else {
            eprintln!(
                "[fast-onepack] note: macOS .app bundle expects an .icns icon; skipping {}",
                icon_src.display()
            );
        }
    }

    let plist = render_info_plist(spec, copied_icon.as_deref());
    fs::write(contents.join("Info.plist"), plist)?;
    Ok((app_dir, macos_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_bundle_id_sanitizes_name() {
        assert_eq!(
            default_bundle_id("My Demo_App!"),
            "com.fastonepack.my-demo-app"
        );
        assert_eq!(default_bundle_id("///"), "com.fastonepack.app");
    }

    #[test]
    fn prepare_macos_app_bundle_writes_plist_and_copies_icns() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-macos-app-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let icns = tmp.join("AppIcon.icns");
        fs::write(&icns, b"icns-dummy").unwrap();

        let (app_dir, macos_dir) = prepare_macos_app_bundle(
            &tmp,
            &MacosBundleSpec {
                app_name: "Demo&GUI",
                bundle_id: Some("org.example.demogui"),
                version: "2.1.0",
                icon_path: Some(&icns),
            },
        )
        .unwrap();
        assert_eq!(macos_dir, app_dir.join("Contents").join("MacOS"));
        assert!(
            app_dir
                .join("Contents")
                .join("Resources")
                .join("AppIcon.icns")
                .is_file()
        );
        let plist = fs::read_to_string(app_dir.join("Contents").join("Info.plist")).unwrap();
        assert!(plist.contains("<string>Demo&amp;GUI</string>"));
        assert!(plist.contains("<string>org.example.demogui</string>"));
        assert!(plist.contains("<string>AppIcon.icns</string>"));
        assert!(plist.contains("<string>2.1.0</string>"));
        assert!(plist.contains("<key>NSHighResolutionCapable</key>"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
