use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use fast_onepack_analyzer::{
    AnalyzeRequest, PythonModuleFile, QtTrimOptions, analyze_project, compute_stdlib_closure,
    native::{list_vcredist_deps, max_glibc_version},
    target_os_from_triple,
};
use fast_onepack_archive::{
    ArchiveReader, Codec, EntryKind, EntrypointKind, InputEntry, InputSource, Manifest, PackMode,
    write_archive,
};
use fast_onepack_runtime::{
    FetchOptions, ResolvedRuntime, RuntimeTrimOptions, cached_runtime_stats,
    collect_runtime_entries_embedded, collect_stdlib_bytecode_entries, copy_runtime_embedded,
    default_cache_root, ensure_runtime, ensure_stub, find_cached_runtime, host_target,
    is_supported_target, is_windows_target, list_cached_runtimes, read_runtime_modes,
    read_runtime_symlinks, runtime_cache_dir, split_python_version_abi, stub_binary_name,
};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};

mod config;
mod dx;
mod linux_appimage;
mod linux_deb;
mod macos_bundle;
mod win_res;
mod win_sign;

#[derive(Debug, Parser)]
#[command(
    name = "fast-onepack",
    version,
    about = "Fast Rust packager for Python GUI, CLI, and FastAPI services with auto python-build-standalone"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Analyze, compile bytecode, fetch python-build-standalone, and package an application.
    Build(Box<BuildArgs>),
    /// Inspect an FOPK archive or self-contained onefile executable.
    Inspect {
        /// Path to `.fopk`, `.exe`, or Linux binary.
        path: PathBuf,
        /// Emit structured JSON output instead of human-readable lines.
        #[arg(long)]
        json: bool,
    },
    /// Manage cached `astral-sh/python-build-standalone` runtimes.
    Runtime {
        #[command(subcommand)]
        action: RuntimeAction,
    },
    /// Inspect or clean the local fast-onepack cache directory.
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Generate a commented `fast-onepack.toml` config file in the current or target directory.
    Init {
        /// Output config file path (or directory; writes `<dir>/fast-onepack.toml`).
        #[arg(default_value = "fast-onepack.toml")]
        path: PathBuf,
        /// Override auto-detected Python entry file.
        #[arg(long)]
        entry: Option<PathBuf>,
        /// Override auto-detected project name.
        #[arg(long)]
        name: Option<String>,
        /// Override auto-detected template kind (`script`, `asgi`, or `gui`).
        #[arg(long, value_enum)]
        kind: Option<dx::InitKind>,
        /// Overwrite an existing config file.
        #[arg(long)]
        force: bool,
    },
    /// Diagnose local toolchain, cached runtimes/stubs, Python `.venv`, and platform packager readiness.
    Doctor {
        /// Emit structured JSON output instead of human-readable lines.
        #[arg(long)]
        json: bool,
        /// Target triple to validate (defaults to host platform).
        #[arg(long)]
        target: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RuntimeAction {
    /// Download and verify a python-build-standalone runtime into the local cache.
    Fetch {
        /// Python version (e.g. `3.12` or `3.12.16`).
        #[arg(long, default_value = "3.12")]
        python: String,
        /// Target triple (`x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-apple-darwin`).
        #[arg(long)]
        target: Option<String>,
        /// Optional pinned python-build-standalone release tag (e.g. `20261215`).
        #[arg(long)]
        pbs_tag: Option<String>,
        /// Optional local `.tar.gz` tarball (offline mode).
        #[arg(long)]
        runtime_tarball: Option<PathBuf>,
        /// Skip SHA-256 checksum verification.
        #[arg(long)]
        skip_checksum: bool,
    },
    /// List locally cached python-build-standalone runtimes.
    List,
}

#[derive(Debug, Subcommand)]
enum CacheAction {
    /// Print cache directory path and disk usage.
    Info,
    /// Remove cached runtimes, downloads, and extracted site/runtime caches.
    Clean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliMode {
    Onefile,
    Onedir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliEntryKind {
    Asgi,
    Module,
    Script,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliDpiAware {
    PerMonitorV2,
    System,
    Unaware,
}

#[derive(Debug, Parser)]
struct BuildArgs {
    /// Entry Python source file (e.g. `examples/fastapi_demo/app.py`; optional when set in config).
    entry_file: Option<PathBuf>,
    /// Path to project config file (`fast-onepack.toml` or `pyproject.toml` with `[tool.fast-onepack]`).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Optional `[profiles.<name>]` override table to apply from the config file.
    #[arg(long)]
    profile: Option<String>,
    /// Entry specification (`module:attr` for ASGI, or `module` for module/script).
    #[arg(long)]
    entry: Option<String>,
    /// Entrypoint execution mode (auto-detected: `asgi` if `--entry` contains `:`, else `script`).
    #[arg(long, value_enum)]
    entry_kind: Option<CliEntryKind>,
    /// Path to virtual environment (or `site-packages`) providing dependencies.
    #[arg(long)]
    venv: Option<PathBuf>,
    /// Requirements file (`requirements.txt` or `pyproject.toml`) installed via `uv` (repeatable).
    #[arg(short = 'r', long = "requirements")]
    requirements: Vec<PathBuf>,
    /// Inline package requirement spec installed via `uv` (repeatable, e.g. `--dep fastapi`).
    #[arg(long = "dep")]
    dependencies: Vec<String>,
    /// Custom PyPI index URL passed to `uv pip install --index-url`.
    #[arg(long = "index-url")]
    index_url: Option<String>,
    /// Manylinux tag version for Linux wheel selection [default: 2_28].
    #[arg(long = "manylinux")]
    manylinux: Option<String>,
    /// Additional site-packages directory (repeatable).
    #[arg(long = "site-dir")]
    extra_site_dirs: Vec<PathBuf>,
    /// Additional application source directory (repeatable).
    #[arg(long = "src")]
    extra_src_dirs: Vec<PathBuf>,
    /// Packaging mode: self-contained single binary (`onefile`) or directory (`onedir`) [default: onefile].
    #[arg(long, value_enum)]
    mode: Option<CliMode>,
    /// Output application name (without `.exe` extension).
    #[arg(long)]
    name: Option<String>,
    /// Output directory [default: dist].
    #[arg(long)]
    out_dir: Option<PathBuf>,
    /// Target Python version for `python-build-standalone` (auto-detected from `--venv` if omitted).
    #[arg(long)]
    python: Option<String>,
    /// Target triple (defaults to host platform).
    #[arg(long)]
    target: Option<String>,
    /// Optional pinned python-build-standalone release tag.
    #[arg(long)]
    pbs_tag: Option<String>,
    /// Optional local `python-build-standalone` `.tar.gz` archive for offline builds.
    #[arg(long)]
    runtime_tarball: Option<PathBuf>,
    /// Skip SHA-256 checksum verification when downloading runtime.
    #[arg(long)]
    skip_checksum: bool,
    /// Custom path to `fast-onepack-stub` executable (auto-discovered beside CLI or downloaded by default).
    #[arg(long, visible_alias = "stub")]
    stub_path: Option<PathBuf>,
    /// Release tag used when downloading stub archives from GitHub Releases [default: v<version>].
    #[arg(long = "stub-version")]
    stub_version: Option<String>,
    /// Package output into `<out>.tar.gz` preserving POSIX `0755` permissions and symlinks.
    #[arg(long = "tar-gz")]
    tar_gz: bool,
    /// Extra hidden import module names (repeatable).
    #[arg(long = "hidden-import")]
    hidden_imports: Vec<String>,
    /// Force-include whole packages including data/native files (repeatable).
    #[arg(long = "include-package")]
    include_packages: Vec<String>,
    /// Modules/packages to exclude (repeatable).
    #[arg(long = "exclude")]
    exclude_modules: Vec<String>,
    /// Custom TOML rule file (repeatable).
    #[arg(long = "rules")]
    rule_files: Vec<PathBuf>,
    /// Default bind host for ASGI apps [default: 127.0.0.1].
    #[arg(long)]
    host: Option<String>,
    /// Default bind port for ASGI apps [default: 8000].
    #[arg(long)]
    port: Option<u16>,
    /// Default uvicorn worker count for ASGI apps (can be overridden at runtime via `--workers`) [default: 1].
    #[arg(long)]
    workers: Option<u16>,
    /// Disable import-aware pruning of stdlib bytecode and optional native/GUI libraries.
    #[arg(long)]
    keep_all_stdlib: bool,
    /// Retain Tcl `tix8.4.3` widgets when bundling `tkinter`.
    #[arg(long)]
    keep_tix: bool,
    /// Disable on-demand Qt (`PySide6`/`PyQt6`) module, plugin, QML, and resource pruning.
    #[arg(long)]
    keep_all_qt: bool,
    /// Retain Qt `translations/*.qm` localization files when pruning `PySide6`/`PyQt6`.
    #[arg(long)]
    keep_translations: bool,
    /// Retain software OpenGL fallback (`opengl32sw.dll`) when pruning `PySide6`/`PyQt6`.
    #[arg(long)]
    keep_opengl_sw: bool,
    /// Optimize output for smallest size (defaults `--zstd-level` to 19 when omitted).
    #[arg(long)]
    small: bool,
    /// Hide console window on Windows (uses `fast-onepack-stubw.exe` GUI subsystem launcher).
    #[arg(long, visible_aliases = ["noconsole", "gui"], conflicts_with = "console")]
    windowed: bool,
    /// Explicitly use console subsystem launcher (default; mutually exclusive with `--windowed`).
    #[arg(long, conflicts_with = "windowed")]
    console: bool,
    /// Application icon file (`.ico` on Windows PE resources; `.png` for Linux `--deb`/`--appimage`; `.icns` for macOS `.app` bundle).
    #[arg(long)]
    icon: Option<PathBuf>,
    /// Optional startup splash image (`.bmp` or `.png`, displayed on Windows before Python finishes loading).
    #[arg(long)]
    splash: Option<PathBuf>,
    /// Windows PE `FileVersion` / macOS `CFBundleVersion` (e.g. `1.0.0.0`).
    #[arg(long)]
    file_version: Option<String>,
    /// Windows PE `ProductVersion` / macOS `CFBundleShortVersionString` (e.g. `1.0.0`).
    #[arg(long)]
    product_version: Option<String>,
    /// Windows PE `FileDescription`.
    #[arg(long)]
    file_description: Option<String>,
    /// Windows PE `CompanyName`.
    #[arg(long)]
    company_name: Option<String>,
    /// Windows PE `ProductName`.
    #[arg(long)]
    product_name: Option<String>,
    /// Windows PE `LegalCopyright`.
    #[arg(long = "copyright")]
    legal_copyright: Option<String>,
    /// Request administrator elevation (`requireAdministrator`) in the embedded Windows `RT_MANIFEST`.
    #[arg(long = "uac-admin")]
    uac_admin: bool,
    /// Embed DPI awareness mode in the Windows `RT_MANIFEST` (`per-monitor-v2`, `system`, `unaware`).
    #[arg(long = "dpi-aware", value_enum)]
    dpi_aware: Option<CliDpiAware>,
    /// Sign the generated Windows executable with a `.pfx` certificate via `signtool.exe`.
    #[arg(long = "sign-pfx")]
    sign_pfx: Option<PathBuf>,
    /// Sign the generated Windows executable using a certificate store SHA-1 thumbprint via `signtool.exe`.
    #[arg(long = "sign-thumbprint")]
    sign_thumbprint: Option<String>,
    /// Optional RFC 3161 timestamp server URL passed to `signtool.exe /tr <URL> /td sha256`.
    #[arg(long = "sign-timestamp")]
    sign_timestamp: Option<String>,
    /// Environment variable containing the `--sign-pfx` password [default: FAST_ONEPACK_PFX_PASSWORD].
    #[arg(long = "sign-password-env")]
    sign_password_env: Option<String>,
    /// Explicit path to `signtool.exe` (auto-discovers from `PATH` or newest Windows Kits bin dir).
    #[arg(long = "signtool")]
    signtool: Option<PathBuf>,
    /// Generate a Debian `.deb` package (Linux targets; works cross-platform).
    #[arg(long = "deb")]
    deb: bool,
    /// Generate a Linux `AppImage` via `appimagetool` (Linux targets on Linux hosts only).
    #[arg(long = "appimage")]
    appimage: bool,
    /// Explicit path to `appimagetool` (defaults to `PATH` lookup).
    #[arg(long = "appimagetool")]
    appimagetool: Option<PathBuf>,
    /// FreeDesktop `.desktop` `Categories=` field (enables `.desktop` generation inside `--deb`; used by `--appimage`).
    #[arg(long = "desktop-categories")]
    desktop_categories: Option<String>,
    /// FreeDesktop `.desktop` `Comment=` field (enables `.desktop` generation inside `--deb`; used by `--appimage`).
    #[arg(long = "desktop-comment")]
    desktop_comment: Option<String>,
    /// Debian `Maintainer` control field for `--deb`.
    #[arg(long = "deb-maintainer")]
    deb_maintainer: Option<String>,
    /// Optional Debian `Depends` control field for `--deb`.
    #[arg(long = "deb-depends")]
    deb_depends: Option<String>,
    /// Generate a macOS `.app` bundle (auto-enabled on macOS targets when `--windowed` is set).
    #[arg(long)]
    macos_bundle: bool,
    /// Bundle identifier for macOS `Info.plist` (e.g. `com.example.myapp`).
    #[arg(long)]
    bundle_id: Option<String>,
    /// Code-sign a macOS `.app` bundle with `codesign` (supports `"-"` ad-hoc; requires `--mode onedir --macos-bundle` on macOS).
    #[arg(long = "codesign")]
    codesign: Option<String>,
    /// Optional entitlements `.plist` passed to `codesign --entitlements`.
    #[arg(long = "entitlements")]
    entitlements: Option<PathBuf>,
    /// Keychain profile for `xcrun notarytool submit --keychain-profile <PROFILE> --wait` (macOS only).
    #[arg(long = "notarize-profile")]
    notarize_profile: Option<String>,
    /// Package a macOS `.app` bundle into a compressed `.dmg` image via `hdiutil` (macOS only).
    #[arg(long = "dmg")]
    dmg: bool,
    /// Extra data file or directory bundled into `site/` (`SRC=DEST`, repeatable).
    #[arg(long = "add-data", value_name = "SRC=DEST")]
    add_data: Vec<String>,
    /// Optional companion executable(s) copied beside the output binary (e.g. `fast-logd.exe`).
    #[arg(long = "extra-bin")]
    extra_bins: Vec<PathBuf>,
    /// Extract `*.dist-info/` and `tzdata/` files to disk instead of packing them as virtual in-memory archive entries.
    #[arg(long)]
    no_virtual_data: bool,
    /// Do not auto-bundle missing VC++ redistributable DLLs (e.g. `msvcp140*.dll`) on Windows targets.
    #[arg(long)]
    no_bundle_vcredist: bool,
    /// Run a post-build self-check by executing the built binary with `FAST_ONEPACK_VERIFY=1` against a temp cache.
    #[arg(long)]
    verify: bool,
    /// Zstd compression level (1..=19) for runtime/native/data entries [default: 3].
    #[arg(long)]
    zstd_level: Option<i32>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Build(args) => cmd_build(*args),
        Commands::Inspect { path, json } => cmd_inspect(&path, json),
        Commands::Runtime { action } => cmd_runtime(action),
        Commands::Cache { action } => cmd_cache(action),
        Commands::Init {
            path,
            entry,
            name,
            kind,
            force,
        } => dx::cmd_init(&dx::InitOptions {
            path,
            entry,
            name,
            kind,
            force,
        }),
        Commands::Doctor { json, target } => dx::cmd_doctor(json, target.as_deref()),
    }
}

fn cmd_runtime(action: RuntimeAction) -> Result<()> {
    match action {
        RuntimeAction::Fetch {
            python,
            target,
            pbs_tag,
            runtime_tarball,
            skip_checksum,
        } => {
            let target = match target {
                Some(t) => t,
                None => host_target()?.to_string(),
            };
            let rt = ensure_runtime(&FetchOptions {
                python_version: python,
                target,
                release_tag: pbs_tag,
                local_tarball: runtime_tarball,
                skip_checksum,
            })?;
            println!(
                "ready: python {} ({}, tag={}) -> {}",
                rt.python_version,
                rt.target,
                rt.release_tag,
                rt.root_dir.display()
            );
        }
        RuntimeAction::List => {
            let list = list_cached_runtimes()?;
            if list.is_empty() {
                println!(
                    "no cached runtimes found in {}",
                    default_cache_root().display()
                );
                return Ok(());
            }
            for (target, ver, tag, path) in list {
                println!("{target}\t{ver}\t{tag}\t{}", path.display());
            }
        }
    }
    Ok(())
}

fn cmd_cache(action: CacheAction) -> Result<()> {
    let root = default_cache_root();
    match action {
        CacheAction::Info => {
            let stats = cached_runtime_stats();
            let bytes = stats.get("bytes").copied().unwrap_or(0);
            let files = stats.get("files").copied().unwrap_or(0);
            println!("cache dir : {}", root.display());
            println!("files     : {files}");
            println!("size      : {:.2} MiB", bytes as f64 / (1024.0 * 1024.0));
        }
        CacheAction::Clean => {
            if root.exists() {
                fs::remove_dir_all(&root)
                    .with_context(|| format!("failed to remove {}", root.display()))?;
                println!("cleaned cache dir: {}", root.display());
            } else {
                println!("cache dir does not exist: {}", root.display());
            }
        }
    }
    Ok(())
}

#[derive(Debug, serde::Serialize)]
struct InspectGroup {
    kind: String,
    count: usize,
    raw_bytes: u64,
    packed_bytes: u64,
    ratio: f64,
}

#[derive(Debug, serde::Serialize)]
struct InspectEntry {
    path: String,
    kind: String,
    raw_bytes: u64,
    packed_bytes: u64,
}

#[derive(Debug, serde::Serialize)]
struct InspectReport {
    app_name: String,
    mode: String,
    target: String,
    python_version: String,
    python_rel_exe: String,
    entry_kind: String,
    entry: String,
    runtime_hash: String,
    extract_hash: String,
    stub_offset: u64,
    entries_total: usize,
    groups: Vec<InspectGroup>,
    entries: Vec<InspectEntry>,
}

fn entry_kind_label(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Runtime => "runtime",
        EntryKind::Native => "native",
        EntryKind::Data => "data",
        EntryKind::VirtualData => "virtual",
        EntryKind::Bytecode => "bytecode",
    }
}

fn pack_mode_label(mode: PackMode) -> &'static str {
    match mode {
        PackMode::Onefile => "onefile",
        PackMode::Onedir => "onedir",
    }
}

fn entrypoint_kind_label(kind: EntrypointKind) -> &'static str {
    match kind {
        EntrypointKind::Asgi => "asgi",
        EntrypointKind::Module => "module",
        EntrypointKind::Script => "script",
    }
}

