//! Pure data model, CLI/TOML serialization, presets, and JSON report types.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub const DEFAULT_OUT_DIR: &str = "dist";
pub const DEFAULT_MANYLINUX: &str = "2_28";
pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: &str = "8000";
pub const DEFAULT_WORKERS: &str = "1";
pub const DEFAULT_SIGN_PASSWORD_ENV: &str = "FAST_ONEPACK_PFX_PASSWORD";

pub const SUPPORTED_TARGETS: &[&str] = &[
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
];

pub const PYTHON_VERSIONS: &[&str] = &[
    "auto", "3.10", "3.11", "3.12", "3.13", "3.14", "3.15", "3.14t", "3.15t",
];

pub const ENTRY_KINDS: &[&str] = &["auto", "asgi", "module", "script"];
pub const DPI_AWARE_MODES: &[&str] = &["none", "per-monitor-v2", "system", "unaware"];

/// Detect the default host target triple matching `fast-onepack-runtime`.
pub fn host_target() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return "x86_64-pc-windows-msvc";
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    return "aarch64-pc-windows-msvc";
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "musl"))]
    return "x86_64-unknown-linux-musl";
    #[cfg(all(target_os = "linux", target_arch = "x86_64", not(target_env = "musl")))]
    return "x86_64-unknown-linux-gnu";
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_env = "musl"))]
    return "aarch64-unknown-linux-musl";
    #[cfg(all(target_os = "linux", target_arch = "aarch64", not(target_env = "musl")))]
    return "aarch64-unknown-linux-gnu";
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return "aarch64-apple-darwin";
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return "x86_64-apple-darwin";
    #[cfg(not(any(
        all(
            target_os = "windows",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(
            target_os = "macos",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
    )))]
    return "x86_64-unknown-linux-gnu";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EntryKind {
    #[default]
    Auto,
    Asgi,
    Module,
    Script,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EntryKind::Auto => "auto",
            EntryKind::Asgi => "asgi",
            EntryKind::Module => "module",
            EntryKind::Script => "script",
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "asgi" => EntryKind::Asgi,
            "module" => EntryKind::Module,
            "script" => EntryKind::Script,
            _ => EntryKind::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PackMode {
    #[default]
    Onefile,
    Onedir,
}

impl PackMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PackMode::Onefile => "onefile",
            PackMode::Onedir => "onedir",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepsMode {
    #[default]
    Venv,
    Uv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DpiAware {
    #[default]
    None,
    PerMonitorV2,
    System,
    Unaware,
}

impl DpiAware {
    pub fn as_str(self) -> &'static str {
        match self {
            DpiAware::None => "none",
            DpiAware::PerMonitorV2 => "per-monitor-v2",
            DpiAware::System => "system",
            DpiAware::Unaware => "unaware",
        }
    }

    pub fn from_label(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "per-monitor-v2" | "per_monitor_v2" | "permonitorv2" => DpiAware::PerMonitorV2,
            "system" => DpiAware::System,
            "unaware" => DpiAware::Unaware,
            _ => DpiAware::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    FastApi,
    GuiApp,
    CliScript,
    CrossLinux,
}

/// Complete GUI build form mirroring `crates/cli/src/config.rs::BuildConfig`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildForm {
    // Core
    pub entry_file: String,
    pub name: String,
    pub entry: String,
    pub entry_kind: EntryKind,
    pub mode: PackMode,
    pub target: String,
    pub python: String,
    pub out_dir: String,

    // Dependencies
    pub deps_mode: DepsMode,
    pub venv: String,
    pub requirements: String,
    pub dependencies: String,
    pub index_url: String,
    pub manylinux: String,

    // General options
    pub small: bool,
    pub verify: bool,
    pub windowed: bool,
    pub console: bool,
    pub virtual_data: bool,
    pub keep_all_stdlib: bool,
    pub keep_tix: bool,
    pub keep_all_qt: bool,
    pub hidden_imports: String,
    pub include_packages: String,
    pub exclude_modules: String,
    pub add_data: String,
    pub extra_bins: String,
    pub host: String,
    pub port: String,
    pub workers: String,

    // Windows options
    pub icon: String,
    pub splash: String,
    pub uac_admin: bool,
    pub dpi_aware: DpiAware,
    pub file_version: String,
    pub product_version: String,
    pub product_name: String,
    pub company_name: String,
    pub file_description: String,
    pub legal_copyright: String,
    pub sign_pfx: String,
    pub sign_thumbprint: String,
    pub sign_timestamp: String,
    pub sign_password_env: String,
    pub signtool: String,

    // Linux options
    pub tar_gz: bool,
    pub deb: bool,
    pub desktop_categories: String,
    pub desktop_comment: String,
    pub deb_maintainer: String,
    pub deb_depends: String,
    pub appimage: bool,
    pub appimagetool: String,

    // macOS options
    pub macos_bundle: bool,
    pub bundle_id: String,
    pub codesign: String,
    pub entitlements: String,
    pub notarize_profile: String,
    pub dmg: bool,
}

impl Default for BuildForm {
    fn default() -> Self {
        Self {
            entry_file: String::new(),
            name: String::new(),
            entry: String::new(),
            entry_kind: EntryKind::Auto,
            mode: PackMode::Onefile,
            target: host_target().to_string(),
            python: "auto".to_string(),
            out_dir: DEFAULT_OUT_DIR.to_string(),

            deps_mode: DepsMode::Venv,
            venv: String::new(),
            requirements: String::new(),
            dependencies: String::new(),
            index_url: String::new(),
            manylinux: DEFAULT_MANYLINUX.to_string(),

            small: false,
            verify: false,
            windowed: false,
            console: false,
            virtual_data: true,
            keep_all_stdlib: false,
            keep_tix: false,
            keep_all_qt: false,
            hidden_imports: String::new(),
            include_packages: String::new(),
            exclude_modules: String::new(),
            add_data: String::new(),
            extra_bins: String::new(),
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT.to_string(),
            workers: DEFAULT_WORKERS.to_string(),

            icon: String::new(),
            splash: String::new(),
            uac_admin: false,
            dpi_aware: DpiAware::None,
            file_version: String::new(),
            product_version: String::new(),
            product_name: String::new(),
            company_name: String::new(),
            file_description: String::new(),
            legal_copyright: String::new(),
            sign_pfx: String::new(),
            sign_thumbprint: String::new(),
            sign_timestamp: String::new(),
            sign_password_env: DEFAULT_SIGN_PASSWORD_ENV.to_string(),
            signtool: String::new(),

            tar_gz: false,
            deb: false,
            desktop_categories: String::new(),
            desktop_comment: String::new(),
            deb_maintainer: String::new(),
            deb_depends: String::new(),
            appimage: false,
            appimagetool: String::new(),

            macos_bundle: false,
            bundle_id: String::new(),
            codesign: String::new(),
            entitlements: String::new(),
            notarize_profile: String::new(),
            dmg: false,
        }
    }
}

impl BuildForm {
    /// Apply a one-click preset while preserving the user's entry file if already set.
    pub fn apply_preset(&mut self, preset: Preset) {
        match preset {
            Preset::FastApi => {
                self.entry_kind = EntryKind::Asgi;
                if self.entry.trim().is_empty() {
                    self.entry = "app:app".to_string();
                }
                self.mode = PackMode::Onefile;
                self.target = host_target().to_string();
                self.windowed = false;
                self.console = false;
                self.small = false;
                self.verify = true;
                self.tar_gz = false;
                self.macos_bundle = false;
                if self.host.trim().is_empty() {
                    self.host = DEFAULT_HOST.to_string();
                }
                if self.port.trim().is_empty() {
                    self.port = DEFAULT_PORT.to_string();
                }
                if self.workers.trim().is_empty() {
                    self.workers = DEFAULT_WORKERS.to_string();
                }
            }
            Preset::GuiApp => {
                self.entry_kind = EntryKind::Script;
                self.entry.clear();
                self.mode = if host_target().contains("apple-darwin") {
                    PackMode::Onedir
                } else {
                    PackMode::Onefile
                };
                self.target = host_target().to_string();
                self.windowed = true;
                self.console = false;
                self.small = false;
                self.verify = false;
                self.dpi_aware = DpiAware::PerMonitorV2;
                self.macos_bundle = host_target().contains("apple-darwin");
            }
            Preset::CliScript => {
                self.entry_kind = EntryKind::Script;
                self.entry.clear();
                self.mode = PackMode::Onefile;
                self.target = host_target().to_string();
                self.windowed = false;
                self.console = true;
                self.small = true;
                self.verify = true;
                self.tar_gz = false;
                self.macos_bundle = false;
            }
            Preset::CrossLinux => {
                self.entry_kind = EntryKind::Asgi;
                if self.entry.trim().is_empty() {
                    self.entry = "app:app".to_string();
                }
                self.mode = PackMode::Onefile;
                self.target = "x86_64-unknown-linux-gnu".to_string();
                if self.python == "auto" {
                    self.python = "3.12".to_string();
                }
                self.deps_mode = DepsMode::Uv;
                self.manylinux = DEFAULT_MANYLINUX.to_string();
                self.windowed = false;
                self.console = false;
                self.tar_gz = true;
                self.macos_bundle = false;
            }
        }
    }

    pub fn effective_app_name(&self) -> String {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        let entry = self.entry_file.trim();
        if !entry.is_empty()
            && let Some(stem) = Path::new(entry).file_stem().and_then(|s| s.to_str())
            && !stem.is_empty()
        {
            return stem.to_string();
        }
        "app".to_string()
    }
}

/// Return a concise framework/kind label for the entry-file badge.
pub fn detect_entry_tag(form: &BuildForm, file_hint: Option<&'static str>) -> &'static str {
    if let Some(tag) = file_hint {
        return tag;
    }
    if form.entry_kind == EntryKind::Asgi {
        return "ASGI";
    }
    if form.windowed {
        return "GUI";
    }
    if form.console {
        return "CLI";
    }
    if form.entry_kind == EntryKind::Module {
        return "Module";
    }
    if !form.entry_file.trim().is_empty() {
        return "Script";
    }
    "Auto"
}

/// Inspect up to the first 8 KiB of an entry Python file to infer a framework badge.
pub fn sniff_entry_framework(entry_file: &str) -> Option<&'static str> {
    let trimmed = entry_file.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if !path.is_file() {
        return None;
    }
    use std::io::Read as _;
    let mut buf = [0u8; 8192];
    let mut file = std::fs::File::open(path).ok()?;
    let n = file.read(&mut buf).ok()?;
    let text = std::str::from_utf8(&buf[..n]).ok()?;
    if text.contains("FastAPI") || text.contains("fastapi") {
        Some("FastAPI")
    } else if text.contains("PySide6") || text.contains("PyQt6") || text.contains("PyQt5") {
        Some("Qt GUI")
    } else if text.contains("tkinter") || text.contains("customtkinter") {
        Some("GUI")
    } else if text.contains("Flask") || text.contains("flask") {
        Some("Flask")
    } else if text.contains("argparse") || text.contains("typer") || text.contains("click") {
        Some("CLI")
    } else {
        None
    }
}

/// Split module-name lists on commas or newlines.
pub fn split_list_commas_or_lines(raw: &str) -> Vec<String> {
    raw.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Split line-oriented lists (paths, `SRC=DEST`, specs that may contain commas).
pub fn split_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Split inline Python dependencies on whitespace or newlines while preserving commas in version pins.
pub fn split_deps(raw: &str) -> Vec<String> {
    raw.lines()
        .flat_map(str::split_whitespace)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn push_opt(args: &mut Vec<String>, flag: &str, value: &str) {
    let trimmed = value.trim();
    if !trimmed.is_empty() {
        args.push(flag.to_string());
        args.push(trimmed.to_string());
    }
}

/// Build the argument vector passed to `fast-onepack` (starting with `"build"`).
/// Never includes any signing certificate password.
pub fn build_cli_args(form: &BuildForm) -> Vec<String> {
    let mut args = vec!["build".to_string()];

    let entry_file = form.entry_file.trim();
    if !entry_file.is_empty() {
        args.push(entry_file.to_string());
    }

    push_opt(&mut args, "--name", &form.name);
    push_opt(&mut args, "--entry", &form.entry);
    if form.entry_kind != EntryKind::Auto {
        args.push("--entry-kind".to_string());
        args.push(form.entry_kind.as_str().to_string());
    }

    if form.mode == PackMode::Onedir {
        args.push("--mode".to_string());
        args.push("onedir".to_string());
    }

    let target = form.target.trim();
    if !target.is_empty() && target != host_target() {
        args.push("--target".to_string());
        args.push(target.to_string());
    }

    let python = form.python.trim();
    if !python.is_empty() && python != "auto" {
        args.push("--python".to_string());
        args.push(python.to_string());
    }

    let out_dir = form.out_dir.trim();
    if !out_dir.is_empty() && out_dir != DEFAULT_OUT_DIR {
        args.push("--out-dir".to_string());
        args.push(out_dir.to_string());
    }

    match form.deps_mode {
        DepsMode::Venv => {
            push_opt(&mut args, "--venv", &form.venv);
        }
        DepsMode::Uv => {
            for req in split_lines(&form.requirements) {
                args.push("-r".to_string());
                args.push(req);
            }
            for dep in split_deps(&form.dependencies) {
                args.push("--dep".to_string());
                args.push(dep);
            }
            push_opt(&mut args, "--index-url", &form.index_url);
            let ml = form.manylinux.trim();
            if !ml.is_empty() && ml != DEFAULT_MANYLINUX {
                args.push("--manylinux".to_string());
                args.push(ml.to_string());
            }
        }
    }

    if form.small {
        args.push("--small".to_string());
    }
    if form.verify {
        args.push("--verify".to_string());
    }
    if form.windowed {
        args.push("--windowed".to_string());
    } else if form.console {
        args.push("--console".to_string());
    }
    if !form.virtual_data {
        args.push("--no-virtual-data".to_string());
    }
    if form.keep_all_stdlib {
        args.push("--keep-all-stdlib".to_string());
    }
    if form.keep_tix {
        args.push("--keep-tix".to_string());
    }
    if form.keep_all_qt {
        args.push("--keep-all-qt".to_string());
    }

    for item in split_list_commas_or_lines(&form.hidden_imports) {
        args.push("--hidden-import".to_string());
        args.push(item);
    }
    for item in split_list_commas_or_lines(&form.include_packages) {
        args.push("--include-package".to_string());
        args.push(item);
    }
    for item in split_list_commas_or_lines(&form.exclude_modules) {
        args.push("--exclude".to_string());
        args.push(item);
    }
    for item in split_lines(&form.add_data) {
        args.push("--add-data".to_string());
        args.push(item);
    }
    for item in split_lines(&form.extra_bins) {
        args.push("--extra-bin".to_string());
        args.push(item);
    }

    let host = form.host.trim();
    if !host.is_empty() && host != DEFAULT_HOST {
        args.push("--host".to_string());
        args.push(host.to_string());
    }
    let port = form.port.trim();
    if !port.is_empty() && port != DEFAULT_PORT {
        args.push("--port".to_string());
        args.push(port.to_string());
    }
    let workers = form.workers.trim();
    if !workers.is_empty() && workers != DEFAULT_WORKERS {
        args.push("--workers".to_string());
        args.push(workers.to_string());
    }

    // Windows options
    push_opt(&mut args, "--icon", &form.icon);
    push_opt(&mut args, "--splash", &form.splash);
    if form.uac_admin {
        args.push("--uac-admin".to_string());
    }
    if form.dpi_aware != DpiAware::None {
        args.push("--dpi-aware".to_string());
        args.push(form.dpi_aware.as_str().to_string());
    }
    push_opt(&mut args, "--file-version", &form.file_version);
    push_opt(&mut args, "--product-version", &form.product_version);
    push_opt(&mut args, "--product-name", &form.product_name);
    push_opt(&mut args, "--company-name", &form.company_name);
    push_opt(&mut args, "--file-description", &form.file_description);
    push_opt(&mut args, "--copyright", &form.legal_copyright);
    push_opt(&mut args, "--sign-pfx", &form.sign_pfx);
    push_opt(&mut args, "--sign-thumbprint", &form.sign_thumbprint);
    push_opt(&mut args, "--sign-timestamp", &form.sign_timestamp);
    let pwd_env = form.sign_password_env.trim();
    if (!form.sign_pfx.trim().is_empty() || !pwd_env.is_empty())
        && !pwd_env.is_empty()
        && pwd_env != DEFAULT_SIGN_PASSWORD_ENV
    {
        args.push("--sign-password-env".to_string());
        args.push(pwd_env.to_string());
    }
    push_opt(&mut args, "--signtool", &form.signtool);

    // Linux options
    if form.tar_gz {
        args.push("--tar-gz".to_string());
    }
    if form.deb {
        args.push("--deb".to_string());
    }
    push_opt(&mut args, "--desktop-categories", &form.desktop_categories);
    push_opt(&mut args, "--desktop-comment", &form.desktop_comment);
    push_opt(&mut args, "--deb-maintainer", &form.deb_maintainer);
    push_opt(&mut args, "--deb-depends", &form.deb_depends);
    if form.appimage {
        args.push("--appimage".to_string());
    }
    push_opt(&mut args, "--appimagetool", &form.appimagetool);

    // macOS options
    if form.macos_bundle {
        args.push("--macos-bundle".to_string());
    }
    push_opt(&mut args, "--bundle-id", &form.bundle_id);
    push_opt(&mut args, "--codesign", &form.codesign);
    push_opt(&mut args, "--entitlements", &form.entitlements);
    push_opt(&mut args, "--notarize-profile", &form.notarize_profile);
    if form.dmg {
        args.push("--dmg".to_string());
    }

    args
}

fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if arg.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// Format the full human-readable CLI command string (never contains secrets).
pub fn format_cli_command(form: &BuildForm) -> String {
    let mut parts = Vec::new();
    parts.push("fast-onepack".to_string());
    for arg in build_cli_args(form) {
        parts.push(quote_arg(&arg));
    }
    parts.join(" ")
}

fn toml_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn write_toml_str(out: &mut String, key: &str, value: &str) {
    let trimmed = value.trim();
    if !trimmed.is_empty() {
        let _ = writeln!(out, "{key} = \"{}\"", toml_escape(trimmed));
    }
}

fn write_toml_array(out: &mut String, key: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    let quoted: Vec<String> = items
        .iter()
        .map(|s| format!("\"{}\"", toml_escape(s)))
        .collect();
    let _ = writeln!(out, "{key} = [{}]", quoted.join(", "));
}

fn write_toml_bool_if_true(out: &mut String, key: &str, val: bool) {
    if val {
        let _ = writeln!(out, "{key} = true");
    }
}

/// Render a clean, commented `fast-onepack.toml` strictly matching `crates/cli/src/config.rs`.
pub fn to_toml_string(form: &BuildForm) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# fast-onepack project configuration");
    let _ = writeln!(out, "# Generated by fast-onepack-gui");
    let _ = writeln!(out);

    write_toml_str(&mut out, "entry_file", &form.entry_file);
    write_toml_str(&mut out, "name", &form.name);
    write_toml_str(&mut out, "entry", &form.entry);
    if form.entry_kind != EntryKind::Auto {
        let _ = writeln!(out, "entry_kind = \"{}\"", form.entry_kind.as_str());
    }
    let _ = writeln!(out, "mode = \"{}\"", form.mode.as_str());
    let out_dir = form.out_dir.trim();
    if !out_dir.is_empty() {
        write_toml_str(&mut out, "out_dir", out_dir);
    }
    let target = form.target.trim();
    if !target.is_empty() && target != host_target() {
        write_toml_str(&mut out, "target", target);
    }
    let python = form.python.trim();
    if !python.is_empty() && python != "auto" {
        write_toml_str(&mut out, "python", python);
    }

    // Dependencies
    let mut deps_buf = String::new();
    match form.deps_mode {
        DepsMode::Venv => {
            write_toml_str(&mut deps_buf, "venv", &form.venv);
        }
        DepsMode::Uv => {
            write_toml_array(
                &mut deps_buf,
                "requirements",
                &split_lines(&form.requirements),
            );
            write_toml_array(
                &mut deps_buf,
                "dependencies",
                &split_deps(&form.dependencies),
            );
            write_toml_str(&mut deps_buf, "index_url", &form.index_url);
            let ml = form.manylinux.trim();
            if !ml.is_empty() && ml != DEFAULT_MANYLINUX {
                write_toml_str(&mut deps_buf, "manylinux", ml);
            }
        }
    }
    if !deps_buf.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "# Dependencies");
        out.push_str(&deps_buf);
    }

    // General options
    let mut gen_buf = String::new();
    write_toml_bool_if_true(&mut gen_buf, "small", form.small);
    write_toml_bool_if_true(&mut gen_buf, "verify", form.verify);
    write_toml_bool_if_true(&mut gen_buf, "windowed", form.windowed);
    if !form.windowed {
        write_toml_bool_if_true(&mut gen_buf, "console", form.console);
    }
    if !form.virtual_data {
        let _ = writeln!(gen_buf, "virtual_data = false");
    }
    write_toml_bool_if_true(&mut gen_buf, "keep_all_stdlib", form.keep_all_stdlib);
    write_toml_bool_if_true(&mut gen_buf, "keep_tix", form.keep_tix);
    write_toml_bool_if_true(&mut gen_buf, "keep_all_qt", form.keep_all_qt);
    write_toml_array(
        &mut gen_buf,
        "hidden_imports",
        &split_list_commas_or_lines(&form.hidden_imports),
    );
    write_toml_array(
        &mut gen_buf,
        "include_packages",
        &split_list_commas_or_lines(&form.include_packages),
    );
    write_toml_array(
        &mut gen_buf,
        "exclude_modules",
        &split_list_commas_or_lines(&form.exclude_modules),
    );
    write_toml_array(&mut gen_buf, "add_data", &split_lines(&form.add_data));
    write_toml_array(&mut gen_buf, "extra_bins", &split_lines(&form.extra_bins));
    let host = form.host.trim();
    if !host.is_empty() && host != DEFAULT_HOST {
        write_toml_str(&mut gen_buf, "host", host);
    }
    if let Ok(port) = form.port.trim().parse::<u16>()
        && port != 8000
    {
        let _ = writeln!(gen_buf, "port = {port}");
    }
    if let Ok(workers) = form.workers.trim().parse::<u16>()
        && workers != 1
    {
        let _ = writeln!(gen_buf, "workers = {workers}");
    }
    if !gen_buf.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "# General options");
        out.push_str(&gen_buf);
    }

    // Windows options
    let mut win_buf = String::new();
    write_toml_str(&mut win_buf, "icon", &form.icon);
    write_toml_str(&mut win_buf, "splash", &form.splash);
    write_toml_bool_if_true(&mut win_buf, "uac_admin", form.uac_admin);
    if form.dpi_aware != DpiAware::None {
        let _ = writeln!(win_buf, "dpi_aware = \"{}\"", form.dpi_aware.as_str());
    }
    write_toml_str(&mut win_buf, "file_version", &form.file_version);
    write_toml_str(&mut win_buf, "product_version", &form.product_version);
    write_toml_str(&mut win_buf, "product_name", &form.product_name);
    write_toml_str(&mut win_buf, "company_name", &form.company_name);
    write_toml_str(&mut win_buf, "file_description", &form.file_description);
    write_toml_str(&mut win_buf, "legal_copyright", &form.legal_copyright);
    write_toml_str(&mut win_buf, "sign_pfx", &form.sign_pfx);
    write_toml_str(&mut win_buf, "sign_thumbprint", &form.sign_thumbprint);
    write_toml_str(&mut win_buf, "sign_timestamp", &form.sign_timestamp);
    let pwd_env = form.sign_password_env.trim();
    if !pwd_env.is_empty() && pwd_env != DEFAULT_SIGN_PASSWORD_ENV {
        write_toml_str(&mut win_buf, "sign_password_env", pwd_env);
    }
    write_toml_str(&mut win_buf, "signtool", &form.signtool);
    if !win_buf.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "# Windows options");
        out.push_str(&win_buf);
    }

    // Linux options
    let mut lin_buf = String::new();
    write_toml_bool_if_true(&mut lin_buf, "tar_gz", form.tar_gz);
    write_toml_bool_if_true(&mut lin_buf, "deb", form.deb);
    write_toml_str(&mut lin_buf, "desktop_categories", &form.desktop_categories);
    write_toml_str(&mut lin_buf, "desktop_comment", &form.desktop_comment);
    write_toml_str(&mut lin_buf, "deb_maintainer", &form.deb_maintainer);
    write_toml_str(&mut lin_buf, "deb_depends", &form.deb_depends);
    write_toml_bool_if_true(&mut lin_buf, "appimage", form.appimage);
    write_toml_str(&mut lin_buf, "appimagetool", &form.appimagetool);
    if !lin_buf.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "# Linux options");
        out.push_str(&lin_buf);
    }

    // macOS options
    let mut mac_buf = String::new();
    write_toml_bool_if_true(&mut mac_buf, "macos_bundle", form.macos_bundle);
    write_toml_str(&mut mac_buf, "bundle_id", &form.bundle_id);
    write_toml_str(&mut mac_buf, "codesign", &form.codesign);
    write_toml_str(&mut mac_buf, "entitlements", &form.entitlements);
    write_toml_str(&mut mac_buf, "notarize_profile", &form.notarize_profile);
    write_toml_bool_if_true(&mut mac_buf, "dmg", form.dmg);
    if !mac_buf.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "# macOS options");
        out.push_str(&mac_buf);
    }

    out
}

