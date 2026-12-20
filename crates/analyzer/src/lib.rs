pub mod imports;
pub mod native;
pub mod qt;
pub mod rules;
pub mod stdlib;

pub use qt::QtTrimOptions;
pub use stdlib::compute_stdlib_closure;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use thiserror::Error;
use walkdir::WalkDir;

use crate::imports::{parse_imports, resolve_import_targets};
use crate::native::{list_dynamic_deps, normalize_dep_name};
use crate::rules::{RuleError, load_builtin_rules, load_rule_file};

#[derive(Debug, Error)]
pub enum AnalyzerError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("rule error: {0}")]
    Rule(#[from] RuleError),
    #[error("site-packages directory not found in venv: {0}")]
    SitePackagesNotFound(String),
    #[error("entry file not found: {0}")]
    EntryNotFound(String),
}

#[derive(Debug, Clone)]
pub struct AnalyzeRequest {
    pub entry_file: PathBuf,
    pub entry_module: String,
    pub venv_dir: Option<PathBuf>,
    pub extra_site_dirs: Vec<PathBuf>,
    pub extra_src_dirs: Vec<PathBuf>,
    pub extra_ignore_dirs: Vec<PathBuf>,
    pub hidden_imports: Vec<String>,
    pub exclude_modules: Vec<String>,
    pub include_packages: Vec<String>,
    pub rule_files: Vec<PathBuf>,
    pub qt_trim: QtTrimOptions,
    /// Target OS (`"windows"`, `"linux"`, `"macos"`); defaults to host OS when `None`.
    pub target_os: Option<String>,
}

/// Derive a normalized OS name (`"windows"`, `"linux"`, `"macos"`) from a Rust target triple.
pub fn target_os_from_triple(target: &str) -> &'static str {
    let lower = target.to_ascii_lowercase();
    if lower.contains("windows") {
        "windows"
    } else if lower.contains("darwin") || lower.contains("macos") {
        "macos"
    } else {
        "linux"
    }
}

#[derive(Debug, Clone)]
pub struct PythonModuleFile {
    pub module_name: String,
    pub is_package: bool,
    pub source_path: PathBuf,
    /// Slash-normalized relative `.py` path (e.g. `fastapi/applications.py`).
    pub rel_py_path: String,
}

#[derive(Debug, Clone)]
pub struct SiteAssetFile {
    pub source_path: PathBuf,
    /// Slash-normalized relative path inside `site/` (e.g. `pydantic_core/_pydantic_core.cp312-win_amd64.pyd`).
    pub rel_path: String,
    pub is_native: bool,
    pub executable: bool,
}

#[derive(Debug, Clone)]
pub struct AnalysisResult {
    pub modules: Vec<PythonModuleFile>,
    pub assets: Vec<SiteAssetFile>,
    pub site_dirs: Vec<PathBuf>,
    pub triggered_rules: Vec<String>,
    pub visited_top_levels: Vec<String>,
    pub visited_modules: Vec<String>,
    pub unresolved_native_deps: Vec<(String, String)>,
    pub qt_pruned_summary: Vec<String>,
}

const DEFAULT_EXCLUDES: &[&str] = &[
    "pip",
    "setuptools",
    "wheel",
    "pkg_resources",
    "pytest",
    "_pytest",
    "mypy",
    "ruff",
    "pyinstaller",
    "PyInstaller",
    "maturin",
    "virtualenv",
    "uv",
];

/// Locate `site-packages` inside a Windows or Linux virtual environment directory.
pub fn find_site_packages(venv_dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let win_sp = venv_dir.join("Lib").join("site-packages");
    if win_sp.is_dir() {
        found.push(win_sp);
    }
    let lib_dir = venv_dir.join("lib");
    if lib_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&lib_dir)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && entry.file_name().to_string_lossy().starts_with("python") {
                let sp = p.join("site-packages");
                if sp.is_dir() {
                    found.push(sp);
                }
            }
        }
    }
    // Also handle passing site-packages itself.
    if found.is_empty()
        && venv_dir.file_name().is_some_and(|n| n == "site-packages")
        && venv_dir.is_dir()
    {
        found.push(venv_dir.to_path_buf());
    }
    found
}

