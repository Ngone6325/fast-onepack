//! Pure-Rust Debian `.deb` (`ar` + `control.tar.gz` + `data.tar.gz`) and `.desktop` generator.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use fast_onepack_archive::PackMode;
use flate2::{Compression, write::GzEncoder};

/// Metadata used to build a Debian `.deb` archive and optional `.desktop` entry.
pub struct DebSpec<'a> {
    pub app_name: &'a str,
    pub exe_name: &'a str,
    pub mode: PackMode,
    pub target: &'a str,
    pub version: Option<&'a str>,
    pub description: Option<&'a str>,
    pub maintainer: Option<&'a str>,
    pub depends: Option<&'a str>,
    pub windowed: bool,
    pub desktop_categories: Option<&'a str>,
    pub desktop_comment: Option<&'a str>,
    pub icon_path: Option<&'a Path>,
    pub source_path: &'a Path,
    pub extra_onefile_bins: &'a [(String, PathBuf)],
    pub exec_paths: &'a BTreeSet<String>,
    pub symlinks: &'a BTreeMap<String, String>,
}

/// Map a Linux target triple to a Debian architecture string.
pub fn deb_architecture(target: &str) -> Result<&'static str> {
    if !target.contains("linux") {
        bail!("--deb requires a Linux target (got '{target}')");
    }
    if target.starts_with("x86_64") {
        Ok("amd64")
    } else if target.starts_with("aarch64") {
        Ok("arm64")
    } else {
        bail!("unsupported Linux architecture for --deb: '{target}'")
    }
}

/// Sanitize an application name into a valid Debian `Package` name.
pub fn sanitize_deb_package_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '+' || lower == '.' {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if trimmed.is_empty() {
        return "app".to_string();
    }
    let mut name = if trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        trimmed.to_string()
    } else {
        format!("app-{trimmed}")
    };
    if name.len() < 2 {
        name.push('0');
    }
    name
}

/// Sanitize a version string into a valid Debian `Version` field starting with an ASCII digit.
pub fn sanitize_deb_version(raw: Option<&str>) -> String {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "0.1.0".to_string();
    };
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '+' | '-' | '~' | ':') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-');
    if trimmed.is_empty() {
        return "0.1.0".to_string();
    }
    if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        trimmed.to_string()
    } else {
        format!("0.{trimmed}")
    }
}

pub(crate) fn single_line(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").trim().to_string()
}

fn infer_deb_section(categories: Option<&str>) -> &'static str {
    let Some(cats) = categories else {
        return "utils";
    };
    let lower = cats.to_ascii_lowercase();
    if lower.contains("graphics") {
        "graphics"
    } else if lower.contains("network") {
        "net"
    } else {
        "utils"
    }
}

