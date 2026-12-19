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
use crate::native::list_dynamic_deps;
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
    let index = index_python_modules(&normalized_roots, &excludes, &ignore_dirs);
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
                    batch_files.push((mod_name, info.is_package, info.source_path.clone()));
                }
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
                    }
                }
                parsed_cache.insert(path, stmts);
            }
        }

        // 3. Fire any declarative rules triggered by discovered top-level packages.
        let mut added_new = false;
        for rule in &rules {
            if triggered_rules.contains(&rule.name) {
                continue;
            }
            if rule.triggers.iter().any(|t| visited_top_levels.contains(t)) {
                triggered_rules.insert(rule.name.clone());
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
    if !excluded_asset_prefixes.is_empty() {
        assets_map.retain(|rel, _| !is_excluded_asset(rel, &excluded_asset_prefixes));
    }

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
                            executable: is_exec_asset(&fname),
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
            let dep_lower = dep.to_ascii_lowercase();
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

struct ModuleIndex {
    modules: HashMap<String, IndexedModule>,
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
) -> ModuleIndex {
    let mut modules = HashMap::new();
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
            if path.extension().and_then(|s| s.to_str()) != Some("py") {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_slash = rel.to_string_lossy().replace('\\', "/");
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
        }
    }
    ModuleIndex { modules }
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
                if rel_slash.contains("/__pycache__/")
                    || rel_slash.ends_with(".py")
                    || rel_slash.ends_with(".pyc")
                    || rel_slash.ends_with(".pyo")
                    || rel_slash.ends_with(".pyi")
                    || is_excluded_asset(&rel_slash, excluded_asset_prefixes)
                {
                    continue;
                }
                let is_native = is_native_ext(&rel_slash);
                assets_map
                    .entry(rel_slash.clone())
                    .or_insert_with(|| SiteAssetFile {
                        source_path: path.to_path_buf(),
                        executable: is_exec_asset(&rel_slash),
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
                            source_path: path,
                            rel_path: fname.clone(),
                            is_native: true,
                            executable: is_exec_asset(&fname),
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
                        executable: is_exec_asset(&rel_slash),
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

fn is_native_ext(rel_or_name: &str) -> bool {
    let lower = rel_or_name.to_ascii_lowercase();
    lower.ends_with(".pyd")
        || lower.ends_with(".dll")
        || lower.ends_with(".so")
        || lower.contains(".so.")
        || lower.ends_with(".dylib")
}

fn is_exec_asset(rel_or_name: &str) -> bool {
    is_native_ext(rel_or_name) || rel_or_name.to_ascii_lowercase().ends_with(".exe")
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

        let excludes: BTreeSet<String> = ["numpy.testing", "numpy.f2py.tests"]
            .into_iter()
            .map(String::from)
            .collect();
        assert!(is_excluded("numpy.testing", &excludes));
        assert!(is_excluded("numpy.testing._private.utils", &excludes));
        assert!(is_excluded("numpy.f2py.tests.test_f2py", &excludes));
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
        })
        .unwrap();

        assert!(res.triggered_rules.iter().any(|r| r == "numpy"));
        let mods: BTreeSet<&str> = res.modules.iter().map(|m| m.module_name.as_str()).collect();
        let assets: BTreeSet<&str> = res.assets.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(mods.contains("numpy"));
        assert!(mods.contains("numpy._core"));
        assert!(!mods.contains("numpy._core.tests.test_api"));
        assert!(!mods.contains("numpy.f2py.tests.test_f2py"));
        assert!(!mods.contains("numpy.testing._private.utils"));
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
}