/// Analyze user entrypoint, virtual environment `site-packages`, declarative rules, and native deps.
pub fn analyze_project(req: &AnalyzeRequest) -> Result<AnalysisResult, AnalyzerError> {
    if !req.entry_file.is_file() {
        return Err(AnalyzerError::EntryNotFound(
            req.entry_file.display().to_string(),
        ));
    }

    let mut site_dirs = Vec::new();
    if let Some(venv) = &req.venv_dir {
        let found = find_site_packages(venv);
        if found.is_empty() {
            return Err(AnalyzerError::SitePackagesNotFound(
                venv.display().to_string(),
            ));
        }
        site_dirs.extend(found);
    }
    for d in &req.extra_site_dirs {
        if d.is_dir() {
            site_dirs.push(d.clone());
        }
    }

    let mut rules = load_builtin_rules()?;
    for rule_path in &req.rule_files {
        rules.push(load_rule_file(rule_path)?);
    }

    let mut excludes: BTreeSet<String> =
        DEFAULT_EXCLUDES.iter().map(|s| (*s).to_string()).collect();
    for ex in &req.exclude_modules {
        excludes.insert(ex.clone());
    }
    let mut excluded_asset_prefixes: Vec<String> = Vec::new();
    let mut included_source_assets: Vec<String> = Vec::new();

    // Index search roots: entry dir + extra_src_dirs first (user code wins), then site_dirs.
    let mut search_roots = Vec::new();
    if let Some(parent) = req.entry_file.parent()
        && !parent.as_os_str().is_empty()
    {
        search_roots.push((parent.to_path_buf(), true));
    }
    for src in &req.extra_src_dirs {
        if src.is_dir() {
            search_roots.push((src.clone(), true));
        }
    }
    for sp in &site_dirs {
        search_roots.push((sp.clone(), false));
    }

    let mut ignore_dirs: Vec<PathBuf> = req
        .extra_ignore_dirs
        .iter()
        .map(|d| normalize_path(d))
        .collect();
    if let Some(venv) = &req.venv_dir {
        ignore_dirs.push(normalize_path(venv));
    }
    let normalized_roots: Vec<(PathBuf, bool)> = search_roots
        .into_iter()
        .map(|(p, is_user)| (normalize_path(&p), is_user))
        .collect();
    let target_os = req.target_os.as_deref().unwrap_or(std::env::consts::OS);
    let mut index = index_python_modules(&normalized_roots, &excludes, &ignore_dirs, target_os);
    index_pth_dirs(&site_dirs, &excludes, target_os, &mut index);
    let mut modules_map: BTreeMap<String, PythonModuleFile> = BTreeMap::new();
    let mut assets_map: BTreeMap<String, SiteAssetFile> = BTreeMap::new();
    let mut dist_info_prefixes: BTreeSet<String> = BTreeSet::new();
    let mut libs_dirs: BTreeSet<String> = BTreeSet::new();
    let mut triggered_rules = BTreeSet::new();
    let mut forced_packages: BTreeSet<String> = req.include_packages.iter().cloned().collect();
    let mut seen_imports: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();

    // Always include entry module file directly.
    let entry_rel = if req.entry_module.is_empty() {
        req.entry_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("app.py")
            .to_string()
    } else {
        format!("{}.py", req.entry_module.replace('.', "/"))
    };
    let entry_mod_name = req.entry_module.clone();
    modules_map.insert(
        entry_mod_name.clone(),
        PythonModuleFile {
            module_name: entry_mod_name.clone(),
            is_package: false,
            source_path: req.entry_file.clone(),
            rel_py_path: entry_rel,
        },
    );
    queue.push_back(entry_mod_name);

    // Seed explicit hidden imports.
    for h in &req.hidden_imports {
        enqueue_module(h, &mut seen_imports, &mut queue);
    }

    // Also include sibling .py files in user entry directory if it's a normal project dir (shallow).
    if let Some(entry_parent) = req.entry_file.parent() {
        let norm_parent = normalize_path(entry_parent);
        for (mod_name, entry) in &index.modules {
            if entry.is_user_code && entry.source_path.starts_with(&norm_parent) {
                enqueue_module(mod_name, &mut seen_imports, &mut queue);
            }
        }
    }

    // Parallel cache of parsed imports per source file so we only read/parse each file once.
    let mut parsed_cache: HashMap<PathBuf, Vec<crate::imports::ImportStatement>> = HashMap::new();

    let mut visited_top_levels: BTreeSet<String> = BTreeSet::new();
    let mut visited_modules: BTreeSet<String> = BTreeSet::new();
    let mut qt_imported_modules: BTreeSet<String> = BTreeSet::new();
    let mut qt_wildcards: BTreeSet<String> = BTreeSet::new();
    let mut collected_packages: BTreeSet<String> = BTreeSet::new();

    // Worklist loop: discover imports + fire declarative rules + collect whole packages.
    loop {
        // 1. Collect newly requested whole packages and their non-Python assets.
        let pending_pkgs: Vec<String> = forced_packages
            .difference(&collected_packages)
            .cloned()
            .collect();
        for pkg in pending_pkgs {
            collected_packages.insert(pkg.clone());
            dist_info_prefixes.insert(normalize_dist_name(&pkg));
            collect_whole_package(
                &pkg,
                &site_dirs,
                &index,
                &excludes,
                &excluded_asset_prefixes,
                target_os,
                &mut modules_map,
                &mut assets_map,
                &mut seen_imports,
                &mut queue,
            );
        }

        // 2. Drain a batch of queued module names and parse their imports in parallel.
        let mut batch_files: Vec<(String, bool, PathBuf)> = Vec::new();
        while let Some(mod_name) = queue.pop_front() {
            if is_excluded(&mod_name, &excludes) {
                continue;
            }
            let top = mod_name.split('.').next().unwrap_or(&mod_name).to_string();
            visited_top_levels.insert(top.clone());
            if mod_name != req.entry_module
                && !index.modules.get(&mod_name).is_some_and(|i| i.is_user_code)
            {
                visited_modules.insert(mod_name.clone());
            }

            // Also ensure parent packages are queued so `__init__.py` is always present.
            let parts: Vec<&str> = mod_name.split('.').collect();
            for depth in 1..parts.len() {
                let parent = parts[..depth].join(".");
                if !modules_map.contains_key(&parent) && index.modules.contains_key(&parent) {
                    enqueue_module(&parent, &mut seen_imports, &mut queue);
                }
            }

            if let Some(existing) = modules_map.get(&mod_name) {
                if !parsed_cache.contains_key(&existing.source_path) {
                    batch_files.push((
                        existing.module_name.clone(),
                        existing.is_package,
                        existing.source_path.clone(),
                    ));
                }
                continue;
            }

            if let Some(info) = index.modules.get(&mod_name) {
                let mf = PythonModuleFile {
                    module_name: mod_name.clone(),
                    is_package: info.is_package,
                    source_path: info.source_path.clone(),
                    rel_py_path: info.rel_py_path.clone(),
                };
                modules_map.insert(mod_name.clone(), mf);
                dist_info_prefixes.insert(normalize_dist_name(&top));
                if !parsed_cache.contains_key(&info.source_path) {
                    batch_files.push((mod_name.clone(), info.is_package, info.source_path.clone()));
                }
            }
            if let Some(native) = index.native_modules.get(&mod_name)
                && !is_excluded_asset(&native.rel_path, &excluded_asset_prefixes)
            {
                assets_map
                    .entry(native.rel_path.clone())
                    .or_insert_with(|| SiteAssetFile {
                        source_path: native.source_path.clone(),
                        rel_path: native.rel_path.clone(),
                        is_native: true,
                        executable: native.executable,
                    });
                dist_info_prefixes.insert(normalize_dist_name(&top));
            }
        }

        if !batch_files.is_empty() {
            let parsed_batch: Vec<(String, bool, PathBuf, Vec<crate::imports::ImportStatement>)> =
                batch_files
                    .into_par_iter()
                    .map(|(m, is_pkg, path)| {
                        let stmts = fs::read_to_string(&path)
                            .map(|src| parse_imports(&src))
                            .unwrap_or_default();
                        (m, is_pkg, path, stmts)
                    })
                    .collect();

            for (mod_name, is_pkg, path, stmts) in parsed_batch {
                // Ignore internal imports inside `PySide6`/`PyQt6` (e.g. `scripts/qml.py`) so only
                // Qt submodules referenced by the app or its dependencies drive Qt pruning.
                let is_qt_internal = mod_name == "PySide6"
                    || mod_name.starts_with("PySide6.")
                    || mod_name == "PyQt6"
                    || mod_name.starts_with("PyQt6.");
                let is_pil_gui_bridge = is_optional_pillow_gui_bridge(&mod_name);
                for stmt in &stmts {
                    if !is_qt_internal
                        && stmt.names.iter().any(|n| n == "*")
                        && (stmt.module == "PySide6" || stmt.module == "PyQt6")
                    {
                        qt_wildcards.insert(stmt.module.clone());
                    }
                    for target in resolve_import_targets(stmt, &mod_name, is_pkg) {
                        let target_top = target.split('.').next().unwrap_or(&target);
                        if is_pil_gui_bridge && is_optional_gui_target(target_top) {
                            continue;
                        }
                        visited_top_levels.insert(target_top.to_string());
                        visited_modules.insert(target.clone());
                        if !is_qt_internal {
                            qt_imported_modules.insert(target.clone());
                        }
                        if index.modules.contains_key(&target) {
                            enqueue_module(&target, &mut seen_imports, &mut queue);
                        } else if let Some((top, _)) = target.split_once('.')
                            && index.modules.contains_key(top)
                        {
                            enqueue_module(top, &mut seen_imports, &mut queue);
                        }
                        if let Some(native) = index.native_modules.get(&target)
                            && !is_excluded(&target, &excludes)
                            && !is_excluded_asset(&native.rel_path, &excluded_asset_prefixes)
                        {
                            assets_map
                                .entry(native.rel_path.clone())
                                .or_insert_with(|| SiteAssetFile {
                                    source_path: native.source_path.clone(),
                                    rel_path: native.rel_path.clone(),
                                    is_native: true,
                                    executable: native.executable,
                                });
                            dist_info_prefixes.insert(normalize_dist_name(target_top));
                            let parts: Vec<&str> = target.split('.').collect();
                            for depth in 1..parts.len() {
                                let parent = parts[..depth].join(".");
                                if !modules_map.contains_key(&parent)
                                    && index.modules.contains_key(&parent)
                                {
                                    enqueue_module(&parent, &mut seen_imports, &mut queue);
                                }
                            }
                        }
                    }
                }
                parsed_cache.insert(path, stmts);
            }
        }

        // 3. Fire any declarative rules triggered by discovered top-level packages.
        let mut added_new = false;
        for rule in &rules {
            if triggered_rules.contains(&rule.name) || !rule.matches_target_os(target_os) {
                continue;
            }
            if rule.triggers.iter().any(|t| visited_top_levels.contains(t)) {
                triggered_rules.insert(rule.name.clone());
                if rule.name == "pywin32" {
                    collect_pywin32_system_dlls(&site_dirs, &mut assets_map);
                }
                for pkg in &rule.include_packages {
                    if forced_packages.insert(pkg.clone()) {
                        added_new = true;
                    }
                }
                for h in &rule.hidden_imports {
                    if enqueue_module(h, &mut seen_imports, &mut queue) {
                        added_new = true;
                    }
                }
                for di in &rule.include_dist_info {
                    dist_info_prefixes.insert(normalize_dist_name(di));
                }
                for ex in &rule.exclude_modules {
                    excludes.insert(ex.clone());
                }
                for prefix in &rule.exclude_asset_prefixes {
                    let norm = normalize_asset_prefix(prefix);
                    if !norm.is_empty() && !excluded_asset_prefixes.contains(&norm) {
                        excluded_asset_prefixes.push(norm);
                    }
                }
                for prefix in &rule.include_source_assets {
                    let norm = normalize_source_asset_prefix(prefix);
                    if !norm.is_empty() && !included_source_assets.contains(&norm) {
                        included_source_assets.push(norm);
                    }
                }
                for lib_dir in &rule.include_libs_dirs {
                    let norm = normalize_libs_dir(lib_dir);
                    if !norm.is_empty() {
                        libs_dirs.insert(norm);
                    }
                }
            }
        }

        if queue.is_empty()
            && forced_packages
                .difference(&collected_packages)
                .next()
                .is_none()
            && !added_new
        {
            break;
        }
    }

    // Ensure rule-driven exclusions also apply when a package was collected before its rule fired
    // (e.g. via explicit `--include-package`).
    modules_map.retain(|m, _| m == &req.entry_module || !is_excluded(m, &excludes));
    assets_map.retain(|rel, _| {
        !is_excluded_asset(rel, &excluded_asset_prefixes)
            && !native_ext_module_name(rel).is_some_and(|m| is_excluded(&m, &excludes))
    });
    // Likewise, collect explicitly requested `.py` source assets (e.g. `cv2/config*.py`)
    // regardless of whether the rule fired before or after `collect_whole_package`.
    collect_source_assets(
        &site_dirs,
        &included_source_assets,
        &excluded_asset_prefixes,
        &mut assets_map,
    );

    // 4. Also grab any native extensions directly at top-level of site-packages whose module name was imported.
    for sp in &site_dirs {
        if let Ok(entries) = fs::read_dir(sp) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().into_owned();
                if !is_native_ext(&fname) {
                    continue;
                }
                let stem = fname.split('.').next().unwrap_or(&fname);
                if visited_top_levels.contains(stem) {
                    assets_map
                        .entry(fname.clone())
                        .or_insert_with(|| SiteAssetFile {
                            source_path: path.clone(),
                            rel_path: fname.clone(),
                            is_native: true,
                            executable: is_exec_asset(&path, &fname, target_os),
                        });
                }
            }
        }
    }

    // 5. Collect sibling `*.libs` shared-library dirs and matching `*.dist-info` metadata dirs
    //    (needed for delvewheel/auditwheel wheels and importlib.metadata.version()).
    collect_libs_dirs(
        &site_dirs,
        &libs_dirs,
        &excluded_asset_prefixes,
        target_os,
        &mut assets_map,
    );
    collect_dist_info(&site_dirs, &dist_info_prefixes, &mut assets_map);

    // 5b. On-demand dependency-closure pruning for PySide6 / PyQt6 bundles.
    let mut qt_pruned_summary = Vec::new();
    for (rule_name, pkg_name) in [("pyside6", "PySide6"), ("pyqt6", "PyQt6")] {
        if triggered_rules.contains(rule_name) {
            let explicit = req.include_packages.iter().any(|p| p == pkg_name);
            let has_wildcard = qt_wildcards.contains(pkg_name);
            let (removed, kept) = qt::prune_qt_assets(
                pkg_name,
                &qt_imported_modules,
                has_wildcard,
                explicit,
                req.qt_trim,
                &mut assets_map,
            );
            if removed > 0 {
                qt_pruned_summary.push(format!("{pkg_name}: kept {kept}, pruned {removed}"));
            }
        }
    }

    // 6. Scan native binaries with goblin in parallel for non-system library deps.
    let native_files: Vec<SiteAssetFile> = assets_map
        .values()
        .filter(|a| a.is_native)
        .cloned()
        .collect();
    let known_native_names: BTreeSet<String> = assets_map
        .keys()
        .filter_map(|k| k.rsplit('/').next().map(|n| n.to_ascii_lowercase()))
        .collect();
    let dep_scan: Vec<(String, Vec<String>)> = native_files
        .par_iter()
        .map(|a| (a.rel_path.clone(), list_dynamic_deps(&a.source_path)))
        .collect();

    let mut unresolved_native_deps = Vec::new();
    for (owner, deps) in dep_scan {
        for dep in deps {
            let dep_lower = normalize_dep_name(&dep);
            if !known_native_names.contains(&dep_lower) {
                unresolved_native_deps.push((owner.clone(), dep));
            }
        }
    }
    unresolved_native_deps.sort();
    unresolved_native_deps.dedup();

    Ok(AnalysisResult {
        modules: modules_map.into_values().collect(),
        assets: assets_map.into_values().collect(),
        site_dirs,
        triggered_rules: triggered_rules.into_iter().collect(),
        visited_top_levels: visited_top_levels.into_iter().collect(),
        visited_modules: visited_modules.into_iter().collect(),
        unresolved_native_deps,
        qt_pruned_summary,
    })
}

struct IndexedModule {
    source_path: PathBuf,
    is_package: bool,
    rel_py_path: String,
    is_user_code: bool,
}

struct IndexedNativeModule {
    source_path: PathBuf,
    rel_path: String,
    executable: bool,
}

struct ModuleIndex {
    modules: HashMap<String, IndexedModule>,
    native_modules: HashMap<String, IndexedNativeModule>,
}

fn should_skip_user_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".hg"
            | ".svn"
            | ".venv"
            | "venv"
            | "env"
            | "target"
            | "dist"
            | "build"
            | "node_modules"
            | "runtime-cache"
            | "site-cache"
            | "stdlib-pyc"
            | "stdlib-zips"
            | "runtimes"
    ) || name.starts_with(".venv-")
        || name.starts_with("venv-")
        || name.starts_with("dist-")
        || name.starts_with("work-")
}