fn build_inspect_report(m: &Manifest, stub_offset: u64) -> InspectReport {
    let mut group_acc: [(EntryKind, &str, usize, u64, u64); 5] = [
        (EntryKind::Runtime, "runtime", 0, 0, 0),
        (EntryKind::Native, "native", 0, 0, 0),
        (EntryKind::Data, "data", 0, 0, 0),
        (EntryKind::VirtualData, "virtual", 0, 0, 0),
        (EntryKind::Bytecode, "bytecode", 0, 0, 0),
    ];
    let mut entries = Vec::with_capacity(m.entries.len());
    for e in &m.entries {
        if let Some(g) = group_acc.iter_mut().find(|g| g.0 == e.kind) {
            g.2 += 1;
            g.3 += e.uncompressed_len;
            g.4 += e.compressed_len;
        }
        entries.push(InspectEntry {
            path: e.path.clone(),
            kind: entry_kind_label(e.kind).to_string(),
            raw_bytes: e.uncompressed_len,
            packed_bytes: e.compressed_len,
        });
    }
    let groups = group_acc
        .into_iter()
        .map(|(_, name, count, raw_bytes, packed_bytes)| {
            let ratio = if raw_bytes > 0 {
                packed_bytes as f64 / raw_bytes as f64 * 100.0
            } else {
                0.0
            };
            InspectGroup {
                kind: name.to_string(),
                count,
                raw_bytes,
                packed_bytes,
                ratio,
            }
        })
        .collect();
    InspectReport {
        app_name: m.app_name.clone(),
        mode: pack_mode_label(m.mode).to_string(),
        target: m.target.clone(),
        python_version: m.python_version.clone(),
        python_rel_exe: m.python_rel_exe.clone(),
        entry_kind: entrypoint_kind_label(m.entry_kind).to_string(),
        entry: m.entry.clone(),
        runtime_hash: m.runtime_hash.clone(),
        extract_hash: m.extract_hash.clone(),
        stub_offset,
        entries_total: m.entries.len(),
        groups,
        entries,
    }
}