pub(crate) fn normalize_desktop_categories(raw: Option<&str>) -> String {
    let s = raw
        .map(single_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Utility;".to_string());
    if s.ends_with(';') { s } else { format!("{s};") }
}

/// Render a FreeDesktop `.desktop` entry file with an explicit `Exec=` command.
pub(crate) fn render_desktop_entry_with_exec(
    display_name: &str,
    pkg_name: &str,
    exec_cmd: &str,
    windowed: bool,
    categories: Option<&str>,
    comment: Option<&str>,
    has_icon: bool,
) -> String {
    let mut lines = vec![
        "[Desktop Entry]".to_string(),
        "Type=Application".to_string(),
        format!("Name={}", single_line(display_name)),
    ];
    if let Some(c) = comment.map(single_line).filter(|s| !s.is_empty()) {
        lines.push(format!("Comment={c}"));
    }
    lines.push(format!("Exec={}", single_line(exec_cmd)));
    if has_icon {
        lines.push(format!("Icon={pkg_name}"));
    }
    lines.push(format!(
        "Terminal={}",
        if windowed { "false" } else { "true" }
    ));
    lines.push(format!(
        "Categories={}",
        normalize_desktop_categories(categories)
    ));
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Render a FreeDesktop `.desktop` entry file.
pub fn render_desktop_entry(
    display_name: &str,
    pkg_name: &str,
    windowed: bool,
    categories: Option<&str>,
    comment: Option<&str>,
    has_icon: bool,
) -> String {
    render_desktop_entry_with_exec(
        display_name,
        pkg_name,
        &format!("/usr/bin/{pkg_name}"),
        windowed,
        categories,
        comment,
        has_icon,
    )
}

/// Read a `.png` icon file for Linux packaging, warning and skipping non-PNG paths.
pub(crate) fn read_png_icon(
    icon_path: Option<&Path>,
    context_label: &str,
) -> Result<Option<Vec<u8>>> {
    let Some(icon_src) = icon_path else {
        return Ok(None);
    };
    let is_png = icon_src
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if is_png && icon_src.is_file() {
        let bytes = fs::read(icon_src)
            .with_context(|| format!("failed to read PNG icon {}", icon_src.display()))?;
        return Ok(Some(bytes));
    }
    if !is_png {
        eprintln!(
            "[fast-onepack] note: Linux {context_label} icon expects a .png file; skipping {}",
            icon_src.display()
        );
    }
    Ok(None)
}

/// Render a Debian `control` metadata file.
#[allow(clippy::too_many_arguments)]
pub fn render_control_file(
    pkg_name: &str,
    version: &str,
    section: &str,
    arch: &str,
    maintainer: &str,
    installed_size_kib: u64,
    depends: Option<&str>,
    description: &str,
) -> String {
    let mut out = format!(
        "Package: {pkg_name}\n\
         Version: {version}\n\
         Section: {section}\n\
         Priority: optional\n\
         Architecture: {arch}\n\
         Maintainer: {}\n\
         Installed-Size: {installed_size_kib}\n",
        single_line(maintainer)
    );
    if let Some(deps) = depends.map(single_line).filter(|s| !s.is_empty()) {
        out.push_str(&format!("Depends: {deps}\n"));
    }
    out.push_str(&format!("Description: {}\n", single_line(description)));
    out
}

/// Write a GNU `ar` archive with 60-byte ASCII headers and even-byte `\n` padding.
pub fn write_gnu_ar<W: Write>(mut writer: W, members: &[(&str, &[u8])]) -> Result<()> {
    writer.write_all(b"!<arch>\n")?;
    for (name, data) in members {
        if name.len() > 16 || !name.is_ascii() {
            bail!("invalid GNU ar member name '{name}' (must be <= 16 ASCII bytes)");
        }
        let header = format!(
            "{name:<16}{mtime:<12}{uid:<6}{gid:<6}{mode:<8}{size:<10}`\n",
            mtime = 0,
            uid = 0,
            gid = 0,
            mode = "100644",
            size = data.len(),
        );
        debug_assert_eq!(header.len(), 60);
        writer.write_all(header.as_bytes())?;
        writer.write_all(data)?;
        if !data.len().is_multiple_of(2) {
            writer.write_all(b"\n")?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn new_root_header(entry_type: tar::EntryType, size: u64, mode: u32) -> tar::Header {
    let mut hdr = tar::Header::new_gnu();
    hdr.set_entry_type(entry_type);
    hdr.set_size(size);
    hdr.set_mode(mode);
    hdr.set_uid(0);
    hdr.set_gid(0);
    let _ = hdr.set_username("root");
    let _ = hdr.set_groupname("root");
    hdr.set_mtime(0);
    hdr.set_cksum();
    hdr
}

fn append_dir<W: Write>(builder: &mut tar::Builder<W>, path: &str) -> Result<()> {
    let mut hdr = new_root_header(tar::EntryType::Directory, 0, 0o755);
    builder.append_data(&mut hdr, path, std::io::empty())?;
    Ok(())
}

fn append_bytes<W: Write>(
    builder: &mut tar::Builder<W>,
    path: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<()> {
    let mut hdr = new_root_header(tar::EntryType::Regular, bytes.len() as u64, mode);
    builder.append_data(&mut hdr, path, bytes)?;
    Ok(())
}

fn append_file<W: Write>(
    builder: &mut tar::Builder<W>,
    path: &str,
    src: &Path,
    mode: u32,
) -> Result<u64> {
    let mut f = fs::File::open(src)
        .with_context(|| format!("failed to open {} for .deb packaging", src.display()))?;
    let len = f.metadata()?.len();
    let mut hdr = new_root_header(tar::EntryType::Regular, len, mode);
    builder.append_data(&mut hdr, path, &mut f)?;
    Ok(len)
}

fn append_symlink<W: Write>(builder: &mut tar::Builder<W>, path: &str, target: &str) -> Result<()> {
    let mut hdr = new_root_header(tar::EntryType::Symlink, 0, 0o777);
    builder.append_link(&mut hdr, path, target)?;
    Ok(())
}

pub(crate) fn entry_mode(
    path: &Path,
    rel: &str,
    exe_name: &str,
    exec_paths: &BTreeSet<String>,
) -> u32 {
    if rel == exe_name || exec_paths.contains(rel) {
        return 0o755;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = fs::metadata(path)
            && (m.permissions().mode() & 0o111) != 0
        {
            return 0o755;
        }
    }
    let _ = path;
    0o644
}

fn build_control_tar_gz(control_text: &str) -> Result<Vec<u8>> {
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(enc);
    append_bytes(&mut builder, "./control", control_text.as_bytes(), 0o644)?;
    let enc = builder.into_inner()?;
    Ok(enc.finish()?)
}

fn ensure_parent_dirs<W: Write>(
    builder: &mut tar::Builder<W>,
    created_dirs: &mut BTreeSet<String>,
    dir_path: &str,
) -> Result<()> {
    let trimmed = dir_path.trim_end_matches('/');
    if trimmed == "." || trimmed.is_empty() {
        return Ok(());
    }
    let mut cur = if trimmed.starts_with("./") {
        ".".to_string()
    } else {
        String::new()
    };
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(seg);
        if created_dirs.insert(cur.clone()) {
            append_dir(builder, &format!("{cur}/"))?;
        }
    }
    Ok(())
}

/// Build `<out_dir>/<pkg>_<version>_<arch>.deb` and return the written `.deb` path.
pub fn write_deb_package(out_dir: &Path, spec: &DebSpec<'_>) -> Result<PathBuf> {
    let arch = deb_architecture(spec.target)?;
    let pkg = sanitize_deb_package_name(spec.app_name);
    let version = sanitize_deb_version(spec.version);
    let emit_desktop =
        spec.windowed || spec.desktop_categories.is_some() || spec.desktop_comment.is_some();

    let icon_bytes = read_png_icon(spec.icon_path, ".deb")?;

    let mut created_dirs = BTreeSet::new();
    let mut total_bytes: u64 = 0;
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut data_builder = tar::Builder::new(enc);

    match spec.mode {
        PackMode::Onefile => {
            ensure_parent_dirs(&mut data_builder, &mut created_dirs, "./usr/bin")?;
            total_bytes += append_file(
                &mut data_builder,
                &format!("./usr/bin/{pkg}"),
                spec.source_path,
                0o755,
            )?;
            for (name, extra_path) in spec.extra_onefile_bins {
                total_bytes += append_file(
                    &mut data_builder,
                    &format!("./usr/bin/{name}"),
                    extra_path,
                    0o755,
                )?;
            }
        }
        PackMode::Onedir => {
            let opt_root = format!("./opt/{pkg}");
            ensure_parent_dirs(&mut data_builder, &mut created_dirs, &opt_root)?;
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
                let tar_path = format!("{opt_root}/{rel}");
                let ft = entry.file_type();
                if ft.is_dir() {
                    ensure_parent_dirs(&mut data_builder, &mut created_dirs, &tar_path)?;
                    continue;
                }
                if ft.is_symlink() {
                    let target = fs::read_link(path)?.to_string_lossy().replace('\\', "/");
                    append_symlink(&mut data_builder, &tar_path, &target)?;
                    emitted.insert(rel);
                    continue;
                }
                if spec.symlinks.contains_key(&rel) {
                    continue;
                }
                if let Some((parent, _)) = tar_path.rsplit_once('/') {
                    ensure_parent_dirs(&mut data_builder, &mut created_dirs, parent)?;
                }
                let mode = entry_mode(path, &rel, spec.exe_name, spec.exec_paths);
                total_bytes += append_file(&mut data_builder, &tar_path, path, mode)?;
                emitted.insert(rel);
            }
            for (rel, target) in spec.symlinks {
                if emitted.contains(rel) {
                    continue;
                }
                let tar_path = format!("{opt_root}/{rel}");
                if let Some((parent, _)) = tar_path.rsplit_once('/') {
                    ensure_parent_dirs(&mut data_builder, &mut created_dirs, parent)?;
                }
                append_symlink(&mut data_builder, &tar_path, target)?;
            }
            ensure_parent_dirs(&mut data_builder, &mut created_dirs, "./usr/bin")?;
            append_symlink(
                &mut data_builder,
                &format!("./usr/bin/{pkg}"),
                &format!("/opt/{pkg}/{}", spec.exe_name),
            )?;
        }
    }

    if emit_desktop {
        ensure_parent_dirs(
            &mut data_builder,
            &mut created_dirs,
            "./usr/share/applications",
        )?;
        let desktop = render_desktop_entry(
            spec.app_name,
            &pkg,
            spec.windowed,
            spec.desktop_categories,
            spec.desktop_comment,
            icon_bytes.is_some(),
        );
        let bytes = desktop.as_bytes();
        append_bytes(
            &mut data_builder,
            &format!("./usr/share/applications/{pkg}.desktop"),
            bytes,
            0o644,
        )?;
        total_bytes += bytes.len() as u64;
    }

    if let Some(ref png) = icon_bytes {
        ensure_parent_dirs(
            &mut data_builder,
            &mut created_dirs,
            "./usr/share/icons/hicolor/256x256/apps",
        )?;
        append_bytes(
            &mut data_builder,
            &format!("./usr/share/icons/hicolor/256x256/apps/{pkg}.png"),
            png,
            0o644,
        )?;
        total_bytes += png.len() as u64;
    }

    let data_tar_gz = data_builder.into_inner()?.finish()?;
    let installed_size_kib = total_bytes.div_ceil(1024).max(1);
    let maintainer = spec
        .maintainer
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("fast-onepack <noreply@example.com>");
    let description = spec
        .description
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(spec.app_name);
    let control = render_control_file(
        &pkg,
        &version,
        infer_deb_section(spec.desktop_categories),
        arch,
        maintainer,
        installed_size_kib,
        spec.depends,
        description,
    );
    let control_tar_gz = build_control_tar_gz(&control)?;

    fs::create_dir_all(out_dir)?;
    let deb_path = out_dir.join(format!("{pkg}_{version}_{arch}.deb"));
    let file = fs::File::create(&deb_path)
        .with_context(|| format!("failed to create {}", deb_path.display()))?;
    let writer = std::io::BufWriter::with_capacity(1 << 20, file);
    write_gnu_ar(
        writer,
        &[
            ("debian-binary", b"2.0\n"),
            ("control.tar.gz", &control_tar_gz),
            ("data.tar.gz", &data_tar_gz),
        ],
    )?;
    Ok(deb_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use std::io::Read;

    fn parse_ar_members(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        assert_eq!(&bytes[..8], b"!<arch>\n");
        let mut pos = 8usize;
        let mut members = Vec::new();
        while pos < bytes.len() {
            let hdr = &bytes[pos..pos + 60];
            assert_eq!(&hdr[58..60], b"`\n");
            let name = std::str::from_utf8(&hdr[0..16]).unwrap().trim().to_string();
            let size: usize = std::str::from_utf8(&hdr[48..58])
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            pos += 60;
            let data = bytes[pos..pos + size].to_vec();
            pos += size;
            if !size.is_multiple_of(2) {
                assert_eq!(bytes[pos], b'\n');
                pos += 1;
            }
            members.push((name, data));
        }
        members
    }

    fn read_tar_gz(bytes: &[u8]) -> BTreeMap<String, (u32, Option<String>, Vec<u8>)> {
        let gz = GzDecoder::new(bytes);
        let mut archive = tar::Archive::new(gz);
        let mut out = BTreeMap::new();
        for item in archive.entries().unwrap() {
            let mut entry = item.unwrap();
            let path = entry.path().unwrap().to_string_lossy().replace('\\', "/");
            let mode = entry.header().mode().unwrap() & 0o777;
            let link = entry
                .link_name()
                .unwrap()
                .map(|l| l.to_string_lossy().into_owned());
            let mut data = Vec::new();
            if entry.header().entry_type().is_file() {
                entry.read_to_end(&mut data).unwrap();
            }
            out.insert(path, (mode, link, data));
        }
        out
    }

    #[test]
    fn sanitizes_package_names_versions_and_arches() {
        assert_eq!(sanitize_deb_package_name("My Demo_App!"), "my-demo-app");
        assert_eq!(sanitize_deb_package_name("FastAPI+v2.0"), "fastapi+v2.0");
        assert_eq!(sanitize_deb_package_name("///"), "app");
        assert_eq!(sanitize_deb_package_name("x"), "x0");

        assert_eq!(sanitize_deb_version(None), "0.1.0");
        assert_eq!(sanitize_deb_version(Some("1.2.3")), "1.2.3");
        assert_eq!(sanitize_deb_version(Some("v1.2.3")), "0.v1.2.3");
        assert_eq!(sanitize_deb_version(Some("1.0 rc1")), "1.0-rc1");

        assert_eq!(
            deb_architecture("x86_64-unknown-linux-gnu").unwrap(),
            "amd64"
        );
        assert_eq!(
            deb_architecture("aarch64-unknown-linux-gnu").unwrap(),
            "arm64"
        );
        assert!(deb_architecture("x86_64-pc-windows-msvc").is_err());
        assert!(deb_architecture("aarch64-apple-darwin").is_err());
    }

    #[test]
    fn writes_valid_ar_even_byte_padding_and_onefile_deb() {
        let mut ar = Vec::new();
        write_gnu_ar(&mut ar, &[("odd", b"abc"), ("even", b"1234")]).unwrap();
        let raw_members = parse_ar_members(&ar);
        assert_eq!(raw_members.len(), 2);
        assert_eq!(raw_members[0].0, "odd");
        assert_eq!(raw_members[0].1, b"abc");
        assert_eq!(raw_members[1].0, "even");
        assert_eq!(raw_members[1].1, b"1234");

        let tmp = std::env::temp_dir().join(format!("fast-onepack-deb-one-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let bin = tmp.join("my-app");
        fs::write(&bin, vec![0x7fu8; 2050]).unwrap();
        let icon = tmp.join("icon.png");
        fs::write(&icon, b"\x89PNG-fake").unwrap();

        let deb = write_deb_package(
            &tmp.join("out"),
            &DebSpec {
                app_name: "My App",
                exe_name: "My App",
                mode: PackMode::Onefile,
                target: "x86_64-unknown-linux-gnu",
                version: Some("1.2.3"),
                description: Some("Demo Service\nLine2"),
                maintainer: Some("Acme <dev@acme.test>"),
                depends: Some("libstdc++6"),
                windowed: true,
                desktop_categories: Some("Network"),
                desktop_comment: Some("FastAPI Demo"),
                icon_path: Some(&icon),
                source_path: &bin,
                extra_onefile_bins: &[],
                exec_paths: &BTreeSet::new(),
                symlinks: &BTreeMap::new(),
            },
        )
        .unwrap();
        assert_eq!(
            deb.file_name().unwrap().to_str().unwrap(),
            "my-app_1.2.3_amd64.deb"
        );

        let members = parse_ar_members(&fs::read(&deb).unwrap());
        assert_eq!(members[0].0, "debian-binary");
        assert_eq!(members[0].1, b"2.0\n");
        assert_eq!(members[1].0, "control.tar.gz");
        assert_eq!(members[2].0, "data.tar.gz");

        let ctrl_tar = read_tar_gz(&members[1].1);
        let (ctrl_mode, _, ctrl_bytes) = ctrl_tar.get("control").unwrap();
        assert_eq!(*ctrl_mode, 0o644);
        let ctrl_text = std::str::from_utf8(ctrl_bytes).unwrap();
        assert!(ctrl_text.contains("Package: my-app\n"));
        assert!(ctrl_text.contains("Version: 1.2.3\n"));
        assert!(ctrl_text.contains("Section: net\n"));
        assert!(ctrl_text.contains("Architecture: amd64\n"));
        assert!(ctrl_text.contains("Maintainer: Acme <dev@acme.test>\n"));
        assert!(ctrl_text.contains("Depends: libstdc++6\n"));
        assert!(ctrl_text.contains("Description: Demo Service Line2\n"));
        // 2050 (bin) + desktop (~130) + 9 (icon) = ~2189 bytes => 3 KiB
        assert!(ctrl_text.contains("Installed-Size: 3\n"), "{ctrl_text}");

        let data_tar = read_tar_gz(&members[2].1);
        let (bin_mode, _, bin_bytes) = data_tar.get("usr/bin/my-app").unwrap();
        assert_eq!(*bin_mode, 0o755);
        assert_eq!(bin_bytes.len(), 2050);

        let (desk_mode, _, desk_bytes) = data_tar
            .get("usr/share/applications/my-app.desktop")
            .unwrap();
        assert_eq!(*desk_mode, 0o644);
        let desk = std::str::from_utf8(desk_bytes).unwrap();
        assert!(desk.contains("Exec=/usr/bin/my-app\n"));
        assert!(desk.contains("Icon=my-app\n"));
        assert!(desk.contains("Terminal=false\n"));
        assert!(desk.contains("Categories=Network;\n"));
        assert!(desk.contains("Comment=FastAPI Demo\n"));

        let (icon_mode, _, icon_data) = data_tar
            .get("usr/share/icons/hicolor/256x256/apps/my-app.png")
            .unwrap();
        assert_eq!(*icon_mode, 0o644);
        assert_eq!(icon_data, b"\x89PNG-fake");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn writes_onedir_deb_with_opt_layout_modes_and_symlinks() {
        let tmp = std::env::temp_dir().join(format!("fast-onepack-deb-dir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let app_dir = tmp.join("DemoApp");
        fs::create_dir_all(app_dir.join("_internal/runtime/lib")).unwrap();
        fs::write(app_dir.join("DemoApp"), b"elf-stub").unwrap();
        fs::write(app_dir.join("_internal/runtime/lib/libpy.so.1.0"), b"so").unwrap();
        fs::write(app_dir.join("_internal/app.fopk"), b"fopk").unwrap();

        let exec_paths = BTreeSet::from(["_internal/runtime/lib/libpy.so.1.0".to_string()]);
        let symlinks = BTreeMap::from([(
            "_internal/runtime/lib/libpy.so".to_string(),
            "libpy.so.1.0".to_string(),
        )]);
        let deb = write_deb_package(
            &tmp.join("out"),
            &DebSpec {
                app_name: "DemoApp",
                exe_name: "DemoApp",
                mode: PackMode::Onedir,
                target: "aarch64-unknown-linux-gnu",
                version: None,
                description: None,
                maintainer: None,
                depends: None,
                windowed: false,
                desktop_categories: None,
                desktop_comment: None,
                icon_path: None,
                source_path: &app_dir,
                extra_onefile_bins: &[],
                exec_paths: &exec_paths,
                symlinks: &symlinks,
            },
        )
        .unwrap();
        assert_eq!(
            deb.file_name().unwrap().to_str().unwrap(),
            "demoapp_0.1.0_arm64.deb"
        );

        let members = parse_ar_members(&fs::read(&deb).unwrap());
        let data_tar = read_tar_gz(&members[2].1);
        assert_eq!(data_tar.get("opt/demoapp/DemoApp").unwrap().0, 0o755);
        assert_eq!(
            data_tar
                .get("opt/demoapp/_internal/runtime/lib/libpy.so.1.0")
                .unwrap()
                .0,
            0o755
        );
        assert_eq!(
            data_tar.get("opt/demoapp/_internal/app.fopk").unwrap().0,
            0o644
        );
        assert_eq!(
            data_tar
                .get("opt/demoapp/_internal/runtime/lib/libpy.so")
                .unwrap()
                .1
                .as_deref(),
            Some("libpy.so.1.0")
        );
        assert_eq!(
            data_tar.get("usr/bin/demoapp").unwrap().1.as_deref(),
            Some("/opt/demoapp/DemoApp")
        );
        assert!(!data_tar.contains_key("usr/share/applications/demoapp.desktop"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
