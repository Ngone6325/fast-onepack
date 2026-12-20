//! Linux `AppImage` (`AppDir` staging + `appimagetool`) wrapper.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use fast_onepack_archive::PackMode;

use crate::linux_deb::{
    entry_mode, read_png_icon, render_desktop_entry_with_exec, sanitize_deb_package_name,
    sanitize_deb_version,
};

/// Minimal valid 1x1 transparent RGBA PNG used when `--icon` is omitted or non-PNG,
/// because `appimagetool` aborts if the desktop icon file is missing.
pub(crate) const FALLBACK_ICON_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0x7a, 0x5e, 0xab, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

/// Metadata used to stage an `AppDir` and invoke `appimagetool`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct AppImageSpec<'a> {
    pub app_name: &'a str,
    pub exe_name: &'a str,
    pub mode: PackMode,
    pub target: &'a str,
    pub version: Option<&'a str>,
    pub windowed: bool,
    pub desktop_categories: Option<&'a str>,
    pub desktop_comment: Option<&'a str>,
    pub icon_path: Option<&'a Path>,
    pub source_path: &'a Path,
    pub extra_onefile_bins: &'a [(String, PathBuf)],
    pub exec_paths: &'a BTreeSet<String>,
    pub symlinks: &'a BTreeMap<String, String>,
    pub appimagetool: Option<&'a Path>,
}

/// Command invocation specification for `appimagetool`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppImageToolCommandSpec {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
    pub args: Vec<OsString>,
}

/// Recorded layout metadata from staging an `AppDir` (used by cross-platform tests).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Default)]
pub(crate) struct StagedAppDirLayout {
    pub pkg_name: String,
    pub version: String,
    pub arch: &'static str,
    pub modes: BTreeMap<String, u32>,
    pub symlinks: BTreeMap<String, String>,
    pub used_fallback_icon: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct AppDirGuard(PathBuf);

impl Drop for AppDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Map a Linux target triple to the `ARCH` value expected by `appimagetool`.
pub fn appimage_arch(target: &str) -> Result<&'static str> {
    if !target.contains("linux") {
        bail!("--appimage requires a Linux target (got '{target}')");
    }
    if target.starts_with("x86_64") {
        Ok("x86_64")
    } else if target.starts_with("aarch64") {
        Ok("aarch64")
    } else {
        bail!("unsupported Linux architecture for --appimage: '{target}'")
    }
}

/// Return the output AppImage file name (`<pkg>-<version>-<arch>.AppImage`).
pub fn appimage_output_filename(pkg: &str, version: &str, arch: &str) -> String {
    format!("{pkg}-{version}-{arch}.AppImage")
}

/// Locate `appimagetool` via explicit `--appimagetool` or `PATH`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn find_appimagetool(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if !p.is_file() {
            bail!("explicit --appimagetool not found: {}", p.display());
        }
        return Ok(p.to_path_buf());
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let cand = dir.join("appimagetool");
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    bail!("`appimagetool` not found in PATH; install appimagetool or pass --appimagetool <PATH>")
}

/// Build the `appimagetool` command line (`ARCH=<arch> <tool> --no-appstream <AppDir> <out>`).
pub fn build_appimagetool_command_spec(
    tool: &Path,
    target: &str,
    appdir: &Path,
    out_path: &Path,
) -> Result<AppImageToolCommandSpec> {
    let arch = appimage_arch(target)?;
    Ok(AppImageToolCommandSpec {
        program: tool.to_path_buf(),
        env: vec![("ARCH".to_string(), arch.to_string())],
        args: vec![
            OsString::from("--no-appstream"),
            appdir.as_os_str().to_os_string(),
            out_path.as_os_str().to_os_string(),
        ],
    })
}