/// Strict mirror of `crates/cli/src/config.rs::BuildConfig` (`deny_unknown_fields`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TomlBuildConfig {
    entry_file: Option<String>,
    entry: Option<String>,
    entry_kind: Option<String>,
    venv: Option<String>,
    #[serde(alias = "requirement")]
    requirements: Option<Vec<String>>,
    #[serde(alias = "dep")]
    dependencies: Option<Vec<String>>,
    index_url: Option<String>,
    manylinux: Option<String>,
    #[serde(alias = "site_dir")]
    extra_site_dirs: Option<Vec<String>>,
    #[serde(alias = "src")]
    extra_src_dirs: Option<Vec<String>>,
    mode: Option<String>,
    name: Option<String>,
    out_dir: Option<String>,
    python: Option<String>,
    target: Option<String>,
    pbs_tag: Option<String>,
    runtime_tarball: Option<String>,
    skip_checksum: Option<bool>,
    stub_path: Option<String>,
    stub_version: Option<String>,
    tar_gz: Option<bool>,
    #[serde(alias = "hidden_import")]
    hidden_imports: Option<Vec<String>>,
    #[serde(alias = "include_package")]
    include_packages: Option<Vec<String>>,
    #[serde(alias = "exclude")]
    exclude_modules: Option<Vec<String>>,
    #[serde(alias = "rules")]
    rule_files: Option<Vec<String>>,
    host: Option<String>,
    port: Option<u16>,
    workers: Option<u16>,
    keep_all_stdlib: Option<bool>,
    keep_tix: Option<bool>,
    keep_all_qt: Option<bool>,
    keep_translations: Option<bool>,
    keep_opengl_sw: Option<bool>,
    small: Option<bool>,
    windowed: Option<bool>,
    console: Option<bool>,
    icon: Option<String>,
    splash: Option<String>,
    file_version: Option<String>,
    product_version: Option<String>,
    file_description: Option<String>,
    company_name: Option<String>,
    product_name: Option<String>,
    #[serde(alias = "copyright")]
    legal_copyright: Option<String>,
    uac_admin: Option<bool>,
    dpi_aware: Option<String>,
    sign_pfx: Option<String>,
    sign_thumbprint: Option<String>,
    sign_timestamp: Option<String>,
    sign_password_env: Option<String>,
    signtool: Option<String>,
    deb: Option<bool>,
    desktop_categories: Option<String>,
    desktop_comment: Option<String>,
    deb_maintainer: Option<String>,
    deb_depends: Option<String>,
    appimage: Option<bool>,
    appimagetool: Option<String>,
    macos_bundle: Option<bool>,
    bundle_id: Option<String>,
    codesign: Option<String>,
    entitlements: Option<String>,
    notarize_profile: Option<String>,
    dmg: Option<bool>,
    add_data: Option<Vec<String>>,
    #[serde(alias = "extra_bin")]
    extra_bins: Option<Vec<String>>,
    virtual_data: Option<bool>,
    bundle_vcredist: Option<bool>,
    verify: Option<bool>,
    zstd_level: Option<i32>,
}