fn cmd_inspect(path: &Path, json: bool) -> Result<()> {
    let reader = ArchiveReader::open(path)
        .with_context(|| format!("failed to open FOPK archive {}", path.display()))?;
    let m = &reader.manifest;
    if json {
        let report = build_inspect_report(m, reader.archive_start_offset());
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("app_name      : {}", m.app_name);
    println!("mode          : {:?}", m.mode);
    println!("target        : {}", m.target);
    println!(
        "python        : {} ({})",
        m.python_version, m.python_rel_exe
    );
    println!("entry         : {:?} {}", m.entry_kind, m.entry);
    println!("runtime_hash  : {}", m.runtime_hash);
    println!("extract_hash  : {}", m.extract_hash);
    println!("stub_offset   : {} bytes", reader.archive_start_offset());
    println!("entries       : {}", m.entries.len());

    let mut groups: [(EntryKind, &str, usize, u64, u64); 5] = [
        (EntryKind::Runtime, "runtime", 0, 0, 0),
        (EntryKind::Native, "native", 0, 0, 0),
        (EntryKind::Data, "data", 0, 0, 0),
        (EntryKind::VirtualData, "virtual", 0, 0, 0),
        (EntryKind::Bytecode, "bytecode", 0, 0, 0),
    ];
    for e in &m.entries {
        if let Some(g) = groups.iter_mut().find(|g| g.0 == e.kind) {
            g.2 += 1;
            g.3 += e.uncompressed_len;
            g.4 += e.compressed_len;
        }
    }
    println!("\nkind\tcount\traw (MiB)\tpacked (MiB)\tratio");
    for (_, name, count, raw, comp) in groups {
        let ratio = if raw > 0 {
            comp as f64 / raw as f64 * 100.0
        } else {
            0.0
        };
        println!(
            "{name}\t{count}\t{:.2}\t\t{:.2}\t\t{ratio:.1}%",
            raw as f64 / (1024.0 * 1024.0),
            comp as f64 / (1024.0 * 1024.0)
        );
    }
    Ok(())
}

fn cmd_build(raw_args: BuildArgs) -> Result<()> {
    let t_total = Instant::now();
    let cwd = std::env::current_dir().context("failed to determine current working directory")?;
    let (args, loaded_config) = config::resolve_build_args(raw_args, &cwd)?;
    if let Some(cfg) = &loaded_config {
        if let Some(profile) = &cfg.profile {
            eprintln!(
                "[fast-onepack] using config: {} (profile: {profile})",
                cfg.path.display()
            );
        } else {
            eprintln!("[fast-onepack] using config: {}", cfg.path.display());
        }
    }
    let entry_file = args
        .entry_file
        .canonicalize()
        .with_context(|| format!("entry file not found: {}", args.entry_file.display()))?;

    let target = match &args.target {
        Some(t) => t.clone(),
        None => host_target()?.to_string(),
    };
    if !is_supported_target(&target) {
        bail!("unsupported target triple: {target}");
    }
    let host = host_target()?.to_string();

    let default_stem = entry_file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_string();
    let resolved_entry_kind = resolve_entry_kind(args.entry_kind, args.entry.as_deref());
    let entry_spec = args
        .entry
        .clone()
        .unwrap_or_else(|| match resolved_entry_kind {
            CliEntryKind::Asgi => format!("{default_stem}:app"),
            CliEntryKind::Module | CliEntryKind::Script => default_stem.clone(),
        });
    let entry_module = entry_spec
        .split(':')
        .next()
        .unwrap_or(&default_stem)
        .to_string();
    let app_name = args.name.as_deref().unwrap_or(&default_stem).to_string();
    let mut extra_data = collect_add_data_entries(&args.add_data)?;
    let is_windows = target.contains("windows");
    let is_macos = target.contains("apple-darwin");
    let is_linux = target.contains("linux");
    let windowed = args.windowed && !args.console;
    let pack_mode = match args.mode {
        CliMode::Onefile => PackMode::Onefile,
        CliMode::Onedir => PackMode::Onedir,
    };
    let make_macos_bundle = is_macos && (args.macos_bundle || windowed);
    let sign_opts = win_sign::SignOptions {
        pfx: args.sign_pfx.as_deref(),
        thumbprint: args.sign_thumbprint.as_deref(),
        password_env: &args.sign_password_env,
        timestamp_url: args.sign_timestamp.as_deref(),
        signtool: args.signtool.as_deref(),
        target: &target,
    };

    if sign_opts.is_requested() {
        if !is_windows {
            bail!("--sign-pfx / --sign-thumbprint requires a Windows target (got '{target}')");
        }
        if !cfg!(windows) {
            bail!(
                "Windows Authenticode signing (--sign-pfx / --sign-thumbprint) requires a Windows host"
            );
        }
    }
    if args.deb {
        if !is_linux {
            bail!("--deb requires a Linux target (got '{target}')");
        }
        if target.contains("musl") {
            eprintln!(
                "[fast-onepack] warning: --deb targeting '{target}' produces a dynamically linked musl binary; running on Debian/Ubuntu requires `apt install musl` (for /lib/ld-musl-*.so.1)"
            );
        }
    }
    let resolved_appimagetool = if args.appimage {
        if !is_linux {
            bail!("--appimage requires a Linux target (got '{target}')");
        }
        if !cfg!(target_os = "linux") {
            bail!("AppImage creation (--appimage) requires a Linux host");
        }
        Some(linux_appimage::find_appimagetool(
            args.appimagetool.as_deref(),
        )?)
    } else {
        None
    };
    if args.codesign.is_some() {
        if !is_macos {
            bail!("--codesign requires a macOS target (got '{target}')");
        }
        if pack_mode == PackMode::Onefile || !make_macos_bundle {
            bail!(
                "--codesign is not supported for raw onefile Mach-O overlays; use --mode onedir --macos-bundle"
            );
        }
        if !cfg!(target_os = "macos") {
            bail!("macOS code signing (--codesign) requires a macOS host");
        }
    }
    if args.dmg {
        if !is_macos || !make_macos_bundle {
            bail!(
                "--dmg requires a macOS .app bundle (--target *-apple-darwin and --macos-bundle)"
            );
        }
        if !cfg!(target_os = "macos") {
            bail!("macOS DMG creation (--dmg) requires a macOS host");
        }
    }
    if args.notarize_profile.is_some() {
        if !is_macos || (!make_macos_bundle && !args.dmg) {
            bail!("--notarize-profile requires a macOS .app bundle or --dmg");
        }
        if !cfg!(target_os = "macos") {
            bail!("macOS notarization (--notarize-profile) requires a macOS host");
        }
    }

    let exe_name = if is_windows {
        format!("{app_name}.exe")
    } else {
        app_name.clone()
    };

    let splash_image = if let Some(splash_src) = args.splash.as_deref() {
        if !splash_src.is_file() {
            bail!("--splash image not found: {}", splash_src.display());
        }
        let ext = splash_src
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "bmp" | "png" | "jpg" | "jpeg") {
            bail!(
                "--splash supports .bmp/.png/.jpg images, got: {}",
                splash_src.display()
            );
        }
        let rel = format!("_fast_onepack_splash.{ext}");
        extra_data.retain(|item| item.rel_path != rel);
        extra_data.push(AddDataItem {
            source_path: splash_src.to_path_buf(),
            rel_path: rel.clone(),
        });
        Some(rel)
    } else {
        None
    };

    let version_info = build_version_info(&args, &app_name, &exe_name);

    // 1. Resolve python-build-standalone runtime (auto-matching venv version if omitted).
    let t_rt = Instant::now();
    let requested_py = args
        .python
        .or_else(|| args.venv.as_deref().and_then(detect_venv_python_version))
        .unwrap_or_else(|| "3.12".to_string());
    let runtime = ensure_runtime(&FetchOptions {
        python_version: requested_py,
        target: target.clone(),
        release_tag: args.pbs_tag.clone(),
        local_tarball: args.runtime_tarball,
        skip_checksum: args.skip_checksum,
    })
    .context("failed to prepare python-build-standalone runtime")?;
    let d_rt = t_rt.elapsed();

    // Resolve host compiler Python early so free-threaded `uv` wheel staging can reuse it.
    let compiler_python = resolve_compiler_python(
        &target,
        &host,
        &runtime,
        args.venv.as_deref(),
        args.skip_checksum,
    )?;

    // 1b. Optionally stage target-platform wheels via `uv`.
    let mut extra_site_dirs = args.extra_site_dirs;
    if !args.requirements.is_empty() || !args.dependencies.is_empty() {
        let staged_site = stage_uv_wheels(
            &target,
            &runtime,
            &compiler_python,
            &args.manylinux,
            args.index_url.as_deref(),
            &args.requirements,
            &args.dependencies,
        )?;
        extra_site_dirs.push(staged_site);
    }

    // 2. Analyze Python imports, rules, native binaries, and dist-info metadata in parallel.
    let t_an = Instant::now();
    let extra_ignore_dirs = vec![default_cache_root(), args.out_dir.clone()];
    let analysis = analyze_project(&AnalyzeRequest {
        entry_file: entry_file.clone(),
        entry_module,
        venv_dir: args.venv.clone(),
        extra_site_dirs,
        extra_src_dirs: args.extra_src_dirs,
        extra_ignore_dirs,
        hidden_imports: args.hidden_imports,
        exclude_modules: args.exclude_modules,
        include_packages: args.include_packages,
        rule_files: args.rule_files,
        qt_trim: QtTrimOptions {
            keep_all: args.keep_all_qt,
            keep_translations: args.keep_translations,
            keep_opengl_sw: args.keep_opengl_sw,
        },
        target_os: Some(target_os_from_triple(&target).to_string()),
    })
    .context("dependency analysis failed")?;
    let stdlib_closure = if args.keep_all_stdlib {
        None
    } else {
        let seeds: BTreeSet<String> = analysis.visited_modules.iter().cloned().collect();
        Some(compute_stdlib_closure(&runtime.stdlib_dir(), &seeds))
    };
    let d_an = t_an.elapsed();

    // 3. Batch-compile all discovered `.py` modules to `.pyc` using the matching-version Python.
    let t_cc = Instant::now();
    let compiled_pyc = compile_modules_batch(&compiler_python, &analysis.modules)?;
    let d_cc = t_cc.elapsed();

    // 4. Locate stub executable (console or Windows GUI subsystem).
    let base_stub_path = locate_stub(
        args.stub_path.as_deref(),
        &target,
        &host,
        windowed,
        &args.stub_version,
    )?;
    let manifest_xml = if is_windows && (args.uac_admin || args.dpi_aware.is_some()) {
        Some(win_res::build_manifest_xml(args.uac_admin, args.dpi_aware))
    } else {
        None
    };
    let mut patched_stub_tmp: Option<PathBuf> = None;
    let stub_path = if is_windows
        && (args.icon.is_some() || !version_info.is_empty() || manifest_xml.is_some())
    {
        if let Some(icon) = args.icon.as_deref()
            && !icon.is_file()
        {
            bail!("--icon file not found: {}", icon.display());
        }
        let tmp = std::env::temp_dir().join(format!(
            "fast-onepack-stub-res-{}-{}.exe",
            std::process::id(),
            app_name
        ));
        fs::copy(&base_stub_path, &tmp).with_context(|| {
            format!(
                "failed to stage stub copy {} -> {}",
                base_stub_path.display(),
                tmp.display()
            )
        })?;
        if let Err(err) = win_res::apply_windows_resources(
            &tmp,
            args.icon.as_deref(),
            (!version_info.is_empty()).then_some(&version_info),
            manifest_xml.as_deref(),
        ) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        patched_stub_tmp = Some(tmp.clone());
        tmp
    } else {
        base_stub_path
    };

    // 5. Assemble archive entries & write output.
    let t_pack = Instant::now();
    let entry_kind = match resolved_entry_kind {
        CliEntryKind::Asgi => EntrypointKind::Asgi,
        CliEntryKind::Module => EntrypointKind::Module,
        CliEntryKind::Script => EntrypointKind::Script,
    };

    let runtime_trim = compute_runtime_trim_options(
        args.keep_all_stdlib,
        args.keep_tix,
        &analysis.visited_top_levels,
        &analysis.visited_modules,
        stdlib_closure.as_ref(),
    );

    let mut inputs: Vec<InputEntry> =
        Vec::with_capacity(compiled_pyc.len() + analysis.assets.len() + extra_data.len() + 600);
    let mut seen_bytecode_mods = BTreeSet::new();

    for (mod_info, pyc_bytes) in analysis.modules.iter().zip(compiled_pyc) {
        let stem = mod_info
            .rel_py_path
            .strip_suffix(".py")
            .unwrap_or(&mod_info.rel_py_path);
        let pyc_rel = format!("{stem}.pyc");
        seen_bytecode_mods.insert(mod_info.module_name.clone());
        inputs.push(InputEntry {
            path: pyc_rel,
            kind: EntryKind::Bytecode,
            // Level 2 embedded Rust `_fast_onepack` importer decodes zstd natively in memory.
            codec_hint: Codec::Zstd,
            source: InputSource::Bytes(pyc_bytes),
            executable: false,
            module_name: Some(mod_info.module_name.clone()),
            is_package: mod_info.is_package,
            rel_py_path: Some(mod_info.rel_py_path.clone()),
        });
    }

    // Pack stdlib `.pyc` modules (pruned via import closure unless `--keep-all-stdlib`).
    let (stdlib_entries, stdlib_total) = collect_stdlib_bytecode_entries(
        &runtime,
        &compiler_python,
        runtime_trim.keep_tkinter,
        stdlib_closure.as_ref(),
    )
    .context("failed to compile stdlib bytecode entries")?;
    let stdlib_kept = stdlib_entries.len();
    for entry in stdlib_entries {
        if let Some(m) = &entry.module_name
            && seen_bytecode_mods.contains(m)
        {
            continue;
        }
        inputs.push(entry);
    }

    let uvicorn_options = build_uvicorn_options(args.workers);

    let manifest_template = Manifest {
        format_version: 1,
        app_name: app_name.clone(),
        mode: pack_mode,
        target: target.clone(),
        python_version: runtime.python_version.clone(),
        python_rel_exe: runtime.python_rel_exe.clone(),
        runtime_hash: String::new(),
        extract_hash: String::new(),
        entry_kind,
        entry: entry_spec.clone(),
        default_host: args.host,
        default_port: args.port,
        uvicorn_options,
        splash_image,
        entries: Vec::new(),
    };

    let macos_version = args
        .product_version
        .as_deref()
        .or(args.file_version.as_deref())
        .unwrap_or("0.1.0");
    let (bundle_root_override, target_out_dir) = if make_macos_bundle {
        let (app_bundle, macos_dir) = macos_bundle::prepare_macos_app_bundle(
            &args.out_dir,
            &macos_bundle::MacosBundleSpec {
                app_name: &app_name,
                bundle_id: args.bundle_id.as_deref(),
                version: macos_version,
                icon_path: args.icon.as_deref(),
            },
        )?;
        (Some(app_bundle), macos_dir)
    } else {
        (None, args.out_dir.clone())
    };

    let mut extra_data_paths = std::collections::BTreeSet::new();
    for item in &extra_data {
        extra_data_paths.insert(item.rel_path.clone());
    }

    let vcredist_resolution = if is_windows {
        let mut required = BTreeSet::new();
        for asset in analysis.assets.iter().filter(|a| a.is_native) {
            required.extend(list_vcredist_deps(&asset.source_path));
        }
        let present = collect_present_dll_names(&runtime.root_dir, &analysis.assets, &extra_data);
        let sys32 = if target == host {
            windows_system32_dir()
        } else {
            None
        };
        resolve_vcredist_fallbacks(
            &required,
            &present,
            &analysis.site_dirs,
            sys32.as_deref(),
            args.bundle_vcredist,
        )
    } else {
        VcredistResolution::default()
    };

    let max_glibc = if target.contains("linux") && !target.contains("musl") {
        scan_max_glibc_version(&analysis.assets)
    } else {
        None
    };

    let mut virtual_count = 0usize;
    let mut disk_data_count = extra_data.len();

    let final_output = match pack_mode {
        PackMode::Onefile => {
            let rt_entries = collect_runtime_entries_embedded(&runtime, runtime_trim)?;
            inputs.extend(rt_entries);
            for asset in &analysis.assets {
                if extra_data_paths.contains(&asset.rel_path) {
                    continue;
                }
                let is_virtual =
                    args.virtual_data && is_virtual_data_asset(&asset.rel_path, asset.is_native);
                let kind = if is_virtual {
                    virtual_count += 1;
                    EntryKind::VirtualData
                } else if asset.is_native {
                    EntryKind::Native
                } else {
                    disk_data_count += 1;
                    EntryKind::Data
                };
                inputs.push(InputEntry {
                    path: asset.rel_path.clone(),
                    kind,
                    codec_hint: Codec::Zstd,
                    source: InputSource::File(asset.source_path.clone()),
                    executable: asset.executable && !is_virtual,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                });
            }
            for (dll_name, src_path) in &vcredist_resolution.bundled {
                inputs.push(InputEntry {
                    path: dll_name.clone(),
                    kind: EntryKind::Native,
                    codec_hint: Codec::Zstd,
                    source: InputSource::File(src_path.clone()),
                    executable: false,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                });
            }
            for item in &extra_data {
                inputs.push(InputEntry {
                    path: item.rel_path.clone(),
                    kind: EntryKind::Data,
                    codec_hint: Codec::Zstd,
                    source: InputSource::File(item.source_path.clone()),
                    executable: false,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                });
            }
            let out_path = target_out_dir.join(&exe_name);
            write_archive(
                &out_path,
                Some(&stub_path),
                manifest_template,
                inputs,
                args.zstd_level,
            )?;
            #[cfg(unix)]
            fast_onepack_archive::set_executable_bit(&out_path)?;
            bundle_root_override.clone().unwrap_or(out_path)
        }
        PackMode::Onedir => {
            let bundle_dir = if make_macos_bundle {
                target_out_dir.clone()
            } else {
                args.out_dir.join(&app_name)
            };
            if !make_macos_bundle && bundle_dir.exists() {
                fs::remove_dir_all(&bundle_dir)?;
            }
            fs::create_dir_all(&bundle_dir)?;
            let internal_dir = bundle_dir.join("_internal");
            fs::create_dir_all(&internal_dir)?;

            // 1) Copy minimal embedded runtime DLLs/SOs (no `python.exe`, no `python3XX.zip`, no `.py`).
            copy_runtime_embedded(&runtime, &internal_dir.join("runtime"), runtime_trim)?;

            // 2) Pack virtual data (`*.dist-info/`, `tzdata/`) in `_internal/app.fopk` and copy disk assets into `_internal/site/`.
            let site_dir = internal_dir.join("site");
            for asset in &analysis.assets {
                if extra_data_paths.contains(&asset.rel_path) {
                    continue;
                }
                if args.virtual_data && is_virtual_data_asset(&asset.rel_path, asset.is_native) {
                    virtual_count += 1;
                    inputs.push(InputEntry {
                        path: asset.rel_path.clone(),
                        kind: EntryKind::VirtualData,
                        codec_hint: Codec::Zstd,
                        source: InputSource::File(asset.source_path.clone()),
                        executable: false,
                        module_name: None,
                        is_package: false,
                        rel_py_path: None,
                    });
                    continue;
                }
                if !asset.is_native {
                    disk_data_count += 1;
                }
                let dst = site_dir.join(asset.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
                if let Some(p) = dst.parent() {
                    fs::create_dir_all(p)?;
                }
                fs::copy(&asset.source_path, &dst)?;
                #[cfg(unix)]
                if asset.executable {
                    let _ = fast_onepack_archive::set_executable_bit(&dst);
                }
            }
            for (dll_name, src_path) in &vcredist_resolution.bundled {
                let dst = site_dir.join(dll_name);
                if let Some(p) = dst.parent() {
                    fs::create_dir_all(p)?;
                }
                fs::copy(src_path, &dst)?;
            }
            for item in &extra_data {
                let dst = site_dir.join(item.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
                if let Some(p) = dst.parent() {
                    fs::create_dir_all(p)?;
                }
                fs::copy(&item.source_path, &dst)?;
            }

            // 3) Copy stub executable + write `_internal/app.fopk` containing bytecode and virtual data.
            let exe_out = bundle_dir.join(&exe_name);
            fs::copy(&stub_path, &exe_out)?;
            #[cfg(unix)]
            fast_onepack_archive::set_executable_bit(&exe_out)?;

            let fopk_out = internal_dir.join("app.fopk");
            write_archive(&fopk_out, None, manifest_template, inputs, args.zstd_level)?;
            bundle_root_override.clone().unwrap_or(bundle_dir)
        }
    };
    if let Some(tmp) = patched_stub_tmp.take() {
        let _ = fs::remove_file(tmp);
    }
    let d_pack = t_pack.elapsed();

    let mut copied_extra_bins = Vec::new();
    // Copy optional companion executables (e.g. `fast-logd.exe`) beside the final binary.
    if !args.extra_bins.is_empty() {
        let bin_parent = if make_macos_bundle {
            target_out_dir.as_path()
        } else {
            match pack_mode {
                PackMode::Onefile => final_output.parent().unwrap_or(&args.out_dir),
                PackMode::Onedir => final_output.as_path(),
            }
        };
        for bin in &args.extra_bins {
            let fname = bin
                .file_name()
                .with_context(|| format!("invalid --extra-bin path: {}", bin.display()))?;
            let dst = bin_parent.join(fname);
            fs::copy(bin, &dst).with_context(|| {
                format!(
                    "failed to copy --extra-bin {} -> {}",
                    bin.display(),
                    dst.display()
                )
            })?;
            #[cfg(unix)]
            fast_onepack_archive::set_executable_bit(&dst)?;
            copied_extra_bins.push(dst);
        }
    }

    let signed_exe = if sign_opts.is_requested() {
        let exe_to_sign = match pack_mode {
            PackMode::Onefile => final_output.clone(),
            PackMode::Onedir => final_output.join(&exe_name),
        };
        win_sign::sign_windows_binary(&exe_to_sign, &sign_opts)?;
        Some(exe_to_sign)
    } else {
        None
    };

    if let Some(identity) = args.codesign.as_deref() {
        macos_bundle::codesign_bundle(&final_output, identity, args.entitlements.as_deref())?;
    }

    let dmg_output = if args.dmg {
        let dmg_path = args.out_dir.join(format!("{app_name}.dmg"));
        macos_bundle::create_dmg(&final_output, &dmg_path, &app_name)?;
        Some(dmg_path)
    } else {
        None
    };

    if let Some(profile) = args.notarize_profile.as_deref() {
        let artifact = dmg_output.as_deref().unwrap_or(final_output.as_path());
        macos_bundle::notarize_path(artifact, profile)?;
    }

    let (bundle_exec_rels, bundle_symlinks) = if pack_mode == PackMode::Onedir {
        collect_onedir_posix_metadata(&analysis.assets, &runtime)
    } else {
        (BTreeSet::new(), BTreeMap::new())
    };
    let extra_onefile_bins: Vec<(String, PathBuf)> =
        if pack_mode == PackMode::Onefile && !make_macos_bundle {
            copied_extra_bins
                .iter()
                .filter_map(|p| {
                    let name = p.file_name()?.to_str()?.to_string();
                    Some((name, p.clone()))
                })
                .collect()
        } else {
            Vec::new()
        };

    let tar_gz_output = if args.tar_gz {
        let (tar_path, tar_root_name) = if make_macos_bundle {
            (
                args.out_dir.join(format!("{app_name}.app.tar.gz")),
                format!("{app_name}.app"),
            )
        } else {
            (
                args.out_dir.join(format!("{app_name}.tar.gz")),
                exe_name.clone(),
            )
        };
        let mut exec_paths = BTreeSet::new();
        let mut symlinks = BTreeMap::new();
        let bin_rel_prefix = if make_macos_bundle {
            format!("{tar_root_name}/Contents/MacOS")
        } else {
            tar_root_name.clone()
        };
        if pack_mode == PackMode::Onefile && !make_macos_bundle {
            exec_paths.insert(tar_root_name.clone());
        } else {
            exec_paths.insert(format!("{bin_rel_prefix}/{exe_name}"));
        }
        for bin_dst in &copied_extra_bins {
            if let Some(fname) = bin_dst.file_name().and_then(|n| n.to_str()) {
                let rel = if pack_mode == PackMode::Onefile && !make_macos_bundle {
                    fname.to_string()
                } else {
                    format!("{bin_rel_prefix}/{fname}")
                };
                exec_paths.insert(rel);
            }
        }
        if pack_mode == PackMode::Onedir {
            for rel in &bundle_exec_rels {
                exec_paths.insert(format!("{bin_rel_prefix}/{rel}"));
            }
            for (rel, link_target) in &bundle_symlinks {
                symlinks.insert(format!("{bin_rel_prefix}/{rel}"), link_target.clone());
            }
        }
        write_output_tar_gz(
            &tar_path,
            &tar_root_name,
            &final_output,
            &extra_onefile_bins,
            &exec_paths,
            &symlinks,
        )?;
        Some(tar_path)
    } else {
        None
    };

    let deb_output = if args.deb {
        let deb_ver = args
            .product_version
            .as_deref()
            .or(args.file_version.as_deref());
        let deb_path = linux_deb::write_deb_package(
            &args.out_dir,
            &linux_deb::DebSpec {
                app_name: &app_name,
                exe_name: &exe_name,
                mode: pack_mode,
                target: &target,
                version: deb_ver,
                description: args.file_description.as_deref(),
                maintainer: args.deb_maintainer.as_deref(),
                depends: args.deb_depends.as_deref(),
                windowed,
                desktop_categories: args.desktop_categories.as_deref(),
                desktop_comment: args.desktop_comment.as_deref(),
                icon_path: args.icon.as_deref(),
                source_path: &final_output,
                extra_onefile_bins: &extra_onefile_bins,
                exec_paths: &bundle_exec_rels,
                symlinks: &bundle_symlinks,
            },
        )?;
        Some(deb_path)
    } else {
        None
    };

    let appimage_output = if args.appimage {
        let appimage_ver = args
            .product_version
            .as_deref()
            .or(args.file_version.as_deref());
        let appimage_path = linux_appimage::write_appimage_package(
            &args.out_dir,
            &linux_appimage::AppImageSpec {
                app_name: &app_name,
                exe_name: &exe_name,
                mode: pack_mode,
                target: &target,
                version: appimage_ver,
                windowed,
                desktop_categories: args.desktop_categories.as_deref(),
                desktop_comment: args.desktop_comment.as_deref(),
                icon_path: args.icon.as_deref(),
                source_path: &final_output,
                extra_onefile_bins: &extra_onefile_bins,
                exec_paths: &bundle_exec_rels,
                symlinks: &bundle_symlinks,
                appimagetool: resolved_appimagetool.as_deref(),
            },
        )?;
        Some(appimage_path)
    } else {
        None
    };

    let d_total = t_total.elapsed();

    let output_bytes = path_size_bytes(&final_output);
    let native_count =
        analysis.assets.iter().filter(|a| a.is_native).count() + vcredist_resolution.bundled.len();

    println!("fast-onepack build succeeded!");
    println!(
        "  output          : {} ({:.2} MiB)",
        final_output.display(),
        output_bytes as f64 / (1024.0 * 1024.0)
    );
    if let Some(tar_path) = &tar_gz_output {
        let tar_bytes = path_size_bytes(tar_path);
        println!(
            "  tar.gz          : {} ({:.2} MiB)",
            tar_path.display(),
            tar_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if let Some(deb_path) = &deb_output {
        let deb_bytes = path_size_bytes(deb_path);
        println!(
            "  deb             : {} ({:.2} MiB)",
            deb_path.display(),
            deb_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if let Some(appimage_path) = &appimage_output {
        let appimage_bytes = path_size_bytes(appimage_path);
        println!(
            "  appimage        : {} ({:.2} MiB)",
            appimage_path.display(),
            appimage_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if let Some(dmg_path) = &dmg_output {
        let dmg_bytes = path_size_bytes(dmg_path);
        println!(
            "  dmg             : {} ({:.2} MiB)",
            dmg_path.display(),
            dmg_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    if let Some(exe) = &signed_exe {
        println!(
            "  signed          : {} (Authenticode SHA-256)",
            exe.display()
        );
    }
    println!("  mode / target   : {:?} / {target}", pack_mode);
    println!(
        "  python runtime  : {} (tag={})",
        runtime.python_version, runtime.release_tag
    );
    println!("  entry           : {:?} {entry_spec}", entry_kind);
    println!(
        "  contents        : {} bytecode modules, {} native libs, {} data files, {} virtual data files",
        analysis.modules.len(),
        native_count,
        disk_data_count,
        virtual_count
    );
    println!(
        "  virtual data    : {} ({} files packed in archive)",
        if args.virtual_data {
            "enabled"
        } else {
            "disabled"
        },
        virtual_count
    );
    if args.small {
        if args.zstd_level == 19 {
            println!("  compression     : zstd level 19 (--small)");
        } else {
            println!("  compression     : zstd level {}", args.zstd_level);
        }
    }
    if stdlib_closure.is_some() {
        println!("  stdlib pruned   : kept {stdlib_kept} / {stdlib_total} modules");
    }
    if !analysis.triggered_rules.is_empty() {
        println!(
            "  triggered rules : {}",
            analysis.triggered_rules.join(", ")
        );
    }
    if !analysis.qt_pruned_summary.is_empty() {
        println!(
            "  qt pruning      : {}",
            analysis.qt_pruned_summary.join("; ")
        );
    }
    if !vcredist_resolution.bundled.is_empty() {
        let names: Vec<&str> = vcredist_resolution
            .bundled
            .iter()
            .map(|(n, _)| n.as_str())
            .collect();
        println!("  vcredist        : bundled {}", names.join(", "));
    } else if !args.bundle_vcredist && !vcredist_resolution.missing.is_empty() {
        println!(
            "  vcredist        : skipped (--no-bundle-vcredist; missing {})",
            vcredist_resolution.missing.join(", ")
        );
    }
    if let Some((ver, ref owner)) = max_glibc {
        println!(
            "  glibc max       : {} ({owner})",
            format_glibc_version(ver)
        );
    }
    println!(
        "  timings         : runtime={:.2}s analyze={:.2}s compile={:.2}s pack={:.2}s total={:.2}s",
        d_rt.as_secs_f64(),
        d_an.as_secs_f64(),
        d_cc.as_secs_f64(),
        d_pack.as_secs_f64(),
        d_total.as_secs_f64()
    );
    if args.bundle_vcredist && !vcredist_resolution.missing.is_empty() {
        eprintln!(
            "[fast-onepack] warning: missing VC++ redistributable DLL(s) for target {target}: {} (install VC++ 2015-2022 Redistributable on target hosts or copy DLLs beside the app)",
            vcredist_resolution.missing.join(", ")
        );
    }
    if let Some((ver, ref owner)) = max_glibc
        && ver > GLIBC_WARN_BASELINE
    {
        eprintln!(
            "[fast-onepack] warning: {owner} requires {} (> GLIBC_2.28); binary may not run on older Linux distros (RHEL 8/CentOS 8/Debian 10=2.28, Debian 11=2.31, Ubuntu 22.04=2.35, Ubuntu 24.04=2.39)",
            format_glibc_version(ver)
        );
    }
    if !analysis.unresolved_native_deps.is_empty() {
        let preview: Vec<String> = analysis
            .unresolved_native_deps
            .iter()
            .take(8)
            .map(|(o, d)| format!("{o} -> {d}"))
            .collect();
        eprintln!(
            "[fast-onepack] note: {} non-system native dep(s) not inside site-packages (may live in OS/runtime): {}",
            analysis.unresolved_native_deps.len(),
            preview.join(", ")
        );
    }

    if !is_windows && cfg!(windows) && !args.tar_gz && !args.deb {
        eprintln!(
            "[fast-onepack] note: NTFS does not store POSIX executable bits; run `chmod +x` on the target OS (or pass --tar-gz / --deb to emit outputs with 0755 permissions)"
        );
    }

    if args.verify {
        if target != host {
            eprintln!(
                "[fast-onepack] warning: cannot execute {target} binary on {host}; skipping --verify"
            );
        } else {
            let verify_exe = match (make_macos_bundle, pack_mode) {
                (true, _) => target_out_dir.join(&exe_name),
                (false, PackMode::Onefile) => final_output.clone(),
                (false, PackMode::Onedir) => final_output.join(&exe_name),
            };
            verify_built_executable(&verify_exe)?;
            println!("[fast-onepack] verify passed");
        }
    }

    Ok(())
}

const GLIBC_WARN_BASELINE: (u32, u32, u32) = (2, 28, 0);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(30);
const VERIFY_OK_MARKER: &str = "[fast-onepack-verify] ok:";

#[derive(Debug, Default)]
struct VcredistResolution {
    bundled: Vec<(String, PathBuf)>,
    missing: Vec<String>,
}

fn lower_basename(rel_or_name: &str) -> Option<String> {
    let norm = rel_or_name.replace('\\', "/");
    norm.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
}

fn collect_present_dll_names(
    runtime_root: &Path,
    assets: &[fast_onepack_analyzer::SiteAssetFile],
    extra_data: &[AddDataItem],
) -> BTreeSet<String> {
    let mut present = BTreeSet::new();
    for dir in [runtime_root.to_path_buf(), runtime_root.join("DLLs")] {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file())
                    && let Some(name) = entry.file_name().to_str()
                {
                    present.insert(name.to_ascii_lowercase());
                }
            }
        }
    }
    for asset in assets {
        if let Some(name) = lower_basename(&asset.rel_path) {
            present.insert(name);
        }
    }
    for item in extra_data {
        if let Some(name) = lower_basename(&item.rel_path) {
            present.insert(name);
        }
    }
    present
}

#[cfg(windows)]
pub(crate) fn windows_system32_dir() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let sys32 = root.join("System32");
    sys32.is_dir().then_some(sys32)
}

#[cfg(not(windows))]
pub(crate) fn windows_system32_dir() -> Option<PathBuf> {
    None
}

fn resolve_vcredist_fallbacks(
    required_dlls: &BTreeSet<String>,
    present_dlls: &BTreeSet<String>,
    search_dirs: &[PathBuf],
    system_dir: Option<&Path>,
    bundle_enabled: bool,
) -> VcredistResolution {
    let mut result = VcredistResolution::default();
    let mut queue: VecDeque<String> = required_dlls
        .iter()
        .map(|d| d.to_ascii_lowercase())
        .collect();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if !bundle_enabled {
        for dll in queue {
            if !present_dlls.contains(&dll) && seen.insert(dll.clone()) {
                result.missing.push(dll);
            }
        }
        result.missing.sort();
        return result;
    }

    let mut indexed_search: Option<BTreeMap<String, PathBuf>> = None;
    let mut bundled_map: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut missing_set: BTreeSet<String> = BTreeSet::new();

    while let Some(dll) = queue.pop_front() {
        if !seen.insert(dll.clone()) || present_dlls.contains(&dll) {
            continue;
        }
        let search_index = indexed_search.get_or_insert_with(|| {
            let mut map = BTreeMap::new();
            for dir in search_dirs {
                for entry in walkdir::WalkDir::new(dir)
                    .follow_links(false)
                    .into_iter()
                    .flatten()
                {
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    if let Some(name) = entry.file_name().to_str() {
                        let lower = name.to_ascii_lowercase();
                        if fast_onepack_analyzer::native::is_vcredist_dll(&lower) {
                            map.entry(lower)
                                .or_insert_with(|| entry.path().to_path_buf());
                        }
                    }
                }
            }
            map
        });

        let found = search_index.get(&dll).cloned().or_else(|| {
            system_dir.and_then(|dir| {
                let candidate = dir.join(&dll);
                if candidate.is_file() {
                    return Some(candidate);
                }
                if let Ok(entries) = fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        if entry.file_type().is_ok_and(|t| t.is_file())
                            && entry
                                .file_name()
                                .to_str()
                                .is_some_and(|n| n.eq_ignore_ascii_case(&dll))
                        {
                            return Some(entry.path());
                        }
                    }
                }
                None
            })
        });

        if let Some(src_path) = found {
            for transitive in list_vcredist_deps(&src_path) {
                if !seen.contains(&transitive) && !present_dlls.contains(&transitive) {
                    queue.push_back(transitive);
                }
            }
            bundled_map.insert(dll, src_path);
        } else {
            missing_set.insert(dll);
        }
    }

    result.bundled = bundled_map.into_iter().collect();
    result.missing = missing_set.into_iter().collect();
    result
}

fn format_glibc_version(v: (u32, u32, u32)) -> String {
    if v.2 == 0 {
        format!("GLIBC_{}.{}", v.0, v.1)
    } else {
        format!("GLIBC_{}.{}.{}", v.0, v.1, v.2)
    }
}

fn scan_max_glibc_version(
    assets: &[fast_onepack_analyzer::SiteAssetFile],
) -> Option<((u32, u32, u32), String)> {
    let mut best: Option<((u32, u32, u32), String)> = None;
    for asset in assets.iter().filter(|a| a.is_native) {
        if let Some(ver) = max_glibc_version(&asset.source_path) {
            let replace = match &best {
                None => true,
                Some((cur, cur_owner)) => {
                    ver > *cur || (ver == *cur && asset.rel_path < *cur_owner)
                }
            };
            if replace {
                best = Some((ver, asset.rel_path.clone()));
            }
        }
    }
    best
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn verify_built_executable(exe_path: &Path) -> Result<()> {
    let cache_dir = std::env::temp_dir().join(format!(
        "fast-onepack-verify-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&cache_dir)
        .with_context(|| format!("failed to create temp verify cache {}", cache_dir.display()))?;
    let _guard = TempDirGuard(cache_dir.clone());

    let mut child = Command::new(exe_path)
        .env("FAST_ONEPACK_VERIFY", "1")
        .env("FAST_ONEPACK_CACHE_DIR", &cache_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {} for --verify", exe_path.display()))?;

    let stdout_handle = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr_handle = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let start = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .context("failed waiting for --verify process")?
        {
            break Some(status);
        }
        if start.elapsed() >= VERIFY_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);

    let (success, status_desc) = match status {
        Some(s) => (Some(s.success()), s.to_string()),
        None => (None, String::new()),
    };
    check_verify_output(exe_path, success, &status_desc, &stdout, &stderr)
}

fn check_verify_output(
    exe_path: &Path,
    success: Option<bool>,
    status_desc: &str,
    stdout: &str,
    stderr: &str,
) -> Result<()> {
    match success {
        Some(true) => {
            if stdout
                .lines()
                .any(|line| line.trim_start().starts_with(VERIFY_OK_MARKER))
            {
                Ok(())
            } else {
                bail!(
                    "--verify exited 0 without '{VERIFY_OK_MARKER}' marker for {}\nstdout:\n{}\nstderr:\n{}",
                    exe_path.display(),
                    stdout.trim_end(),
                    stderr.trim_end()
                )
            }
        }
        Some(false) => bail!(
            "--verify failed with {status_desc} for {}\nstdout:\n{}\nstderr:\n{}",
            exe_path.display(),
            stdout.trim_end(),
            stderr.trim_end()
        ),
        None => bail!(
            "--verify timed out after {}s for {}\nstdout:\n{}\nstderr:\n{}",
            VERIFY_TIMEOUT.as_secs(),
            exe_path.display(),
            stdout.trim_end(),
            stderr.trim_end()
        ),
    }
}

fn compile_modules_batch(python_exe: &Path, modules: &[PythonModuleFile]) -> Result<Vec<Vec<u8>>> {
    if modules.is_empty() {
        return Ok(Vec::new());
    }
    let stage_dir = std::env::temp_dir().join(format!("fast-onepack-pyc-{}", std::process::id()));
    if stage_dir.exists() {
        let _ = fs::remove_dir_all(&stage_dir);
    }
    fs::create_dir_all(&stage_dir)?;

    let job_list_path = stage_dir.join("jobs.json");
    let jobs: Vec<serde_json::Value> = modules
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            serde_json::json!({
                "idx": idx,
                "src": m.source_path.to_string_lossy(),
                "dfile": m.rel_py_path,
                "out": stage_dir.join(format!("{idx}.pyc")).to_string_lossy(),
            })
        })
        .collect();
    fs::write(&job_list_path, serde_json::to_vec(&jobs)?)?;

    let py_script = r#"
import importlib._bootstrap_external as be
import json, os, sys
from concurrent.futures import ThreadPoolExecutor

with open(sys.argv[1], "r", encoding="utf-8") as _jf:
    jobs = json.load(_jf)

def compile_one(job):
    with open(job["src"], "rb") as f:
        src = f.read()
    code = compile(src, job["dfile"], "exec", dont_inherit=True, optimize=0)
    st = os.stat(job["src"])
    data = be._code_to_timestamp_pyc(code, int(st.st_mtime), st.st_size)
    with open(job["out"], "wb") as out:
        out.write(data)

with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 4)) as ex:
    list(ex.map(compile_one, jobs))
"#;

    let child = Command::new(python_exe)
        .arg("-I")
        .arg("-c")
        .arg(py_script)
        .arg(&job_list_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn python compiler {}", python_exe.display()))?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = fs::remove_dir_all(&stage_dir);
        bail!("bytecode compilation failed:\n{stderr}");
    }

    let mut results = Vec::with_capacity(modules.len());
    for idx in 0..modules.len() {
        let pyc_path = stage_dir.join(format!("{idx}.pyc"));
        let bytes = fs::read(&pyc_path)
            .with_context(|| format!("missing compiled pyc {}", pyc_path.display()))?;
        results.push(bytes);
    }
    let _ = std::io::stdout().flush();
    let _ = fs::remove_dir_all(&stage_dir);
    Ok(results)
}

fn build_version_info(
    args: &config::ResolvedBuildArgs,
    app_name: &str,
    exe_name: &str,
) -> win_res::VersionInfo {
    let any_explicit = args.file_version.is_some()
        || args.product_version.is_some()
        || args.file_description.is_some()
        || args.company_name.is_some()
        || args.product_name.is_some()
        || args.legal_copyright.is_some();
    if !any_explicit {
        return win_res::VersionInfo::default();
    }
    let file_ver = args
        .file_version
        .clone()
        .or_else(|| args.product_version.clone())
        .unwrap_or_else(|| "0.1.0.0".to_string());
    let prod_ver = args
        .product_version
        .clone()
        .unwrap_or_else(|| file_ver.clone());
    win_res::VersionInfo {
        file_version: file_ver,
        product_version: prod_ver,
        file_description: args
            .file_description
            .clone()
            .unwrap_or_else(|| app_name.to_string()),
        company_name: args.company_name.clone().unwrap_or_default(),
        product_name: args
            .product_name
            .clone()
            .unwrap_or_else(|| app_name.to_string()),
        internal_name: app_name.to_string(),
        original_filename: exe_name.to_string(),
        legal_copyright: args.legal_copyright.clone().unwrap_or_default(),
    }
}

fn resolve_entry_kind(explicit: Option<CliEntryKind>, entry_spec: Option<&str>) -> CliEntryKind {
    if let Some(kind) = explicit {
        return kind;
    }
    if entry_spec.is_some_and(|s| s.contains(':')) {
        CliEntryKind::Asgi
    } else {
        CliEntryKind::Script
    }
}

struct AddDataItem {
    source_path: PathBuf,
    rel_path: String,
}

fn normalize_add_data_dest(dest: &str) -> Result<(String, bool)> {
    let raw = dest.trim();
    if raw.is_empty() {
        bail!("--add-data destination must not be empty");
    }
    let trailing_sep = raw.ends_with('/') || raw.ends_with('\\');
    let slashed = raw.replace('\\', "/");
    if slashed.starts_with('/')
        || (slashed.len() >= 2
            && slashed.as_bytes()[1] == b':'
            && slashed.as_bytes()[0].is_ascii_alphabetic())
    {
        bail!("--add-data destination must be a relative path: {dest}");
    }
    let mut parts = Vec::new();
    for seg in slashed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            bail!("--add-data destination must not contain '..': {dest}");
        }
        parts.push(seg);
    }
    Ok((parts.join("/"), trailing_sep))
}

fn collect_add_data_entries(specs: &[String]) -> Result<Vec<AddDataItem>> {
    let mut map = std::collections::BTreeMap::<String, PathBuf>::new();
    for spec in specs {
        let Some((src_raw, dest_raw)) = spec.rsplit_once('=') else {
            bail!("invalid --add-data '{spec}': expected SRC=DEST");
        };
        let src = PathBuf::from(src_raw.trim());
        if !src.exists() {
            bail!("--add-data source not found: {}", src.display());
        }
        let (dest_norm, trailing_sep) = normalize_add_data_dest(dest_raw)?;
        if src.is_file() {
            let rel = if dest_norm.is_empty() || trailing_sep {
                let fname = src
                    .file_name()
                    .and_then(|n| n.to_str())
                    .with_context(|| format!("invalid --add-data file name: {}", src.display()))?;
                if dest_norm.is_empty() {
                    fname.to_string()
                } else {
                    format!("{dest_norm}/{fname}")
                }
            } else {
                dest_norm
            };
            map.insert(rel, src);
        } else if src.is_dir() {
            for entry in walkdir::WalkDir::new(&src).follow_links(false) {
                let entry = entry.with_context(|| {
                    format!("failed to walk --add-data directory {}", src.display())
                })?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let p = entry.path();
                let Ok(sub) = p.strip_prefix(&src) else {
                    continue;
                };
                let sub_slash = sub.to_string_lossy().replace('\\', "/");
                if sub_slash.starts_with("__pycache__/") || sub_slash.contains("/__pycache__/") {
                    continue;
                }
                let rel = if dest_norm.is_empty() {
                    sub_slash
                } else {
                    format!("{dest_norm}/{sub_slash}")
                };
                map.insert(rel, p.to_path_buf());
            }
        }
    }
    Ok(map
        .into_iter()
        .map(|(rel_path, source_path)| AddDataItem {
            source_path,
            rel_path,
        })
        .collect())
}

fn resolve_compiler_python(
    target: &str,
    host: &str,
    runtime: &ResolvedRuntime,
    venv_dir: Option<&Path>,
    skip_checksum: bool,
) -> Result<PathBuf> {
    if target == host {
        return Ok(runtime.python_exe());
    }
    let wanted = runtime.major_minor();

    // 1. Explicit `--venv` python (verify exact major.minor + free-threaded ABI matches target runtime).
    if let Some(venv_py) = venv_dir.and_then(find_venv_python_exe) {
        let found = probe_python_major_minor(&venv_py).with_context(|| {
            format!(
                "failed to probe Python version of --venv interpreter {}",
                venv_py.display()
            )
        })?;
        if found != wanted {
            bail!(
                "--venv interpreter {} is Python {found}, but target runtime requires Python {wanted}",
                venv_py.display()
            );
        }
        eprintln!(
            "[fast-onepack] cross-target build ({target} on {host}): compiling bytecode with venv python {}",
            venv_py.display()
        );
        return Ok(venv_py);
    }

    // 2. Cached host python-build-standalone runtime matching `major.minor(+t)`.
    let host_cache = runtime_cache_dir().join(host);
    if let Some(cached) = find_cached_runtime(&host_cache, &wanted, None, host) {
        let py = cached.python_exe();
        eprintln!(
            "[fast-onepack] cross-target build ({target} on {host}): compiling bytecode with cached host runtime {}",
            py.display()
        );
        return Ok(py);
    }

    // 3. Host interpreter discovered via `uv python find --no-project <wanted>` (verify ABI).
    if let Ok(out) = Command::new("uv")
        .args(["python", "find", "--no-project", &wanted])
        .output()
        && out.status.success()
    {
        let cand_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !cand_str.is_empty() {
            let cand = PathBuf::from(cand_str);
            if cand.is_file() && probe_python_major_minor(&cand).as_deref() == Some(wanted.as_str())
            {
                eprintln!(
                    "[fast-onepack] cross-target build ({target} on {host}): compiling bytecode with host python {}",
                    cand.display()
                );
                return Ok(cand);
            }
        }
    }

    // 4. Auto-fetch host python-build-standalone runtime matching `wanted`.
    eprintln!(
        "[fast-onepack] cross-target build ({target} on {host}): fetching host Python {wanted} runtime for bytecode compilation"
    );
    let host_rt = ensure_runtime(&FetchOptions {
        python_version: wanted,
        target: host.to_string(),
        release_tag: None,
        local_tarball: None,
        skip_checksum,
    })
    .context(
        "failed to auto-fetch host python-build-standalone runtime for bytecode compilation",
    )?;
    Ok(host_rt.python_exe())
}

fn uv_python_platform(target: &str, manylinux: &str) -> Result<String> {
    let ml = manylinux.trim().trim_start_matches("manylinux_");
    match target {
        "x86_64-unknown-linux-gnu" => {
            if ml.is_empty() || !ml.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
                bail!("invalid --manylinux value '{manylinux}' (expected e.g. 2_17 or 2_28)");
            }
            Ok(format!("x86_64-manylinux_{ml}"))
        }
        "aarch64-unknown-linux-gnu" => {
            if ml.is_empty() || !ml.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
                bail!("invalid --manylinux value '{manylinux}' (expected e.g. 2_17 or 2_28)");
            }
            Ok(format!("aarch64-manylinux_{ml}"))
        }
        "x86_64-unknown-linux-musl" => Ok("x86_64-unknown-linux-musl".to_string()),
        "aarch64-unknown-linux-musl" => Ok("aarch64-unknown-linux-musl".to_string()),
        "aarch64-apple-darwin" => Ok("aarch64-apple-darwin".to_string()),
        "x86_64-apple-darwin" => Ok("x86_64-apple-darwin".to_string()),
        "x86_64-pc-windows-msvc" => Ok("x86_64-pc-windows-msvc".to_string()),
        "aarch64-pc-windows-msvc" => Ok("aarch64-pc-windows-msvc".to_string()),
        _ => bail!("unsupported target triple for uv wheel staging: {target}"),
    }
}