fn index_python_modules(
    roots: &[(PathBuf, bool)],
    excludes: &BTreeSet<String>,
    ignore_dirs: &[PathBuf],
    target_os: &str,
) -> ModuleIndex {
    let mut modules = HashMap::new();
    let mut native_modules = HashMap::new();
    for (root, is_user) in roots {
        if !root.is_dir() {
            continue;
        }
        let max_depth = if *is_user { 8 } else { 16 };
        for entry in WalkDir::new(root)
            .max_depth(max_depth)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                if e.depth() > 0 {
                    if *is_user
                        && ignore_dirs
                            .iter()
                            .any(|ig| e.path() == ig || e.path().starts_with(ig))
                    {
                        return false;
                    }
                    if name == "__pycache__"
                        || name.ends_with(".dist-info")
                        || name.ends_with(".egg-info")
                    {
                        return false;
                    }
                    if e.depth() == 1 && !*is_user && excludes.contains(name.as_ref()) {
                        return false;
                    }
                    if *is_user && e.file_type().is_dir() && should_skip_user_dir(name.as_ref()) {
                        return false;
                    }
                }
                true
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_slash = rel.to_string_lossy().replace('\\', "/");
            if path.extension().and_then(|s| s.to_str()) == Some("py") {
                let (mod_name, is_pkg) = path_to_module_name(&rel_slash);
                if mod_name.is_empty() || is_excluded(&mod_name, excludes) {
                    continue;
                }
                modules.entry(mod_name).or_insert(IndexedModule {
                    source_path: path.to_path_buf(),
                    is_package: is_pkg,
                    rel_py_path: rel_slash,
                    is_user_code: *is_user,
                });
            } else if !*is_user
                && let Some(mod_name) = native_ext_module_name(&rel_slash)
                && !is_excluded(&mod_name, excludes)
            {
                let executable = is_exec_asset(path, &rel_slash, target_os);
                native_modules
                    .entry(mod_name)
                    .or_insert(IndexedNativeModule {
                        source_path: path.to_path_buf(),
                        rel_path: rel_slash,
                        executable,
                    });
            }
        }
    }
    ModuleIndex {
        modules,
        native_modules,
    }
}

/// Parse relative directory entries from a PEP-compliant `.pth` file without executing code.
///
/// Blank lines, `#` comments, executable `import ...` lines, absolute paths, `..` escapes above
/// `site_dir`, missing directories, and duplicate entries are ignored safely.
fn parse_pth_entries(site_dir: &Path, content: &str, target_os: &str) -> Vec<PathBuf> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut dirs = Vec::new();
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "import" || trimmed.starts_with("import ") || trimmed.starts_with("import\t")
        {
            continue;
        }
        let slashed = trimmed.replace('\\', "/");
        if slashed.starts_with('/')
            || (slashed.len() >= 2
                && slashed.as_bytes()[1] == b':'
                && slashed.as_bytes()[0].is_ascii_alphabetic())
        {
            continue;
        }
        let mut parts: Vec<&str> = Vec::new();
        let mut escaped = false;
        for seg in slashed.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                if parts.pop().is_none() {
                    escaped = true;
                    break;
                }
            } else {
                parts.push(seg);
            }
        }
        if escaped || parts.is_empty() {
            continue;
        }
        let joined = parts.join("/");
        let dedup_key = if target_os.eq_ignore_ascii_case("windows") {
            joined.to_ascii_lowercase()
        } else {
            joined
        };
        if !seen.insert(dedup_key) {
            continue;
        }
        let mut candidate = site_dir.to_path_buf();
        for part in parts {
            candidate.push(part);
        }
        if candidate.is_dir() {
            dirs.push(candidate);
        }
    }
    dirs
}

/// Discover and deduplicate all valid relative directories declared by `*.pth` files in `site_dir`.
fn discover_pth_dirs(site_dir: &Path, target_os: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(site_dir) else {
        return Vec::new();
    };
    let mut pth_files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("pth"))
        })
        .collect();
    pth_files.sort();

    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut out = Vec::new();
    for pth_path in pth_files {
        let Ok(bytes) = fs::read(&pth_path) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        for dir in parse_pth_entries(site_dir, &content, target_os) {
            if seen.insert(dir.clone()) {
                out.push(dir);
            }
        }
    }
    out
}

/// Index `.py` modules, packages (subdirs with `__init__.py`), and native extensions inside all
/// directories referenced by `*.pth` files in `site_dirs`, flattening their paths to `site/` root.
fn index_pth_dirs(
    site_dirs: &[PathBuf],
    excludes: &BTreeSet<String>,
    target_os: &str,
    index: &mut ModuleIndex,
) {
    for sp in site_dirs {
        let pth_dirs = discover_pth_dirs(sp, target_os);
        if pth_dirs.is_empty() {
            continue;
        }
        let pth_dir_set: BTreeSet<PathBuf> = pth_dirs.iter().cloned().collect();
        for dir in &pth_dirs {
            for entry in WalkDir::new(dir)
                .max_depth(8)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    if e.depth() == 0 {
                        return true;
                    }
                    let name = e.file_name().to_string_lossy();
                    if e.file_type().is_dir() {
                        if name == "__pycache__"
                            || name.ends_with(".dist-info")
                            || name.ends_with(".egg-info")
                            || pth_dir_set.contains(e.path())
                        {
                            return false;
                        }
                        if e.depth() == 1 && excludes.contains(name.as_ref()) {
                            return false;
                        }
                        // Only descend into real packages so helper dirs like `win32/test/` stay unindexed.
                        if !e.path().join("__init__.py").is_file() {
                            return false;
                        }
                    }
                    true
                })
                .flatten()
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                let Ok(rel) = path.strip_prefix(dir) else {
                    continue;
                };
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if rel_slash.ends_with(".py") {
                    let (mod_name, is_pkg) = path_to_module_name(&rel_slash);
                    if mod_name.is_empty()
                        || !mod_name.split('.').all(is_py_identifier)
                        || is_excluded(&mod_name, excludes)
                    {
                        continue;
                    }
                    index.modules.entry(mod_name).or_insert(IndexedModule {
                        source_path: path.to_path_buf(),
                        is_package: is_pkg,
                        rel_py_path: rel_slash,
                        is_user_code: false,
                    });
                } else if let Some(mod_name) = native_ext_module_name(&rel_slash)
                    && !is_excluded(&mod_name, excludes)
                {
                    let executable = is_exec_asset(path, &rel_slash, target_os);
                    index
                        .native_modules
                        .entry(mod_name)
                        .or_insert(IndexedNativeModule {
                            source_path: path.to_path_buf(),
                            rel_path: rel_slash,
                            executable,
                        });
                }
            }
        }
    }
}

/// Place `pywin32_system32/*.dll` (`pywintypes3XX.dll`, `pythoncom3XX.dll`) directly at `site/`
/// root so frozen `pywintypes.py` finds them on `sys.path` and `os.add_dll_directory` covers them.
fn collect_pywin32_system_dlls(
    site_dirs: &[PathBuf],
    assets_map: &mut BTreeMap<String, SiteAssetFile>,
) {
    for sp in site_dirs {
        let sys32 = sp.join("pywin32_system32");
        let Ok(entries) = fs::read_dir(&sys32) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().into_owned();
            if !fname.to_ascii_lowercase().ends_with(".dll") {
                continue;
            }
            assets_map
                .entry(fname.clone())
                .or_insert_with(|| SiteAssetFile {
                    source_path: path,
                    rel_path: fname,
                    is_native: true,
                    executable: true,
                });
        }
    }
}

fn path_to_module_name(rel_slash: &str) -> (String, bool) {
    let without_ext = match rel_slash.strip_suffix(".py") {
        Some(s) => s,
        None => return (String::new(), false),
    };
    if let Some(pkg) = without_ext.strip_suffix("/__init__") {
        (pkg.replace('/', "."), true)
    } else if without_ext == "__init__" {
        (String::new(), false)
    } else {
        (without_ext.replace('/', "."), false)
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_whole_package(
    pkg: &str,
    site_dirs: &[PathBuf],
    index: &ModuleIndex,
    excludes: &BTreeSet<String>,
    excluded_asset_prefixes: &[String],
    target_os: &str,
    modules_map: &mut BTreeMap<String, PythonModuleFile>,
    assets_map: &mut BTreeMap<String, SiteAssetFile>,
    seen_imports: &mut BTreeSet<String>,
    queue: &mut VecDeque<String>,
) {
    let prefix = format!("{pkg}.");
    for (mod_name, info) in &index.modules {
        if (mod_name == pkg || mod_name.starts_with(&prefix)) && !is_excluded(mod_name, excludes) {
            modules_map
                .entry(mod_name.clone())
                .or_insert_with(|| PythonModuleFile {
                    module_name: mod_name.clone(),
                    is_package: info.is_package,
                    source_path: info.source_path.clone(),
                    rel_py_path: info.rel_py_path.clone(),
                });
            enqueue_module(mod_name, seen_imports, queue);
        }
    }

    for sp in site_dirs {
        let pkg_dir = sp.join(pkg.replace('.', "/"));
        if pkg_dir.is_dir() {
            for entry in WalkDir::new(&pkg_dir)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                let Ok(rel) = path.strip_prefix(sp) else {
                    continue;
                };
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if is_non_runtime_package_asset(&rel_slash)
                    || is_excluded_asset(&rel_slash, excluded_asset_prefixes)
                {
                    continue;
                }
                let is_native = is_native_ext(&rel_slash);
                assets_map
                    .entry(rel_slash.clone())
                    .or_insert_with(|| SiteAssetFile {
                        source_path: path.to_path_buf(),
                        executable: is_exec_asset(path, &rel_slash, target_os),
                        rel_path: rel_slash,
                        is_native,
                    });
            }
        } else if let Ok(entries) = fs::read_dir(sp) {
            // Single-file package or top-level native extension matching `pkg`.
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().into_owned();
                if is_native_ext(&fname) && fname.split('.').next() == Some(pkg) {
                    assets_map
                        .entry(fname.clone())
                        .or_insert_with(|| SiteAssetFile {
                            executable: is_exec_asset(&path, &fname, target_os),
                            source_path: path,
                            rel_path: fname.clone(),
                            is_native: true,
                        });
                }
            }
        }
    }
}

fn collect_libs_dirs(
    site_dirs: &[PathBuf],
    libs_dirs: &BTreeSet<String>,
    excluded_asset_prefixes: &[String],
    target_os: &str,
    assets_map: &mut BTreeMap<String, SiteAssetFile>,
) {
    if libs_dirs.is_empty() {
        return;
    }
    for sp in site_dirs {
        let Ok(entries) = fs::read_dir(sp) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            if !libs_dirs.contains(&dir_name.to_ascii_lowercase()) {
                continue;
            }
            for item in WalkDir::new(&path)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                if !item.file_type().is_file() {
                    continue;
                }
                let file_path = item.path();
                let Ok(rel) = file_path.strip_prefix(sp) else {
                    continue;
                };
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if rel_slash.contains("/__pycache__/")
                    || is_excluded_asset(&rel_slash, excluded_asset_prefixes)
                {
                    continue;
                }
                let is_native = is_native_ext(&rel_slash);
                assets_map
                    .entry(rel_slash.clone())
                    .or_insert_with(|| SiteAssetFile {
                        source_path: file_path.to_path_buf(),
                        executable: is_exec_asset(file_path, &rel_slash, target_os),
                        rel_path: rel_slash,
                        is_native,
                    });
            }
        }
    }
}

