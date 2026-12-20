use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use fast_onepack_archive::DEFAULT_ZSTD_LEVEL;
use serde::Deserialize;

use crate::win_res::DpiAwareMode;
use crate::win_sign::DEFAULT_SIGN_PASSWORD_ENV;
use crate::{BuildArgs, CliDpiAware, CliEntryKind, CliMode};

pub(crate) const DEFAULT_OUT_DIR: &str = "dist";
pub(crate) const DEFAULT_HOST: &str = "127.0.0.1";
pub(crate) const DEFAULT_PORT: u16 = 8000;
pub(crate) const DEFAULT_WORKERS: u16 = 1;
pub(crate) const SMALL_ZSTD_LEVEL: i32 = 19;
pub(crate) const DEFAULT_MANYLINUX: &str = "2_28";

pub(crate) fn default_stub_version() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

const PROJECT_CONFIG_FILE: &str = "fast-onepack.toml";
const PYPROJECT_FILE: &str = "pyproject.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConfigMode {
    Onefile,
    Onedir,
}

impl From<ConfigMode> for CliMode {
    fn from(value: ConfigMode) -> Self {
        match value {
            ConfigMode::Onefile => CliMode::Onefile,
            ConfigMode::Onedir => CliMode::Onedir,
        }
    }
}