fn compute_uv_cache_key(
    target: &str,
    py_major_minor: &str,
    manylinux: &str,
    index_url: Option<&str>,
    req_contents: &[(String, String)],
    deps: &[String],
) -> String {
    let mut hasher = Sha256::new();
    let feed = |h: &mut Sha256, label: &str, val: &str| {
        h.update(label.as_bytes());
        h.update([0]);
        h.update((val.len() as u64).to_le_bytes());
        h.update(val.as_bytes());
        h.update([0xff]);
    };
    feed(&mut hasher, "target", target);
    feed(&mut hasher, "python", py_major_minor);
    feed(&mut hasher, "manylinux", manylinux.trim());
    feed(&mut hasher, "index_url", index_url.unwrap_or(""));

    let mut reqs_sorted: Vec<(&str, &str)> = req_contents
        .iter()
        .map(|(name, body)| (name.as_str(), body.as_str()))
        .collect();
    reqs_sorted.sort();
    for (name, body) in reqs_sorted {
        feed(&mut hasher, "req_name", name);
        feed(&mut hasher, "req_body", body);
    }

    let mut deps_sorted: Vec<&str> = deps.iter().map(|s| s.trim()).collect();
    deps_sorted.sort();
    for dep in deps_sorted {
        feed(&mut hasher, "dep", dep);
    }
    let hex_full = hex::encode(hasher.finalize());
    hex_full[..24].to_string()
}

