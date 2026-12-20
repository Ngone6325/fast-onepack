//! macOS `.app` bundle generator for windowed/GUI applications.

use std::ffi::OsString;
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

/// Build `codesign` CLI arguments for a `.app` bundle (adds `--options runtime` for non-ad-hoc identities).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn build_codesign_args(
    app_path: &Path,
    identity: &str,
    entitlements: Option<&Path>,
) -> Vec<OsString> {
    let id = identity.trim();
    let mut args: Vec<OsString> = vec![
        "--force".into(),
        "--deep".into(),
        "--sign".into(),
        id.into(),
    ];
    if id != "-" {
        args.push("--options".into());
        args.push("runtime".into());
    }
    if let Some(ent) = entitlements {
        args.push("--entitlements".into());
        args.push(ent.as_os_str().to_os_string());
    }
    args.push(app_path.as_os_str().to_os_string());
    args
}

/// Build `xcrun notarytool submit` CLI arguments.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn build_notarytool_args(artifact_path: &Path, keychain_profile: &str) -> Vec<OsString> {
    vec![
        "notarytool".into(),
        "submit".into(),
        artifact_path.as_os_str().to_os_string(),
        "--keychain-profile".into(),
        keychain_profile.trim().into(),
        "--wait".into(),
    ]
}

/// Build `xcrun stapler staple` CLI arguments.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn build_stapler_args(path: &Path) -> Vec<OsString> {
    vec![
        "stapler".into(),
        "staple".into(),
        path.as_os_str().to_os_string(),
    ]
}

/// Build `hdiutil create` CLI arguments for a compressed UDZO `.dmg` image.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn build_hdiutil_args(staging_dir: &Path, dmg_path: &Path, volname: &str) -> Vec<OsString> {
    vec![
        "create".into(),
        "-volname".into(),
        volname.into(),
        "-srcfolder".into(),
        staging_dir.as_os_str().to_os_string(),
        "-ov".into(),
        "-format".into(),
        "UDZO".into(),
        dmg_path.as_os_str().to_os_string(),
    ]
}

#[cfg(target_os = "macos")]
struct TempCleanDir(PathBuf);