/// Load a `BuildForm` from `fast-onepack.toml` or `pyproject.toml` (`[tool.fast-onepack]`).
pub fn from_toml_str(content: &str, is_pyproject: bool) -> Result<BuildForm> {
    let root: toml::Table = toml::from_str(content).context("failed to parse TOML")?;
    let mut table = if is_pyproject {
        let tool = root
            .get("tool")
            .and_then(toml::Value::as_table)
            .context("missing [tool.fast-onepack] table in pyproject.toml")?;
        tool.get("fast-onepack")
            .and_then(toml::Value::as_table)
            .context("missing [tool.fast-onepack] table in pyproject.toml")?
            .clone()
    } else {
        root
    };
    table.remove("profiles");

    let cfg: TomlBuildConfig = toml::Value::Table(table)
        .try_into()
        .context("invalid fast-onepack config")?;

    let mut form = BuildForm::default();
    if let Some(v) = cfg.entry_file {
        form.entry_file = v;
    }
    if let Some(v) = cfg.name {
        form.name = v;
    }
    if let Some(v) = cfg.entry {
        form.entry = v;
    }
    if let Some(v) = cfg.entry_kind {
        form.entry_kind = EntryKind::from_label(&v);
    }
    if let Some(v) = cfg.mode {
        form.mode = match v.trim().to_ascii_lowercase().as_str() {
            "onedir" => PackMode::Onedir,
            "onefile" => PackMode::Onefile,
            other => bail!("unsupported mode: {other}"),
        };
    }
    if let Some(v) = cfg.target {
        form.target = v;
    }
    if let Some(v) = cfg.python {
        form.python = v;
    }
    if let Some(v) = cfg.out_dir {
        form.out_dir = v;
    }

    let has_req = cfg.requirements.as_ref().is_some_and(|v| !v.is_empty());
    let has_dep = cfg.dependencies.as_ref().is_some_and(|v| !v.is_empty());
    if let Some(v) = cfg.venv {
        form.venv = v;
        form.deps_mode = DepsMode::Venv;
    } else if has_req || has_dep {
        form.deps_mode = DepsMode::Uv;
    }
    if let Some(v) = cfg.requirements {
        form.requirements = v.join("\n");
    }
    if let Some(v) = cfg.dependencies {
        form.dependencies = v.join(" ");
    }
    if let Some(v) = cfg.index_url {
        form.index_url = v;
    }
    if let Some(v) = cfg.manylinux {
        form.manylinux = v;
    }

    if let Some(v) = cfg.small {
        form.small = v;
    }
    if let Some(v) = cfg.verify {
        form.verify = v;
    }
    if let Some(v) = cfg.windowed {
        form.windowed = v;
    }
    if let Some(v) = cfg.console {
        form.console = v;
    }
    if let Some(v) = cfg.virtual_data {
        form.virtual_data = v;
    }
    if let Some(v) = cfg.keep_all_stdlib {
        form.keep_all_stdlib = v;
    }
    if let Some(v) = cfg.keep_tix {
        form.keep_tix = v;
    }
    if let Some(v) = cfg.keep_all_qt {
        form.keep_all_qt = v;
    }
    if let Some(v) = cfg.hidden_imports {
        form.hidden_imports = v.join(", ");
    }
    if let Some(v) = cfg.include_packages {
        form.include_packages = v.join(", ");
    }
    if let Some(v) = cfg.exclude_modules {
        form.exclude_modules = v.join(", ");
    }
    if let Some(v) = cfg.add_data {
        form.add_data = v.join("\n");
    }
    if let Some(v) = cfg.extra_bins {
        form.extra_bins = v.join("\n");
    }
    if let Some(v) = cfg.host {
        form.host = v;
    }
    if let Some(v) = cfg.port {
        form.port = v.to_string();
    }
    if let Some(v) = cfg.workers {
        form.workers = v.to_string();
    }

    if let Some(v) = cfg.icon {
        form.icon = v;
    }
    if let Some(v) = cfg.splash {
        form.splash = v;
    }
    if let Some(v) = cfg.uac_admin {
        form.uac_admin = v;
    }
    if let Some(v) = cfg.dpi_aware {
        form.dpi_aware = DpiAware::from_label(&v);
    }
    if let Some(v) = cfg.file_version {
        form.file_version = v;
    }
    if let Some(v) = cfg.product_version {
        form.product_version = v;
    }
    if let Some(v) = cfg.product_name {
        form.product_name = v;
    }
    if let Some(v) = cfg.company_name {
        form.company_name = v;
    }
    if let Some(v) = cfg.file_description {
        form.file_description = v;
    }
    if let Some(v) = cfg.legal_copyright {
        form.legal_copyright = v;
    }
    if let Some(v) = cfg.sign_pfx {
        form.sign_pfx = v;
    }
    if let Some(v) = cfg.sign_thumbprint {
        form.sign_thumbprint = v;
    }
    if let Some(v) = cfg.sign_timestamp {
        form.sign_timestamp = v;
    }
    if let Some(v) = cfg.sign_password_env {
        form.sign_password_env = v;
    }
    if let Some(v) = cfg.signtool {
        form.signtool = v;
    }

    if let Some(v) = cfg.tar_gz {
        form.tar_gz = v;
    }
    if let Some(v) = cfg.deb {
        form.deb = v;
    }
    if let Some(v) = cfg.desktop_categories {
        form.desktop_categories = v;
    }
    if let Some(v) = cfg.desktop_comment {
        form.desktop_comment = v;
    }
    if let Some(v) = cfg.deb_maintainer {
        form.deb_maintainer = v;
    }
    if let Some(v) = cfg.deb_depends {
        form.deb_depends = v;
    }
    if let Some(v) = cfg.appimage {
        form.appimage = v;
    }
    if let Some(v) = cfg.appimagetool {
        form.appimagetool = v;
    }

    if let Some(v) = cfg.macos_bundle {
        form.macos_bundle = v;
    }
    if let Some(v) = cfg.bundle_id {
        form.bundle_id = v;
    }
    if let Some(v) = cfg.codesign {
        form.codesign = v;
    }
    if let Some(v) = cfg.entitlements {
        form.entitlements = v;
    }
    if let Some(v) = cfg.notarize_profile {
        form.notarize_profile = v;
    }
    if let Some(v) = cfg.dmg {
        form.dmg = v;
    }

    // Acknowledge fields preserved in CLI config schema without UI editors.
    let _ = (
        cfg.extra_site_dirs,
        cfg.extra_src_dirs,
        cfg.pbs_tag,
        cfg.runtime_tarball,
        cfg.skip_checksum,
        cfg.stub_path,
        cfg.stub_version,
        cfg.rule_files,
        cfg.keep_translations,
        cfg.keep_opengl_sw,
        cfg.bundle_vcredist,
        cfg.zstd_level,
    );

    Ok(form)
}