fn set_file_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("failed to set mode {mode:o} on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}

fn create_symlink(link_path: &Path, target: &str) -> Result<()> {
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).with_context(|| {
            format!(
                "failed to create symlink {} -> {target}",
                link_path.display()
            )
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = target;
    }
    Ok(())
}

fn write_file_with_mode(
    appdir: &Path,
    rel: &str,
    bytes: &[u8],
    mode: u32,
    layout: &mut StagedAppDirLayout,
) -> Result<()> {
    let dst = appdir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&dst, bytes).with_context(|| format!("failed to write {}", dst.display()))?;
    set_file_mode(&dst, mode)?;
    layout.modes.insert(rel.to_string(), mode);
    Ok(())
}

fn copy_file_with_mode(
    appdir: &Path,
    rel: &str,
    src: &Path,
    mode: u32,
    layout: &mut StagedAppDirLayout,
) -> Result<()> {
    let dst = appdir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(src, &dst)
        .with_context(|| format!("failed to copy {} -> {}", src.display(), dst.display()))?;
    set_file_mode(&dst, mode)?;
    layout.modes.insert(rel.to_string(), mode);
    Ok(())
}

fn add_symlink(
    appdir: &Path,
    rel: &str,
    target: &str,
    layout: &mut StagedAppDirLayout,
) -> Result<()> {
    let dst = appdir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    create_symlink(&dst, target)?;
    layout.symlinks.insert(rel.to_string(), target.to_string());
    Ok(())
}

/// Populate `appdir` with an `AppImage`-compliant layout (`AppRun`, `.desktop`, icon, payload).
pub(crate) fn stage_appdir_into(
    appdir: &Path,
    spec: &AppImageSpec<'_>,
) -> Result<StagedAppDirLayout> {
    let arch = appimage_arch(spec.target)?;
    let pkg = sanitize_deb_package_name(spec.app_name);
    let version = sanitize_deb_version(spec.version);
    fs::create_dir_all(appdir)?;

    let mut layout = StagedAppDirLayout {
        pkg_name: pkg.clone(),
        version,
        arch,
        ..Default::default()
    };

    let (icon_bytes, used_fallback_icon) = match read_png_icon(spec.icon_path, "--appimage")? {
        Some(bytes) => (bytes, false),
        None => {
            eprintln!(
                "[fast-onepack] warning: --appimage requires a PNG icon; using embedded 1x1 transparent PNG fallback (pass --icon <file.png> to customize)"
            );
            (FALLBACK_ICON_PNG.to_vec(), true)
        }
    };
    layout.used_fallback_icon = used_fallback_icon;

    match spec.mode {
        PackMode::Onefile => {
            copy_file_with_mode(
                appdir,
                &format!("usr/bin/{pkg}"),
                spec.source_path,
                0o755,
                &mut layout,
            )?;
            for (name, extra_path) in spec.extra_onefile_bins {
                copy_file_with_mode(
                    appdir,
                    &format!("usr/bin/{name}"),
                    extra_path,
                    0o755,
                    &mut layout,
                )?;
            }
        }
        PackMode::Onedir => {
            let opt_prefix = format!("opt/{pkg}");
            fs::create_dir_all(appdir.join("opt").join(&pkg))?;
            let mut emitted = BTreeSet::new();
            for entry in walkdir::WalkDir::new(spec.source_path).follow_links(false) {
                let entry = entry?;
                let path = entry.path();
                if path == spec.source_path {
                    continue;
                }
                let rel = path
                    .strip_prefix(spec.source_path)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let appdir_rel = format!("{opt_prefix}/{rel}");
                let ft = entry.file_type();
                if ft.is_dir() {
                    fs::create_dir_all(
                        appdir.join(appdir_rel.replace('/', std::path::MAIN_SEPARATOR_STR)),
                    )?;
                    continue;
                }
                if ft.is_symlink() {
                    let link_target = fs::read_link(path)?.to_string_lossy().replace('\\', "/");
                    add_symlink(appdir, &appdir_rel, &link_target, &mut layout)?;
                    emitted.insert(rel);
                    continue;
                }
                if spec.symlinks.contains_key(&rel) {
                    continue;
                }
                let mode = entry_mode(path, &rel, spec.exe_name, spec.exec_paths);
                copy_file_with_mode(appdir, &appdir_rel, path, mode, &mut layout)?;
                emitted.insert(rel);
            }
            for (rel, link_target) in spec.symlinks {
                if emitted.contains(rel) {
                    continue;
                }
                add_symlink(
                    appdir,
                    &format!("{opt_prefix}/{rel}"),
                    link_target,
                    &mut layout,
                )?;
            }
            add_symlink(
                appdir,
                &format!("usr/bin/{pkg}"),
                &format!("../../opt/{pkg}/{}", spec.exe_name),
                &mut layout,
            )?;
        }
    }

    let apprun = format!("#!/bin/sh\nexec \"$(dirname \"$0\")/usr/bin/{pkg}\" \"$@\"\n");
    write_file_with_mode(appdir, "AppRun", apprun.as_bytes(), 0o755, &mut layout)?;

    let desktop = render_desktop_entry_with_exec(
        spec.app_name,
        &pkg,
        &pkg,
        spec.windowed,
        spec.desktop_categories,
        spec.desktop_comment,
        true,
    );
    write_file_with_mode(
        appdir,
        &format!("{pkg}.desktop"),
        desktop.as_bytes(),
        0o644,
        &mut layout,
    )?;
    write_file_with_mode(
        appdir,
        &format!("usr/share/applications/{pkg}.desktop"),
        desktop.as_bytes(),
        0o644,
        &mut layout,
    )?;

    let icon_root_rel = format!("{pkg}.png");
    write_file_with_mode(appdir, &icon_root_rel, &icon_bytes, 0o644, &mut layout)?;
    write_file_with_mode(
        appdir,
        &format!("usr/share/icons/hicolor/256x256/apps/{pkg}.png"),
        &icon_bytes,
        0o644,
        &mut layout,
    )?;
    add_symlink(appdir, ".DirIcon", &icon_root_rel, &mut layout)?;

    Ok(layout)
}