fn stage_uv_wheels(
    target: &str,
    runtime: &ResolvedRuntime,
    compiler_python: &Path,
    manylinux: &str,
    index_url: Option<&str>,
    requirements: &[PathBuf],
    dependencies: &[String],
) -> Result<PathBuf> {
    let platform_tag = uv_python_platform(target, manylinux)?;
    let py_major_minor = runtime.major_minor();
    let is_ft = split_python_version_abi(&py_major_minor).1 == "t";

    let mut req_contents = Vec::with_capacity(requirements.len());
    for req_path in requirements {
        if !req_path.is_file() {
            bail!("requirements file not found: {}", req_path.display());
        }
        let raw = fs::read_to_string(req_path)
            .with_context(|| format!("failed to read requirements file {}", req_path.display()))?;
        let normalized = raw.replace("\r\n", "\n");
        let name = req_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("requirements.txt")
            .to_string();
        req_contents.push((name, normalized));
    }

    let cache_key = compute_uv_cache_key(
        target,
        &py_major_minor,
        manylinux,
        index_url,
        &req_contents,
        dependencies,
    );
    let stage_root = default_cache_root().join("xplat-site").join(&cache_key);
    let site_dir = stage_root.join("site-packages");
    let stamp_file = stage_root.join(".stamp");
    if stamp_file.is_file() && site_dir.is_dir() {
        eprintln!(
            "[fast-onepack] reusing cached uv wheels ({platform_tag}, py{py_major_minor}): {}",
            site_dir.display()
        );
        return Ok(site_dir);
    }

    if stage_root.exists() {
        let _ = fs::remove_dir_all(&stage_root);
    }
    fs::create_dir_all(&site_dir)
        .with_context(|| format!("failed to create uv staging dir {}", site_dir.display()))?;

    let mut cmd = Command::new("uv");
    cmd.args(["pip", "install", "--target"])
        .arg(&site_dir)
        .args(["--python-platform", &platform_tag]);
    if is_ft {
        // `uv` rejects `--python-version 3.14t`; pass the matching free-threaded interpreter directly.
        cmd.arg("--python").arg(compiler_python);
    } else {
        cmd.args(["--python-version", &py_major_minor]);
    }
    cmd.args(["--only-binary", ":all:", "--link-mode=copy"]);
    if let Some(url) = index_url.filter(|s| !s.trim().is_empty()) {
        cmd.args(["--index-url", url.trim()]);
    }
    for req_path in requirements {
        cmd.arg("-r").arg(req_path);
    }
    for dep in dependencies {
        cmd.arg(dep);
    }

    eprintln!(
        "[fast-onepack] staging wheels via uv ({platform_tag}, py{py_major_minor}) -> {}",
        site_dir.display()
    );
    let output = match cmd.output() {
        Ok(o) => o,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = fs::remove_dir_all(&stage_root);
            bail!(
                "`uv` executable not found in PATH; install uv (https://docs.astral.sh/uv/) or pass an existing --venv"
            );
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&stage_root);
            return Err(err).context("failed to run `uv pip install`");
        }
    };

    if !output.status.success() {
        let _ = fs::remove_dir_all(&stage_root);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lower = stderr.to_ascii_lowercase();
        let hint = if stderr_lower.contains("source distribution")
            || stderr_lower.contains("no wheels")
        {
            "\nhint: cross-platform staging uses --only-binary :all:; sdist-only packages cannot be compiled across platforms."
        } else if is_ft && stderr_lower.contains("free-threaded") {
            "\nhint: one or more dependencies do not publish free-threaded wheels for this Python version/platform."
        } else {
            ""
        };
        bail!(
            "uv pip install failed for {platform_tag} (py{py_major_minor}):\n{}{hint}",
            stderr.trim_end()
        );
    }

    fs::write(&stamp_file, b"ok")?;
    Ok(site_dir)
}