impl From<CliMode> for ConfigMode {
    fn from(value: CliMode) -> Self {
        match value {
            CliMode::Onefile => ConfigMode::Onefile,
            CliMode::Onedir => ConfigMode::Onedir,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConfigEntryKind {
    Asgi,
    Module,
    Script,
}

impl From<ConfigEntryKind> for CliEntryKind {
    fn from(value: ConfigEntryKind) -> Self {
        match value {
            ConfigEntryKind::Asgi => CliEntryKind::Asgi,
            ConfigEntryKind::Module => CliEntryKind::Module,
            ConfigEntryKind::Script => CliEntryKind::Script,
        }
    }
}

impl From<CliEntryKind> for ConfigEntryKind {
    fn from(value: CliEntryKind) -> Self {
        match value {
            CliEntryKind::Asgi => ConfigEntryKind::Asgi,
            CliEntryKind::Module => ConfigEntryKind::Module,
            CliEntryKind::Script => ConfigEntryKind::Script,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ConfigDpiAware {
    #[serde(alias = "per_monitor_v2", alias = "PerMonitorV2")]
    PerMonitorV2,
    #[serde(alias = "System")]
    System,
    #[serde(alias = "Unaware")]
    Unaware,
}

impl From<ConfigDpiAware> for DpiAwareMode {
    fn from(value: ConfigDpiAware) -> Self {
        match value {
            ConfigDpiAware::PerMonitorV2 => DpiAwareMode::PerMonitorV2,
            ConfigDpiAware::System => DpiAwareMode::System,
            ConfigDpiAware::Unaware => DpiAwareMode::Unaware,
        }
    }
}

impl From<CliDpiAware> for ConfigDpiAware {
    fn from(value: CliDpiAware) -> Self {
        match value {
            CliDpiAware::PerMonitorV2 => ConfigDpiAware::PerMonitorV2,
            CliDpiAware::System => ConfigDpiAware::System,
            CliDpiAware::Unaware => ConfigDpiAware::Unaware,
        }
    }
}

/// Declarative build configuration shared between root tables and `[profiles.<name>]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildConfig {
    pub entry_file: Option<PathBuf>,
    pub entry: Option<String>,
    pub entry_kind: Option<ConfigEntryKind>,
    pub venv: Option<PathBuf>,
    #[serde(alias = "requirement")]
    pub requirements: Option<Vec<PathBuf>>,
    #[serde(alias = "dep")]
    pub dependencies: Option<Vec<String>>,
    pub index_url: Option<String>,
    pub manylinux: Option<String>,
    #[serde(alias = "site_dir")]
    pub extra_site_dirs: Option<Vec<PathBuf>>,
    #[serde(alias = "src")]
    pub extra_src_dirs: Option<Vec<PathBuf>>,
    pub mode: Option<ConfigMode>,
    pub name: Option<String>,
    pub out_dir: Option<PathBuf>,
    pub python: Option<String>,
    pub target: Option<String>,
    pub pbs_tag: Option<String>,
    pub runtime_tarball: Option<PathBuf>,
    pub skip_checksum: Option<bool>,
    pub stub_path: Option<PathBuf>,
    pub stub_version: Option<String>,
    pub tar_gz: Option<bool>,
    #[serde(alias = "hidden_import")]
    pub hidden_imports: Option<Vec<String>>,
    #[serde(alias = "include_package")]
    pub include_packages: Option<Vec<String>>,
    #[serde(alias = "exclude")]
    pub exclude_modules: Option<Vec<String>>,
    #[serde(alias = "rules")]
    pub rule_files: Option<Vec<PathBuf>>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub workers: Option<u16>,
    pub keep_all_stdlib: Option<bool>,
    pub keep_tix: Option<bool>,
    pub keep_all_qt: Option<bool>,
    pub keep_translations: Option<bool>,
    pub keep_opengl_sw: Option<bool>,
    pub small: Option<bool>,
    pub windowed: Option<bool>,
    pub console: Option<bool>,
    pub icon: Option<PathBuf>,
    pub splash: Option<PathBuf>,
    pub file_version: Option<String>,
    pub product_version: Option<String>,
    pub file_description: Option<String>,
    pub company_name: Option<String>,
    pub product_name: Option<String>,
    #[serde(alias = "copyright")]
    pub legal_copyright: Option<String>,
    pub uac_admin: Option<bool>,
    pub dpi_aware: Option<ConfigDpiAware>,
    pub sign_pfx: Option<PathBuf>,
    pub sign_thumbprint: Option<String>,
    pub sign_timestamp: Option<String>,
    pub sign_password_env: Option<String>,
    pub signtool: Option<PathBuf>,
    pub deb: Option<bool>,
    pub desktop_categories: Option<String>,
    pub desktop_comment: Option<String>,
    pub deb_maintainer: Option<String>,
    pub deb_depends: Option<String>,
    pub appimage: Option<bool>,
    pub appimagetool: Option<PathBuf>,
    pub macos_bundle: Option<bool>,
    pub bundle_id: Option<String>,
    pub codesign: Option<String>,
    pub entitlements: Option<PathBuf>,
    pub notarize_profile: Option<String>,
    pub dmg: Option<bool>,
    pub add_data: Option<Vec<String>>,
    #[serde(alias = "extra_bin")]
    pub extra_bins: Option<Vec<PathBuf>>,
    pub virtual_data: Option<bool>,
    pub bundle_vcredist: Option<bool>,
    pub verify: Option<bool>,
    pub zstd_level: Option<i32>,
}

/// Parsed project configuration file (`fast-onepack.toml` or `[tool.fast-onepack]`).
#[derive(Debug, Clone, Default)]
pub(crate) struct ProjectConfig {
    pub base: BuildConfig,
    pub profiles: BTreeMap<String, BuildConfig>,
}

/// Loaded config file along with the selected profile name (if any).
#[derive(Debug, Clone)]
pub(crate) struct LoadedConfig {
    pub path: PathBuf,
    pub profile: Option<String>,
}

/// Finalized build arguments after merging config file, profile override, CLI flags, and defaults.
#[derive(Debug)]
pub(crate) struct ResolvedBuildArgs {
    pub entry_file: PathBuf,
    pub entry: Option<String>,
    pub entry_kind: Option<CliEntryKind>,
    pub venv: Option<PathBuf>,
    pub requirements: Vec<PathBuf>,
    pub dependencies: Vec<String>,
    pub index_url: Option<String>,
    pub manylinux: String,
    pub extra_site_dirs: Vec<PathBuf>,
    pub extra_src_dirs: Vec<PathBuf>,
    pub mode: CliMode,
    pub name: Option<String>,
    pub out_dir: PathBuf,
    pub python: Option<String>,
    pub target: Option<String>,
    pub pbs_tag: Option<String>,
    pub runtime_tarball: Option<PathBuf>,
    pub skip_checksum: bool,
    pub stub_path: Option<PathBuf>,
    pub stub_version: String,
    pub tar_gz: bool,
    pub hidden_imports: Vec<String>,
    pub include_packages: Vec<String>,
    pub exclude_modules: Vec<String>,
    pub rule_files: Vec<PathBuf>,
    pub host: String,
    pub port: u16,
    pub workers: u16,
    pub keep_all_stdlib: bool,
    pub keep_tix: bool,
    pub keep_all_qt: bool,
    pub keep_translations: bool,
    pub keep_opengl_sw: bool,
    pub small: bool,
    pub windowed: bool,
    pub console: bool,
    pub icon: Option<PathBuf>,
    pub splash: Option<PathBuf>,
    pub file_version: Option<String>,
    pub product_version: Option<String>,
    pub file_description: Option<String>,
    pub company_name: Option<String>,
    pub product_name: Option<String>,
    pub legal_copyright: Option<String>,
    pub uac_admin: bool,
    pub dpi_aware: Option<DpiAwareMode>,
    pub sign_pfx: Option<PathBuf>,
    pub sign_thumbprint: Option<String>,
    pub sign_timestamp: Option<String>,
    pub sign_password_env: String,
    pub signtool: Option<PathBuf>,
    pub deb: bool,
    pub desktop_categories: Option<String>,
    pub desktop_comment: Option<String>,
    pub deb_maintainer: Option<String>,
    pub deb_depends: Option<String>,
    pub appimage: bool,
    pub appimagetool: Option<PathBuf>,
    pub macos_bundle: bool,
    pub bundle_id: Option<String>,
    pub codesign: Option<String>,
    pub entitlements: Option<PathBuf>,
    pub notarize_profile: Option<String>,
    pub dmg: bool,
    pub add_data: Vec<String>,
    pub extra_bins: Vec<PathBuf>,
    pub virtual_data: bool,
    pub bundle_vcredist: bool,
    pub verify: bool,
    pub zstd_level: i32,
}

impl BuildConfig {
    fn validate(&self, label: &str) -> Result<()> {
        if self.windowed == Some(true) && self.console == Some(true) {
            bail!("{label}: `windowed` and `console` cannot both be true");
        }
        let has_req = self.requirements.as_ref().is_some_and(|v| !v.is_empty());
        let has_dep = self.dependencies.as_ref().is_some_and(|v| !v.is_empty());
        if self.venv.is_some() && (has_req || has_dep) {
            bail!(
                "{label}: `venv` cannot be combined with `requirements` or `dependencies` (choose either --venv or --requirements/--dep)"
            );
        }
        if self.sign_pfx.is_some() && self.sign_thumbprint.is_some() {
            bail!("{label}: `sign_pfx` and `sign_thumbprint` cannot both be set");
        }
        Ok(())
    }

    fn resolve_relative_paths(&mut self, base_dir: &Path) {
        if let Some(p) = &mut self.entry_file {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.venv {
            *p = resolve_path(base_dir, p);
        }
        if let Some(list) = &mut self.requirements {
            for p in list {
                *p = resolve_path(base_dir, p);
            }
        }
        if let Some(list) = &mut self.extra_site_dirs {
            for p in list {
                *p = resolve_path(base_dir, p);
            }
        }
        if let Some(list) = &mut self.extra_src_dirs {
            for p in list {
                *p = resolve_path(base_dir, p);
            }
        }
        if let Some(p) = &mut self.out_dir {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.runtime_tarball {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.stub_path {
            *p = resolve_path(base_dir, p);
        }
        if let Some(list) = &mut self.rule_files {
            for p in list {
                *p = resolve_path(base_dir, p);
            }
        }
        if let Some(p) = &mut self.icon {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.splash {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.sign_pfx {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.signtool {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.appimagetool {
            *p = resolve_path(base_dir, p);
        }
        if let Some(p) = &mut self.entitlements {
            *p = resolve_path(base_dir, p);
        }
        if let Some(list) = &mut self.extra_bins {
            for p in list {
                *p = resolve_path(base_dir, p);
            }
        }
        if let Some(list) = &mut self.add_data {
            for spec in list {
                *spec = resolve_add_data_spec(base_dir, spec);
            }
        }
    }

    fn merge_from(&mut self, overlay: BuildConfig) {
        macro_rules! override_opt {
            ($($field:ident),+ $(,)?) => {
                $(
                    if overlay.$field.is_some() {
                        self.$field = overlay.$field;
                    }
                )+
            };
        }
        override_opt!(
            entry_file,
            entry,
            entry_kind,
            venv,
            requirements,
            dependencies,
            index_url,
            manylinux,
            extra_site_dirs,
            extra_src_dirs,
            mode,
            name,
            out_dir,
            python,
            target,
            pbs_tag,
            runtime_tarball,
            skip_checksum,
            stub_path,
            stub_version,
            tar_gz,
            hidden_imports,
            include_packages,
            exclude_modules,
            rule_files,
            host,
            port,
            workers,
            keep_all_stdlib,
            keep_tix,
            keep_all_qt,
            keep_translations,
            keep_opengl_sw,
            small,
            icon,
            splash,
            file_version,
            product_version,
            file_description,
            company_name,
            product_name,
            legal_copyright,
            uac_admin,
            dpi_aware,
            sign_pfx,
            sign_thumbprint,
            sign_timestamp,
            sign_password_env,
            signtool,
            deb,
            desktop_categories,
            desktop_comment,
            deb_maintainer,
            deb_depends,
            appimage,
            appimagetool,
            macos_bundle,
            bundle_id,
            codesign,
            entitlements,
            notarize_profile,
            dmg,
            add_data,
            extra_bins,
            virtual_data,
            bundle_vcredist,
            verify,
            zstd_level,
        );

        // Keep mutually exclusive `windowed` / `console` coherent across override layers.
        if let Some(w) = overlay.windowed {
            self.windowed = Some(w);
            if w && overlay.console.is_none() {
                self.console = Some(false);
            }
        }
        if let Some(c) = overlay.console {
            self.console = Some(c);
            if c && overlay.windowed.is_none() {
                self.windowed = Some(false);
            }
        }
    }

    fn from_cli(cli: BuildArgs) -> Self {
        let non_empty_paths = |v: Vec<PathBuf>| (!v.is_empty()).then_some(v);
        let non_empty_strings = |v: Vec<String>| (!v.is_empty()).then_some(v);
        let true_only = |b: bool| b.then_some(true);

        Self {
            entry_file: cli.entry_file,
            entry: cli.entry,
            entry_kind: cli.entry_kind.map(Into::into),
            venv: cli.venv,
            requirements: non_empty_paths(cli.requirements),
            dependencies: non_empty_strings(cli.dependencies),
            index_url: cli.index_url,
            manylinux: cli.manylinux,
            extra_site_dirs: non_empty_paths(cli.extra_site_dirs),
            extra_src_dirs: non_empty_paths(cli.extra_src_dirs),
            mode: cli.mode.map(Into::into),
            name: cli.name,
            out_dir: cli.out_dir,
            python: cli.python,
            target: cli.target,
            pbs_tag: cli.pbs_tag,
            runtime_tarball: cli.runtime_tarball,
            skip_checksum: true_only(cli.skip_checksum),
            stub_path: cli.stub_path,
            stub_version: cli.stub_version,
            tar_gz: true_only(cli.tar_gz),
            hidden_imports: non_empty_strings(cli.hidden_imports),
            include_packages: non_empty_strings(cli.include_packages),
            exclude_modules: non_empty_strings(cli.exclude_modules),
            rule_files: non_empty_paths(cli.rule_files),
            host: cli.host,
            port: cli.port,
            workers: cli.workers,
            keep_all_stdlib: true_only(cli.keep_all_stdlib),
            keep_tix: true_only(cli.keep_tix),
            keep_all_qt: true_only(cli.keep_all_qt),
            keep_translations: true_only(cli.keep_translations),
            keep_opengl_sw: true_only(cli.keep_opengl_sw),
            small: true_only(cli.small),
            windowed: true_only(cli.windowed),
            console: true_only(cli.console),
            icon: cli.icon,
            splash: cli.splash,
            file_version: cli.file_version,
            product_version: cli.product_version,
            file_description: cli.file_description,
            company_name: cli.company_name,
            product_name: cli.product_name,
            legal_copyright: cli.legal_copyright,
            uac_admin: true_only(cli.uac_admin),
            dpi_aware: cli.dpi_aware.map(Into::into),
            sign_pfx: cli.sign_pfx,
            sign_thumbprint: cli.sign_thumbprint,
            sign_timestamp: cli.sign_timestamp,
            sign_password_env: cli.sign_password_env,
            signtool: cli.signtool,
            deb: true_only(cli.deb),
            desktop_categories: cli.desktop_categories,
            desktop_comment: cli.desktop_comment,
            deb_maintainer: cli.deb_maintainer,
            deb_depends: cli.deb_depends,
            appimage: true_only(cli.appimage),
            appimagetool: cli.appimagetool,
            macos_bundle: true_only(cli.macos_bundle),
            bundle_id: cli.bundle_id,
            codesign: cli.codesign,
            entitlements: cli.entitlements,
            notarize_profile: cli.notarize_profile,
            dmg: true_only(cli.dmg),
            add_data: non_empty_strings(cli.add_data),
            extra_bins: non_empty_paths(cli.extra_bins),
            virtual_data: cli.no_virtual_data.then_some(false),
            bundle_vcredist: cli.no_bundle_vcredist.then_some(false),
            verify: true_only(cli.verify),
            zstd_level: cli.zstd_level,
        }
    }

    fn finalize(self) -> Result<ResolvedBuildArgs> {
        let entry_file = self.entry_file.context(
            "missing entry_file: pass <ENTRY_FILE> on the command line or set `entry_file` in fast-onepack.toml / [tool.fast-onepack]",
        )?;
        let requirements = self.requirements.unwrap_or_default();
        let dependencies = self.dependencies.unwrap_or_default();
        if self.venv.is_some() && (!requirements.is_empty() || !dependencies.is_empty()) {
            bail!(
                "--venv cannot be combined with --requirements or --dep (choose either an existing --venv or uv wheel staging)"
            );
        }
        if self.sign_pfx.is_some() && self.sign_thumbprint.is_some() {
            bail!("--sign-pfx and --sign-thumbprint are mutually exclusive");
        }
        let small = self.small.unwrap_or(false);
        let zstd_level = self.zstd_level.unwrap_or(if small {
            SMALL_ZSTD_LEVEL
        } else {
            DEFAULT_ZSTD_LEVEL
        });
        Ok(ResolvedBuildArgs {
            entry_file,
            entry: self.entry,
            entry_kind: self.entry_kind.map(Into::into),
            venv: self.venv,
            requirements,
            dependencies,
            index_url: self.index_url,
            manylinux: self
                .manylinux
                .unwrap_or_else(|| DEFAULT_MANYLINUX.to_string()),
            extra_site_dirs: self.extra_site_dirs.unwrap_or_default(),
            extra_src_dirs: self.extra_src_dirs.unwrap_or_default(),
            mode: self.mode.map(Into::into).unwrap_or(CliMode::Onefile),
            name: self.name,
            out_dir: self
                .out_dir
                .unwrap_or_else(|| PathBuf::from(DEFAULT_OUT_DIR)),
            python: self.python,
            target: self.target,
            pbs_tag: self.pbs_tag,
            runtime_tarball: self.runtime_tarball,
            skip_checksum: self.skip_checksum.unwrap_or(false),
            stub_path: self.stub_path,
            stub_version: self.stub_version.unwrap_or_else(default_stub_version),
            tar_gz: self.tar_gz.unwrap_or(false),
            hidden_imports: self.hidden_imports.unwrap_or_default(),
            include_packages: self.include_packages.unwrap_or_default(),
            exclude_modules: self.exclude_modules.unwrap_or_default(),
            rule_files: self.rule_files.unwrap_or_default(),
            host: self.host.unwrap_or_else(|| DEFAULT_HOST.to_string()),
            port: self.port.unwrap_or(DEFAULT_PORT),
            workers: self.workers.unwrap_or(DEFAULT_WORKERS),
            keep_all_stdlib: self.keep_all_stdlib.unwrap_or(false),
            keep_tix: self.keep_tix.unwrap_or(false),
            keep_all_qt: self.keep_all_qt.unwrap_or(false),
            keep_translations: self.keep_translations.unwrap_or(false),
            keep_opengl_sw: self.keep_opengl_sw.unwrap_or(false),
            small,
            windowed: self.windowed.unwrap_or(false),
            console: self.console.unwrap_or(false),
            icon: self.icon,
            splash: self.splash,
            file_version: self.file_version,
            product_version: self.product_version,
            file_description: self.file_description,
            company_name: self.company_name,
            product_name: self.product_name,
            legal_copyright: self.legal_copyright,
            uac_admin: self.uac_admin.unwrap_or(false),
            dpi_aware: self.dpi_aware.map(Into::into),
            sign_pfx: self.sign_pfx,
            sign_thumbprint: self.sign_thumbprint,
            sign_timestamp: self.sign_timestamp,
            sign_password_env: self
                .sign_password_env
                .unwrap_or_else(|| DEFAULT_SIGN_PASSWORD_ENV.to_string()),
            signtool: self.signtool,
            deb: self.deb.unwrap_or(false),
            desktop_categories: self.desktop_categories,
            desktop_comment: self.desktop_comment,
            deb_maintainer: self.deb_maintainer,
            deb_depends: self.deb_depends,
            appimage: self.appimage.unwrap_or(false),
            appimagetool: self.appimagetool,
            macos_bundle: self.macos_bundle.unwrap_or(false),
            bundle_id: self.bundle_id,
            codesign: self.codesign,
            entitlements: self.entitlements,
            notarize_profile: self.notarize_profile,
            dmg: self.dmg.unwrap_or(false),
            add_data: self.add_data.unwrap_or_default(),
            extra_bins: self.extra_bins.unwrap_or_default(),
            virtual_data: self.virtual_data.unwrap_or(true),
            bundle_vcredist: self.bundle_vcredist.unwrap_or(true),
            verify: self.verify.unwrap_or(false),
            zstd_level,
        })
    }
}

fn config_base_dir(config_path: &Path) -> &Path {
    config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn resolve_path(base_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() || base_dir == Path::new(".") {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

fn resolve_add_data_spec(base_dir: &Path, spec: &str) -> String {
    let Some((src_raw, dest_raw)) = spec.rsplit_once('=') else {
        return spec.to_string();
    };
    let trimmed = src_raw.trim();
    if trimmed.is_empty() {
        return spec.to_string();
    }
    let resolved = resolve_path(base_dir, Path::new(trimmed));
    format!("{}={dest_raw}", resolved.display())
}

fn is_pyproject_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(PYPROJECT_FILE))
}

fn parse_project_table(mut table: toml::Table, path: &Path) -> Result<ProjectConfig> {
    let profiles = if let Some(profiles_val) = table.remove("profiles") {
        profiles_val
            .try_into::<BTreeMap<String, BuildConfig>>()
            .with_context(|| format!("invalid [profiles] section in {}", path.display()))?
    } else {
        BTreeMap::new()
    };
    let base = toml::Value::Table(table)
        .try_into::<BuildConfig>()
        .with_context(|| format!("invalid config in {}", path.display()))?;
    base.validate(&path.display().to_string())?;
    for (name, prof) in &profiles {
        prof.validate(&format!("{} [profiles.{name}]", path.display()))?;
    }
    Ok(ProjectConfig { base, profiles })
}

pub(crate) fn load_config_file(path: &Path, explicit: bool) -> Result<Option<ProjectConfig>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read config file {}", path.display()))?;
    let root: toml::Table = toml::from_str(&content)
        .with_context(|| format!("failed to parse TOML in {}", path.display()))?;

    let table = if is_pyproject_path(path) {
        let Some(tool_val) = root.get("tool") else {
            if explicit {
                bail!("missing [tool.fast-onepack] table in {}", path.display());
            }
            return Ok(None);
        };
        let tool_tbl = tool_val
            .as_table()
            .with_context(|| format!("[tool] in {} must be a table", path.display()))?;
        let Some(cfg_val) = tool_tbl.get("fast-onepack") else {
            if explicit {
                bail!("missing [tool.fast-onepack] table in {}", path.display());
            }
            return Ok(None);
        };
        cfg_val
            .as_table()
            .with_context(|| format!("[tool.fast-onepack] in {} must be a table", path.display()))?
            .clone()
    } else {
        root
    };

    parse_project_table(table, path).map(Some)
}

fn entry_parent_dir(cwd: &Path, entry_file: Option<&Path>) -> Option<PathBuf> {
    let entry = entry_file?;
    let full = if entry.is_absolute() {
        entry.to_path_buf()
    } else {
        cwd.join(entry)
    };
    let parent = full.parent()?;
    if parent.as_os_str().is_empty() {
        None
    } else {
        Some(parent.to_path_buf())
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

/// Auto-discover `fast-onepack.toml` in `cwd` or `entry_file`'s parent directory,
/// falling back to `pyproject.toml` (only if it defines `[tool.fast-onepack]`).
pub(crate) fn discover_and_load_config(
    cwd: &Path,
    entry_file: Option<&Path>,
) -> Result<Option<(PathBuf, ProjectConfig)>> {
    let entry_dir = entry_parent_dir(cwd, entry_file).filter(|d| !same_dir(d, cwd));

    let mut candidates = Vec::with_capacity(4);
    candidates.push(cwd.join(PROJECT_CONFIG_FILE));
    if let Some(dir) = &entry_dir {
        candidates.push(dir.join(PROJECT_CONFIG_FILE));
    }
    candidates.push(cwd.join(PYPROJECT_FILE));
    if let Some(dir) = &entry_dir {
        candidates.push(dir.join(PYPROJECT_FILE));
    }

    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        if let Some(cfg) = load_config_file(&candidate, false)? {
            return Ok(Some((candidate, cfg)));
        }
    }
    Ok(None)
}

pub(crate) fn resolve_build_args(
    cli: BuildArgs,
    cwd: &Path,
) -> Result<(ResolvedBuildArgs, Option<LoadedConfig>)> {
    let explicit_config = cli.config.clone();
    let profile_name = cli.profile.clone();

    let discovered = if let Some(path) = explicit_config {
        let cfg = load_config_file(&path, true)?
            .with_context(|| format!("missing [tool.fast-onepack] table in {}", path.display()))?;
        Some((path, cfg))
    } else {
        discover_and_load_config(cwd, cli.entry_file.as_deref())?
    };

    let mut effective = BuildConfig::default();
    let loaded = if let Some((path, mut project)) = discovered {
        let base_dir = config_base_dir(&path);
        project.base.resolve_relative_paths(base_dir);
        effective.merge_from(project.base);

        let selected_profile = if let Some(name) = profile_name {
            let Some(mut profile_cfg) = project.profiles.remove(&name) else {
                let avail: Vec<&str> = project.profiles.keys().map(String::as_str).collect();
                if avail.is_empty() {
                    bail!(
                        "profile '{name}' not found in {} (no [profiles.<name>] sections defined)",
                        path.display()
                    );
                }
                bail!(
                    "profile '{name}' not found in {} (available profiles: {})",
                    path.display(),
                    avail.join(", ")
                );
            };
            profile_cfg.resolve_relative_paths(base_dir);
            effective.merge_from(profile_cfg);
            Some(name)
        } else {
            None
        };

        Some(LoadedConfig {
            path,
            profile: selected_profile,
        })
    } else if let Some(name) = profile_name {
        bail!(
            "--profile '{name}' requires a config file (pass --config or add fast-onepack.toml / [tool.fast-onepack])"
        );
    } else {
        None
    };

    effective.merge_from(BuildConfig::from_cli(cli));
    Ok((effective.finalize()?, loaded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cli;
    use clap::Parser;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fast-onepack-cfg-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn parse_build(args: &[&str]) -> BuildArgs {
        let mut full = vec!["fast-onepack", "build"];
        full.extend_from_slice(args);
        let cli = Cli::try_parse_from(full).unwrap();
        match cli.command {
            crate::Commands::Build(b) => *b,
            _ => panic!("expected build command"),
        }
    }

    #[test]
    fn auto_discovers_fast_onepack_toml_in_cwd_and_entry_dir_before_pyproject() {
        let root = temp_dir("discover");
        let app_dir = root.join("app");
        fs::create_dir_all(&app_dir).unwrap();

        // pyproject.toml without [tool.fast-onepack] is ignored.
        fs::write(root.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        assert!(
            discover_and_load_config(&root, Some(Path::new("app/main.py")))
                .unwrap()
                .is_none()
        );

        // Falls back to entry_dir/pyproject.toml when it has [tool.fast-onepack].
        fs::write(
            app_dir.join("pyproject.toml"),
            "[project]\nname = \"sub\"\n[tool.fast-onepack]\nname = \"from-entry-pyproject\"\n",
        )
        .unwrap();
        let (found, cfg) = discover_and_load_config(&root, Some(Path::new("app/main.py")))
            .unwrap()
            .unwrap();
        assert_eq!(found, root.join("app").join("pyproject.toml"));
        assert_eq!(cfg.base.name.as_deref(), Some("from-entry-pyproject"));

        // cwd/pyproject.toml with [tool.fast-onepack] beats entry_dir/pyproject.toml.
        fs::write(
            root.join("pyproject.toml"),
            "[tool.fast-onepack]\nname = \"from-cwd-pyproject\"\n",
        )
        .unwrap();
        let (found, cfg) = discover_and_load_config(&root, Some(Path::new("app/main.py")))
            .unwrap()
            .unwrap();
        assert_eq!(found, root.join("pyproject.toml"));
        assert_eq!(cfg.base.name.as_deref(), Some("from-cwd-pyproject"));

        // entry_dir/fast-onepack.toml beats cwd/pyproject.toml.
        fs::write(
            app_dir.join("fast-onepack.toml"),
            "name = \"from-entry-toml\"\n",
        )
        .unwrap();
        let (found, cfg) = discover_and_load_config(&root, Some(Path::new("app/main.py")))
            .unwrap()
            .unwrap();
        assert_eq!(found, root.join("app").join("fast-onepack.toml"));
        assert_eq!(cfg.base.name.as_deref(), Some("from-entry-toml"));

        // cwd/fast-onepack.toml wins overall.
        fs::write(root.join("fast-onepack.toml"), "name = \"from-cwd-toml\"\n").unwrap();
        let (found, cfg) = discover_and_load_config(&root, Some(Path::new("app/main.py")))
            .unwrap()
            .unwrap();
        assert_eq!(found, root.join("fast-onepack.toml"));
        assert_eq!(cfg.base.name.as_deref(), Some("from-cwd-toml"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pyproject_supports_tool_table_and_profiles() {
        let root = temp_dir("pyproject");
        let pyproject = root.join("pyproject.toml");
        fs::write(
            &pyproject,
            r#"
[project]
name = "sample"
version = "1.0.0"

[tool.ruff]
line-length = 100

[tool.fast-onepack]
entry_file = "src/app.py"
entry = "src.app:app"
entry_kind = "asgi"
name = "sample-api"
mode = "onefile"
port = 9001
workers = 4
windowed = true
hidden_import = ["pkg.a"]
include_package = ["pkg"]
exclude = ["pkg.tests"]
rules = ["custom.toml"]
site_dir = ["extra_site"]
src = ["extra_src"]
copyright = "Copyright 2026"
extra_bin = ["bin/helper.exe"]
zstd_level = 9

[tool.fast-onepack.profiles.dev]
mode = "onedir"
console = true
port = 8080
out_dir = "build/dev"
"#,
        )
        .unwrap();

        let (resolved, loaded) =
            resolve_build_args(parse_build(&["--profile", "dev"]), &root).unwrap();
        let loaded = loaded.unwrap();
        assert_eq!(loaded.path, pyproject);
        assert_eq!(loaded.profile.as_deref(), Some("dev"));
        assert_eq!(resolved.entry_file, root.join("src/app.py"));
        assert_eq!(resolved.entry.as_deref(), Some("src.app:app"));
        assert_eq!(resolved.entry_kind, Some(CliEntryKind::Asgi));
        assert_eq!(resolved.name.as_deref(), Some("sample-api"));
        assert_eq!(resolved.mode, CliMode::Onedir);
        assert_eq!(resolved.port, 8080);
        assert_eq!(resolved.workers, 4);
        assert!(!resolved.windowed);
        assert!(resolved.console);
        assert_eq!(resolved.out_dir, root.join("build/dev"));
        assert_eq!(resolved.hidden_imports, vec!["pkg.a"]);
        assert_eq!(resolved.include_packages, vec!["pkg"]);
        assert_eq!(resolved.exclude_modules, vec!["pkg.tests"]);
        assert_eq!(resolved.rule_files, vec![root.join("custom.toml")]);
        assert_eq!(resolved.extra_site_dirs, vec![root.join("extra_site")]);
        assert_eq!(resolved.extra_src_dirs, vec![root.join("extra_src")]);
        assert_eq!(resolved.legal_copyright.as_deref(), Some("Copyright 2026"));
        assert_eq!(resolved.extra_bins, vec![root.join("bin/helper.exe")]);
        assert_eq!(resolved.zstd_level, 9);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_paths_resolve_against_config_dir_not_cwd() {
        let root = temp_dir("relpaths");
        let sub = root.join("proj");
        fs::create_dir_all(&sub).unwrap();
        let abs_data = root.join("global.cfg");
        let cfg_path = sub.join("fast-onepack.toml");
        fs::write(
            &cfg_path,
            format!(
                r#"
entry_file = "app.py"
venv = ".venv"
out_dir = "out"
icon = "res/app.ico"
splash = "res/splash.png"
runtime_tarball = "cache/py.tar.gz"
stub_path = "stubs/custom-stub.exe"
extra_bins = ["bin/helper.exe"]
rule_files = ["rules/extra.toml"]
add_data = [
    "assets=assets",
    "{}=cfg/global.cfg",
]
"#,
                abs_data.display().to_string().replace('\\', "/")
            ),
        )
        .unwrap();

        let (resolved, _) = resolve_build_args(
            parse_build(&["--config", cfg_path.to_str().unwrap()]),
            &root,
        )
        .unwrap();

        assert_eq!(resolved.entry_file, sub.join("app.py"));
        assert_eq!(resolved.venv, Some(sub.join(".venv")));
        assert_eq!(resolved.out_dir, sub.join("out"));
        assert_eq!(resolved.icon, Some(sub.join("res/app.ico")));
        assert_eq!(resolved.splash, Some(sub.join("res/splash.png")));
        assert_eq!(resolved.runtime_tarball, Some(sub.join("cache/py.tar.gz")));
        assert_eq!(resolved.stub_path, Some(sub.join("stubs/custom-stub.exe")));
        assert_eq!(resolved.extra_bins, vec![sub.join("bin/helper.exe")]);
        assert_eq!(resolved.rule_files, vec![sub.join("rules/extra.toml")]);
        assert_eq!(
            resolved.add_data,
            vec![
                format!("{}=assets", sub.join("assets").display()),
                format!(
                    "{}=cfg/global.cfg",
                    abs_data.display().to_string().replace('\\', "/")
                ),
            ]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cli_flags_override_config_without_defaults_clobbering() {
        let root = temp_dir("cli-override");
        let cfg_path = root.join("fast-onepack.toml");
        fs::write(
            &cfg_path,
            r#"
entry_file = "from_cfg.py"
mode = "onedir"
out_dir = "cfg-dist"
host = "0.0.0.0"
port = 9999
workers = 3
zstd_level = 12
windowed = true
keep_all_stdlib = true
hidden_imports = ["cfg_mod"]
"#,
        )
        .unwrap();

        // Zero CLI overrides besides --config: config values must not be clobbered by defaults.
        let (cfg_only, _) = resolve_build_args(parse_build(&[]), &root).unwrap();
        assert_eq!(cfg_only.entry_file, root.join("from_cfg.py"));
        assert_eq!(cfg_only.mode, CliMode::Onedir);
        assert_eq!(cfg_only.out_dir, root.join("cfg-dist"));
        assert_eq!(cfg_only.host, "0.0.0.0");
        assert_eq!(cfg_only.port, 9999);
        assert_eq!(cfg_only.workers, 3);
        assert_eq!(cfg_only.zstd_level, 12);
        assert!(cfg_only.windowed);
        assert!(!cfg_only.console);
        assert!(cfg_only.keep_all_stdlib);
        assert_eq!(cfg_only.hidden_imports, vec!["cfg_mod"]);

        // Explicit CLI flags override config values (CLI paths stay relative to cwd).
        let (overridden, _) = resolve_build_args(
            parse_build(&[
                "from_cli.py",
                "--mode",
                "onefile",
                "--out-dir",
                "cli-dist",
                "--host",
                "127.0.0.1",
                "--port",
                "8000",
                "--workers",
                "1",
                "--zstd-level",
                "3",
                "--console",
                "--hidden-import",
                "cli_mod",
            ]),
            &root,
        )
        .unwrap();
        assert_eq!(overridden.entry_file, PathBuf::from("from_cli.py"));
        assert_eq!(overridden.mode, CliMode::Onefile);
        assert_eq!(overridden.out_dir, PathBuf::from("cli-dist"));
        assert_eq!(overridden.host, "127.0.0.1");
        assert_eq!(overridden.port, 8000);
        assert_eq!(overridden.workers, 1);
        assert_eq!(overridden.zstd_level, 3);
        assert!(!overridden.windowed);
        assert!(overridden.console);
        // Unspecified bool flag stays true from config.
        assert!(overridden.keep_all_stdlib);
        assert_eq!(overridden.hidden_imports, vec!["cli_mod"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn errors_on_unknown_fields_bad_toml_missing_entry_and_missing_profile() {
        let root = temp_dir("errors");

        // Unknown top-level field
        let unknown = root.join("unknown.toml");
        fs::write(&unknown, "entry_file = \"app.py\"\nbogus_key = 123\n").unwrap();
        let err = resolve_build_args(parse_build(&["--config", unknown.to_str().unwrap()]), &root)
            .unwrap_err();
        assert!(format!("{err:#}").contains("bogus_key"), "err={err:#}");

        // Unknown field inside profile
        let unknown_prof = root.join("unknown_prof.toml");
        fs::write(
            &unknown_prof,
            "entry_file = \"app.py\"\n[profiles.fast]\nunknown_opt = true\n",
        )
        .unwrap();
        let err = resolve_build_args(
            parse_build(&["--config", unknown_prof.to_str().unwrap()]),
            &root,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("unknown_opt"), "err={err:#}");

        // Malformed TOML
        let bad = root.join("bad.toml");
        fs::write(&bad, "entry_file = [not closed").unwrap();
        assert!(
            resolve_build_args(parse_build(&["--config", bad.to_str().unwrap()]), &root).is_err()
        );

        // Mutually exclusive windowed + console in same table
        let conflict = root.join("conflict.toml");
        fs::write(
            &conflict,
            "entry_file = \"app.py\"\nwindowed = true\nconsole = true\n",
        )
        .unwrap();
        assert!(
            resolve_build_args(
                parse_build(&["--config", conflict.to_str().unwrap()]),
                &root
            )
            .is_err()
        );

        // Missing profile
        let valid = root.join("valid.toml");
        fs::write(
            &valid,
            "entry_file = \"app.py\"\n[profiles.dev]\nmode = \"onedir\"\n",
        )
        .unwrap();
        let err = resolve_build_args(
            parse_build(&["--config", valid.to_str().unwrap(), "--profile", "prod"]),
            &root,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("dev"), "err={err:#}");

        // Explicit --config pyproject.toml without [tool.fast-onepack]
        let empty_pyproj = root.join("pyproject.toml");
        fs::write(&empty_pyproj, "[project]\nname = \"x\"\n").unwrap();
        assert!(
            resolve_build_args(
                parse_build(&["--config", empty_pyproj.to_str().unwrap()]),
                &root
            )
            .is_err()
        );

        // Missing entry_file with no config
        let empty_dir = temp_dir("empty");
        assert!(resolve_build_args(parse_build(&[]), &empty_dir).is_err());

        // --profile without any config file
        let err = resolve_build_args(parse_build(&["app.py", "--profile", "dev"]), &empty_dir)
            .unwrap_err();
        assert!(format!("{err:#}").contains("--profile"), "err={err:#}");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn sample_tkinter_demo_config_parses_and_resolves_paths() {
        let demo_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("examples")
            .join("tkinter_demo");
        let (resolved, loaded) = resolve_build_args(parse_build(&[]), &demo_dir).unwrap();
        let loaded = loaded.unwrap();
        assert_eq!(loaded.path, demo_dir.join("fast-onepack.toml"));
        assert!(resolved.entry_file.is_file());
        assert_eq!(resolved.name.as_deref(), Some("tkinter-demo"));
        assert_eq!(resolved.mode, CliMode::Onefile);
        assert!(resolved.windowed);
        assert_eq!(
            resolved.add_data,
            vec![format!("{}=assets", demo_dir.join("assets").display())]
        );
    }

    #[test]
    fn small_and_keep_tix_work_in_config_and_cli() {
        let root = temp_dir("small-tix");
        let cfg_path = root.join("fast-onepack.toml");
        fs::write(
            &cfg_path,
            "entry_file = \"app.py\"\nsmall = true\nkeep_tix = true\n",
        )
        .unwrap();

        let (cfg_only, _) = resolve_build_args(parse_build(&[]), &root).unwrap();
        assert!(cfg_only.small);
        assert!(cfg_only.keep_tix);
        assert_eq!(cfg_only.zstd_level, SMALL_ZSTD_LEVEL);

        let (explicit_level, _) =
            resolve_build_args(parse_build(&["--zstd-level", "5"]), &root).unwrap();
        assert!(explicit_level.small);
        assert_eq!(explicit_level.zstd_level, 5);

        let empty = temp_dir("small-cli");
        let (cli_small, _) =
            resolve_build_args(parse_build(&["app.py", "--small", "--keep-tix"]), &empty).unwrap();
        assert!(cli_small.small);
        assert!(cli_small.keep_tix);
        assert_eq!(cli_small.zstd_level, SMALL_ZSTD_LEVEL);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn virtual_data_defaults_true_and_respects_config_and_no_virtual_data_flag() {
        let empty = temp_dir("vdata-default");
        let (default_res, _) = resolve_build_args(parse_build(&["app.py"]), &empty).unwrap();
        assert!(default_res.virtual_data);

        let (cli_off, _) =
            resolve_build_args(parse_build(&["app.py", "--no-virtual-data"]), &empty).unwrap();
        assert!(!cli_off.virtual_data);

        let root = temp_dir("vdata-cfg");
        fs::write(
            root.join("fast-onepack.toml"),
            "entry_file = \"app.py\"\nvirtual_data = false\n",
        )
        .unwrap();
        let (cfg_off, _) = resolve_build_args(parse_build(&[]), &root).unwrap();
        assert!(!cfg_off.virtual_data);

        let root_on = temp_dir("vdata-cfg-on");
        fs::write(
            root_on.join("fast-onepack.toml"),
            "entry_file = \"app.py\"\nvirtual_data = true\n",
        )
        .unwrap();
        let (cfg_on, _) = resolve_build_args(parse_build(&[]), &root_on).unwrap();
        assert!(cfg_on.virtual_data);
        let (cfg_overridden, _) =
            resolve_build_args(parse_build(&["--no-virtual-data"]), &root_on).unwrap();
        assert!(!cfg_overridden.virtual_data);

        let _ = fs::remove_dir_all(&empty);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root_on);
    }

    #[test]
    fn verify_and_bundle_vcredist_defaults_config_and_cli_overrides() {
        let empty = temp_dir("compat-default");
        let (default_res, _) = resolve_build_args(parse_build(&["app.py"]), &empty).unwrap();
        assert!(!default_res.verify);
        assert!(default_res.bundle_vcredist);

        let (cli_res, _) = resolve_build_args(
            parse_build(&["app.py", "--verify", "--no-bundle-vcredist"]),
            &empty,
        )
        .unwrap();
        assert!(cli_res.verify);
        assert!(!cli_res.bundle_vcredist);

        let root_cfg = temp_dir("compat-cfg");
        fs::write(
            root_cfg.join("fast-onepack.toml"),
            "entry_file = \"app.py\"\nverify = true\nbundle_vcredist = false\n",
        )
        .unwrap();
        let (cfg_res, _) = resolve_build_args(parse_build(&[]), &root_cfg).unwrap();
        assert!(cfg_res.verify);
        assert!(!cfg_res.bundle_vcredist);

        let root_override = temp_dir("compat-override");
        fs::write(
            root_override.join("fast-onepack.toml"),
            "entry_file = \"app.py\"\nverify = false\nbundle_vcredist = true\n",
        )
        .unwrap();
        let (override_res, _) = resolve_build_args(
            parse_build(&["--verify", "--no-bundle-vcredist"]),
            &root_override,
        )
        .unwrap();
        assert!(override_res.verify);
        assert!(!override_res.bundle_vcredist);

        let _ = fs::remove_dir_all(&empty);
        let _ = fs::remove_dir_all(&root_cfg);
        let _ = fs::remove_dir_all(&root_override);
    }

    #[test]
    fn xplat_fields_merge_resolve_paths_and_reject_venv_conflict() {
        let root = temp_dir("xplat-cfg");
        let cfg_path = root.join("fast-onepack.toml");
        fs::write(
            &cfg_path,
            r#"
entry_file = "app.py"
requirements = ["reqs/base.txt", "pyproject.toml"]
dependencies = ["fastapi", "uvicorn"]
index_url = "https://pypi.example/simple"
manylinux = "2_17"
stub_version = "v0.4.1"
tar_gz = true
"#,
        )
        .unwrap();

        let (cfg_res, _) = resolve_build_args(parse_build(&[]), &root).unwrap();
        assert_eq!(
            cfg_res.requirements,
            vec![root.join("reqs/base.txt"), root.join("pyproject.toml")]
        );
        assert_eq!(cfg_res.dependencies, vec!["fastapi", "uvicorn"]);
        assert_eq!(
            cfg_res.index_url.as_deref(),
            Some("https://pypi.example/simple")
        );
        assert_eq!(cfg_res.manylinux, "2_17");
        assert_eq!(cfg_res.stub_version, "v0.4.1");
        assert!(cfg_res.tar_gz);

        // CLI alias `--stub` and defaults check.
        let empty = temp_dir("xplat-cli");
        let (cli_res, _) = resolve_build_args(
            parse_build(&[
                "app.py",
                "-r",
                "req.txt",
                "--dep",
                "orjson",
                "--stub",
                "custom-stub",
                "--tar-gz",
            ]),
            &empty,
        )
        .unwrap();
        assert_eq!(cli_res.requirements, vec![PathBuf::from("req.txt")]);
        assert_eq!(cli_res.dependencies, vec!["orjson"]);
        assert_eq!(cli_res.stub_path, Some(PathBuf::from("custom-stub")));
        assert_eq!(cli_res.manylinux, DEFAULT_MANYLINUX);
        assert_eq!(cli_res.stub_version, default_stub_version());
        assert!(cli_res.tar_gz);

        // Reject --venv combined with --dep or -r on CLI.
        assert!(
            resolve_build_args(
                parse_build(&["app.py", "--venv", ".venv", "--dep", "fastapi"]),
                &empty
            )
            .is_err()
        );
        assert!(
            resolve_build_args(
                parse_build(&["app.py", "--venv", ".venv", "-r", "requirements.txt"]),
                &empty
            )
            .is_err()
        );

        // Reject venv from config merged with --dep from CLI.
        let venv_cfg = root.join("venv.toml");
        fs::write(&venv_cfg, "entry_file = \"app.py\"\nvenv = \".venv\"\n").unwrap();
        assert!(
            resolve_build_args(
                parse_build(&["--config", venv_cfg.to_str().unwrap(), "--dep", "fastapi"]),
                &root
            )
            .is_err()
        );

        // Reject venv + requirements in the same TOML table.
        let both_cfg = root.join("both.toml");
        fs::write(
            &both_cfg,
            "entry_file = \"app.py\"\nvenv = \".venv\"\nrequirements = [\"requirements.txt\"]\n",
        )
        .unwrap();
        assert!(
            resolve_build_args(
                parse_build(&["--config", both_cfg.to_str().unwrap()]),
                &root
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn dist_3a_fields_merge_resolve_paths_and_reject_sign_conflict() {
        let root = temp_dir("dist3a-cfg");
        let cfg_path = root.join("fast-onepack.toml");
        fs::write(
            &cfg_path,
            r#"
entry_file = "app.py"
uac_admin = true
dpi_aware = "per-monitor-v2"
sign_pfx = "certs/dev.pfx"
sign_timestamp = "http://ts.example"
sign_password_env = "MY_PFX_PW"
signtool = "tools/signtool.exe"
deb = true
desktop_categories = "Network;"
desktop_comment = "Web service"
deb_maintainer = "Dev <dev@example.com>"
deb_depends = "libc6"
codesign = "-"
entitlements = "macos/app.entitlements"
notarize_profile = "my-profile"
dmg = true
"#,
        )
        .unwrap();

        let (cfg_res, _) = resolve_build_args(parse_build(&[]), &root).unwrap();
        assert!(cfg_res.uac_admin);
        assert_eq!(cfg_res.dpi_aware, Some(DpiAwareMode::PerMonitorV2));
        assert_eq!(cfg_res.sign_pfx, Some(root.join("certs/dev.pfx")));
        assert_eq!(cfg_res.sign_timestamp.as_deref(), Some("http://ts.example"));
        assert_eq!(cfg_res.sign_password_env, "MY_PFX_PW");
        assert_eq!(cfg_res.signtool, Some(root.join("tools/signtool.exe")));
        assert!(cfg_res.deb);
        assert_eq!(cfg_res.desktop_categories.as_deref(), Some("Network;"));
        assert_eq!(cfg_res.desktop_comment.as_deref(), Some("Web service"));
        assert_eq!(
            cfg_res.deb_maintainer.as_deref(),
            Some("Dev <dev@example.com>")
        );
        assert_eq!(cfg_res.deb_depends.as_deref(), Some("libc6"));
        assert_eq!(cfg_res.codesign.as_deref(), Some("-"));
        assert_eq!(
            cfg_res.entitlements,
            Some(root.join("macos/app.entitlements"))
        );
        assert_eq!(cfg_res.notarize_profile.as_deref(), Some("my-profile"));
        assert!(cfg_res.dmg);

        let empty = temp_dir("dist3a-cli");
        let (defaults, _) = resolve_build_args(parse_build(&["app.py"]), &empty).unwrap();
        assert!(!defaults.uac_admin);
        assert_eq!(defaults.dpi_aware, None);
        assert_eq!(defaults.sign_password_env, DEFAULT_SIGN_PASSWORD_ENV);
        assert!(!defaults.deb);
        assert!(!defaults.dmg);

        // Reject --sign-pfx + --sign-thumbprint on CLI and across config merge.
        assert!(
            resolve_build_args(
                parse_build(&["app.py", "--sign-pfx", "a.pfx", "--sign-thumbprint", "DEAD",]),
                &empty
            )
            .is_err()
        );
        assert!(resolve_build_args(parse_build(&["--sign-thumbprint", "DEAD"]), &root).is_err());

        let conflict_cfg = root.join("sign_conflict.toml");
        fs::write(
            &conflict_cfg,
            "entry_file = \"app.py\"\nsign_pfx = \"a.pfx\"\nsign_thumbprint = \"DEAD\"\n",
        )
        .unwrap();
        assert!(
            resolve_build_args(
                parse_build(&["--config", conflict_cfg.to_str().unwrap()]),
                &root
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&empty);
    }

    #[test]
    fn appimage_fields_merge_and_resolve_paths() {
        let root = temp_dir("appimage-cfg");
        fs::write(
            root.join("fast-onepack.toml"),
            "entry_file = \"app.py\"\nappimage = true\nappimagetool = \"tools/appimagetool\"\n",
        )
        .unwrap();

        let (cfg_res, _) = resolve_build_args(parse_build(&[]), &root).unwrap();
        assert!(cfg_res.appimage);
        assert_eq!(cfg_res.appimagetool, Some(root.join("tools/appimagetool")));

        let empty = temp_dir("appimage-cli");
        let (defaults, _) = resolve_build_args(parse_build(&["app.py"]), &empty).unwrap();
        assert!(!defaults.appimage);
        assert_eq!(defaults.appimagetool, None);

        let (cli_res, _) = resolve_build_args(
            parse_build(&["app.py", "--appimage", "--appimagetool", "bin/appimagetool"]),
            &empty,
        )
        .unwrap();
        assert!(cli_res.appimage);
        assert_eq!(
            cli_res.appimagetool,
            Some(PathBuf::from("bin/appimagetool"))
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&empty);
    }
}