/// Predict the primary output artifact path generated by `fast-onepack build`.
pub fn expected_output_path(form: &BuildForm) -> PathBuf {
    let out_dir_str = form.out_dir.trim();
    let out_dir = if out_dir_str.is_empty() {
        PathBuf::from(DEFAULT_OUT_DIR)
    } else {
        PathBuf::from(out_dir_str)
    };
    let name = form.effective_app_name();
    let target = form.target.trim();
    let is_windows = target.contains("windows");
    let is_macos = target.contains("apple-darwin");
    let make_macos_bundle = is_macos && (form.macos_bundle || form.windowed);

    if form.tar_gz {
        return out_dir.join(format!("{name}.tar.gz"));
    }
    if make_macos_bundle {
        return out_dir.join(format!("{name}.app"));
    }
    if form.mode == PackMode::Onedir {
        return out_dir.join(name);
    }
    if is_windows {
        out_dir.join(format!("{name}.exe"))
    } else {
        out_dir.join(name)
    }
}

/// JSON schema emitted by `fast-onepack doctor --json`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DoctorReport {
    pub version: String,
    pub host: String,
    pub target: String,
    pub target_supported: bool,
    pub cache_dir: String,
    pub cached_runtimes: Vec<CachedRuntimeEntry>,
    pub cached_stubs: Vec<CachedStubEntry>,
    pub checks: Vec<DoctorCheck>,
    pub summary: DoctorSummary,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CachedRuntimeEntry {
    pub target: String,
    pub python_version: String,
    pub release_tag: String,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CachedStubEntry {
    pub version: String,
    pub target: String,
    pub files: Vec<String>,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DoctorCheck {
    pub category: String,
    pub name: String,
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct DoctorSummary {
    pub ok: usize,
    pub warn: usize,
    pub info: usize,
    pub miss: usize,
}

/// JSON schema emitted by `fast-onepack inspect --json`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InspectReport {
    pub app_name: String,
    pub mode: String,
    pub target: String,
    pub python_version: String,
    pub python_rel_exe: String,
    pub entry_kind: String,
    pub entry: String,
    pub runtime_hash: String,
    pub extract_hash: String,
    pub stub_offset: u64,
    pub entries_total: usize,
    pub groups: Vec<InspectGroup>,
    pub entries: Vec<InspectEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InspectGroup {
    pub kind: String,
    pub count: usize,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
    pub ratio: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InspectEntry {
    pub path: String,
    pub kind: String,
    pub raw_bytes: u64,
    pub packed_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Normal,
    Success,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub text: String,
    pub level: LogLevel,
}

pub fn classify_log_line(line: &str, is_stderr: bool) -> LogLevel {
    let lower = line.to_ascii_lowercase();
    if line.starts_with("[fast-onepack-verify] ok:") || lower.contains("build finished") {
        return LogLevel::Success;
    }
    if lower.starts_with("error:")
        || lower.contains("error:")
        || lower.contains("failed to")
        || lower.contains("traceback")
        || lower.contains("fatal")
        || lower.contains("exit code")
    {
        return LogLevel::Error;
    }
    if lower.contains("warning:")
        || lower.contains("warn:")
        || lower.contains("[warn]")
        || lower.starts_with("note:")
        || lower.contains(" note:")
    {
        return LogLevel::Warn;
    }
    if is_stderr && lower.starts_with("caused by:") {
        return LogLevel::Error;
    }
    LogLevel::Normal
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs >= 60.0 {
        let mins = (secs / 60.0).floor() as u64;
        let rem = secs - (mins as f64 * 60.0);
        format!("{mins}m {rem:.1}s")
    } else {
        format!("{secs:.1}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_args_venv_vs_uv_and_flags() {
        let mut f = BuildForm {
            entry_file: "examples/fastapi_demo/app.py".to_string(),
            name: "demo-api".to_string(),
            entry: "app:app".to_string(),
            entry_kind: EntryKind::Asgi,
            deps_mode: DepsMode::Venv,
            venv: ".venv".to_string(),
            requirements: "requirements.txt".to_string(), // ignored in venv mode
            dependencies: "fastapi".to_string(),          // ignored in venv mode
            virtual_data: false,
            small: true,
            verify: true,
            windowed: true,
            sign_pfx: "certs/dev.pfx".to_string(),
            sign_password_env: "MY_PFX_PWD".to_string(),
            ..Default::default()
        };

        let args = build_cli_args(&f);
        assert_eq!(args[0], "build");
        assert_eq!(args[1], "examples/fastapi_demo/app.py");
        assert!(args.contains(&"--venv".to_string()));
        assert!(!args.contains(&"-r".to_string()));
        assert!(!args.contains(&"--dep".to_string()));
        assert!(args.contains(&"--no-virtual-data".to_string()));
        assert!(args.contains(&"--small".to_string()));
        assert!(args.contains(&"--verify".to_string()));
        assert!(args.contains(&"--windowed".to_string()));
        assert!(!args.contains(&"--console".to_string()));
        assert!(args.contains(&"--sign-password-env".to_string()));
        assert!(args.contains(&"MY_PFX_PWD".to_string()));

        // Switch to uv mode + console
        f.deps_mode = DepsMode::Uv;
        f.windowed = false;
        f.console = true;
        f.dependencies = "fastapi>=0.110,<1.0 uvicorn".to_string();
        f.index_url = "https://example.com/simple".to_string();
        f.manylinux = "2_17".to_string();
        let uv_args = build_cli_args(&f);
        assert!(!uv_args.contains(&"--venv".to_string()));
        assert!(uv_args.contains(&"-r".to_string()));
        assert!(uv_args.contains(&"fastapi>=0.110,<1.0".to_string()));
        assert!(uv_args.contains(&"uvicorn".to_string()));
        assert!(uv_args.contains(&"--index-url".to_string()));
        assert!(uv_args.contains(&"--manylinux".to_string()));
        assert!(uv_args.contains(&"--console".to_string()));

        let cmd = format_cli_command(&f);
        assert!(cmd.starts_with("fast-onepack build "));
        assert!(cmd.contains("--sign-password-env MY_PFX_PWD"));
    }

    #[test]
    fn toml_round_trip_strict_fields() {
        let f = BuildForm {
            entry_file: "src/app.py".to_string(),
            name: "my-app".to_string(),
            entry: "app:app".to_string(),
            entry_kind: EntryKind::Asgi,
            mode: PackMode::Onedir,
            target: "x86_64-unknown-linux-gnu".to_string(),
            python: "3.12".to_string(),
            out_dir: "out".to_string(),
            deps_mode: DepsMode::Uv,
            requirements: "requirements.txt".to_string(),
            dependencies: "fastapi>=0.110 pydantic".to_string(),
            index_url: "https://pypi.org/simple".to_string(),
            manylinux: "2_17".to_string(),
            small: true,
            verify: true,
            virtual_data: false,
            keep_all_stdlib: true,
            keep_tix: true,
            keep_all_qt: true,
            hidden_imports: "uvicorn.loops.auto, anyio".to_string(),
            include_packages: "certifi".to_string(),
            exclude_modules: "pytest".to_string(),
            add_data: "assets=assets".to_string(),
            extra_bins: "helper.exe".to_string(),
            host: "0.0.0.0".to_string(),
            port: "9000".to_string(),
            workers: "4".to_string(),
            dpi_aware: DpiAware::PerMonitorV2,
            uac_admin: true,
            tar_gz: true,
            deb: true,
            macos_bundle: true,
            dmg: true,
            ..Default::default()
        };

        let toml_text = to_toml_string(&f);
        let parsed = from_toml_str(&toml_text, false).expect("TOML must round-trip cleanly");

        assert_eq!(parsed.entry_file, f.entry_file);
        assert_eq!(parsed.name, f.name);
        assert_eq!(parsed.entry, f.entry);
        assert_eq!(parsed.entry_kind, f.entry_kind);
        assert_eq!(parsed.mode, f.mode);
        assert_eq!(parsed.target, f.target);
        assert_eq!(parsed.python, f.python);
        assert_eq!(parsed.out_dir, f.out_dir);
        assert_eq!(parsed.deps_mode, DepsMode::Uv);
        assert_eq!(parsed.requirements, f.requirements);
        assert_eq!(parsed.dependencies, f.dependencies);
        assert_eq!(parsed.index_url, f.index_url);
        assert_eq!(parsed.manylinux, f.manylinux);
        assert_eq!(parsed.small, f.small);
        assert_eq!(parsed.verify, f.verify);
        assert!(!parsed.virtual_data);
        assert!(parsed.keep_all_stdlib);
        assert!(parsed.keep_tix);
        assert!(parsed.keep_all_qt);
        assert_eq!(parsed.hidden_imports, "uvicorn.loops.auto, anyio");
        assert_eq!(parsed.include_packages, "certifi");
        assert_eq!(parsed.exclude_modules, "pytest");
        assert_eq!(parsed.add_data, "assets=assets");
        assert_eq!(parsed.extra_bins, "helper.exe");
        assert_eq!(parsed.host, "0.0.0.0");
        assert_eq!(parsed.port, "9000");
        assert_eq!(parsed.workers, "4");
        assert_eq!(parsed.dpi_aware, DpiAware::PerMonitorV2);
        assert!(parsed.uac_admin);
        assert!(parsed.tar_gz);
        assert!(parsed.deb);
        assert!(parsed.macos_bundle);
        assert!(parsed.dmg);
    }

    #[test]
    fn from_pyproject_toml_and_rejects_unknown_fields() {
        let pyproject = r#"
[project]
name = "demo"

[tool.fast-onepack]
entry_file = "main.py"
name = "demo-cli"
entry_kind = "script"
venv = ".venv"
small = true
console = true
"#;
        let form = from_toml_str(pyproject, true).unwrap();
        assert_eq!(form.entry_file, "main.py");
        assert_eq!(form.name, "demo-cli");
        assert_eq!(form.entry_kind, EntryKind::Script);
        assert_eq!(form.deps_mode, DepsMode::Venv);
        assert_eq!(form.venv, ".venv");
        assert!(form.small);
        assert!(form.console);

        let bad = "entry_file = \"a.py\"\nunknown_key = 123\n";
        assert!(from_toml_str(bad, false).is_err());
    }

    #[test]
    fn presets_configure_expected_defaults() {
        let mut f = BuildForm::default();
        f.apply_preset(Preset::FastApi);
        assert_eq!(f.entry_kind, EntryKind::Asgi);
        assert_eq!(f.entry, "app:app");
        assert!(f.verify);

        f.apply_preset(Preset::GuiApp);
        assert_eq!(f.entry_kind, EntryKind::Script);
        assert!(f.windowed);
        assert!(!f.console);
        assert_eq!(f.dpi_aware, DpiAware::PerMonitorV2);

        f.apply_preset(Preset::CliScript);
        assert_eq!(f.entry_kind, EntryKind::Script);
        assert!(f.console);
        assert!(!f.windowed);
        assert!(f.small);

        f.apply_preset(Preset::CrossLinux);
        assert_eq!(f.target, "x86_64-unknown-linux-gnu");
        assert_eq!(f.deps_mode, DepsMode::Uv);
        assert!(f.tar_gz);
    }

    #[test]
    fn expected_output_paths_cover_all_platforms() {
        let mut f = BuildForm {
            name: "hello".to_string(),
            out_dir: "dist".to_string(),
            target: "x86_64-pc-windows-msvc".to_string(),
            mode: PackMode::Onefile,
            ..Default::default()
        };
        assert_eq!(expected_output_path(&f), PathBuf::from("dist/hello.exe"));

        f.mode = PackMode::Onedir;
        assert_eq!(expected_output_path(&f), PathBuf::from("dist/hello"));

        f.target = "aarch64-apple-darwin".to_string();
        f.macos_bundle = true;
        assert_eq!(expected_output_path(&f), PathBuf::from("dist/hello.app"));

        f.macos_bundle = false;
        f.mode = PackMode::Onefile;
        f.target = "x86_64-unknown-linux-gnu".to_string();
        assert_eq!(expected_output_path(&f), PathBuf::from("dist/hello"));

        f.tar_gz = true;
        assert_eq!(expected_output_path(&f), PathBuf::from("dist/hello.tar.gz"));
    }

    #[test]
    fn deserialize_doctor_and_inspect_reports() {
        let doctor_json = r#"{
            "version": "0.9.0",
            "host": "x86_64-pc-windows-msvc",
            "target": "x86_64-pc-windows-msvc",
            "target_supported": true,
            "cache_dir": "C:\\cache",
            "cached_runtimes": [{"target":"x86_64-pc-windows-msvc","python_version":"3.12.16","release_tag":"20261215","path":"C:\\rt"}],
            "cached_stubs": [{"version":"v0.9.0","target":"x86_64-pc-windows-msvc","files":["fast-onepack-stub.exe"],"path":"C:\\stub"}],
            "checks": [{"category":"env","name":"version","status":"ok","detail":"0.9.0"}],
            "summary": {"ok":1,"warn":0,"info":0,"miss":0}
        }"#;
        let doc: DoctorReport = serde_json::from_str(doctor_json).unwrap();
        assert_eq!(doc.version, "0.9.0");
        assert_eq!(doc.cached_runtimes.len(), 1);
        assert_eq!(doc.cached_stubs.len(), 1);
        assert_eq!(doc.summary.ok, 1);

        let inspect_json = r#"{
            "app_name": "demo-api",
            "mode": "onefile",
            "target": "x86_64-pc-windows-msvc",
            "python_version": "3.12.16",
            "python_rel_exe": "python.exe",
            "entry_kind": "asgi",
            "entry": "app:app",
            "runtime_hash": "abc",
            "extract_hash": "def",
            "stub_offset": 12345,
            "entries_total": 1,
            "groups": [{"kind":"runtime","count":1,"raw_bytes":1000,"packed_bytes":500,"ratio":50.0}],
            "entries": [{"path":"python312.dll","kind":"runtime","raw_bytes":1000,"packed_bytes":500}]
        }"#;
        let insp: InspectReport = serde_json::from_str(inspect_json).unwrap();
        assert_eq!(insp.app_name, "demo-api");
        assert_eq!(insp.entries_total, 1);
        assert_eq!(insp.groups[0].kind, "runtime");
        assert_eq!(insp.entries[0].packed_bytes, 500);
    }

    #[test]
    fn classify_log_lines_and_formatters() {
        assert_eq!(
            classify_log_line("[fast-onepack-verify] ok: 0.1s", false),
            LogLevel::Success
        );
        assert_eq!(
            classify_log_line("Error: missing file", true),
            LogLevel::Error
        );
        assert_eq!(
            classify_log_line("[fast-onepack] warning: deprecated", true),
            LogLevel::Warn
        );
        assert_eq!(
            classify_log_line("compiling modules...", false),
            LogLevel::Normal
        );
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(1024 * 1024 * 3), "3.00 MiB");
        assert_eq!(format_elapsed(Duration::from_millis(2450)), "2.5s");
        assert_eq!(format_elapsed(Duration::from_secs(75)), "1m 15.0s");
    }
}