fn validate_stub_binary(path: &Path, target: &str) -> Result<()> {
    let bytes =
        fs::read(path).with_context(|| format!("failed to read stub binary {}", path.display()))?;
    let obj = goblin::Object::parse(&bytes).with_context(|| {
        format!(
            "explicit --stub-path {} is not a recognized PE/ELF/Mach-O executable",
            path.display()
        )
    })?;
    let matches = match (target, &obj) {
        ("x86_64-pc-windows-msvc", goblin::Object::PE(pe)) => {
            pe.header.coff_header.machine == goblin::pe::header::COFF_MACHINE_X86_64
        }
        ("aarch64-pc-windows-msvc", goblin::Object::PE(pe)) => {
            pe.header.coff_header.machine == goblin::pe::header::COFF_MACHINE_ARM64
        }
        ("x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl", goblin::Object::Elf(elf)) => {
            elf.header.e_machine == goblin::elf::header::EM_X86_64
        }
        ("aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl", goblin::Object::Elf(elf)) => {
            elf.header.e_machine == goblin::elf::header::EM_AARCH64
        }
        ("aarch64-apple-darwin", goblin::Object::Mach(goblin::mach::Mach::Binary(m))) => {
            m.header.cputype == goblin::mach::cputype::CPU_TYPE_ARM64
        }
        ("aarch64-apple-darwin", goblin::Object::Mach(goblin::mach::Mach::Fat(fat))) => fat
            .iter_arches()
            .flatten()
            .any(|a| a.cputype() == goblin::mach::cputype::CPU_TYPE_ARM64),
        ("x86_64-apple-darwin", goblin::Object::Mach(goblin::mach::Mach::Binary(m))) => {
            m.header.cputype == goblin::mach::cputype::CPU_TYPE_X86_64
        }
        ("x86_64-apple-darwin", goblin::Object::Mach(goblin::mach::Mach::Fat(fat))) => fat
            .iter_arches()
            .flatten()
            .any(|a| a.cputype() == goblin::mach::cputype::CPU_TYPE_X86_64),
        _ => false,
    };
    if !matches {
        let actual = describe_binary_object(&obj);
        bail!(
            "stub binary {} ({actual}) does not match target '{target}'",
            path.display()
        );
    }
    if target.ends_with("-musl")
        && let goblin::Object::Elf(elf) = &obj
        && !elf.program_headers.is_empty()
    {
        match elf.interpreter {
            Some(interp) if interp.contains("ld-musl-") => {}
            Some(interp) => bail!(
                "stub binary {} uses ELF interpreter '{interp}', not musl ('ld-musl-*'); \
                 rebuild fast-onepack-stub for '{target}' with RUSTFLAGS=\"-C target-feature=-crt-static\"",
                path.display()
            ),
            None => bail!(
                "stub binary {} appears to be statically linked (missing PT_INTERP); \
                 fast-onepack requires a dynamically linked musl stub (rebuild with RUSTFLAGS=\"-C target-feature=-crt-static\")",
                path.display()
            ),
        }
    }
    Ok(())
}

fn describe_binary_object(obj: &goblin::Object<'_>) -> String {
    match obj {
        goblin::Object::PE(pe) => format!("PE machine=0x{:x}", pe.header.coff_header.machine),
        goblin::Object::Elf(elf) => format!("ELF e_machine={}", elf.header.e_machine),
        goblin::Object::Mach(goblin::mach::Mach::Binary(m)) => {
            format!("Mach-O cputype=0x{:x}", m.header.cputype)
        }
        goblin::Object::Mach(goblin::mach::Mach::Fat(_)) => "Mach-O universal fat".to_string(),
        _ => "unknown binary format".to_string(),
    }
}

fn find_adjacent_stub(dir: &Path, target: &str, host: &str, windowed: bool) -> Option<PathBuf> {
    let suffixed = if is_windows_target(target) {
        if windowed {
            format!("fast-onepack-stubw-{target}.exe")
        } else {
            format!("fast-onepack-stub-{target}.exe")
        }
    } else {
        format!("fast-onepack-stub-{target}")
    };
    let candidate = dir.join(suffixed);
    if candidate.is_file() {
        return Some(candidate);
    }
    if target == host {
        let plain = dir.join(stub_binary_name(target, windowed));
        if plain.is_file() {
            return Some(plain);
        }
    }
    None
}

fn locate_stub(
    explicit: Option<&Path>,
    target: &str,
    host: &str,
    windowed: bool,
    stub_version: &str,
) -> Result<PathBuf> {
    // 1. Explicit `--stub-path` / `--stub` (validated against target format & arch).
    if let Some(p) = explicit {
        if !p.is_file() {
            bail!("explicit --stub-path not found: {}", p.display());
        }
        validate_stub_binary(p, target)?;
        return Ok(p.to_path_buf());
    }

    // 2. Adjacent target-suffixed stub, or plain sibling stub ONLY when `target == host`.
    let current = std::env::current_exe()?;
    if let Some(dir) = current.parent()
        && let Some(found) = find_adjacent_stub(dir, target, host, windowed)
    {
        return Ok(found);
    }

    // 3. Download/cache target stub from GitHub Releases.
    match ensure_stub(stub_version, target, windowed) {
        Ok(p) => Ok(p),
        Err(err) => bail!(
            "could not locate stub for {target} (tried adjacent stubs and GitHub release {stub_version}): {err}\n\
             hint: pass --stub-path <path-to-stub> or --stub-version <release-tag> (e.g. v0.4.1)"
        ),
    }
}

fn collect_onedir_posix_metadata(
    assets: &[fast_onepack_analyzer::SiteAssetFile],
    runtime: &ResolvedRuntime,
) -> (BTreeSet<String>, BTreeMap<String, String>) {
    let mut exec_paths = BTreeSet::new();
    let mut symlinks = BTreeMap::new();
    for asset in assets {
        if asset.executable {
            exec_paths.insert(format!("_internal/site/{}", asset.rel_path));
        }
    }
    if let Some(modes) = read_runtime_modes(runtime) {
        for rel in modes {
            exec_paths.insert(format!("_internal/runtime/{rel}"));
        }
    }
    for (rel, link_target) in read_runtime_symlinks(runtime) {
        symlinks.insert(format!("_internal/runtime/{rel}"), link_target);
    }
    (exec_paths, symlinks)
}

fn write_output_tar_gz(
    tar_gz_path: &Path,
    root_name: &str,
    source_path: &Path,
    extra_onefile_bins: &[(String, PathBuf)],
    exec_paths: &BTreeSet<String>,
    symlinks: &BTreeMap<String, String>,
) -> Result<()> {
    if let Some(parent) = tar_gz_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::create(tar_gz_path)
        .with_context(|| format!("failed to create {}", tar_gz_path.display()))?;
    let enc = GzEncoder::new(
        std::io::BufWriter::with_capacity(1 << 20, file),
        Compression::default(),
    );
    let mut builder = tar::Builder::new(enc);

    if source_path.is_file() {
        append_tar_file(&mut builder, root_name, source_path, 0o755)?;
        for (name, p) in extra_onefile_bins {
            append_tar_file(&mut builder, name, p, 0o755)?;
        }
    } else if source_path.is_dir() {
        let mut emitted = BTreeSet::new();
        for entry in walkdir::WalkDir::new(source_path).follow_links(false) {
            let entry = entry?;
            let path = entry.path();
            if path == source_path {
                continue;
            }
            let rel_sub = path
                .strip_prefix(source_path)?
                .to_string_lossy()
                .replace('\\', "/");
            let tar_rel = format!("{root_name}/{rel_sub}");
            let ft = entry.file_type();
            if ft.is_dir() {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_entry_type(tar::EntryType::Directory);
                hdr.set_size(0);
                hdr.set_mode(0o755);
                hdr.set_cksum();
                builder.append_data(&mut hdr, &tar_rel, std::io::empty())?;
                continue;
            }
            if ft.is_symlink() {
                let link_target = fs::read_link(path)?.to_string_lossy().replace('\\', "/");
                append_tar_symlink(&mut builder, &tar_rel, &link_target)?;
                emitted.insert(tar_rel);
                continue;
            }
            if symlinks.contains_key(&tar_rel) {
                continue;
            }
            let mode = tar_entry_mode(path, &tar_rel, exec_paths);
            append_tar_file(&mut builder, &tar_rel, path, mode)?;
            emitted.insert(tar_rel);
        }
        for (tar_rel, link_target) in symlinks {
            if emitted.contains(tar_rel) {
                continue;
            }
            append_tar_symlink(&mut builder, tar_rel, link_target)?;
        }
    }

    let enc = builder.into_inner()?;
    enc.finish()?;
    Ok(())
}