#[cfg(target_os = "macos")]
impl Drop for TempCleanDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Code-sign a macOS `.app` bundle via `codesign`.
#[cfg(target_os = "macos")]
pub fn codesign_bundle(app_path: &Path, identity: &str, entitlements: Option<&Path>) -> Result<()> {
    use anyhow::bail;
    use std::process::Command;

    if identity.trim().is_empty() {
        bail!("--codesign identity must not be empty");
    }
    if let Some(ent) = entitlements
        && !ent.is_file()
    {
        bail!("--entitlements file not found: {}", ent.display());
    }
    let args = build_codesign_args(app_path, identity, entitlements);
    let output = Command::new("codesign")
        .args(&args)
        .output()
        .context("failed to execute `codesign`")?;
    if !output.status.success() {
        bail!(
            "codesign failed ({}) for {}:\n{}",
            output.status,
            app_path.display(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn codesign_bundle(
    _app_path: &Path,
    _identity: &str,
    _entitlements: Option<&Path>,
) -> Result<()> {
    anyhow::bail!("macOS code signing (--codesign) requires a macOS host")
}

/// Notarize and staple a macOS `.app` bundle (zipped via `ditto`) or `.dmg` image via `xcrun notarytool`.
#[cfg(target_os = "macos")]
pub fn notarize_path(path: &Path, keychain_profile: &str) -> Result<()> {
    use anyhow::bail;
    use std::process::Command;

    let profile = keychain_profile.trim();
    if profile.is_empty() {
        bail!("--notarize-profile must not be empty");
    }
    let mut _tmp_guard = None;
    let artifact = if path.is_dir() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "fast-onepack-notarize-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&tmp_dir)?;
        let zip_path = tmp_dir.join("bundle.zip");
        let ditto_out = Command::new("ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(path)
            .arg(&zip_path)
            .output()
            .context("failed to execute `ditto`")?;
        if !ditto_out.status.success() {
            bail!(
                "ditto failed ({}) for {}:\n{}",
                ditto_out.status,
                path.display(),
                String::from_utf8_lossy(&ditto_out.stderr).trim_end()
            );
        }
        _tmp_guard = Some(TempCleanDir(tmp_dir));
        zip_path
    } else {
        path.to_path_buf()
    };

    let submit_args = build_notarytool_args(&artifact, profile);
    let submit_out = Command::new("xcrun")
        .args(&submit_args)
        .output()
        .context("failed to execute `xcrun notarytool submit`")?;
    if !submit_out.status.success() {
        bail!(
            "notarytool submit failed ({}) for {}:\n{}\n{}",
            submit_out.status,
            path.display(),
            String::from_utf8_lossy(&submit_out.stdout).trim_end(),
            String::from_utf8_lossy(&submit_out.stderr).trim_end()
        );
    }

    let staple_args = build_stapler_args(path);
    let staple_out = Command::new("xcrun")
        .args(&staple_args)
        .output()
        .context("failed to execute `xcrun stapler staple`")?;
    if !staple_out.status.success() {
        bail!(
            "stapler staple failed ({}) for {}:\n{}",
            staple_out.status,
            path.display(),
            String::from_utf8_lossy(&staple_out.stderr).trim_end()
        );
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn notarize_path(_path: &Path, _keychain_profile: &str) -> Result<()> {
    anyhow::bail!("macOS notarization (--notarize-profile) requires a macOS host")
}

/// Package a `.app` bundle into a compressed UDZO `.dmg` with an `/Applications` symlink.
#[cfg(target_os = "macos")]
pub fn create_dmg(app_path: &Path, dmg_path: &Path, volname: &str) -> Result<()> {
    use anyhow::bail;
    use std::process::Command;

    if !app_path.is_dir() {
        bail!(
            "--dmg expects a .app bundle directory, got {}",
            app_path.display()
        );
    }
    let app_file_name = app_path
        .file_name()
        .with_context(|| format!("invalid .app bundle path: {}", app_path.display()))?;
    let staging = std::env::temp_dir().join(format!(
        "fast-onepack-dmg-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&staging)?;
    let _guard = TempCleanDir(staging.clone());

    let dst_app = staging.join(app_file_name);
    let ditto_out = Command::new("ditto")
        .arg(app_path)
        .arg(&dst_app)
        .output()
        .context("failed to stage .app bundle with `ditto`")?;
    if !ditto_out.status.success() {
        bail!(
            "ditto failed ({}) staging {}:\n{}",
            ditto_out.status,
            app_path.display(),
            String::from_utf8_lossy(&ditto_out.stderr).trim_end()
        );
    }
    std::os::unix::fs::symlink("/Applications", staging.join("Applications"))
        .context("failed to create /Applications symlink in DMG staging dir")?;

    if let Some(parent) = dmg_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let args = build_hdiutil_args(&staging, dmg_path, volname);
    let output = Command::new("hdiutil")
        .args(&args)
        .output()
        .context("failed to execute `hdiutil create`")?;
    if !output.status.success() {
        bail!(
            "hdiutil create failed ({}) for {}:\n{}",
            output.status,
            dmg_path.display(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn create_dmg(_app_path: &Path, _dmg_path: &Path, _volname: &str) -> Result<()> {
    anyhow::bail!("macOS DMG creation (--dmg) requires a macOS host")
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

    #[test]
    fn builds_codesign_notarytool_stapler_and_hdiutil_args() {
        let app = Path::new("dist/Demo.app");
        let ent = Path::new("entitlements.plist");
        let adhoc: Vec<String> = build_codesign_args(app, "-", None)
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            adhoc,
            vec!["--force", "--deep", "--sign", "-", "dist/Demo.app"]
        );

        let devid: Vec<String> =
            build_codesign_args(app, "Developer ID Application: Acme", Some(ent))
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert_eq!(
            devid,
            vec![
                "--force",
                "--deep",
                "--sign",
                "Developer ID Application: Acme",
                "--options",
                "runtime",
                "--entitlements",
                "entitlements.plist",
                "dist/Demo.app",
            ]
        );

        let notary: Vec<String> = build_notarytool_args(Path::new("dist/Demo.dmg"), "acme-profile")
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            notary,
            vec![
                "notarytool",
                "submit",
                "dist/Demo.dmg",
                "--keychain-profile",
                "acme-profile",
                "--wait",
            ]
        );

        let staple: Vec<String> = build_stapler_args(app)
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(staple, vec!["stapler", "staple", "dist/Demo.app"]);

        let hdi: Vec<String> =
            build_hdiutil_args(Path::new("/tmp/stage"), Path::new("dist/Demo.dmg"), "Demo")
                .into_iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
        assert_eq!(
            hdi,
            vec![
                "create",
                "-volname",
                "Demo",
                "-srcfolder",
                "/tmp/stage",
                "-ov",
                "-format",
                "UDZO",
                "dist/Demo.dmg",
            ]
        );
    }
}