fn collect_dist_info(
    site_dirs: &[PathBuf],
    dist_prefixes: &BTreeSet<String>,
    assets_map: &mut BTreeMap<String, SiteAssetFile>,
) {
    let keep_files = [
        "METADATA",
        "entry_points.txt",
        "top_level.txt",
        "INSTALLER",
        "RECORD",
    ];
    for sp in site_dirs {
        let Ok(entries) = fs::read_dir(sp) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            let Some(base) = dir_name.strip_suffix(".dist-info") else {
                continue;
            };
            let dist_name = base.split('-').next().unwrap_or(base);
            if !dist_prefixes.contains(&normalize_dist_name(dist_name)) {
                continue;
            }
            for keep in keep_files {
                let candidate = path.join(keep);
                if candidate.is_file() {
                    let rel = format!("{dir_name}/{keep}");
                    assets_map
                        .entry(rel.clone())
                        .or_insert_with(|| SiteAssetFile {
                            source_path: candidate,
                            rel_path: rel,
                            is_native: false,
                            executable: false,
                        });
                }
            }
        }
    }
}

fn enqueue_module(
    mod_name: &str,
    seen: &mut BTreeSet<String>,
    queue: &mut VecDeque<String>,
) -> bool {
    if seen.insert(mod_name.to_string()) {
        queue.push_back(mod_name.to_string());
        true
    } else {
        false
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    resolved
}

fn normalize_asset_prefix(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/").to_ascii_lowercase();
    while s.starts_with('/') {
        s.remove(0);
    }
    if !s.is_empty() && !s.ends_with('/') {
        s.push('/');
    }
    s
}

fn is_excluded_asset(rel_slash: &str, prefixes: &[String]) -> bool {
    if prefixes.is_empty() {
        return false;
    }
    let lower = rel_slash.to_ascii_lowercase();
    prefixes.iter().any(|p| lower.starts_with(p))
}

fn normalize_source_asset_prefix(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/").to_ascii_lowercase();
    while s.starts_with('/') {
        s.remove(0);
    }
    if s.is_empty() || !s.contains('/') || s.split('/').any(|seg| seg == ".." || seg == ".") {
        return String::new();
    }
    s
}

fn collect_source_assets(
    site_dirs: &[PathBuf],
    prefixes: &[String],
    excluded_asset_prefixes: &[String],
    assets_map: &mut BTreeMap<String, SiteAssetFile>,
) {
    if prefixes.is_empty() {
        return;
    }
    let mut walk_dirs = BTreeSet::new();
    for p in prefixes {
        if let Some((dir, _)) = p.rsplit_once('/')
            && !dir.is_empty()
        {
            walk_dirs.insert(dir.to_string());
        }
    }
    for sp in site_dirs {
        for rel_dir in &walk_dirs {
            let dir = sp.join(rel_dir);
            if !dir.is_dir() {
                continue;
            }
            for entry in WalkDir::new(&dir).follow_links(false).into_iter().flatten() {
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path();
                let Ok(rel) = path.strip_prefix(sp) else {
                    continue;
                };
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                let lower = rel_slash.to_ascii_lowercase();
                if !lower.ends_with(".py")
                    || lower.contains("/__pycache__/")
                    || is_excluded_asset(&rel_slash, excluded_asset_prefixes)
                    || !prefixes.iter().any(|p| lower.starts_with(p))
                {
                    continue;
                }
                assets_map
                    .entry(rel_slash.clone())
                    .or_insert_with(|| SiteAssetFile {
                        source_path: path.to_path_buf(),
                        rel_path: rel_slash,
                        is_native: false,
                        executable: false,
                    });
            }
        }
    }
}

/// Filter non-runtime source/typing/agent/link-library files when collecting whole packages from `site-packages`.
/// Keeps `cffi/*.h` because `cffi.recompiler` reads those headers when invoked at runtime.
fn is_non_runtime_package_asset(rel_slash: &str) -> bool {
    let lower = rel_slash.to_ascii_lowercase();
    if lower.contains("/__pycache__/")
        || lower.starts_with(".agents/")
        || lower.contains("/.agents/")
    {
        return true;
    }
    let fname = lower.rsplit('/').next().unwrap_or(&lower);
    if fname == "py.typed" {
        return true;
    }
    if lower.ends_with(".py")
        || lower.ends_with(".pyc")
        || lower.ends_with(".pyo")
        || lower.ends_with(".pyi")
        || lower.ends_with(".pxd")
        || lower.ends_with(".pyx")
        || lower.ends_with(".c")
        || lower.ends_with(".map")
        || lower.ends_with(".pdb")
        || lower.ends_with(".lib")
    {
        return true;
    }
    lower == "urllib3/contrib/emscripten/emscripten_fetch_worker.js"
}

fn is_optional_pillow_gui_bridge(mod_name: &str) -> bool {
    matches!(
        mod_name,
        "PIL.ImageQt" | "PIL.ImageTk" | "PIL._tkinter_finder"
    )
}

fn is_optional_gui_target(top: &str) -> bool {
    matches!(
        top,
        "tkinter" | "_tkinter" | "PySide6" | "PyQt6" | "shiboken6"
    )
}

fn normalize_libs_dir(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." || trimmed.contains(['/', '\\']) {
        return String::new();
    }
    trimmed.to_ascii_lowercase()
}

fn is_excluded(mod_name: &str, excludes: &BTreeSet<String>) -> bool {
    let top = mod_name.split('.').next().unwrap_or(mod_name);
    if excludes.contains(mod_name) || excludes.contains(top) {
        return true;
    }
    let mut rest = mod_name;
    while let Some((prefix, _)) = rest.rsplit_once('.') {
        if excludes.contains(prefix) {
            return true;
        }
        rest = prefix;
    }
    false
}

fn normalize_dist_name(name: &str) -> String {
    name.to_ascii_lowercase().replace(['-', '.'], "_")
}

fn is_py_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_python_ext_module_file(fname: &str) -> bool {
    let lower = fname.to_ascii_lowercase();
    lower.ends_with(".pyd") || lower.ends_with(".so") || lower.ends_with(".dylib")
}

/// Map a slash-normalized relative path inside `site-packages` to its dotted Python module name
/// when it represents a native extension module (`.pyd`, `.so`, `.dylib`), stripping ABI suffixes
/// like `.cp312-win_amd64.pyd`, `.cpython-312-x86_64-linux-gnu.so`, or `.abi3.so`.
fn native_ext_module_name(rel_slash: &str) -> Option<String> {
    let (dir, fname) = match rel_slash.rsplit_once('/') {
        Some((d, f)) => (Some(d), f),
        None => (None, rel_slash),
    };
    if !is_python_ext_module_file(fname) {
        return None;
    }
    let stem = fname.split('.').next()?;
    if !is_py_identifier(stem) {
        return None;
    }
    if let Some(dir) = dir {
        let mut parts = Vec::new();
        for seg in dir.split('/') {
            if !is_py_identifier(seg) {
                return None;
            }
            parts.push(seg);
        }
        parts.push(stem);
        Some(parts.join("."))
    } else {
        Some(stem.to_string())
    }
}

fn is_native_ext(rel_or_name: &str) -> bool {
    let lower = rel_or_name.to_ascii_lowercase();
    lower.ends_with(".pyd")
        || lower.ends_with(".dll")
        || lower.ends_with(".so")
        || lower.contains(".so.")
        || lower.ends_with(".dylib")
}

fn is_exec_asset(source_path: &Path, rel_or_name: &str, target_os: &str) -> bool {
    if is_native_ext(rel_or_name) || rel_or_name.to_ascii_lowercase().ends_with(".exe") {
        return true;
    }
    if !target_os.eq_ignore_ascii_case("windows") {
        let fname = rel_or_name.rsplit('/').next().unwrap_or(rel_or_name);
        if !fname.contains('.') {
            return has_elf_or_macho_magic(source_path);
        }
    }
    false
}