fn tar_entry_mode(path: &Path, tar_rel: &str, exec_paths: &BTreeSet<String>) -> u32 {
    if exec_paths.contains(tar_rel) {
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

fn append_tar_file<W: Write>(
    builder: &mut tar::Builder<W>,
    tar_rel: &str,
    src: &Path,
    mode: u32,
) -> Result<()> {
    let mut f = fs::File::open(src)?;
    let len = f.metadata()?.len();
    let mut hdr = tar::Header::new_gnu();
    hdr.set_entry_type(tar::EntryType::Regular);
    hdr.set_size(len);
    hdr.set_mode(mode);
    hdr.set_cksum();
    builder.append_data(&mut hdr, tar_rel, &mut f)?;
    Ok(())
}

fn append_tar_symlink<W: Write>(
    builder: &mut tar::Builder<W>,
    tar_rel: &str,
    link_target: &str,
) -> Result<()> {
    let mut hdr = tar::Header::new_gnu();
    hdr.set_entry_type(tar::EntryType::Symlink);
    hdr.set_size(0);
    hdr.set_mode(0o777);
    hdr.set_cksum();
    builder.append_link(&mut hdr, tar_rel, link_target)?;
    Ok(())
}

fn probe_python_major_minor(py: &Path) -> Option<String> {
    let out = Command::new(py)
        .arg("-c")
        .arg("import sys, sysconfig; ft = 't' if sysconfig.get_config_var('Py_GIL_DISABLED') == 1 else ''; print(f'{sys.version_info[0]}.{sys.version_info[1]}{ft}')")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn detect_venv_python_version(venv_dir: &Path) -> Option<String> {
    let py = find_venv_python_exe(venv_dir)?;
    probe_python_major_minor(&py)
}

pub(crate) fn find_venv_python_exe(venv_dir: &Path) -> Option<PathBuf> {
    let candidates = [
        venv_dir.join("Scripts").join("python.exe"),
        venv_dir.join("bin").join("python3"),
        venv_dir.join("bin").join("python"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn path_size_bytes(path: &Path) -> u64 {
    if path.is_file() {
        return fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    }
    walkdir::WalkDir::new(path)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum()
}

fn compute_runtime_trim_options(
    keep_all_stdlib: bool,
    keep_tix: bool,
    visited_top_levels: &[String],
    visited_modules: &[String],
    stdlib_closure: Option<&BTreeSet<String>>,
) -> RuntimeTrimOptions {
    if keep_all_stdlib {
        return RuntimeTrimOptions::keep_all();
    }
    let has_any = |names: &[&str]| {
        names.iter().any(|&name| {
            visited_top_levels.iter().any(|m| m == name)
                || visited_modules.iter().any(|m| m == name)
                || stdlib_closure.is_some_and(|c| c.contains(name))
        })
    };
    let has_direct = |names: &[&str]| {
        names.iter().any(|&name| {
            visited_top_levels.iter().any(|m| m == name)
                || visited_modules.iter().any(|m| m == name)
        })
    };
    RuntimeTrimOptions {
        keep_sqlite: has_any(&["sqlite3", "_sqlite3", "aiosqlite"]),
        keep_xml: has_any(&["xml", "pyexpat", "_elementtree", "plistlib", "lxml"]),
        keep_tkinter: has_any(&["tkinter", "_tkinter", "turtle", "customtkinter"]),
        keep_tix: keep_tix || has_direct(&["tkinter.tix"]),
        keep_ssl: has_any(&["ssl", "_ssl", "hashlib", "_hashlib"]),
        keep_decimal: has_any(&["decimal", "_decimal"]),
        keep_compression: has_any(&["lzma", "_lzma", "bz2", "_bz2"]),
        keep_unicodedata: has_any(&["unicodedata", "stringprep", "idna", "encodings.idna"]),
        keep_ctypes: has_any(&["ctypes", "_ctypes"]),
    }
}

fn is_virtual_data_asset(rel_path: &str, is_native: bool) -> bool {
    if is_native {
        return false;
    }
    let norm = rel_path.replace('\\', "/");
    let trimmed = norm.trim_start_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    let first_segment = lower.split('/').next().unwrap_or("");
    first_segment.ends_with(".dist-info") || lower.starts_with("tzdata/")
}

fn build_uvicorn_options(workers: u16) -> Vec<String> {
    if workers > 1 {
        vec!["--workers".to_string(), workers.to_string()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_runtime_trim_options_tracks_all_native_ext_flags() {
        let none = compute_runtime_trim_options(
            false,
            false,
            &["fastapi".into(), "pydantic".into()],
            &["fastapi".into(), "pydantic".into()],
            Some(&BTreeSet::from(["encodings.utf_8".to_string()])),
        );
        assert!(!none.keep_sqlite);
        assert!(!none.keep_xml);
        assert!(!none.keep_tkinter);
        assert!(!none.keep_tix);
        assert!(!none.keep_ssl);
        assert!(!none.keep_decimal);
        assert!(!none.keep_compression);
        assert!(!none.keep_unicodedata);
        assert!(!none.keep_ctypes);

        // `encodings.idna` in stdlib closure must retain `unicodedata` so `traceback`, `idna`,
        // non-ASCII `urllib.parse`, and `re` `\N{...}` never fail at runtime.
        let with_idna_closure = compute_runtime_trim_options(
            false,
            false,
            &[],
            &[],
            Some(&BTreeSet::from(["encodings.idna".to_string()])),
        );
        assert!(with_idna_closure.keep_unicodedata);
        assert!(!with_idna_closure.keep_ssl);

        let all_detected = compute_runtime_trim_options(
            false,
            false,
            &[
                "aiosqlite".into(),
                "lxml".into(),
                "customtkinter".into(),
                "idna".into(),
            ],
            &["tkinter.tix".into()],
            Some(&BTreeSet::from([
                "ssl".to_string(),
                "decimal".to_string(),
                "lzma".to_string(),
                "ctypes".to_string(),
            ])),
        );
        assert!(all_detected.keep_sqlite);
        assert!(all_detected.keep_xml);
        assert!(all_detected.keep_tkinter);
        assert!(all_detected.keep_tix);
        assert!(all_detected.keep_ssl);
        assert!(all_detected.keep_decimal);
        assert!(all_detected.keep_compression);
        assert!(all_detected.keep_unicodedata);
        assert!(all_detected.keep_ctypes);

        let tk = compute_runtime_trim_options(
            false,
            true,
            &["tkinter".into()],
            &["tkinter.ttk".into()],
            None,
        );
        assert!(tk.keep_tkinter);
        assert!(tk.keep_tix);
        assert!(!tk.keep_sqlite);
        assert!(!tk.keep_ssl);

        let forced = compute_runtime_trim_options(true, false, &[], &[], None);
        assert!(forced.keep_sqlite);
        assert!(forced.keep_xml);
        assert!(forced.keep_tkinter);
        assert!(forced.keep_tix);
        assert!(forced.keep_ssl);
        assert!(forced.keep_decimal);
        assert!(forced.keep_compression);
        assert!(forced.keep_unicodedata);
        assert!(forced.keep_ctypes);
    }

    #[test]
    fn resolve_entry_kind_auto_detects_asgi_and_script() {
        assert!(matches!(
            resolve_entry_kind(None, Some("app:app")),
            CliEntryKind::Asgi
        ));
        assert!(matches!(
            resolve_entry_kind(None, Some("main")),
            CliEntryKind::Script
        ));
        assert!(matches!(
            resolve_entry_kind(None, None),
            CliEntryKind::Script
        ));
        assert!(matches!(
            resolve_entry_kind(Some(CliEntryKind::Module), Some("pkg:ignored")),
            CliEntryKind::Module
        ));
    }

    #[test]
    fn collect_add_data_entries_handles_files_dirs_and_rejects_traversal() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-data-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("assets/__pycache__")).unwrap();
        let logo = tmp.join("assets/logo.txt");
        let cfg = tmp.join("config.json");
        fs::write(&logo, b"img").unwrap();
        fs::write(tmp.join("assets/__pycache__/ignored.pyc"), b"pyc").unwrap();
        fs::write(&cfg, b"{}").unwrap();

        let items = collect_add_data_entries(&[
            format!("{}=assets", tmp.join("assets").display()),
            format!("{}=cfg/app.json", cfg.display()),
            format!("{}=.", cfg.display()),
        ])
        .unwrap();
        let rels: Vec<&str> = items.iter().map(|i| i.rel_path.as_str()).collect();
        assert_eq!(rels, vec!["assets/logo.txt", "cfg/app.json", "config.json"]);

        assert!(collect_add_data_entries(&[format!("{}=../escape", cfg.display())]).is_err());
        assert!(collect_add_data_entries(&[format!("{}=/abs", cfg.display())]).is_err());
        assert!(collect_add_data_entries(&[format!("{}=C:/abs", cfg.display())]).is_err());
        assert!(collect_add_data_entries(&["missing-no-eq".to_string()]).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_uvicorn_options_sets_workers_only_above_one() {
        assert!(build_uvicorn_options(1).is_empty());
        assert_eq!(build_uvicorn_options(4), vec!["--workers", "4"]);
    }

    #[test]
    fn find_venv_python_exe_checks_windows_and_posix_paths() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-venv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let posix_py = tmp.join("bin").join("python3");
        fs::create_dir_all(posix_py.parent().unwrap()).unwrap();
        fs::write(&posix_py, b"").unwrap();
        assert_eq!(find_venv_python_exe(&tmp), Some(posix_py));

        let win_py = tmp.join("Scripts").join("python.exe");
        fs::create_dir_all(win_py.parent().unwrap()).unwrap();
        fs::write(&win_py, b"").unwrap();
        assert_eq!(find_venv_python_exe(&tmp), Some(win_py));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn path_size_bytes_handles_file_and_directory() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let f1 = tmp.join("a.bin");
        let f2 = tmp.join("b.bin");
        fs::write(&f1, vec![0u8; 100]).unwrap();
        fs::write(&f2, vec![1u8; 50]).unwrap();
        assert_eq!(path_size_bytes(&f1), 100);
        assert_eq!(path_size_bytes(&tmp), 150);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn is_virtual_data_asset_matches_dist_info_and_tzdata_only() {
        assert!(is_virtual_data_asset(
            "fastapi-0.115.0.dist-info/METADATA",
            false
        ));
        assert!(is_virtual_data_asset(
            "FastAPI-0.115.0.DIST-INFO/licenses/LICENSE",
            false
        ));
        assert!(is_virtual_data_asset(
            "tzdata/zoneinfo/Asia/Shanghai",
            false
        ));
        assert!(is_virtual_data_asset("tzdata/zones", false));
        assert!(is_virtual_data_asset("tzdata\\zoneinfo\\UTC", false));

        assert!(!is_virtual_data_asset(
            "fastapi-0.115.0.dist-info/ext.pyd",
            true
        ));
        assert!(!is_virtual_data_asset("tzdata/zoneinfo/native.dll", true));
        assert!(!is_virtual_data_asset("certifi/cacert.pem", false));
        assert!(!is_virtual_data_asset("assets/logo.png", false));
        assert!(!is_virtual_data_asset("tzdata_extra/file.txt", false));
        assert!(!is_virtual_data_asset("pkg/sub.dist-info/METADATA", false));
        assert!(!is_virtual_data_asset("tzdata", false));
    }

    #[test]
    fn resolve_vcredist_fallbacks_skips_present_picks_missing_and_respects_flag() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-vcredist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let site_dir = tmp.join("site-packages");
        let libs_dir = site_dir.join("numpy.libs");
        let sys_dir = tmp.join("System32");
        fs::create_dir_all(&libs_dir).unwrap();
        fs::create_dir_all(&sys_dir).unwrap();

        let msvcp = libs_dir.join("msvcp140.dll");
        let concrt = sys_dir.join("concrt140.dll");
        fs::write(&msvcp, b"fake").unwrap();
        fs::write(&concrt, b"fake").unwrap();

        let required = BTreeSet::from([
            "vcruntime140.dll".to_string(),
            "msvcp140.dll".to_string(),
            "concrt140.dll".to_string(),
            "msvcp140_2.dll".to_string(),
        ]);
        let present = BTreeSet::from(["vcruntime140.dll".to_string()]);

        let res = resolve_vcredist_fallbacks(
            &required,
            &present,
            std::slice::from_ref(&site_dir),
            Some(&sys_dir),
            true,
        );
        assert_eq!(
            res.bundled,
            vec![
                ("concrt140.dll".to_string(), concrt),
                ("msvcp140.dll".to_string(), msvcp),
            ]
        );
        assert_eq!(res.missing, vec!["msvcp140_2.dll".to_string()]);

        let disabled = resolve_vcredist_fallbacks(
            &required,
            &present,
            std::slice::from_ref(&site_dir),
            Some(&sys_dir),
            false,
        );
        assert!(disabled.bundled.is_empty());
        assert_eq!(
            disabled.missing,
            vec![
                "concrt140.dll".to_string(),
                "msvcp140.dll".to_string(),
                "msvcp140_2.dll".to_string(),
            ]
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn format_glibc_version_omits_zero_patch() {
        assert_eq!(format_glibc_version((2, 17, 0)), "GLIBC_2.17");
        assert_eq!(format_glibc_version((2, 28, 0)), "GLIBC_2.28");
        assert_eq!(format_glibc_version((2, 3, 4)), "GLIBC_2.3.4");
    }

    #[test]
    fn check_verify_output_requires_exit_zero_and_ok_marker() {
        let exe = Path::new("app.exe");
        assert!(
            check_verify_output(
                exe,
                Some(true),
                "exit code: 0",
                "[fast-onepack-verify] ok: script app\r\n",
                "",
            )
            .is_ok()
        );
        assert!(
            check_verify_output(
                exe,
                Some(true),
                "exit code: 0",
                "app printed something\n  [fast-onepack-verify] ok: asgi app:app\n",
                "",
            )
            .is_ok()
        );
        let missing = check_verify_output(exe, Some(true), "exit code: 0", "silent exit\n", "");
        assert!(missing.unwrap_err().to_string().contains(VERIFY_OK_MARKER));
        let mid_line = check_verify_output(
            exe,
            Some(true),
            "exit code: 0",
            "log: [fast-onepack-verify] ok: fake\n",
            "",
        );
        assert!(mid_line.is_err());
        let failed = check_verify_output(
            exe,
            Some(false),
            "exit code: 1",
            "[fast-onepack-verify] ok: script app\n",
            "boom",
        );
        assert!(failed.unwrap_err().to_string().contains("exit code: 1"));
        let timed_out = check_verify_output(exe, None, "", "", "");
        assert!(timed_out.unwrap_err().to_string().contains("timed out"));
    }

    #[test]
    fn uv_python_platform_maps_all_supported_targets() {
        assert_eq!(
            uv_python_platform("x86_64-unknown-linux-gnu", "2_28").unwrap(),
            "x86_64-manylinux_2_28"
        );
        assert_eq!(
            uv_python_platform("aarch64-unknown-linux-gnu", "manylinux_2_17").unwrap(),
            "aarch64-manylinux_2_17"
        );
        assert_eq!(
            uv_python_platform("x86_64-unknown-linux-musl", "2_28").unwrap(),
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(
            uv_python_platform("aarch64-unknown-linux-musl", "2_28").unwrap(),
            "aarch64-unknown-linux-musl"
        );
        assert_eq!(
            uv_python_platform("x86_64-unknown-linux-musl", "2.28").unwrap(),
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(
            uv_python_platform("aarch64-apple-darwin", "2_28").unwrap(),
            "aarch64-apple-darwin"
        );
        assert_eq!(
            uv_python_platform("x86_64-apple-darwin", "2_28").unwrap(),
            "x86_64-apple-darwin"
        );
        assert_eq!(
            uv_python_platform("x86_64-pc-windows-msvc", "2_28").unwrap(),
            "x86_64-pc-windows-msvc"
        );
        assert_eq!(
            uv_python_platform("aarch64-pc-windows-msvc", "2_28").unwrap(),
            "aarch64-pc-windows-msvc"
        );
        assert!(uv_python_platform("x86_64-unknown-linux-gnu", "2.28").is_err());
        assert!(uv_python_platform("wasm32-unknown-unknown", "2_28").is_err());
    }

    #[test]
    fn uv_cache_key_changes_with_inputs() {
        let reqs = vec![(
            "requirements.txt".to_string(),
            "fastapi==0.115.0\n".to_string(),
        )];
        let deps = vec!["uvicorn".to_string()];
        let base = compute_uv_cache_key(
            "x86_64-unknown-linux-gnu",
            "3.12",
            "2_28",
            None,
            &reqs,
            &deps,
        );
        assert_eq!(base.len(), 24);
        assert_ne!(
            base,
            compute_uv_cache_key(
                "x86_64-unknown-linux-gnu",
                "3.12",
                "2_28",
                None,
                &[(
                    "requirements.txt".to_string(),
                    "fastapi==0.116.0\n".to_string()
                )],
                &deps,
            )
        );
        assert_ne!(
            base,
            compute_uv_cache_key(
                "x86_64-unknown-linux-gnu",
                "3.12",
                "2_17",
                None,
                &reqs,
                &deps,
            )
        );
        assert_ne!(
            base,
            compute_uv_cache_key(
                "aarch64-unknown-linux-gnu",
                "3.12",
                "2_28",
                None,
                &reqs,
                &deps,
            )
        );
        assert_ne!(
            base,
            compute_uv_cache_key(
                "x86_64-unknown-linux-gnu",
                "3.14t",
                "2_28",
                None,
                &reqs,
                &deps,
            )
        );
        assert_ne!(
            base,
            compute_uv_cache_key(
                "x86_64-unknown-linux-gnu",
                "3.14",
                "2_28",
                None,
                &reqs,
                &deps,
            )
        );
        assert_ne!(
            base,
            compute_uv_cache_key(
                "x86_64-unknown-linux-gnu",
                "3.12",
                "2_28",
                Some("https://mirror.example/simple"),
                &reqs,
                &deps,
            )
        );
    }

    #[test]
    fn validate_stub_binary_and_adjacent_lookup_enforce_target() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-stub-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // Minimal ELF64 LE headers for x86_64 (e_machine=62) and aarch64 (e_machine=183).
        let make_elf = |machine: u16| {
            let mut b = vec![0u8; 64];
            b[0..4].copy_from_slice(b"\x7fELF");
            b[4] = 2; // ELFCLASS64
            b[5] = 1; // ELFDATA2LSB
            b[6] = 1; // EV_CURRENT
            b[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
            b[18..20].copy_from_slice(&machine.to_le_bytes());
            b[20..24].copy_from_slice(&1u32.to_le_bytes());
            b[52..54].copy_from_slice(&64u16.to_le_bytes());
            b
        };
        let elf_x64 = tmp.join("stub-x64");
        fs::write(&elf_x64, make_elf(62)).unwrap();
        let elf_arm = tmp.join("stub-arm");
        fs::write(&elf_arm, make_elf(183)).unwrap();

        assert!(validate_stub_binary(&elf_x64, "x86_64-unknown-linux-gnu").is_ok());
        assert!(validate_stub_binary(&elf_x64, "aarch64-unknown-linux-gnu").is_err());
        assert!(validate_stub_binary(&elf_x64, "x86_64-pc-windows-msvc").is_err());
        assert!(validate_stub_binary(&elf_arm, "aarch64-unknown-linux-gnu").is_ok());

        // Minimal Mach-O 64-bit LE headers (arm64=0x0100000c, x86_64=0x01000007).
        let make_macho = |cputype: u32| {
            let mut b = vec![0u8; 32];
            b[0..4].copy_from_slice(&0xfeedfacfu32.to_le_bytes());
            b[4..8].copy_from_slice(&cputype.to_le_bytes());
            b
        };
        let mach_arm = tmp.join("stub-mac-arm");
        fs::write(&mach_arm, make_macho(0x0100000c)).unwrap();
        assert!(validate_stub_binary(&mach_arm, "aarch64-apple-darwin").is_ok());
        assert!(validate_stub_binary(&mach_arm, "x86_64-apple-darwin").is_err());

        // Minimal PE32+ headers for x86_64 (0x8664) and ARM64 (0xAA64).
        let make_pe = |machine: u16| {
            let e_lfanew = 0x80usize;
            let opt_off = e_lfanew + 24;
            let mut b = vec![0u8; opt_off + 240];
            b[0..2].copy_from_slice(b"MZ");
            b[0x3C..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());
            b[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");
            b[e_lfanew + 4..e_lfanew + 6].copy_from_slice(&machine.to_le_bytes());
            b[e_lfanew + 20..e_lfanew + 22].copy_from_slice(&240u16.to_le_bytes());
            b[opt_off..opt_off + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
            b
        };
        let pe_x64 = tmp.join("stub-pe-x64.exe");
        fs::write(&pe_x64, make_pe(0x8664)).unwrap();
        let pe_arm64 = tmp.join("stub-pe-arm64.exe");
        fs::write(&pe_arm64, make_pe(0xAA64)).unwrap();
        assert!(validate_stub_binary(&pe_x64, "x86_64-pc-windows-msvc").is_ok());
        assert!(validate_stub_binary(&pe_x64, "aarch64-pc-windows-msvc").is_err());
        assert!(validate_stub_binary(&pe_arm64, "aarch64-pc-windows-msvc").is_ok());
        assert!(validate_stub_binary(&pe_arm64, "x86_64-pc-windows-msvc").is_err());

        // Plain sibling stub is ONLY returned when target == host.
        fs::write(tmp.join("fast-onepack-stub"), b"host").unwrap();
        assert_eq!(
            find_adjacent_stub(
                &tmp,
                "x86_64-unknown-linux-gnu",
                "x86_64-unknown-linux-gnu",
                false
            ),
            Some(tmp.join("fast-onepack-stub"))
        );
        assert_eq!(
            find_adjacent_stub(
                &tmp,
                "aarch64-unknown-linux-gnu",
                "x86_64-unknown-linux-gnu",
                false
            ),
            None
        );
        fs::write(
            tmp.join("fast-onepack-stub-aarch64-unknown-linux-gnu"),
            b"target",
        )
        .unwrap();
        assert_eq!(
            find_adjacent_stub(
                &tmp,
                "aarch64-unknown-linux-gnu",
                "x86_64-unknown-linux-gnu",
                false
            ),
            Some(tmp.join("fast-onepack-stub-aarch64-unknown-linux-gnu"))
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn write_output_tar_gz_preserves_exec_modes_and_symlinks() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-targz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let dir = tmp.join("app");
        fs::create_dir_all(dir.join("_internal/runtime/lib")).unwrap();
        fs::write(dir.join("app"), b"stub").unwrap();
        fs::write(dir.join("_internal/runtime/lib/libpy.so.1.0"), b"so").unwrap();
        fs::write(dir.join("_internal/app.fopk"), b"fopk").unwrap();

        let tar_path = tmp.join("app.tar.gz");
        let exec_paths = BTreeSet::from([
            "app/app".to_string(),
            "app/_internal/runtime/lib/libpy.so.1.0".to_string(),
        ]);
        let symlinks = BTreeMap::from([(
            "app/_internal/runtime/lib/libpy.so".to_string(),
            "libpy.so.1.0".to_string(),
        )]);
        write_output_tar_gz(&tar_path, "app", &dir, &[], &exec_paths, &symlinks).unwrap();

        let f = fs::File::open(&tar_path).unwrap();
        let gz = flate2::read::GzDecoder::new(f);
        let mut archive = tar::Archive::new(gz);
        let mut seen = BTreeMap::new();
        for entry_res in archive.entries().unwrap() {
            let entry = entry_res.unwrap();
            let p = entry.path().unwrap().to_string_lossy().replace('\\', "/");
            let mode = entry.header().mode().unwrap();
            let link = entry
                .link_name()
                .unwrap()
                .map(|l| l.to_string_lossy().into_owned());
            seen.insert(p, (mode, link));
        }
        assert_eq!(seen.get("app/app").unwrap().0 & 0o777, 0o755);
        assert_eq!(
            seen.get("app/_internal/runtime/lib/libpy.so.1.0")
                .unwrap()
                .0
                & 0o777,
            0o755
        );
        assert_eq!(seen.get("app/_internal/app.fopk").unwrap().0 & 0o777, 0o644);
        assert_eq!(
            seen.get("app/_internal/runtime/lib/libpy.so")
                .unwrap()
                .1
                .as_deref(),
            Some("libpy.so.1.0")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn validate_stub_binary_checks_musl_interpreter() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-cli-musl-stub-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let make_elf_with_phdrs = |machine: u16, phdrs: &[(u32, &[u8])]| {
            let ehdr_size = 64usize;
            let phdr_size = 56usize;
            let phdrs_total = phdrs.len() * phdr_size;
            let mut data_off = ehdr_size + phdrs_total;
            let mut out = vec![0u8; data_off];
            out[0..4].copy_from_slice(b"\x7fELF");
            out[4] = 2; // ELFCLASS64
            out[5] = 1; // ELFDATA2LSB
            out[6] = 1; // EV_CURRENT
            out[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
            out[18..20].copy_from_slice(&machine.to_le_bytes());
            out[20..24].copy_from_slice(&1u32.to_le_bytes());
            if !phdrs.is_empty() {
                out[32..40].copy_from_slice(&(ehdr_size as u64).to_le_bytes());
            }
            out[52..54].copy_from_slice(&(ehdr_size as u16).to_le_bytes());
            out[54..56].copy_from_slice(&(phdr_size as u16).to_le_bytes());
            out[56..58].copy_from_slice(&(phdrs.len() as u16).to_le_bytes());

            for (idx, (p_type, payload)) in phdrs.iter().enumerate() {
                let off = ehdr_size + idx * phdr_size;
                let len = payload.len() as u64;
                out[off..off + 4].copy_from_slice(&p_type.to_le_bytes());
                out[off + 4..off + 8].copy_from_slice(&4u32.to_le_bytes()); // PF_R
                out[off + 8..off + 16].copy_from_slice(&(data_off as u64).to_le_bytes());
                out[off + 32..off + 40].copy_from_slice(&len.to_le_bytes());
                out[off + 40..off + 48].copy_from_slice(&len.to_le_bytes());
                out[off + 48..off + 56].copy_from_slice(&1u64.to_le_bytes());
                out.extend_from_slice(payload);
                data_off += payload.len();
            }
            out
        };

        // 1. Header-only synthetic ELFs (no program headers) stay accepted.
        let hdr_only_x64 = tmp.join("hdr-x64");
        fs::write(&hdr_only_x64, make_elf_with_phdrs(62, &[])).unwrap();
        let hdr_only_arm = tmp.join("hdr-arm");
        fs::write(&hdr_only_arm, make_elf_with_phdrs(183, &[])).unwrap();
        assert!(validate_stub_binary(&hdr_only_x64, "x86_64-unknown-linux-musl").is_ok());
        assert!(validate_stub_binary(&hdr_only_arm, "aarch64-unknown-linux-musl").is_ok());
        assert!(validate_stub_binary(&hdr_only_x64, "aarch64-unknown-linux-musl").is_err());

        // 2. Static musl ELF (PT_LOAD, no PT_INTERP) is rejected with -crt-static guidance.
        let static_musl = tmp.join("static-musl");
        fs::write(&static_musl, make_elf_with_phdrs(62, &[(1, b"\x90\x90")])).unwrap();
        let err = validate_stub_binary(&static_musl, "x86_64-unknown-linux-musl")
            .unwrap_err()
            .to_string();
        assert!(err.contains("PT_INTERP"), "{err}");
        assert!(err.contains("-crt-static"), "{err}");

        // 3. glibc PT_INTERP ELF is rejected for a musl target.
        let glibc_stub = tmp.join("glibc-stub");
        fs::write(
            &glibc_stub,
            make_elf_with_phdrs(62, &[(3, b"/lib64/ld-linux-x86-64.so.2\0")]),
        )
        .unwrap();
        let err = validate_stub_binary(&glibc_stub, "x86_64-unknown-linux-musl")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ld-linux-x86-64.so.2"), "{err}");
        assert!(err.contains("-crt-static"), "{err}");

        // 4. Dynamic musl stubs with ld-musl-* PT_INTERP are accepted.
        let musl_x64 = tmp.join("musl-x64");
        fs::write(
            &musl_x64,
            make_elf_with_phdrs(62, &[(3, b"/lib/ld-musl-x86_64.so.1\0")]),
        )
        .unwrap();
        let musl_arm = tmp.join("musl-arm");
        fs::write(
            &musl_arm,
            make_elf_with_phdrs(183, &[(3, b"/lib/ld-musl-aarch64.so.1\0")]),
        )
        .unwrap();
        assert!(validate_stub_binary(&musl_x64, "x86_64-unknown-linux-musl").is_ok());
        assert!(validate_stub_binary(&musl_arm, "aarch64-unknown-linux-musl").is_ok());

        // 5. Adjacent target-suffixed lookup works for musl.
        let suffixed = tmp.join("fast-onepack-stub-x86_64-unknown-linux-musl");
        fs::write(&suffixed, b"musl").unwrap();
        assert_eq!(
            find_adjacent_stub(
                &tmp,
                "x86_64-unknown-linux-musl",
                "x86_64-unknown-linux-gnu",
                false
            ),
            Some(suffixed)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inspect_report_serializes_expected_json_shape() {
        use fast_onepack_archive::ArchiveEntry;

        let manifest = Manifest {
            format_version: 1,
            app_name: "demo-app".to_string(),
            mode: PackMode::Onefile,
            target: "x86_64-pc-windows-msvc".to_string(),
            python_version: "3.12.16".to_string(),
            python_rel_exe: "python.exe".to_string(),
            runtime_hash: "rt_hash".to_string(),
            extract_hash: "ex_hash".to_string(),
            entry_kind: EntrypointKind::Asgi,
            entry: "app:app".to_string(),
            default_host: "127.0.0.1".to_string(),
            default_port: 8000,
            uvicorn_options: Vec::new(),
            splash_image: None,
            entries: vec![
                ArchiveEntry {
                    path: "python312.dll".to_string(),
                    kind: EntryKind::Runtime,
                    codec: Codec::Zstd,
                    offset: 0,
                    compressed_len: 500,
                    uncompressed_len: 1000,
                    executable: false,
                    symlink_target: None,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
                ArchiveEntry {
                    path: "app.pyc".to_string(),
                    kind: EntryKind::Bytecode,
                    codec: Codec::Zlib,
                    offset: 500,
                    compressed_len: 120,
                    uncompressed_len: 300,
                    executable: false,
                    symlink_target: None,
                    module_name: Some("app".to_string()),
                    is_package: false,
                    rel_py_path: Some("app.py".to_string()),
                },
                ArchiveEntry {
                    path: "pkg-1.0.dist-info/METADATA".to_string(),
                    kind: EntryKind::VirtualData,
                    codec: Codec::Zstd,
                    offset: 620,
                    compressed_len: 40,
                    uncompressed_len: 100,
                    executable: false,
                    symlink_target: None,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
            ],
        };

        let report = build_inspect_report(&manifest, 123_456);
        let json_str = serde_json::to_string_pretty(&report).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json_str).unwrap();

        assert_eq!(val["app_name"], "demo-app");
        assert_eq!(val["mode"], "onefile");
        assert_eq!(val["target"], "x86_64-pc-windows-msvc");
        assert_eq!(val["python_version"], "3.12.16");
        assert_eq!(val["python_rel_exe"], "python.exe");
        assert_eq!(val["entry_kind"], "asgi");
        assert_eq!(val["entry"], "app:app");
        assert_eq!(val["runtime_hash"], "rt_hash");
        assert_eq!(val["extract_hash"], "ex_hash");
        assert_eq!(val["stub_offset"], 123_456);
        assert_eq!(val["entries_total"], 3);

        let groups = val["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 5);
        assert_eq!(groups[0]["kind"], "runtime");
        assert_eq!(groups[0]["count"], 1);
        assert_eq!(groups[0]["raw_bytes"], 1000);
        assert_eq!(groups[0]["packed_bytes"], 500);
        assert!((groups[0]["ratio"].as_f64().unwrap() - 50.0).abs() < 1e-6);
        assert_eq!(groups[3]["kind"], "virtual");
        assert_eq!(groups[3]["count"], 1);
        assert_eq!(groups[4]["kind"], "bytecode");
        assert_eq!(groups[4]["count"], 1);

        let entries = val["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["path"], "python312.dll");
        assert_eq!(entries[0]["kind"], "runtime");
        assert_eq!(entries[0]["raw_bytes"], 1000);
        assert_eq!(entries[0]["packed_bytes"], 500);
        assert_eq!(entries[2]["kind"], "virtual");
    }
}