/// Build `<out_dir>/<pkg>-<version>-<arch>.AppImage` using `appimagetool` (Linux hosts only).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn write_appimage_package(out_dir: &Path, spec: &AppImageSpec<'_>) -> Result<PathBuf> {
    let arch = appimage_arch(spec.target)?;
    if !cfg!(target_os = "linux") {
        bail!("AppImage creation (--appimage) requires a Linux host");
    }
    let tool = find_appimagetool(spec.appimagetool)?;
    let pkg = sanitize_deb_package_name(spec.app_name);
    let version = sanitize_deb_version(spec.version);

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stage_parent = std::env::temp_dir().join(format!(
        "fast-onepack-appimage-{}-{nanos}",
        std::process::id()
    ));
    let appdir = stage_parent.join(format!("{pkg}.AppDir"));
    fs::create_dir_all(&appdir)
        .with_context(|| format!("failed to create temp AppDir {}", appdir.display()))?;
    let _guard = AppDirGuard(stage_parent);

    stage_appdir_into(&appdir, spec)?;

    fs::create_dir_all(out_dir)?;
    let out_path = out_dir.join(appimage_output_filename(&pkg, &version, arch));
    let cmd_spec = build_appimagetool_command_spec(&tool, spec.target, &appdir, &out_path)?;
    let mut cmd = Command::new(&cmd_spec.program);
    for (k, v) in &cmd_spec.env {
        cmd.env(k, v);
    }
    cmd.args(&cmd_spec.args);

    let output = cmd.output().with_context(|| {
        format!(
            "failed to invoke appimagetool at {}",
            cmd_spec.program.display()
        )
    })?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "appimagetool failed with {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            stdout.trim_end(),
            stderr.trim_end()
        );
    }
    if !out_path.is_file() {
        bail!(
            "appimagetool exited 0 but did not produce {}",
            out_path.display()
        );
    }
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_appimage_arch_and_builds_command_spec() {
        assert_eq!(appimage_arch("x86_64-unknown-linux-gnu").unwrap(), "x86_64");
        assert_eq!(
            appimage_arch("x86_64-unknown-linux-musl").unwrap(),
            "x86_64"
        );
        assert_eq!(
            appimage_arch("aarch64-unknown-linux-gnu").unwrap(),
            "aarch64"
        );
        assert_eq!(
            appimage_arch("aarch64-unknown-linux-musl").unwrap(),
            "aarch64"
        );
        assert!(appimage_arch("x86_64-pc-windows-msvc").is_err());
        assert!(appimage_arch("aarch64-apple-darwin").is_err());

        assert_eq!(
            appimage_output_filename("my-app", "1.2.3", "x86_64"),
            "my-app-1.2.3-x86_64.AppImage"
        );

        let tool = Path::new("/usr/bin/appimagetool");
        let appdir = Path::new("/tmp/my-app.AppDir");
        let out = Path::new("/tmp/out/my-app-1.2.3-aarch64.AppImage");
        let spec = build_appimagetool_command_spec(tool, "aarch64-unknown-linux-musl", appdir, out)
            .unwrap();
        assert_eq!(spec.program, tool);
        assert_eq!(spec.env, vec![("ARCH".to_string(), "aarch64".to_string())]);
        assert_eq!(
            spec.args,
            vec![
                OsString::from("--no-appstream"),
                appdir.as_os_str().to_os_string(),
                out.as_os_str().to_os_string(),
            ]
        );
    }

    #[test]
    fn stages_onefile_appdir_with_fallback_png_and_exec_name() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-appdir-one-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let bin = tmp.join("my-app");
        fs::write(&bin, b"elf-payload").unwrap();
        let helper = tmp.join("helper");
        fs::write(&helper, b"helper-bin").unwrap();

        let appdir = tmp.join("my-app.AppDir");
        let layout = stage_appdir_into(
            &appdir,
            &AppImageSpec {
                app_name: "My App",
                exe_name: "My App",
                mode: PackMode::Onefile,
                target: "x86_64-unknown-linux-gnu",
                version: Some("1.2.3"),
                windowed: true,
                desktop_categories: Some("Network"),
                desktop_comment: Some("Demo App"),
                icon_path: None,
                source_path: &bin,
                extra_onefile_bins: &[("helper".to_string(), helper)],
                exec_paths: &BTreeSet::new(),
                symlinks: &BTreeMap::new(),
                appimagetool: None,
            },
        )
        .unwrap();

        assert_eq!(layout.pkg_name, "my-app");
        assert_eq!(layout.version, "1.2.3");
        assert_eq!(layout.arch, "x86_64");
        assert!(layout.used_fallback_icon);
        assert_eq!(layout.modes.get("usr/bin/my-app"), Some(&0o755));
        assert_eq!(layout.modes.get("usr/bin/helper"), Some(&0o755));
        assert_eq!(layout.modes.get("AppRun"), Some(&0o755));
        assert_eq!(
            layout.symlinks.get(".DirIcon").map(String::as_str),
            Some("my-app.png")
        );

        assert_eq!(
            fs::read(appdir.join("usr/bin/my-app")).unwrap(),
            b"elf-payload"
        );
        assert_eq!(
            fs::read(appdir.join("usr/bin/helper")).unwrap(),
            b"helper-bin"
        );

        let apprun = fs::read_to_string(appdir.join("AppRun")).unwrap();
        assert_eq!(
            apprun,
            "#!/bin/sh\nexec \"$(dirname \"$0\")/usr/bin/my-app\" \"$@\"\n"
        );

        let desktop_root = fs::read_to_string(appdir.join("my-app.desktop")).unwrap();
        let desktop_share =
            fs::read_to_string(appdir.join("usr/share/applications/my-app.desktop")).unwrap();
        assert_eq!(desktop_root, desktop_share);
        assert!(desktop_root.contains("Exec=my-app\n"), "{desktop_root}");
        assert!(!desktop_root.contains("Exec=/usr/bin/"), "{desktop_root}");
        assert!(desktop_root.contains("Icon=my-app\n"));
        assert!(desktop_root.contains("Terminal=false\n"));
        assert!(desktop_root.contains("Categories=Network;\n"));
        assert!(desktop_root.contains("Comment=Demo App\n"));

        let icon_root = fs::read(appdir.join("my-app.png")).unwrap();
        let icon_hicolor =
            fs::read(appdir.join("usr/share/icons/hicolor/256x256/apps/my-app.png")).unwrap();
        assert_eq!(icon_root, icon_hicolor);
        assert!(icon_root.starts_with(b"\x89PNG\r\n\x1a\n"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::read_link(appdir.join(".DirIcon")).unwrap(),
                PathBuf::from("my-app.png")
            );
            assert_eq!(
                fs::metadata(appdir.join("AppRun"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
            assert_eq!(
                fs::metadata(appdir.join("usr/bin/my-app"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stages_onedir_appdir_with_opt_layout_modes_symlinks_and_custom_icon() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-appdir-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let src_dir = tmp.join("DemoApp");
        fs::create_dir_all(src_dir.join("_internal/runtime/lib")).unwrap();
        fs::write(src_dir.join("DemoApp"), b"elf-stub").unwrap();
        fs::write(src_dir.join("_internal/runtime/lib/libpy.so.1.0"), b"so").unwrap();
        fs::write(src_dir.join("_internal/app.fopk"), b"fopk").unwrap();
        let custom_png = tmp.join("custom.png");
        fs::write(&custom_png, b"\x89PNG\r\n\x1a\ncustom").unwrap();

        let exec_paths = BTreeSet::from(["_internal/runtime/lib/libpy.so.1.0".to_string()]);
        let symlinks = BTreeMap::from([(
            "_internal/runtime/lib/libpy.so".to_string(),
            "libpy.so.1.0".to_string(),
        )]);

        let appdir = tmp.join("demoapp.AppDir");
        let layout = stage_appdir_into(
            &appdir,
            &AppImageSpec {
                app_name: "DemoApp",
                exe_name: "DemoApp",
                mode: PackMode::Onedir,
                target: "aarch64-unknown-linux-musl",
                version: None,
                windowed: false,
                desktop_categories: None,
                desktop_comment: None,
                icon_path: Some(&custom_png),
                source_path: &src_dir,
                extra_onefile_bins: &[],
                exec_paths: &exec_paths,
                symlinks: &symlinks,
                appimagetool: None,
            },
        )
        .unwrap();

        assert_eq!(layout.pkg_name, "demoapp");
        assert_eq!(layout.version, "0.1.0");
        assert_eq!(layout.arch, "aarch64");
        assert!(!layout.used_fallback_icon);
        assert_eq!(layout.modes.get("opt/demoapp/DemoApp"), Some(&0o755));
        assert_eq!(
            layout
                .modes
                .get("opt/demoapp/_internal/runtime/lib/libpy.so.1.0"),
            Some(&0o755)
        );
        assert_eq!(
            layout.modes.get("opt/demoapp/_internal/app.fopk"),
            Some(&0o644)
        );
        assert_eq!(
            layout
                .symlinks
                .get("opt/demoapp/_internal/runtime/lib/libpy.so")
                .map(String::as_str),
            Some("libpy.so.1.0")
        );
        assert_eq!(
            layout.symlinks.get("usr/bin/demoapp").map(String::as_str),
            Some("../../opt/demoapp/DemoApp")
        );
        assert_eq!(
            fs::read(appdir.join("demoapp.png")).unwrap(),
            b"\x89PNG\r\n\x1a\ncustom"
        );
        assert!(
            fs::read_to_string(appdir.join("demoapp.desktop"))
                .unwrap()
                .contains("Exec=demoapp\n")
        );

        #[cfg(unix)]
        {
            assert_eq!(
                fs::read_link(appdir.join("usr/bin/demoapp")).unwrap(),
                PathBuf::from("../../opt/demoapp/DemoApp")
            );
            assert_eq!(
                fs::read_link(appdir.join("opt/demoapp/_internal/runtime/lib/libpy.so")).unwrap(),
                PathBuf::from("libpy.so.1.0")
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