fn has_elf_or_macho_magic(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 8];
    let Ok(n) = file.read(&mut buf) else {
        return false;
    };
    if n < 4 {
        return false;
    }
    let m = [buf[0], buf[1], buf[2], buf[3]];
    if m == [0x7f, b'E', b'L', b'F']
        || matches!(
            m,
            [0xfe, 0xed, 0xfa, 0xce]
                | [0xce, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xcf, 0xfa, 0xed, 0xfe]
        )
    {
        return true;
    }
    // Disambiguate Mach-O universal fat magic from Java class files (major version >= 45).
    m == [0xca, 0xfe, 0xba, 0xbe]
        && n >= 8
        && u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) <= 20
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fast-onepack-an-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn find_site_packages_windows_and_linux_layouts() {
        let tmp = temp_dir("sp");
        let win_venv = tmp.join("win");
        let win_sp = win_venv.join("Lib").join("site-packages");
        fs::create_dir_all(&win_sp).unwrap();
        assert_eq!(find_site_packages(&win_venv), vec![win_sp]);

        let nix_venv = tmp.join("nix");
        let nix_sp = nix_venv
            .join("lib")
            .join("python3.12")
            .join("site-packages");
        fs::create_dir_all(&nix_sp).unwrap();
        assert_eq!(find_site_packages(&nix_venv), vec![nix_sp.clone()]);

        assert_eq!(find_site_packages(&nix_sp), vec![nix_sp]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn analyze_project_discovers_transitive_user_modules_and_excludes_dev() {
        let tmp = temp_dir("graph");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(sp_dir.join("pytest")).unwrap();
        fs::create_dir_all(sp_dir.join("sqlite3")).unwrap();

        let entry = app_dir.join("main.py");
        fs::write(&entry, "import helper\nimport pytest\nimport sqlite3\n").unwrap();
        fs::write(app_dir.join("helper.py"), "VALUE = 1\n").unwrap();
        fs::write(sp_dir.join("pytest/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("sqlite3/__init__.py"), "").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "main".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let mod_names: BTreeSet<String> = res.modules.into_iter().map(|m| m.module_name).collect();
        assert!(mod_names.contains("main"));
        assert!(mod_names.contains("helper"));
        assert!(mod_names.contains("sqlite3"));
        assert!(!mod_names.contains("pytest"));
        assert!(res.visited_top_levels.iter().any(|t| t == "sqlite3"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn analyze_project_triggers_rules_collects_dist_info_and_native_assets() {
        let tmp = temp_dir("rules");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(sp_dir.join("fast_gmssld")).unwrap();
        fs::create_dir_all(sp_dir.join("fast_gmssld-0.3.0.dist-info")).unwrap();

        let entry = app_dir.join("svc.py");
        fs::write(&entry, "import fast_gmssld\n").unwrap();
        fs::write(sp_dir.join("fast_gmssld/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("fast_gmssld/_fast_gmssld.pyd"), b"not-a-pe").unwrap();
        fs::write(
            sp_dir.join("fast_gmssld-0.3.0.dist-info/METADATA"),
            "Name: fast-gmssld\nVersion: 0.3.0\n",
        )
        .unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "svc".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        assert!(res.triggered_rules.iter().any(|r| r == "fast_gmssld"));
        assert!(
            res.assets
                .iter()
                .any(|a| a.is_native && a.rel_path == "fast_gmssld/_fast_gmssld.pyd")
        );
        assert!(
            res.assets
                .iter()
                .any(|a| !a.is_native && a.rel_path == "fast_gmssld-0.3.0.dist-info/METADATA")
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn skips_venvs_caches_and_explicit_ignore_dirs() {
        let tmp = temp_dir("ignores");
        let app_dir = tmp.join("build").join("bench");
        fs::create_dir_all(&app_dir).unwrap();
        let entry = app_dir.join("app.py");
        fs::write(&entry, "X = 1\n").unwrap();

        let custom_cache = app_dir.join("my-cache");
        for polluted in [
            app_dir.join(".venv-pilot").join("bad1.py"),
            app_dir.join("venv").join("bad2.py"),
            app_dir.join("node_modules").join("bad3.py"),
            app_dir.join("dist-out").join("bad4.py"),
            app_dir.join("runtimes").join("bad5.py"),
            custom_cache.join("tcl").join("WmDefault.py"),
        ] {
            fs::create_dir_all(polluted.parent().unwrap()).unwrap();
            fs::write(polluted, "invalid python syntax ((( \t \n").unwrap();
        }
        fs::write(app_dir.join("sibling.py"), "Y = 2\n").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![custom_cache],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let mods: BTreeSet<String> = res.modules.into_iter().map(|m| m.module_name).collect();
        assert!(mods.contains("app"));
        assert!(mods.contains("sibling"));
        assert_eq!(mods.len(), 2, "unexpected modules indexed: {mods:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn exclude_asset_prefixes_normalizes_and_matches_case_insensitively() {
        let prefixes = vec![normalize_asset_prefix(r"\PySide6\metatypes")];
        assert_eq!(prefixes, vec!["pyside6/metatypes/"]);
        assert!(is_excluded_asset(
            "PySide6/metatypes/qt6core.json",
            &prefixes
        ));
        assert!(!is_excluded_asset(
            "PySide6/plugins/platforms/qwindows.dll",
            &prefixes
        ));
        assert!(!is_excluded_asset(
            "PySide6/metatypes_extra/a.bin",
            &prefixes
        ));
    }

    #[test]
    fn normalize_libs_dir_and_dotted_module_excludes() {
        assert_eq!(normalize_libs_dir("Pillow.libs/"), "pillow.libs");
        assert_eq!(normalize_libs_dir(r" numpy.libs\ "), "numpy.libs");
        assert_eq!(normalize_libs_dir("../escape"), "");
        assert_eq!(normalize_libs_dir("a/b.libs"), "");
        assert_eq!(normalize_libs_dir("."), "");

        let excludes: BTreeSet<String> = ["numpy.testing.tests", "numpy.f2py.tests"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(is_excluded("numpy.testing.tests", &excludes));
        assert!(is_excluded("numpy.testing.tests.test_utils", &excludes));
        assert!(is_excluded("numpy.f2py.tests.test_f2py", &excludes));
        assert!(!is_excluded("numpy.testing", &excludes));
        assert!(!is_excluded("numpy.testing._private.utils", &excludes));
        assert!(!is_excluded("numpy.testing_extra", &excludes));
        assert!(!is_excluded("numpy.f2py.crackfortran", &excludes));
    }

    #[test]
    fn pillow_rule_collects_sibling_libs_dir_case_insensitively() {
        let tmp = temp_dir("pillow-libs");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(sp_dir.join("PIL")).unwrap();
        fs::create_dir_all(sp_dir.join("Pillow.libs")).unwrap();
        fs::create_dir_all(sp_dir.join("pillow-11.0.0.dist-info")).unwrap();

        let entry = app_dir.join("img.py");
        fs::write(&entry, "from PIL import Image\n").unwrap();
        fs::write(sp_dir.join("PIL/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("PIL/Image.py"), "").unwrap();
        fs::write(sp_dir.join("PIL/JpegImagePlugin.py"), "").unwrap();
        fs::write(sp_dir.join("PIL/_imaging.cp312-win_amd64.pyd"), b"not-a-pe").unwrap();
        fs::write(sp_dir.join("Pillow.libs/libjpeg-abc.dll"), b"not-a-pe").unwrap();
        fs::write(
            sp_dir.join("Pillow.libs/.load-order-pillow-11.0.0"),
            "libjpeg-abc.dll\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("pillow-11.0.0.dist-info/METADATA"),
            "Name: pillow\nVersion: 11.0.0\n",
        )
        .unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "img".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        assert!(res.triggered_rules.iter().any(|r| r == "pillow"));
        assert!(
            res.modules
                .iter()
                .any(|m| m.module_name == "PIL.JpegImagePlugin")
        );
        assert!(
            res.assets
                .iter()
                .any(|a| a.is_native && a.rel_path == "PIL/_imaging.cp312-win_amd64.pyd")
        );
        assert!(
            res.assets
                .iter()
                .any(|a| a.is_native && a.rel_path == "Pillow.libs/libjpeg-abc.dll")
        );
        assert!(
            res.assets
                .iter()
                .any(|a| !a.is_native && a.rel_path == "Pillow.libs/.load-order-pillow-11.0.0")
        );
        assert!(
            res.assets
                .iter()
                .any(|a| a.rel_path == "pillow-11.0.0.dist-info/METADATA")
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn numpy_rule_keeps_runtime_and_libs_and_prunes_tests_and_headers() {
        let tmp = temp_dir("numpy-rule");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in [
            "numpy/_core/tests/data",
            "numpy/_core/include/numpy",
            "numpy/_core/lib",
            "numpy/core/include/numpy",
            "numpy/f2py/tests",
            "numpy/random/tests",
            "numpy/testing/_private",
            "numpy/testing/tests",
            "numpy/distutils",
            "numpy.libs",
            "numpy-2.1.0.dist-info",
        ] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("calc.py");
        fs::write(&entry, "X = 1\n").unwrap();
        fs::write(sp_dir.join("numpy/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("numpy/_core/__init__.py"), "").unwrap();
        fs::write(
            sp_dir.join("numpy/_core/_multiarray_umath.cp312-win_amd64.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(
            sp_dir.join("numpy.libs/libscipy_openblas64_.dll"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(
            sp_dir.join("numpy.libs/.load-order-numpy-2.1.0"),
            "openblas\n",
        )
        .unwrap();
        fs::write(sp_dir.join("numpy/_core/tests/test_api.py"), "").unwrap();
        fs::write(sp_dir.join("numpy/_core/tests/data/fixture.npz"), b"data").unwrap();
        fs::write(
            sp_dir.join("numpy/_core/include/numpy/arrayobject.h"),
            "/*h*/",
        )
        .unwrap();
        fs::write(sp_dir.join("numpy/_core/lib/npymath.lib"), b"lib").unwrap();
        fs::write(sp_dir.join("numpy/core/include/numpy/old.h"), "/*h*/").unwrap();
        fs::write(sp_dir.join("numpy/f2py/tests/test_f2py.py"), "").unwrap();
        fs::write(sp_dir.join("numpy/random/tests/data.csv"), "a,b\n").unwrap();
        fs::write(sp_dir.join("numpy/testing/_private/utils.py"), "").unwrap();
        fs::write(sp_dir.join("numpy/testing/tests/test_utils.py"), "").unwrap();
        fs::write(sp_dir.join("numpy/distutils/core.py"), "").unwrap();
        fs::write(
            sp_dir.join("numpy-2.1.0.dist-info/METADATA"),
            "Name: numpy\nVersion: 2.1.0\n",
        )
        .unwrap();

        // Explicitly pass `include_packages = ["numpy"]` without importing numpy in `calc.py`
        // to exercise post-loop pruning when the package is collected before its rule fires.
        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "calc".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec!["numpy".into()],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        assert!(res.triggered_rules.iter().any(|r| r == "numpy"));
        let mods: BTreeSet<&str> = res.modules.iter().map(|m| m.module_name.as_str()).collect();
        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(mods.contains("numpy"));
        assert!(mods.contains("numpy._core"));
        assert!(!mods.contains("numpy._core.tests.test_api"));
        assert!(!mods.contains("numpy.f2py.tests.test_f2py"));
        assert!(mods.contains("numpy.testing._private.utils"));
        assert!(!mods.contains("numpy.testing.tests.test_utils"));
        assert!(!mods.contains("numpy.distutils.core"));

        assert!(assets.contains("numpy/_core/_multiarray_umath.cp312-win_amd64.pyd"));
        assert!(assets.contains("numpy.libs/libscipy_openblas64_.dll"));
        assert!(assets.contains("numpy.libs/.load-order-numpy-2.1.0"));
        assert!(assets.contains("numpy-2.1.0.dist-info/METADATA"));
        assert!(!assets.contains("numpy/_core/tests/data/fixture.npz"));
        assert!(!assets.contains("numpy/_core/include/numpy/arrayobject.h"));
        assert!(!assets.contains("numpy/_core/lib/npymath.lib"));
        assert!(!assets.contains("numpy/core/include/numpy/old.h"));
        assert!(!assets.contains("numpy/random/tests/data.csv"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn opencv_rule_keeps_config_source_assets_on_disk() {
        let tmp = temp_dir("opencv-source-assets");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(sp_dir.join("cv2/data")).unwrap();
        fs::create_dir_all(sp_dir.join("cv2/__pycache__")).unwrap();

        let entry = app_dir.join("app.py");
        fs::write(&entry, "X = 1\n").unwrap();
        fs::write(sp_dir.join("cv2/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("cv2/config.py"), "BINARIES_PATHS = []\n").unwrap();
        fs::write(
            sp_dir.join("cv2/config-3.py"),
            "PYTHON_EXTENSIONS_PATHS = []\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("cv2/config-3.12.py"),
            "PYTHON_EXTENSIONS_PATHS = []\n",
        )
        .unwrap();
        fs::write(sp_dir.join("cv2/version.py"), "ci_build = False\n").unwrap();
        fs::write(sp_dir.join("cv2/config-3.pyc"), b"pyc").unwrap();
        fs::write(sp_dir.join("cv2/__pycache__/config.py"), "").unwrap();
        fs::write(sp_dir.join("cv2/cv2.pyd"), b"not-a-pe").unwrap();
        fs::write(sp_dir.join("cv2/data/haarcascade.xml"), "<xml/>").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec!["cv2".into()],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        assert!(res.triggered_rules.iter().any(|r| r == "opencv"));
        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(assets.contains("cv2/config.py"));
        assert!(assets.contains("cv2/config-3.py"));
        assert!(assets.contains("cv2/config-3.12.py"));
        assert!(assets.contains("cv2/cv2.pyd"));
        assert!(assets.contains("cv2/data/haarcascade.xml"));
        assert!(!assets.contains("cv2/__init__.py"));
        assert!(!assets.contains("cv2/version.py"));
        assert!(!assets.contains("cv2/config-3.pyc"));
        assert!(!assets.contains("cv2/__pycache__/config.py"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn requests_certifi_and_cryptography_rules_collect_certs_and_native_bindings() {
        let tmp = temp_dir("net-crypto");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in [
            "requests",
            "urllib3/util",
            "charset_normalizer",
            "idna",
            "certifi",
            "cryptography/hazmat/bindings/openssl",
            "cryptography.libs",
            "cffi",
            "requests-2.32.3.dist-info",
            "certifi-2024.8.30.dist-info",
            "cryptography-43.0.1.dist-info",
        ] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("net.py");
        fs::write(&entry, "import requests\nimport cryptography\n").unwrap();
        for py in [
            "requests/__init__.py",
            "urllib3/__init__.py",
            "urllib3/util/retry.py",
            "charset_normalizer/__init__.py",
            "idna/__init__.py",
            "certifi/__init__.py",
            "cryptography/__init__.py",
            "cryptography/fernet.py",
            "cryptography/hazmat/bindings/openssl/binding.py",
            "cffi/__init__.py",
        ] {
            fs::write(sp_dir.join(py), "").unwrap();
        }
        fs::write(
            sp_dir.join("certifi/cacert.pem"),
            "-----BEGIN CERTIFICATE-----\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("charset_normalizer/md__mypyc.cp312-win_amd64.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(
            sp_dir.join("cryptography/hazmat/bindings/_rust.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(sp_dir.join("cryptography.libs/libssl-3.dll"), b"not-a-pe").unwrap();
        fs::write(
            sp_dir.join("_cffi_backend.cp312-win_amd64.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        for di in [
            "requests-2.32.3.dist-info/METADATA",
            "certifi-2024.8.30.dist-info/METADATA",
            "cryptography-43.0.1.dist-info/METADATA",
        ] {
            fs::write(sp_dir.join(di), "Name: pkg\n").unwrap();
        }

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "net".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let rules: BTreeSet<&str> = res.triggered_rules.iter().map(String::as_str).collect();
        assert!(rules.contains("requests"));
        assert!(rules.contains("certifi"));
        assert!(rules.contains("cryptography"));

        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(assets.contains("certifi/cacert.pem"));
        assert!(assets.contains("charset_normalizer/md__mypyc.cp312-win_amd64.pyd"));
        assert!(assets.contains("cryptography/hazmat/bindings/_rust.pyd"));
        assert!(assets.contains("cryptography.libs/libssl-3.dll"));
        assert!(assets.contains("_cffi_backend.cp312-win_amd64.pyd"));
        assert!(assets.contains("requests-2.32.3.dist-info/METADATA"));
        assert!(assets.contains("certifi-2024.8.30.dist-info/METADATA"));
        assert!(assets.contains("cryptography-43.0.1.dist-info/METADATA"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pillow_gui_bridges_and_yaml_do_not_over_trigger_rules() {
        let tmp = temp_dir("no-over-trigger");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in ["PIL", "yaml", "tkinter", "PySide6", "PyQt6", "uvicorn"] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("app.py");
        fs::write(&entry, "from PIL import Image\nimport yaml\n").unwrap();
        fs::write(sp_dir.join("PIL/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("PIL/Image.py"), "").unwrap();
        fs::write(sp_dir.join("PIL/ImageTk.py"), "import tkinter\n").unwrap();
        fs::write(sp_dir.join("PIL/_tkinter_finder.py"), "import tkinter\n").unwrap();
        fs::write(
            sp_dir.join("PIL/ImageQt.py"),
            "from PyQt6.QtCore import QBuffer\nfrom PySide6.QtGui import QImage\n",
        )
        .unwrap();
        fs::write(sp_dir.join("yaml/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("tkinter/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("PySide6/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("PyQt6/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("uvicorn/__init__.py"), "").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let rules: BTreeSet<&str> = res.triggered_rules.iter().map(String::as_str).collect();
        assert!(rules.contains("pillow"));
        assert!(!rules.contains("tkinter"));
        assert!(!rules.contains("pyside6"));
        assert!(!rules.contains("pyqt6"));
        assert!(!rules.contains("httptools"));
        assert!(!rules.contains("uvicorn"));

        let tops: BTreeSet<&str> = res.visited_top_levels.iter().map(String::as_str).collect();
        assert!(!tops.contains("tkinter"));
        assert!(!tops.contains("PySide6"));
        assert!(!tops.contains("PyQt6"));
        assert!(!tops.contains("uvicorn"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn native_ext_module_name_strips_abi_suffixes_and_skips_non_modules() {
        assert_eq!(
            native_ext_module_name("greenlet/_greenlet.cp312-win_amd64.pyd").as_deref(),
            Some("greenlet._greenlet")
        );
        assert_eq!(
            native_ext_module_name("orjson/orjson.cp312-win_amd64.pyd").as_deref(),
            Some("orjson.orjson")
        );
        assert_eq!(
            native_ext_module_name("greenlet/_greenlet.cpython-312-x86_64-linux-gnu.so").as_deref(),
            Some("greenlet._greenlet")
        );
        assert_eq!(
            native_ext_module_name("cryptography/hazmat/bindings/_rust.abi3.so").as_deref(),
            Some("cryptography.hazmat.bindings._rust")
        );
        assert_eq!(
            native_ext_module_name("_cffi_backend.cp312-win_amd64.pyd").as_deref(),
            Some("_cffi_backend")
        );
        assert_eq!(
            native_ext_module_name("pkg/sub/ext.dylib").as_deref(),
            Some("pkg.sub.ext")
        );
        assert_eq!(native_ext_module_name("numpy.libs/libopenblas.dll"), None);
        assert_eq!(native_ext_module_name("numpy.libs/libopenblas.so"), None);
        assert_eq!(native_ext_module_name("pkg/libfoo.so.1"), None);
        assert_eq!(native_ext_module_name("pkg/bad-name.pyd"), None);
    }

    #[test]
    fn relative_native_ext_imports_bundle_extensions_and_exclude_greenlet_tests() {
        let tmp = temp_dir("native-ext-imports");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in ["greenlet/tests", "orjson", "pkg/sub"] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("app.py");
        fs::write(&entry, "import greenlet\nimport orjson\nimport pkg.sub\n").unwrap();
        fs::write(
            sp_dir.join("greenlet/__init__.py"),
            "from ._greenlet import _C_API\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("greenlet/_greenlet.cp312-win_amd64.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(sp_dir.join("greenlet/tests/__init__.py"), "").unwrap();
        fs::write(
            sp_dir.join("greenlet/tests/_test_extension.cp312-win_amd64.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(sp_dir.join("orjson/__init__.py"), "from .orjson import *\n").unwrap();
        fs::write(
            sp_dir.join("orjson/orjson.cpython-312-x86_64-linux-gnu.so"),
            b"not-an-elf",
        )
        .unwrap();
        fs::write(sp_dir.join("pkg/__init__.py"), "").unwrap();
        fs::write(
            sp_dir.join("pkg/sub/__init__.py"),
            "from ._ext import run\n",
        )
        .unwrap();
        fs::write(sp_dir.join("pkg/sub/_ext.abi3.so"), b"not-an-elf").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry.clone(),
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir.clone()],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let mods: BTreeSet<&str> = res.modules.iter().map(|m| m.module_name.as_str()).collect();
        let asset_paths: Vec<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        let assets: BTreeSet<&str> = asset_paths.iter().copied().collect();
        assert_eq!(asset_paths.len(), assets.len(), "duplicate asset entries");
        assert!(res.triggered_rules.iter().any(|r| r == "greenlet"));
        assert!(mods.contains("greenlet"));
        assert!(mods.contains("orjson"));
        assert!(mods.contains("pkg"));
        assert!(mods.contains("pkg.sub"));
        assert!(assets.contains("greenlet/_greenlet.cp312-win_amd64.pyd"));
        assert!(assets.contains("orjson/orjson.cpython-312-x86_64-linux-gnu.so"));
        assert!(assets.contains("pkg/sub/_ext.abi3.so"));
        assert!(!mods.contains("greenlet.tests"));
        assert!(!assets.contains("greenlet/tests/_test_extension.cp312-win_amd64.pyd"));

        // Even when whole `greenlet` is explicitly requested, test extensions stay excluded.
        let whole_res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec!["greenlet".into()],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();
        let whole_assets: BTreeSet<&str> = whole_res
            .assets
            .iter()
            .map(|a| a.rel_path.as_str())
            .collect();
        assert!(whole_assets.contains("greenlet/_greenlet.cp312-win_amd64.pyd"));
        assert!(!whole_assets.contains("greenlet/tests/_test_extension.cp312-win_amd64.pyd"));
        assert!(
            !whole_res
                .modules
                .iter()
                .any(|m| m.module_name.starts_with("greenlet.tests"))
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tzdata_and_sqlalchemy_rules_collect_zoneinfo_and_sqlite_deps() {
        let tmp = temp_dir("tzdata-sqlalchemy");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        let sp_empty = tmp.join("site-packages-no-tz");
        for dir in [
            "tzdata/zoneinfo/America",
            "tzdata-2025.1.dist-info",
            "sqlalchemy/dialects/sqlite",
            "aiosqlite",
            "greenlet",
            "SQLAlchemy-2.0.38.dist-info",
            "aiosqlite-0.21.0.dist-info",
            "greenlet-3.1.1.dist-info",
        ] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&sp_empty).unwrap();
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("db.py");
        fs::write(&entry, "import zoneinfo\nimport sqlalchemy\n").unwrap();
        fs::write(sp_dir.join("tzdata/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("tzdata/zoneinfo/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("tzdata/zoneinfo/America/__init__.py"), "").unwrap();
        fs::write(
            sp_dir.join("tzdata/zoneinfo/America/New_York"),
            b"TZif2data",
        )
        .unwrap();
        fs::write(sp_dir.join("tzdata/zones"), b"America/New_York\n").unwrap();
        fs::write(
            sp_dir.join("tzdata-2025.1.dist-info/METADATA"),
            "Name: tzdata\n",
        )
        .unwrap();
        fs::write(sp_dir.join("sqlalchemy/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("sqlalchemy/dialects/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("sqlalchemy/dialects/sqlite/__init__.py"), "").unwrap();
        fs::write(
            sp_dir.join("sqlalchemy/dialects/sqlite/pysqlite.py"),
            "import sqlite3\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("sqlalchemy/dialects/sqlite/aiosqlite.py"),
            "import aiosqlite\n",
        )
        .unwrap();
        fs::write(sp_dir.join("aiosqlite/__init__.py"), "import sqlite3\n").unwrap();
        fs::write(
            sp_dir.join("greenlet/__init__.py"),
            "from ._greenlet import _C_API\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("greenlet/_greenlet.cp312-win_amd64.pyd"),
            b"not-a-pe",
        )
        .unwrap();
        for di in [
            "SQLAlchemy-2.0.38.dist-info/METADATA",
            "aiosqlite-0.21.0.dist-info/METADATA",
            "greenlet-3.1.1.dist-info/METADATA",
        ] {
            fs::write(sp_dir.join(di), "Name: pkg\n").unwrap();
        }

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry.clone(),
            entry_module: "db".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let rules: BTreeSet<&str> = res.triggered_rules.iter().map(String::as_str).collect();
        let mods: BTreeSet<&str> = res.modules.iter().map(|m| m.module_name.as_str()).collect();
        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(rules.contains("tzdata"));
        assert!(rules.contains("sqlalchemy"));
        assert!(rules.contains("greenlet"));
        assert!(mods.contains("tzdata.zoneinfo.America"));
        assert!(assets.contains("tzdata/zoneinfo/America/New_York"));
        assert!(assets.contains("tzdata/zones"));
        assert!(assets.contains("tzdata-2025.1.dist-info/METADATA"));
        assert!(mods.contains("sqlalchemy.dialects.sqlite.pysqlite"));
        assert!(mods.contains("sqlalchemy.dialects.sqlite.aiosqlite"));
        assert!(mods.contains("aiosqlite"));
        assert!(mods.contains("greenlet"));
        assert!(assets.contains("greenlet/_greenlet.cp312-win_amd64.pyd"));
        assert!(assets.contains("SQLAlchemy-2.0.38.dist-info/METADATA"));
        assert!(assets.contains("aiosqlite-0.21.0.dist-info/METADATA"));
        assert!(assets.contains("greenlet-3.1.1.dist-info/METADATA"));
        assert!(res.visited_modules.iter().any(|m| m == "sqlite3"));

        // Safe no-op when `tzdata` is not installed.
        let tz_only_dir = tmp.join("app_tz_only");
        fs::create_dir_all(&tz_only_dir).unwrap();
        let tz_only = tz_only_dir.join("tz_only.py");
        fs::write(&tz_only, "import zoneinfo\n").unwrap();
        let no_tz = analyze_project(&AnalyzeRequest {
            entry_file: tz_only,
            entry_module: "tz_only".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_empty],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();
        assert!(no_tz.triggered_rules.iter().any(|r| r == "tzdata"));
        assert!(no_tz.assets.is_empty());
        assert_eq!(no_tz.modules.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pywin32_rule_flattens_pth_subdirs_and_collects_system32_dlls() {
        let tmp = temp_dir("pywin32");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in [
            "docker/transport",
            "win32/lib",
            "win32/test",
            "pywin32_system32",
            "pywin32-308.dist-info",
            "docker-7.1.0.dist-info",
        ] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("ctl.py");
        fs::write(&entry, "import docker\n").unwrap();
        fs::write(
            sp_dir.join("docker/__init__.py"),
            "from . import transport\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("docker/transport/__init__.py"),
            "from . import npipesocket\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("docker/transport/npipesocket.py"),
            "import pywintypes\nimport win32api\nimport win32event\nimport win32file\nimport win32pipe\n",
        )
        .unwrap();
        for pyd in [
            "win32api.pyd",
            "win32file.pyd",
            "win32pipe.pyd",
            "win32event.pyd",
            "_win32sysloader.pyd",
            "win32security.pyd",
        ] {
            fs::write(sp_dir.join("win32").join(pyd), b"not-a-pe").unwrap();
        }
        fs::write(
            sp_dir.join("win32/lib/pywintypes.py"),
            "import _win32sysloader\n",
        )
        .unwrap();
        fs::write(sp_dir.join("win32/lib/win32con.py"), "X = 1\n").unwrap();
        fs::write(sp_dir.join("win32/test/test_win32.py"), "").unwrap();
        fs::write(
            sp_dir.join("pywin32_system32/pywintypes312.dll"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(
            sp_dir.join("pywin32_system32/pythoncom312.dll"),
            b"not-a-pe",
        )
        .unwrap();
        fs::write(
            sp_dir.join("pywin32-308.dist-info/METADATA"),
            "Name: pywin32\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("pywin32.pth"),
            "# .pth file for the PyWin32 extensions\nwin32\nwin32\\lib\nPythonwin\nimport pywin32_bootstrap\n",
        )
        .unwrap();
        fs::write(
            sp_dir.join("docker-7.1.0.dist-info/METADATA"),
            "Name: docker\n",
        )
        .unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "ctl".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir.clone()],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: Some("windows".into()),
        })
        .unwrap();

        assert!(res.triggered_rules.iter().any(|r| r == "pywin32"));
        let py_mod = res
            .modules
            .iter()
            .find(|m| m.module_name == "pywintypes")
            .unwrap();
        assert_eq!(py_mod.rel_py_path, "pywintypes.py");
        let con_mod = res
            .modules
            .iter()
            .find(|m| m.module_name == "win32con")
            .unwrap();
        assert_eq!(con_mod.rel_py_path, "win32con.py");
        assert!(
            !res.modules
                .iter()
                .any(|m| m.module_name.contains("test_win32"))
        );

        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        for expected in [
            "win32api.pyd",
            "win32file.pyd",
            "win32pipe.pyd",
            "win32event.pyd",
            "_win32sysloader.pyd",
            "pywintypes312.dll",
            "pythoncom312.dll",
            "pywin32-308.dist-info/METADATA",
            "docker-7.1.0.dist-info/METADATA",
        ] {
            assert!(
                assets.contains(expected),
                "missing {expected} in {assets:?}"
            );
        }
        assert!(!assets.contains("win32security.pyd"));

        // Non-pywin32 app must not trigger pywin32 or pull any DLLs.
        let plain_dir = tmp.join("app_plain");
        fs::create_dir_all(&plain_dir).unwrap();
        let plain = plain_dir.join("plain.py");
        fs::write(&plain, "X = 42\n").unwrap();
        let plain_res = analyze_project(&AnalyzeRequest {
            entry_file: plain,
            entry_module: "plain".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir.clone()],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();
        assert!(!plain_res.triggered_rules.iter().any(|r| r == "pywin32"));
        assert!(plain_res.assets.is_empty());

        // Direct import of a pywin32 extension outside hidden_imports (win32security) also works.
        let sec_dir = tmp.join("app_sec");
        fs::create_dir_all(&sec_dir).unwrap();
        let sec = sec_dir.join("sec.py");
        fs::write(&sec, "import win32security\n").unwrap();
        let sec_res = analyze_project(&AnalyzeRequest {
            entry_file: sec,
            entry_module: "sec".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: Some("windows".into()),
        })
        .unwrap();
        assert!(sec_res.triggered_rules.iter().any(|r| r == "pywin32"));
        assert!(
            sec_res
                .assets
                .iter()
                .any(|a| a.rel_path == "win32security.pyd")
        );
        assert!(
            sec_res
                .assets
                .iter()
                .any(|a| a.rel_path == "pywintypes312.dll")
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parse_pth_entries_handles_pywin32_comments_imports_dedup_and_escapes() {
        let tmp = temp_dir("pth-parser");
        let sp = tmp.join("site-packages");
        let outside = tmp.join("outside");
        for dir in ["win32/lib", "vendor/sub", "nested/real"] {
            fs::create_dir_all(sp.join(dir)).unwrap();
        }
        fs::create_dir_all(&outside).unwrap();
        let abs_outside = outside.to_string_lossy().replace('\\', "/");
        let content = format!(
            "\u{feff}# pywin32-style .pth\n\
             \n\
               win32  \n\
             win32\\lib\n\
             ./win32\n\
             win32/../win32/lib\n\
             nested/../vendor/sub\n\
             missing_dir\n\
             Pythonwin\n\
             import pywin32_bootstrap\n\
             import os; os.system('evil')\n\
             import\tignored\n\
             ../outside\n\
             win32/../../outside\n\
             {abs_outside}\n\
             /etc\n\
             C:\\Windows\\System32\n\
             .\n\
             ..\n"
        );

        let dirs = parse_pth_entries(&sp, &content, "windows");
        assert_eq!(
            dirs,
            vec![
                sp.join("win32"),
                sp.join("win32").join("lib"),
                sp.join("vendor").join("sub"),
            ]
        );

        // Verify a generic non-pywin32 `.pth` file exposes both flat modules and packages.
        let app_dir = tmp.join("app_src");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(sp.join("vendor/sub/mypkg")).unwrap();
        fs::write(sp.join("vendor/sub/helper_mod.py"), "import mypkg.leaf\n").unwrap();
        fs::write(sp.join("vendor/sub/mypkg/__init__.py"), "").unwrap();
        fs::write(sp.join("vendor/sub/mypkg/leaf.py"), "VAL = 7\n").unwrap();
        fs::write(sp.join("custom.pth"), "vendor/sub\n").unwrap();
        let entry = app_dir.join("main.py");
        fs::write(&entry, "import helper_mod\n").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "main".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();
        let mods: BTreeMap<&str, &str> = res
            .modules
            .iter()
            .map(|m| (m.module_name.as_str(), m.rel_py_path.as_str()))
            .collect();
        assert_eq!(mods.get("helper_mod"), Some(&"helper_mod.py"));
        assert_eq!(mods.get("mypkg"), Some(&"mypkg/__init__.py"));
        assert_eq!(mods.get("mypkg.leaf"), Some(&"mypkg/leaf.py"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pillow_numpy_cryptography_have_zero_duplicate_entries() {
        let tmp = temp_dir("no-dupes");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in [
            "PIL",
            "Pillow.libs",
            "numpy/_core",
            "numpy.libs",
            "cryptography/hazmat/bindings",
            "cryptography.libs",
        ] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("combo.py");
        fs::write(
            &entry,
            "from PIL import Image\nimport numpy\nfrom cryptography.hazmat.bindings import _rust\n",
        )
        .unwrap();
        fs::write(sp_dir.join("PIL/__init__.py"), "from . import _imaging\n").unwrap();
        fs::write(sp_dir.join("PIL/Image.py"), "").unwrap();
        fs::write(sp_dir.join("PIL/_imaging.cp312-win_amd64.pyd"), b"x").unwrap();
        fs::write(sp_dir.join("Pillow.libs/libjpeg.dll"), b"x").unwrap();
        fs::write(sp_dir.join("numpy/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("numpy/_core/__init__.py"), "").unwrap();
        fs::write(
            sp_dir.join("numpy/_core/_multiarray_umath.cp312-win_amd64.pyd"),
            b"x",
        )
        .unwrap();
        fs::write(sp_dir.join("numpy.libs/libopenblas.dll"), b"x").unwrap();
        fs::write(sp_dir.join("cryptography/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("cryptography/hazmat/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("cryptography/hazmat/bindings/__init__.py"), "").unwrap();
        fs::write(sp_dir.join("cryptography/hazmat/bindings/_rust.pyd"), b"x").unwrap();
        fs::write(sp_dir.join("cryptography.libs/libssl.dll"), b"x").unwrap();
        fs::write(sp_dir.join("_cffi_backend.cp312-win_amd64.pyd"), b"x").unwrap();

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "combo".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let mod_names: Vec<&str> = res.modules.iter().map(|m| m.module_name.as_str()).collect();
        let mod_set: BTreeSet<&str> = mod_names.iter().copied().collect();
        assert_eq!(mod_names.len(), mod_set.len(), "duplicate module entries");

        let asset_names: Vec<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        let asset_set: BTreeSet<&str> = asset_names.iter().copied().collect();
        assert_eq!(
            asset_names.len(),
            asset_set.len(),
            "duplicate asset entries"
        );

        assert!(asset_set.contains("PIL/_imaging.cp312-win_amd64.pyd"));
        assert!(asset_set.contains("numpy/_core/_multiarray_umath.cp312-win_amd64.pyd"));
        assert!(asset_set.contains("cryptography/hazmat/bindings/_rust.pyd"));
        assert!(asset_set.contains("_cffi_backend.cp312-win_amd64.pyd"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_whole_package_drops_non_runtime_junk_and_keeps_runtime_assets() {
        let tmp = temp_dir("dev-junk");
        let app_dir = tmp.join("app_src");
        let sp_dir = tmp.join("site-packages");
        for dir in [
            "fastapi/.agents/skills/fastapi",
            "httptools/parser",
            "websockets",
            "urllib3/contrib/emscripten",
            "certifi",
            "cffi",
        ] {
            fs::create_dir_all(sp_dir.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();

        let entry = app_dir.join("app.py");
        fs::write(&entry, "X = 1\n").unwrap();
        for f in [
            ("fastapi/__init__.py", ""),
            ("fastapi/py.typed", ""),
            ("fastapi/.agents/skills/fastapi/SKILL.md", "# doc\n"),
            ("httptools/__init__.py", ""),
            ("httptools/parser/cparser.pxd", "cdef extern:\n"),
            ("httptools/parser/parser.pyx", "cdef class P:\n"),
            ("httptools/parser/types.pyi", "class P: ...\n"),
            ("websockets/__init__.py", ""),
            ("websockets/speedups.c", "/* c src */\n"),
            ("urllib3/__init__.py", ""),
            (
                "urllib3/contrib/emscripten/emscripten_fetch_worker.js",
                "// js\n",
            ),
            ("certifi/__init__.py", ""),
            ("certifi/cacert.pem", "-----BEGIN CERTIFICATE-----\n"),
            ("cffi/__init__.py", ""),
            ("cffi/_cffi_include.h", "/* header */\n"),
        ] {
            fs::write(sp_dir.join(f.0), f.1).unwrap();
        }

        let res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp_dir],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![
                "fastapi".into(),
                "httptools".into(),
                "websockets".into(),
                "urllib3".into(),
                "certifi".into(),
                "cffi".into(),
            ],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: None,
        })
        .unwrap();

        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(assets.contains("certifi/cacert.pem"), "assets={assets:?}");
        assert!(assets.contains("cffi/_cffi_include.h"), "assets={assets:?}");

        for dropped in [
            "fastapi/py.typed",
            "fastapi/.agents/skills/fastapi/SKILL.md",
            "httptools/parser/cparser.pxd",
            "httptools/parser/parser.pyx",
            "httptools/parser/types.pyi",
            "websockets/speedups.c",
            "urllib3/contrib/emscripten/emscripten_fetch_worker.js",
        ] {
            assert!(
                !assets.contains(dropped),
                "expected {dropped} to be filtered out, assets={assets:?}"
            );
        }

        assert!(is_non_runtime_package_asset("fastapi/PY.TYPED"));
        assert!(is_non_runtime_package_asset(".agents/notes.md"));
        assert!(is_non_runtime_package_asset("pkg/Foo.PXD"));
        assert!(is_non_runtime_package_asset(
            "pydeck/nbextension/static/index.js.map"
        ));
        assert!(is_non_runtime_package_asset("foo/bar.pdb"));
        assert!(is_non_runtime_package_asset("foo/BAR.PDB"));
        assert!(is_non_runtime_package_asset("torch/lib/fbgemm.lib"));
        assert!(is_non_runtime_package_asset("torch/lib/C10.LIB"));
        assert!(!is_non_runtime_package_asset("torch/lib/torch_cpu.dll"));
        assert!(!is_non_runtime_package_asset("cffi/parse_c_type.h"));
        assert!(!is_non_runtime_package_asset(
            "lxml/isoschematron/resources/iso-schematron.xsl"
        ));
        assert!(!is_non_runtime_package_asset("pkg/custom_worker.js"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn wave3a_tiktoken_source_asset_and_os_scoped_rules() {
        let tmp = temp_dir("wave3a");
        let app_dir = tmp.join("app_src");
        let sp = tmp.join("site-packages");
        for dir in [
            "tiktoken",
            "tiktoken_ext",
            "lxml/includes",
            "lxml/isoschematron/resources",
            "webview",
            "gunicorn",
        ] {
            fs::create_dir_all(sp.join(dir)).unwrap();
        }
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(sp.join("tiktoken/__init__.py"), "").unwrap();
        fs::write(
            sp.join("tiktoken_ext/openai_public.py"),
            "ENCODING_CONSTRUCTORS = {}\n",
        )
        .unwrap();
        fs::write(sp.join("lxml/__init__.py"), "").unwrap();
        fs::write(sp.join("lxml/includes/etree_defs.h"), "/* dev */\n").unwrap();
        fs::write(
            sp.join("lxml/isoschematron/resources/iso-schematron.xsl"),
            "<xsl:stylesheet/>\n",
        )
        .unwrap();
        fs::write(sp.join("webview/__init__.py"), "").unwrap();
        fs::write(sp.join("gunicorn/__init__.py"), "").unwrap();

        let entry = app_dir.join("app.py");
        fs::write(
            &entry,
            "import tiktoken\nimport lxml\nimport webview\nimport gunicorn\n",
        )
        .unwrap();

        let win = analyze_project(&AnalyzeRequest {
            entry_file: entry.clone(),
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp.clone()],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: Some("windows".into()),
        })
        .unwrap();
        let win_assets: BTreeSet<&str> = win.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(win_assets.contains("tiktoken_ext/openai_public.py"));
        assert!(win_assets.contains("lxml/isoschematron/resources/iso-schematron.xsl"));
        assert!(!win_assets.contains("lxml/includes/etree_defs.h"));
        assert!(win.triggered_rules.iter().any(|r| r == "pywebview"));
        assert!(win.triggered_rules.iter().any(|r| r == "pywebview_win"));
        assert!(!win.triggered_rules.iter().any(|r| r == "gunicorn"));

        let linux = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: Some("linux".into()),
        })
        .unwrap();
        assert!(linux.triggered_rules.iter().any(|r| r == "pywebview"));
        assert!(!linux.triggered_rules.iter().any(|r| r == "pywebview_win"));
        assert!(linux.triggered_rules.iter().any(|r| r == "gunicorn"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn target_os_filters_pywin32_rule_and_pth_dedup() {
        let tmp = temp_dir("target-os-filter");
        let app_dir = tmp.join("app_src");
        let sp = tmp.join("site-packages");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(sp.join("docker")).unwrap();
        fs::create_dir_all(sp.join("win32")).unwrap();
        fs::create_dir_all(sp.join("Win32")).unwrap();
        fs::create_dir_all(sp.join("pywin32_system32")).unwrap();
        fs::write(sp.join("docker/__init__.py"), "").unwrap();
        fs::write(sp.join("pywin32_system32/pywintypes312.dll"), b"dll").unwrap();
        let entry = app_dir.join("app.py");
        fs::write(&entry, "import docker\n").unwrap();

        for os in ["linux", "macos"] {
            let res = analyze_project(&AnalyzeRequest {
                entry_file: entry.clone(),
                entry_module: "app".into(),
                venv_dir: None,
                extra_site_dirs: vec![sp.clone()],
                extra_src_dirs: vec![],
                extra_ignore_dirs: vec![],
                hidden_imports: vec![],
                exclude_modules: vec![],
                include_packages: vec![],
                rule_files: vec![],
                qt_trim: QtTrimOptions::default(),
                target_os: Some(os.into()),
            })
            .unwrap();
            assert!(
                !res.triggered_rules.iter().any(|r| r == "pywin32"),
                "pywin32 must not trigger on {os}"
            );
            assert!(
                !res.assets.iter().any(|a| a.rel_path == "pywintypes312.dll"),
                "pywin32 DLLs must not be collected on {os}"
            );
        }

        let win_res = analyze_project(&AnalyzeRequest {
            entry_file: entry,
            entry_module: "app".into(),
            venv_dir: None,
            extra_site_dirs: vec![sp.clone()],
            extra_src_dirs: vec![],
            extra_ignore_dirs: vec![],
            hidden_imports: vec![],
            exclude_modules: vec![],
            include_packages: vec![],
            rule_files: vec![],
            qt_trim: QtTrimOptions::default(),
            target_os: Some("windows".into()),
        })
        .unwrap();
        assert!(win_res.triggered_rules.iter().any(|r| r == "pywin32"));
        assert!(
            win_res
                .assets
                .iter()
                .any(|a| a.rel_path == "pywintypes312.dll")
        );

        // Verify target-OS `.pth` case-sensitivity dedup (independent of host OS).
        let pth = "win32\nWin32\n";
        let win_dirs = parse_pth_entries(&sp, pth, "windows");
        assert_eq!(win_dirs.len(), 1);
        let linux_dirs = parse_pth_entries(&sp, pth, "linux");
        assert_eq!(linux_dirs.len(), 2);

        // Verify extensionless ELF/Mach-O helper detection on Unix targets only.
        let helper = tmp.join("QtWebEngineProcess");
        fs::write(&helper, b"\x7fELF\x02\x01\x01\x00rest").unwrap();
        assert!(is_exec_asset(
            &helper,
            "PySide6/Qt/libexec/QtWebEngineProcess",
            "linux"
        ));
        assert!(!is_exec_asset(
            &helper,
            "PySide6/Qt/libexec/QtWebEngineProcess",
            "windows"
        ));
        let macho = tmp.join("MachHelper");
        fs::write(&macho, [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0x00, 0x00, 0x01]).unwrap();
        assert!(is_exec_asset(
            &macho,
            "PySide6/Qt/libexec/MachHelper",
            "macos"
        ));
        let text = tmp.join("README");
        fs::write(&text, b"not a binary").unwrap();
        assert!(!is_exec_asset(&text, "pkg/README", "linux"));

        assert_eq!(target_os_from_triple("x86_64-pc-windows-msvc"), "windows");
        assert_eq!(target_os_from_triple("aarch64-apple-darwin"), "macos");
        assert_eq!(target_os_from_triple("x86_64-unknown-linux-gnu"), "linux");

        let _ = fs::remove_dir_all(&tmp);
    }
}
