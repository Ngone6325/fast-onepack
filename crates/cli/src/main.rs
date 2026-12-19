use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use fast_onepack_analyzer::{AnalyzeRequest, PythonModuleFile, analyze_project};
use fast_onepack_archive::{
    ArchiveReader, Codec, DEFAULT_ZSTD_LEVEL, EntryKind, EntrypointKind, InputEntry, InputSource,
    Manifest, PackMode, write_archive,
};
use fast_onepack_runtime::{
    FetchOptions, RuntimeTrimOptions, cached_runtime_stats, collect_runtime_entries_embedded,
    collect_stdlib_bytecode_entries, copy_runtime_embedded, default_cache_root, ensure_runtime,
    host_target, list_cached_runtimes,
};

#[derive(Debug, Parser)]
#[command(
    name = "fast-onepack",
    version,
    about = "Fast Rust packager for FastAPI + Pydantic services with auto python-build-standalone"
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
}

#[derive(Debug, Subcommand)]
enum RuntimeAction {
    /// Download and verify a python-build-standalone runtime into the local cache.
    Fetch {
        /// Python version (e.g. `3.12` or `3.12.16`).
        #[arg(long, default_value = "3.12")]
        python: String,
        /// Target triple (`x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`).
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

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliMode {
    Onefile,
    Onedir,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliEntryKind {
    Asgi,
    Module,
    Script,
}

#[derive(Debug, Parser)]
struct BuildArgs {
    /// Entry Python source file (e.g. `examples/fastapi_demo/app.py`).
    entry_file: PathBuf,
    /// Entry specification (`module:attr` for ASGI, or `module` for module/script).
    #[arg(long)]
    entry: Option<String>,
    /// Entrypoint execution mode.
    #[arg(long, value_enum, default_value_t = CliEntryKind::Asgi)]
    entry_kind: CliEntryKind,
    /// Path to virtual environment (or `site-packages`) providing dependencies.
    #[arg(long)]
    venv: Option<PathBuf>,
    /// Additional site-packages directory (repeatable).
    #[arg(long = "site-dir")]
    extra_site_dirs: Vec<PathBuf>,
    /// Additional application source directory (repeatable).
    #[arg(long = "src")]
    extra_src_dirs: Vec<PathBuf>,
    /// Packaging mode: self-contained single binary (`onefile`) or directory (`onedir`).
    #[arg(long, value_enum, default_value_t = CliMode::Onefile)]
    mode: CliMode,
    /// Output application name (without `.exe` extension).
    #[arg(long)]
    name: Option<String>,
    /// Output directory.
    #[arg(long, default_value = "dist")]
    out_dir: PathBuf,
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
    /// Custom path to `fast-onepack-stub` executable (auto-discovered beside CLI by default).
    #[arg(long)]
    stub_path: Option<PathBuf>,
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
    /// Default bind host for ASGI apps.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Default bind port for ASGI apps.
    #[arg(long, default_value_t = 8000)]
    port: u16,
    /// Default uvicorn worker count for ASGI apps (can be overridden at runtime via `--workers`).
    #[arg(long, default_value_t = 1)]
    workers: u16,
    /// Disable import-aware pruning of optional stdlib native libraries (sqlite3/xml/pyexpat).
    #[arg(long)]
    keep_all_stdlib: bool,
    /// Optional companion executable(s) copied beside the output binary (e.g. `fast-logd.exe`).
    #[arg(long = "extra-bin")]
    extra_bins: Vec<PathBuf>,
    /// Zstd compression level (1..=19) for runtime/native/data entries.
    #[arg(long, default_value_t = DEFAULT_ZSTD_LEVEL)]
    zstd_level: i32,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Build(args) => cmd_build(*args),
        Commands::Inspect { path } => cmd_inspect(&path),
        Commands::Runtime { action } => cmd_runtime(action),
        Commands::Cache { action } => cmd_cache(action),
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

fn cmd_inspect(path: &Path) -> Result<()> {
    let reader = ArchiveReader::open(path)
        .with_context(|| format!("failed to open FOPK archive {}", path.display()))?;
    let m = &reader.manifest;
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

    let mut groups: [(EntryKind, &str, usize, u64, u64); 4] = [
        (EntryKind::Runtime, "runtime", 0, 0, 0),
        (EntryKind::Native, "native", 0, 0, 0),
        (EntryKind::Data, "data", 0, 0, 0),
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

fn cmd_build(args: BuildArgs) -> Result<()> {
    let t_total = Instant::now();
    let entry_file = args
        .entry_file
        .canonicalize()
        .with_context(|| format!("entry file not found: {}", args.entry_file.display()))?;

    let target = match args.target {
        Some(t) => t,
        None => host_target()?.to_string(),
    };
    let host = host_target()?.to_string();

    let default_stem = entry_file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("app")
        .to_string();
    let entry_spec = args.entry.unwrap_or_else(|| match args.entry_kind {
        CliEntryKind::Asgi => format!("{default_stem}:app"),
        CliEntryKind::Module | CliEntryKind::Script => default_stem.clone(),
    });
    let entry_module = entry_spec
        .split(':')
        .next()
        .unwrap_or(&default_stem)
        .to_string();
    let app_name = args.name.unwrap_or_else(|| default_stem.clone());

    // 1. Resolve python-build-standalone runtime (auto-matching venv version if omitted).
    let t_rt = Instant::now();
    let requested_py = args
        .python
        .or_else(|| args.venv.as_deref().and_then(detect_venv_python_version))
        .unwrap_or_else(|| "3.12".to_string());
    let runtime = ensure_runtime(&FetchOptions {
        python_version: requested_py,
        target: target.clone(),
        release_tag: args.pbs_tag,
        local_tarball: args.runtime_tarball,
        skip_checksum: args.skip_checksum,
    })
    .context("failed to prepare python-build-standalone runtime")?;
    let d_rt = t_rt.elapsed();

    // 2. Analyze Python imports, rules, native binaries, and dist-info metadata in parallel.
    let t_an = Instant::now();
    let extra_ignore_dirs = vec![default_cache_root(), args.out_dir.clone()];
    let analysis = analyze_project(&AnalyzeRequest {
        entry_file: entry_file.clone(),
        entry_module,
        venv_dir: args.venv.clone(),
        extra_site_dirs: args.extra_site_dirs,
        extra_src_dirs: args.extra_src_dirs,
        extra_ignore_dirs,
        hidden_imports: args.hidden_imports,
        exclude_modules: args.exclude_modules,
        include_packages: args.include_packages,
        rule_files: args.rule_files,
    })
    .context("dependency analysis failed")?;
    let d_an = t_an.elapsed();

    // 3. Batch-compile all discovered `.py` modules to `.pyc` using a matching-version Python.
    let t_cc = Instant::now();
    let compiler_python = if target == host {
        runtime.python_exe()
    } else if let Some(venv_py) = args.venv.as_deref().and_then(find_venv_python_exe) {
        eprintln!(
            "[fast-onepack] cross-target build ({target} on {host}): compiling bytecode with venv python {}",
            venv_py.display()
        );
        venv_py
    } else {
        bail!(
            "cross-target build ({target} on {host}) requires --venv pointing to a Python {} interpreter for bytecode compilation",
            runtime.major_minor()
        );
    };
    let compiled_pyc = compile_modules_batch(&compiler_python, &analysis.modules)?;
    let d_cc = t_cc.elapsed();

    // 4. Locate stub executable.
    let stub_path = locate_stub(args.stub_path.as_deref(), &target)?;

    // 5. Assemble archive entries & write output.
    let t_pack = Instant::now();
    let pack_mode = match args.mode {
        CliMode::Onefile => PackMode::Onefile,
        CliMode::Onedir => PackMode::Onedir,
    };
    let entry_kind = match args.entry_kind {
        CliEntryKind::Asgi => EntrypointKind::Asgi,
        CliEntryKind::Module => EntrypointKind::Module,
        CliEntryKind::Script => EntrypointKind::Script,
    };

    let mut inputs: Vec<InputEntry> =
        Vec::with_capacity(compiled_pyc.len() + analysis.assets.len() + 600);
    let mut seen_bytecode_mods = std::collections::BTreeSet::new();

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

    // Pack ALL non-bloat stdlib `.pyc` modules straight into FOPK (zero `python3XX.zip` on disk).
    let stdlib_entries = collect_stdlib_bytecode_entries(&runtime, &compiler_python)
        .context("failed to compile stdlib bytecode entries")?;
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
        entries: Vec::new(),
    };

    let exe_name = if target.contains("windows") {
        format!("{app_name}.exe")
    } else {
        app_name.clone()
    };

    let runtime_trim =
        compute_runtime_trim_options(args.keep_all_stdlib, &analysis.visited_top_levels);

    let final_output = match pack_mode {
        PackMode::Onefile => {
            let rt_entries = collect_runtime_entries_embedded(&runtime, runtime_trim)?;
            inputs.extend(rt_entries);
            for asset in &analysis.assets {
                inputs.push(InputEntry {
                    path: asset.rel_path.clone(),
                    kind: if asset.is_native {
                        EntryKind::Native
                    } else {
                        EntryKind::Data
                    },
                    codec_hint: Codec::Zstd,
                    source: InputSource::File(asset.source_path.clone()),
                    executable: asset.executable,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                });
            }
            let out_path = args.out_dir.join(&exe_name);
            write_archive(
                &out_path,
                Some(&stub_path),
                manifest_template,
                inputs,
                args.zstd_level,
            )?;
            out_path
        }
        PackMode::Onedir => {
            let bundle_dir = args.out_dir.join(&app_name);
            if bundle_dir.exists() {
                fs::remove_dir_all(&bundle_dir)?;
            }
            fs::create_dir_all(&bundle_dir)?;

            // 1) Copy minimal embedded runtime DLLs/SOs (no `python.exe`, no `python3XX.zip`, no `.py`).
            copy_runtime_embedded(&runtime, &bundle_dir.join("runtime"), runtime_trim)?;

            // 2) Copy native extensions, data files, and dist-info into `site/` (zero `.py` files).
            let site_dir = bundle_dir.join("site");
            fs::create_dir_all(&site_dir)?;
            for asset in &analysis.assets {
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

            // 3) Copy stub executable + write `app.fopk` containing in-memory bytecode.
            let exe_out = bundle_dir.join(&exe_name);
            fs::copy(&stub_path, &exe_out)?;
            #[cfg(unix)]
            fast_onepack_archive::set_executable_bit(&exe_out)?;

            let fopk_out = bundle_dir.join("app.fopk");
            write_archive(&fopk_out, None, manifest_template, inputs, args.zstd_level)?;
            bundle_dir
        }
    };
    let d_pack = t_pack.elapsed();

    // Copy optional companion executables (e.g. `fast-logd.exe`) beside the final binary.
    if !args.extra_bins.is_empty() {
        let bin_parent = match pack_mode {
            PackMode::Onefile => final_output.parent().unwrap_or(&args.out_dir),
            PackMode::Onedir => final_output.as_path(),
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
        }
    }

    let d_total = t_total.elapsed();

    let output_bytes = path_size_bytes(&final_output);
    let native_count = analysis.assets.iter().filter(|a| a.is_native).count();
    let data_count = analysis.assets.len() - native_count;

    println!("fast-onepack build succeeded!");
    println!(
        "  output          : {} ({:.2} MiB)",
        final_output.display(),
        output_bytes as f64 / (1024.0 * 1024.0)
    );
    println!("  mode / target   : {:?} / {target}", pack_mode);
    println!(
        "  python runtime  : {} (tag={})",
        runtime.python_version, runtime.release_tag
    );
    println!("  entry           : {:?} {entry_spec}", entry_kind);
    println!(
        "  contents        : {} bytecode modules, {} native libs, {} data/dist-info files",
        analysis.modules.len(),
        native_count,
        data_count
    );
    if !analysis.triggered_rules.is_empty() {
        println!(
            "  triggered rules : {}",
            analysis.triggered_rules.join(", ")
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

    Ok(())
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

fn locate_stub(explicit: Option<&Path>, target: &str) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if !p.is_file() {
            bail!("explicit --stub-path not found: {}", p.display());
        }
        return Ok(p.to_path_buf());
    }
    let stub_name = if target.contains("windows") {
        "fast-onepack-stub.exe"
    } else {
        "fast-onepack-stub"
    };
    let current = std::env::current_exe()?;
    if let Some(dir) = current.parent() {
        let sibling = dir.join(stub_name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    bail!(
        "could not locate {stub_name} next to {}. Build the workspace first (`cargo build --release`) or pass --stub-path.",
        current.display()
    );
}

fn detect_venv_python_version(venv_dir: &Path) -> Option<String> {
    let py = find_venv_python_exe(venv_dir)?;
    let out = Command::new(py)
        .arg("-c")
        .arg("import sys; print(f'{sys.version_info[0]}.{sys.version_info[1]}')")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn find_venv_python_exe(venv_dir: &Path) -> Option<PathBuf> {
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
    visited_top_levels: &[String],
) -> RuntimeTrimOptions {
    if keep_all_stdlib {
        RuntimeTrimOptions::keep_all()
    } else {
        RuntimeTrimOptions {
            keep_sqlite: visited_top_levels
                .iter()
                .any(|m| m == "sqlite3" || m == "_sqlite3" || m == "aiosqlite"),
            keep_xml: visited_top_levels
                .iter()
                .any(|m| m == "xml" || m == "pyexpat" || m == "plistlib" || m == "lxml"),
        }
    }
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
    fn compute_runtime_trim_options_tracks_sqlite_and_xml() {
        let none = compute_runtime_trim_options(false, &["fastapi".into(), "pydantic".into()]);
        assert!(!none.keep_sqlite);
        assert!(!none.keep_xml);

        let both = compute_runtime_trim_options(false, &["aiosqlite".into(), "lxml".into()]);
        assert!(both.keep_sqlite);
        assert!(both.keep_xml);

        let forced = compute_runtime_trim_options(true, &[]);
        assert!(forced.keep_sqlite);
        assert!(forced.keep_xml);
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
}
