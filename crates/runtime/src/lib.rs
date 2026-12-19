use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use fast_onepack_archive::{Codec, EntryKind, InputEntry, InputSource};
use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tar::Archive as TarArchive;
use thiserror::Error;
use walkdir::WalkDir;

const PBS_REPO: &str = "astral-sh/python-build-standalone";
/// Verified fallback release tag if GitHub API lookup is unavailable or rate-limited.
pub const DEFAULT_FALLBACK_TAG: &str = "20261215";
/// Last `python-build-standalone` release tag containing Python 3.10 builds.
pub const DEFAULT_PY310_FALLBACK_TAG: &str = "20261009";

/// Split a Python version string like `"3.14t"` or `"3.14.11t"` into `("3.14", "t")`
/// or `("3.14.11", "t")`; regular builds return `(trimmed, "")`.
pub fn split_python_version_abi(version: &str) -> (&str, &'static str) {
    let trimmed = version.trim();
    if let Some(base) = trimmed.strip_suffix('t')
        && !base.is_empty()
        && base.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        (base, "t")
    } else {
        (trimmed, "")
    }
}

fn version_matches_request(candidate: &str, requested: &str) -> bool {
    let (cand_base, cand_abi) = split_python_version_abi(candidate);
    let (req_base, req_abi) = split_python_version_abi(requested);
    if cand_abi != req_abi {
        return false;
    }
    if req_base.split('.').count() >= 3 {
        cand_base == req_base
    } else {
        cand_base == req_base || cand_base.starts_with(&format!("{req_base}."))
    }
}

fn version_sort_key(version: &str) -> (u32, u32, u32, &'static str) {
    let (base, abi) = split_python_version_abi(version);
    let mut parts = base.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    let maj = parts.next().unwrap_or(0);
    let min = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    (maj, min, patch, abi)
}

fn is_py310_request(requested: &str) -> bool {
    let (base, abi) = split_python_version_abi(requested);
    abi.is_empty() && (base == "3.10" || base.starts_with("3.10."))
}

fn default_fallback_tag_for(requested: &str) -> &'static str {
    if is_py310_request(requested) {
        DEFAULT_PY310_FALLBACK_TAG
    } else {
        DEFAULT_FALLBACK_TAG
    }
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("HTTP error: {0}")]
    Http(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported target triple: {0}")]
    UnsupportedTarget(String),
    #[error(
        "no matching python-build-standalone asset for Python {version} ({target}) in tag {tag}"
    )]
    AssetNotFound {
        version: String,
        target: String,
        tag: String,
    },
    #[error("SHA-256 verification failed for {asset}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },
    #[error("unsafe tar path: {0}")]
    UnsafeTarPath(String),
}

pub type Result<T> = std::result::Result<T, RuntimeError>;

/// Supported packaging target triples (Windows, Linux, and macOS).
pub fn host_target() -> Result<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    return Ok("x86_64-pc-windows-msvc");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    return Ok("x86_64-unknown-linux-gnu");
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    return Ok("aarch64-unknown-linux-gnu");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return Ok("aarch64-apple-darwin");
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return Ok("x86_64-apple-darwin");
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
    )))]
    return Err(RuntimeError::UnsupportedTarget(format!(
        "{}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )));
}

pub fn is_supported_target(target: &str) -> bool {
    matches!(
        target,
        "x86_64-pc-windows-msvc"
            | "x86_64-unknown-linux-gnu"
            | "aarch64-unknown-linux-gnu"
            | "aarch64-apple-darwin"
            | "x86_64-apple-darwin"
    )
}

pub fn is_windows_target(target: &str) -> bool {
    target.contains("windows")
}

/// Default cache root directory (`%LOCALAPPDATA%\fast-onepack` on Windows, `~/.cache/fast-onepack` on Linux).
pub fn default_cache_root() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("FAST_ONEPACK_CACHE_DIR")
        && !override_dir.is_empty()
    {
        return PathBuf::from(override_dir);
    }
    dirs::cache_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("fast-onepack")
}

pub fn runtime_cache_dir() -> PathBuf {
    default_cache_root().join("runtimes")
}

/// Resolved standalone Python runtime living in the local cache.
#[derive(Debug, Clone)]
pub struct ResolvedRuntime {
    pub python_version: String,
    pub release_tag: String,
    pub target: String,
    pub root_dir: PathBuf,
    pub python_rel_exe: String,
}

impl ResolvedRuntime {
    pub fn python_exe(&self) -> PathBuf {
        self.root_dir.join(&self.python_rel_exe)
    }

    /// ABI suffix (`"t"` for free-threaded builds, `""` for standard builds).
    pub fn abi_suffix(&self) -> &'static str {
        split_python_version_abi(&self.python_version).1
    }

    pub fn major_minor(&self) -> String {
        let (base, abi) = split_python_version_abi(&self.python_version);
        let parts: Vec<&str> = base.split('.').collect();
        if parts.len() >= 2 {
            format!("{}.{}{abi}", parts[0], parts[1])
        } else {
            format!("{base}{abi}")
        }
    }

    /// Compact major+minor(+ABI) tag, e.g. `"312"` for Python 3.12.16 or `"314t"` for 3.14.11t.
    pub fn compact_version(&self) -> String {
        let (base, abi) = split_python_version_abi(&self.python_version);
        let parts: Vec<&str> = base.split('.').collect();
        if parts.len() >= 2 {
            format!("{}{}{abi}", parts[0], parts[1])
        } else {
            format!("{}{abi}", base.replace('.', ""))
        }
    }

    /// Relative path inside the runtime root where CPython's built-in `zipimport` searches stdlib.
    pub fn stdlib_zip_rel_path(&self) -> String {
        let compact = self.compact_version();
        if is_windows_target(&self.target) {
            format!("python{compact}.zip")
        } else {
            format!("lib/python{compact}.zip")
        }
    }

    /// Stdlib root directory inside the extracted `python-build-standalone` runtime.
    pub fn stdlib_dir(&self) -> PathBuf {
        if is_windows_target(&self.target) {
            self.root_dir.join("Lib")
        } else {
            self.root_dir
                .join("lib")
                .join(format!("python{}", self.major_minor()))
        }
    }
}

/// Options controlling import-aware pruning of optional stdlib native/GUI libraries.
#[derive(Debug, Clone, Copy, Default)]
pub struct RuntimeTrimOptions {
    pub keep_sqlite: bool,
    pub keep_xml: bool,
    pub keep_tkinter: bool,
    pub keep_tix: bool,
    pub keep_ssl: bool,
    pub keep_decimal: bool,
    pub keep_compression: bool,
    pub keep_unicodedata: bool,
    pub keep_ctypes: bool,
}

impl RuntimeTrimOptions {
    pub fn keep_all() -> Self {
        Self {
            keep_sqlite: true,
            keep_xml: true,
            keep_tkinter: true,
            keep_tix: true,
            keep_ssl: true,
            keep_decimal: true,
            keep_compression: true,
            keep_unicodedata: true,
            keep_ctypes: true,
        }
    }
}

/// Compile trimmed stdlib `.py` sources (plus `sitecustomize.pyc`) into a cached `python3XX.zip`
/// containing only `.pyc` bytecode (zero `.py` source files left in packaged `runtime/` or `site/`).
///
/// When `deflate == false` (`ZIP_STORED`), outer `zstd` compression in `--onefile` achieves a
/// smaller archive and faster zero-inflate stdlib imports; when `deflate == true`, `--onedir`
/// stays compact on disk.
pub fn ensure_stdlib_zip(
    runtime: &ResolvedRuntime,
    compiler_python: &Path,
    deflate: bool,
) -> Result<PathBuf> {
    let sc_hash =
        hex::encode(&Sha256::digest(fast_onepack_archive::SITECUSTOMIZE_PY.as_bytes())[..4]);
    let mode_tag = if deflate { "deflate" } else { "stored" };
    let zip_name = format!(
        "{}-{}+{}-{mode_tag}-{sc_hash}.zip",
        runtime.target, runtime.python_version, runtime.release_tag
    );
    let cache_dir = default_cache_root().join("stdlib-zips");
    fs::create_dir_all(&cache_dir)?;
    let zip_path = cache_dir.join(zip_name);
    if zip_path.is_file() {
        return Ok(zip_path);
    }

    let stdlib_root = runtime.stdlib_dir();
    if !stdlib_root.is_dir() {
        return Err(RuntimeError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!("stdlib directory not found: {}", stdlib_root.display()),
        )));
    }

    // Collect every non-bloat `.py` file inside the runtime stdlib.
    let mut py_files: Vec<(PathBuf, String)> = Vec::new();
    for entry_res in WalkDir::new(&stdlib_root).follow_links(false) {
        let entry = entry_res.map_err(io::Error::other)?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("py") {
            continue;
        }
        let rel_from_rt = path
            .strip_prefix(&runtime.root_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if should_trim_runtime_path(&rel_from_rt) {
            continue;
        }
        let rel_in_stdlib = path
            .strip_prefix(&stdlib_root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        py_files.push((path.to_path_buf(), rel_in_stdlib));
    }
    py_files.sort_by(|a, b| a.1.cmp(&b.1));

    let tmp_zip = zip_path.with_extension(format!("zip.tmp-{}", std::process::id()));
    let sc_src_path = cache_dir.join(format!("sitecustomize-{}.py", std::process::id()));
    fs::write(&sc_src_path, fast_onepack_archive::SITECUSTOMIZE_PY)?;
    let job_file = cache_dir.join(format!("jobs-{}.json", std::process::id()));
    let mut jobs: Vec<serde_json::Value> = py_files
        .iter()
        .map(|(src, rel)| {
            serde_json::json!({
                "src": src.to_string_lossy(),
                "rel": rel,
            })
        })
        .collect();
    jobs.push(serde_json::json!({
        "src": sc_src_path.to_string_lossy(),
        "rel": "sitecustomize.py",
    }));
    fs::write(&job_file, serde_json::to_vec(&jobs)?)?;

    let py_script = r#"
import importlib._bootstrap_external as be
import json, os, sys, zipfile
from concurrent.futures import ThreadPoolExecutor

jobs_path, out_path, deflate_flag = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
with open(jobs_path, "r", encoding="utf-8") as jf:
    jobs = json.load(jf)

def compile_one(job):
    with open(job["src"], "rb") as f:
        src = f.read()
    rel = job["rel"]
    code = compile(src, rel, "exec", dont_inherit=True, optimize=0)
    data = be._code_to_timestamp_pyc(code, 0, len(src))
    pyc_name = rel[:-3] + ".pyc"
    return (pyc_name, data)

with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 4)) as ex:
    compiled = list(ex.map(compile_one, jobs))

comp = zipfile.ZIP_DEFLATED if deflate_flag else zipfile.ZIP_STORED
with zipfile.ZipFile(out_path, "w", compression=comp, compresslevel=6 if deflate_flag else None) as zf:
    for pyc_name, data in compiled:
        info = zipfile.ZipInfo(pyc_name, date_time=(2020, 1, 1, 0, 0, 0))
        info.compress_type = comp
        zf.writestr(info, data)
"#;

    let output = std::process::Command::new(compiler_python)
        .arg("-I")
        .arg("-c")
        .arg(py_script)
        .arg(&job_file)
        .arg(&tmp_zip)
        .arg(if deflate { "1" } else { "0" })
        .output()?;
    let _ = fs::remove_file(&job_file);
    let _ = fs::remove_file(&sc_src_path);
    if !output.status.success() {
        let _ = fs::remove_file(&tmp_zip);
        return Err(RuntimeError::Io(io::Error::other(format!(
            "failed to compile stdlib zip:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ))));
    }

    if let Err(err) = fs::rename(&tmp_zip, &zip_path) {
        let _ = fs::remove_file(&tmp_zip);
        if zip_path.is_file() {
            return Ok(zip_path);
        }
        return Err(err.into());
    }
    Ok(zip_path)
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// Requested Python version, e.g. `"3.12"` or `"3.12.16"`.
    pub python_version: String,
    /// Target triple (`x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`).
    pub target: String,
    /// Optional pinned release tag (e.g. `"20261215"`). If `None`, uses latest release or local cache.
    pub release_tag: Option<String>,
    /// Optional local `.tar.gz` tarball (offline mode).
    pub local_tarball: Option<PathBuf>,
    /// Skip SHA-256 verification when explicitly requested.
    pub skip_checksum: bool,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Known exact versions inside the verified fallback release tags (`20261215`, and `20261009` for `3.10`).
fn fallback_full_version(requested: &str) -> Option<&'static str> {
    match requested.trim() {
        "3.10" => Some("3.10.22"),
        "3.11" => Some("3.11.18"),
        "3.12" => Some("3.12.16"),
        "3.13" => Some("3.13.18"),
        "3.13t" => Some("3.13.18t"),
        "3.14" => Some("3.14.11"),
        "3.14t" => Some("3.14.11t"),
        "3.15" => Some("3.15.3"),
        "3.15t" => Some("3.15.3t"),
        _ => None,
    }
}

/// Return the relative path of the Python executable inside an extracted runtime dir.
pub fn python_rel_exe_for_target(target: &str) -> &'static str {
    if is_windows_target(target) {
        "python.exe"
    } else {
        "bin/python3"
    }
}

/// Fetch (or reuse cached) `python-build-standalone` runtime.
pub fn ensure_runtime(opts: &FetchOptions) -> Result<ResolvedRuntime> {
    if !is_supported_target(&opts.target) {
        return Err(RuntimeError::UnsupportedTarget(opts.target.clone()));
    }
    let cache_base = runtime_cache_dir().join(&opts.target);
    fs::create_dir_all(&cache_base)?;

    // 1. Offline local tarball supplied explicitly.
    if let Some(tarball) = &opts.local_tarball {
        let file_name = tarball
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("local-python.tar.gz");
        let (ver, tag) = parse_pbs_filename(file_name)
            .unwrap_or_else(|| (opts.python_version.clone(), "local".to_string()));
        let dest = cache_base.join(format!("{ver}+{tag}"));
        if !dest.join(".ready").is_file() {
            extract_pbs_tarball(tarball, &dest)?;
        }
        return Ok(ResolvedRuntime {
            python_version: ver,
            release_tag: tag,
            target: opts.target.clone(),
            root_dir: dest,
            python_rel_exe: python_rel_exe_for_target(&opts.target).to_string(),
        });
    }

    // 2. Reuse matching cached runtime if already extracted.
    if let Some(cached) = find_cached_runtime(
        &cache_base,
        &opts.python_version,
        opts.release_tag.as_deref(),
        &opts.target,
    ) {
        return Ok(cached);
    }

    // 3. Resolve release metadata from GitHub Releases (or fallback pinned tag).
    let (tag, asset_name, download_url, ver) = resolve_release_asset(opts)?;
    let dest = cache_base.join(format!("{ver}+{tag}"));
    if dest.join(".ready").is_file() {
        return Ok(ResolvedRuntime {
            python_version: ver,
            release_tag: tag,
            target: opts.target.clone(),
            root_dir: dest,
            python_rel_exe: python_rel_exe_for_target(&opts.target).to_string(),
        });
    }

    let downloads_dir = default_cache_root().join("downloads");
    fs::create_dir_all(&downloads_dir)?;
    let tar_path = downloads_dir.join(&asset_name);

    if !tar_path.is_file() {
        eprintln!("[fast-onepack] downloading {asset_name} ...");
        download_file(&download_url, &tar_path)?;
    }

    if !opts.skip_checksum
        && let Some(expected) = fetch_expected_sha256(&tag, &asset_name)
    {
        let actual = sha256_file(&tar_path)?;
        if !actual.eq_ignore_ascii_case(&expected) {
            let _ = fs::remove_file(&tar_path);
            return Err(RuntimeError::ChecksumMismatch {
                asset: asset_name,
                expected,
                actual,
            });
        }
    }

    eprintln!(
        "[fast-onepack] extracting {asset_name} -> {}",
        dest.display()
    );
    extract_pbs_tarball(&tar_path, &dest)?;

    Ok(ResolvedRuntime {
        python_version: ver,
        release_tag: tag,
        target: opts.target.clone(),
        root_dir: dest,
        python_rel_exe: python_rel_exe_for_target(&opts.target).to_string(),
    })
}

fn find_cached_runtime(
    cache_base: &Path,
    requested_version: &str,
    required_tag: Option<&str>,
    target: &str,
) -> Option<ResolvedRuntime> {
    let entries = fs::read_dir(cache_base).ok()?;
    let req = requested_version.trim();
    let mut candidates: Vec<(String, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join(".ready").is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((ver, tag)) = name.split_once('+') else {
            continue;
        };
        if let Some(rt) = required_tag
            && tag != rt
        {
            continue;
        }
        let matches = version_matches_request(ver, req);
        if matches {
            candidates.push((ver.to_string(), tag.to_string(), path));
        }
    }
    candidates.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| version_sort_key(&b.0).cmp(&version_sort_key(&a.0)))
    });
    candidates
        .into_iter()
        .next()
        .map(|(ver, tag, root_dir)| ResolvedRuntime {
            python_version: ver,
            release_tag: tag,
            target: target.to_string(),
            root_dir,
            python_rel_exe: python_rel_exe_for_target(target).to_string(),
        })
}

fn resolve_release_asset(opts: &FetchOptions) -> Result<(String, String, String, String)> {
    // PBS dropped Python 3.10 after tag `20261009`, so pin untagged 3.10 lookups there directly.
    let effective_tag = opts
        .release_tag
        .as_deref()
        .or_else(|| is_py310_request(&opts.python_version).then_some(DEFAULT_PY310_FALLBACK_TAG));
    let api_url = match effective_tag {
        Some(tag) => format!("https://api.github.com/repos/{PBS_REPO}/releases/tags/{tag}"),
        None => format!("https://api.github.com/repos/{PBS_REPO}/releases/latest"),
    };

    let api_res = ureq::get(&api_url)
        .set("User-Agent", "fast-onepack/0.1")
        .set("Accept", "application/vnd.github+json")
        .call();

    if let Ok(resp) = api_res
        && let Ok(release) = resp.into_json::<GithubRelease>()
    {
        let req = opts.python_version.trim();
        let (_, req_abi) = split_python_version_abi(req);
        let suffix = if req_abi == "t" {
            format!("-{}-freethreaded-install_only_stripped.tar.gz", opts.target)
        } else {
            format!("-{}-install_only_stripped.tar.gz", opts.target)
        };
        let mut matched: Vec<(&GithubAsset, String)> = release
            .assets
            .iter()
            .filter_map(|asset| {
                if !asset.name.starts_with("cpython-") || !asset.name.ends_with(&suffix) {
                    return None;
                }
                let (ver, _) = parse_pbs_filename(&asset.name)?;
                version_matches_request(&ver, req).then_some((asset, ver))
            })
            .collect();
        matched.sort_by(|a, b| version_sort_key(&b.1).cmp(&version_sort_key(&a.1)));
        if let Some((asset, ver)) = matched.into_iter().next() {
            return Ok((
                release.tag_name,
                asset.name.clone(),
                asset.browser_download_url.clone(),
                ver,
            ));
        }
        return Err(RuntimeError::AssetNotFound {
            version: opts.python_version.clone(),
            target: opts.target.clone(),
            tag: release.tag_name,
        });
    }

    // Fallback: deterministic URL for pinned tag when GitHub API is unreachable/rate-limited.
    let tag = opts
        .release_tag
        .clone()
        .unwrap_or_else(|| default_fallback_tag_for(&opts.python_version).to_string());
    let ver = fallback_full_version(&opts.python_version)
        .map(str::to_string)
        .unwrap_or_else(|| opts.python_version.trim().to_string());
    let (ver_base, ver_abi) = split_python_version_abi(&ver);
    if ver_base.split('.').count() < 3 {
        return Err(RuntimeError::AssetNotFound {
            version: opts.python_version.clone(),
            target: opts.target.clone(),
            tag,
        });
    }
    let flavor = if ver_abi == "t" { "-freethreaded" } else { "" };
    let asset_name = format!(
        "cpython-{ver_base}+{tag}-{}{flavor}-install_only_stripped.tar.gz",
        opts.target
    );
    let url = format!("https://github.com/{PBS_REPO}/releases/download/{tag}/{asset_name}");
    Ok((tag, asset_name, url, ver))
}

fn fetch_expected_sha256(tag: &str, asset_name: &str) -> Option<String> {
    let url = format!("https://github.com/{PBS_REPO}/releases/download/{tag}/SHA256SUMS");
    let resp = ureq::get(&url)
        .set("User-Agent", "fast-onepack/0.1")
        .call()
        .ok()?;
    let text = resp.into_string().ok()?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sum), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let clean = name.trim_start_matches('*');
        if clean == asset_name {
            return Some(sum.to_string());
        }
    }
    None
}

fn download_file(url: &str, dest: &Path) -> Result<()> {
    let resp = ureq::get(url)
        .set("User-Agent", "fast-onepack/0.1")
        .call()
        .map_err(|e| RuntimeError::Http(format!("failed to download {url}: {e}")))?;

    let tmp = dest.with_extension("tar.gz.part");
    let mut reader = resp.into_reader();
    let mut writer = io::BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    io::copy(&mut reader, &mut writer)?;
    writer.flush()?;
    drop(writer);
    fs::rename(&tmp, dest)?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Parse `cpython-3.12.16+20261215-x86_64-pc-windows-msvc-install_only_stripped.tar.gz` or
/// free-threaded `cpython-3.14.11+20261215-x86_64-pc-windows-msvc-freethreaded-install_only_stripped.tar.gz`
/// (returning `"3.14.11t"` for free-threaded archives).
pub fn parse_pbs_filename(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("cpython-")?;
    let (ver, after_plus) = rest.split_once('+')?;
    let (tag, flavor) = after_plus.split_once('-')?;
    let is_freethreaded = flavor.contains("-freethreaded-")
        || flavor.contains("-freethreaded+")
        || flavor.ends_with("-freethreaded");
    let version = if is_freethreaded && !ver.ends_with('t') {
        format!("{ver}t")
    } else {
        ver.to_string()
    };
    Some((version, tag.to_string()))
}

fn extract_pbs_tarball(tar_gz: &Path, dest_dir: &Path) -> Result<()> {
    let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let dir_name = dest_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("runtime");
    let tmp_dir = parent.join(format!("{dir_name}.tmp-{}", std::process::id()));
    if tmp_dir.exists() {
        let _ = fs::remove_dir_all(&tmp_dir);
    }
    fs::create_dir_all(&tmp_dir)?;

    let file = File::open(tar_gz)?;
    let gz = GzDecoder::new(io::BufReader::with_capacity(1 << 20, file));
    let mut archive = TarArchive::new(gz);

    let extract_res = (|| -> Result<()> {
        for entry_res in archive.entries()? {
            let mut entry = entry_res?;
            let path = entry.path()?.into_owned();
            // python-build-standalone tarballs nest everything under `python/`.
            let stripped = match path.strip_prefix("python") {
                Ok(p) => p.to_path_buf(),
                Err(_) => path,
            };
            if stripped.as_os_str().is_empty() {
                continue;
            }
            for comp in stripped.components() {
                match comp {
                    Component::Normal(_) => {}
                    _ => {
                        return Err(RuntimeError::UnsafeTarPath(stripped.display().to_string()));
                    }
                }
            }
            let out_path = tmp_dir.join(&stripped);
            let entry_type = entry.header().entry_type();
            if entry_type.is_dir() {
                fs::create_dir_all(&out_path)?;
            } else if entry_type.is_symlink() {
                if let Some(p) = out_path.parent() {
                    fs::create_dir_all(p)?;
                }
                if let Some(link_name) = entry.link_name()? {
                    let target_str = link_name.to_string_lossy().into_owned();
                    create_runtime_symlink(&out_path, &target_str)?;
                }
            } else if entry_type.is_file() {
                if let Some(p) = out_path.parent() {
                    fs::create_dir_all(p)?;
                }
                let mut out_file = File::create(&out_path)?;
                io::copy(&mut entry, &mut out_file)?;
                drop(out_file);
                #[cfg(unix)]
                if let Ok(mode) = entry.header().mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
                }
            }
        }
        fs::write(tmp_dir.join(".ready"), b"ok")?;
        Ok(())
    })();

    if let Err(err) = extract_res {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_dir, dest_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        if dest_dir.join(".ready").is_file() {
            return Ok(());
        }
        return Err(err.into());
    }
    Ok(())
}

#[cfg(unix)]
fn create_runtime_symlink(link_path: &Path, target: &str) -> io::Result<()> {
    if link_path.symlink_metadata().is_ok() {
        let _ = fs::remove_file(link_path);
    }
    std::os::unix::fs::symlink(target, link_path)
}

#[cfg(not(unix))]
fn create_runtime_symlink(link_path: &Path, target: &str) -> io::Result<()> {
    let target_path = link_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(target);
    if target_path.is_file() {
        fs::copy(&target_path, link_path)?;
    }
    Ok(())
}

/// Check whether a relative path inside a `python-build-standalone` runtime should be stripped
/// to keep packaged non-GUI binaries lean.
pub fn should_trim_runtime_path(rel_slash: &str) -> bool {
    should_trim_runtime_path_opts(rel_slash, false)
}

/// Same as [`should_trim_runtime_path`], optionally retaining Tcl/Tk libraries and `tkinter/`.
pub fn should_trim_runtime_path_opts(rel_slash: &str, keep_tkinter: bool) -> bool {
    if rel_slash == ".ready" {
        return true;
    }
    let lower = rel_slash.to_ascii_lowercase();
    let lower_dir = format!("{lower}/");
    let always_trim_prefixes = [
        "include/",
        "libs/",
        "scripts/",
        "share/",
        "tcl/nmake/",
        "lib/pkgconfig/",
        "lib/python3.",
        "dlls/_test",
        "dlls/_msi",
        "dlls/winsound",
    ];
    let tk_trim_prefixes = [
        "tcl/",
        "lib/tcl",
        "lib/tk",
        "lib/itcl",
        "lib/tdbc",
        "lib/thread2",
        "lib/thread3",
        "dlls/tcl",
        "dlls/tk",
        "dlls/_tkinter",
    ];
    for prefix in always_trim_prefixes {
        if prefix == "lib/python3." {
            // Only trim known bloat subdirs inside `lib/python3.X/` on Linux/macOS.
            if lower.starts_with("lib/python3.")
                && let Some((_, rest)) = lower.split_once('/')
                && let Some((_, inner)) = rest.split_once('/')
                && is_stdlib_bloat(inner, keep_tkinter)
            {
                return true;
            }
        } else if lower.starts_with(prefix) || lower_dir.starts_with(prefix) {
            return true;
        }
    }
    if !keep_tkinter
        && tk_trim_prefixes
            .iter()
            .any(|prefix| lower.starts_with(prefix) || lower_dir.starts_with(prefix))
    {
        return true;
    }
    if let Some(inner) = lower.strip_prefix("lib/")
        && is_stdlib_bloat(inner, keep_tkinter)
    {
        return true;
    }
    if keep_tkinter && (lower == "tcl/tclconfig.sh" || lower == "tcl/tclooconfig.sh") {
        return true;
    }
    lower.ends_with(".pdb") || lower.ends_with(".a") || lower.ends_with(".lib")
}

fn is_stdlib_bloat(inner_lower: &str, keep_tkinter: bool) -> bool {
    let inner_dir = format!("{inner_lower}/");
    let bloat = [
        "test/",
        "tests/",
        "idlelib/",
        "turtledemo/",
        "ensurepip/",
        "site-packages/",
        "lib2to3/",
        "pydoc_data/",
        "venv/",
        "__pycache__/",
    ];
    if bloat.iter().any(|p| inner_dir.starts_with(p)) {
        return true;
    }
    if !keep_tkinter && inner_dir.starts_with("tkinter/") {
        return true;
    }
    inner_lower.contains("/__pycache__/")
        || inner_lower.ends_with(".pyc")
        || inner_lower.ends_with(".pyo")
}

/// Check whether a relative path inside a `python-build-standalone` runtime should be stripped
/// when stdlib `.py` sources are packaged into `python3XX.zip` instead of kept on disk.
pub fn should_trim_runtime_path_with_zip(rel_slash: &str, trim: RuntimeTrimOptions) -> bool {
    if should_trim_runtime_path_opts(rel_slash, trim.keep_tkinter) {
        return true;
    }
    let lower = rel_slash.to_ascii_lowercase();
    // Always drop GUI launcher & test C extensions.
    if lower == "pythonw.exe"
        || lower.starts_with("dlls/_ctypes_test")
        || lower.contains("/lib-dynload/_ctypes_test")
        || lower.contains("/lib-dynload/_test")
        || (!trim.keep_tkinter && lower.contains("/lib-dynload/_tkinter"))
    {
        return true;
    }
    if !trim.keep_sqlite
        && (lower == "dlls/sqlite3.dll"
            || lower == "dlls/_sqlite3.pyd"
            || lower.contains("/lib-dynload/_sqlite3")
            || lower.starts_with("lib/libsqlite3"))
    {
        return true;
    }
    if !trim.keep_xml
        && (lower == "dlls/pyexpat.pyd"
            || lower == "dlls/_elementtree.pyd"
            || lower.contains("/lib-dynload/pyexpat")
            || lower.contains("/lib-dynload/_elementtree"))
    {
        return true;
    }
    if !trim.keep_tix && (lower.starts_with("tcl/tix") || lower.starts_with("lib/tix")) {
        return true;
    }
    if !trim.keep_ssl
        && (lower.starts_with("dlls/libcrypto")
            || lower.starts_with("dlls/libssl")
            || lower.starts_with("dlls/_ssl")
            || lower.starts_with("dlls/_hashlib")
            || lower.starts_with("lib/libcrypto")
            || lower.starts_with("lib/libssl")
            || lower.contains("/lib-dynload/_ssl")
            || lower.contains("/lib-dynload/_hashlib"))
    {
        return true;
    }
    if !trim.keep_decimal
        && (lower.starts_with("dlls/_decimal") || lower.contains("/lib-dynload/_decimal"))
    {
        return true;
    }
    if !trim.keep_compression
        && (lower.starts_with("dlls/_lzma")
            || lower.starts_with("dlls/_bz2")
            || lower.contains("/lib-dynload/_lzma")
            || lower.contains("/lib-dynload/_bz2")
            || lower.starts_with("lib/liblzma")
            || lower.starts_with("lib/libbz2"))
    {
        return true;
    }
    if !trim.keep_unicodedata
        && (lower.starts_with("dlls/unicodedata") || lower.contains("/lib-dynload/unicodedata"))
    {
        return true;
    }
    if !trim.keep_ctypes
        && (lower.starts_with("dlls/_ctypes")
            || lower.starts_with("dlls/libffi")
            || lower.contains("/lib-dynload/_ctypes")
            || lower.starts_with("lib/libffi"))
    {
        return true;
    }
    if let Some(inner) = strip_stdlib_prefix(&lower) {
        // Keep native extensions (e.g. Linux `lib-dynload/*.so`); strip `.py` sources and doc scraps.
        if inner.starts_with("lib-dynload/") {
            return false;
        }
        return inner.ends_with(".py")
            || inner.starts_with("ctypes/macholib/fetch_macholib")
            || inner == "ctypes/macholib/readme.ctypes"
            || inner == "email/architecture.rst";
    }
    false
}

fn strip_stdlib_prefix(lower: &str) -> Option<&str> {
    if let Some(rest) = lower.strip_prefix("lib/python3.")
        && let Some((_, inner)) = rest.split_once('/')
    {
        return Some(inner);
    }
    if let Some(inner) = lower.strip_prefix("lib/")
        && !inner.starts_with("python3.")
    {
        return Some(inner);
    }
    None
}

/// Check whether a relative path inside a `python-build-standalone` runtime should be stripped
/// in Level 2 embedded mode (no `python.exe` / `bin/python*`, no `python3XX.zip`, no `.py` sources).
pub fn should_trim_runtime_path_embedded(rel_slash: &str, trim: RuntimeTrimOptions) -> bool {
    if should_trim_runtime_path_with_zip(rel_slash, trim) {
        return true;
    }
    let lower = rel_slash.to_ascii_lowercase();
    lower == "python.exe" || lower.starts_with("bin/python")
}

/// Compile every non-bloat stdlib `.py` module into `InputEntry` records (`Codec::Zstd`) so they
/// live straight inside the `FOPK` archive with zero `python3XX.zip` and zero `.py` files on disk.
///
/// Reuses the cached full stdlib `.pyc` bundle across builds; when `allowed_modules` is `Some`,
/// only rows in `allowed_modules` (plus `encodings` / `encodings.*`) are emitted. Returns
/// `(kept_entries, total_cached_stdlib_rows)`.
pub fn collect_stdlib_bytecode_entries(
    runtime: &ResolvedRuntime,
    compiler_python: &Path,
    keep_tkinter: bool,
    allowed_modules: Option<&BTreeSet<String>>,
) -> Result<(Vec<InputEntry>, usize)> {
    let cache_dir = default_cache_root().join("stdlib-pyc");
    fs::create_dir_all(&cache_dir)?;
    let tk_suffix = if keep_tkinter { "-tk" } else { "" };
    let bundle_name = format!(
        "{}-{}+{}{tk_suffix}.fopk-cache",
        runtime.target, runtime.python_version, runtime.release_tag
    );
    let cache_file = cache_dir.join(bundle_name);

    // Cache compiled stdlib `.pyc` records in a tiny JSON+raw sidecar file for sub-100ms rebuilds.
    let stdlib_root = runtime.stdlib_dir();
    if !stdlib_root.is_dir() {
        return Err(RuntimeError::Io(io::Error::new(
            io::ErrorKind::NotFound,
            format!("stdlib directory not found: {}", stdlib_root.display()),
        )));
    }

    if !cache_file.is_file() {
        let mut py_files: Vec<(PathBuf, String)> = Vec::new();
        for entry_res in WalkDir::new(&stdlib_root).follow_links(false) {
            let entry = entry_res.map_err(io::Error::other)?;
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("py") {
                continue;
            }
            let rel_from_rt = path
                .strip_prefix(&runtime.root_dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if should_trim_runtime_path_opts(&rel_from_rt, keep_tkinter) {
                continue;
            }
            let rel_in_stdlib = path
                .strip_prefix(&stdlib_root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            py_files.push((path.to_path_buf(), rel_in_stdlib));
        }
        py_files.sort_by(|a, b| a.1.cmp(&b.1));

        let tmp_cache = cache_file.with_extension(format!("tmp-{}", std::process::id()));
        let job_file = cache_dir.join(format!("jobs-{}.json", std::process::id()));
        let jobs: Vec<serde_json::Value> = py_files
            .iter()
            .map(|(src, rel)| {
                serde_json::json!({
                    "src": src.to_string_lossy(),
                    "rel": rel,
                })
            })
            .collect();
        fs::write(&job_file, serde_json::to_vec(&jobs)?)?;

        let py_script = r#"
import base64, importlib._bootstrap_external as be, json, os, sys
from concurrent.futures import ThreadPoolExecutor

jobs_path, out_path = sys.argv[1], sys.argv[2]
with open(jobs_path, "r", encoding="utf-8") as jf:
    jobs = json.load(jf)

def compile_one(job):
    with open(job["src"], "rb") as f:
        src = f.read()
    rel = job["rel"]
    code = compile(src, rel, "exec", dont_inherit=True, optimize=0)
    data = be._code_to_timestamp_pyc(code, 0, len(src))
    is_pkg = rel.endswith("/__init__.py")
    if is_pkg:
        mod_name = rel[:-len("/__init__.py")].replace("/", ".")
    elif rel == "__init__.py":
        return None
    else:
        mod_name = rel[:-3].replace("/", ".")
    return {
        "module": mod_name,
        "is_package": is_pkg,
        "rel_py_path": rel,
        "pyc_path": rel[:-3] + ".pyc",
        "b64": base64.b64encode(data).decode("ascii"),
    }

with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 4)) as ex:
    rows = [r for r in ex.map(compile_one, jobs) if r is not None]

with open(out_path, "w", encoding="utf-8") as out:
    json.dump(rows, out)
"#;

        let output = std::process::Command::new(compiler_python)
            .arg("-I")
            .arg("-c")
            .arg(py_script)
            .arg(&job_file)
            .arg(&tmp_cache)
            .output()?;
        let _ = fs::remove_file(&job_file);
        if !output.status.success() {
            let _ = fs::remove_file(&tmp_cache);
            return Err(RuntimeError::Io(io::Error::other(format!(
                "failed to compile stdlib bytecode:\n{}",
                String::from_utf8_lossy(&output.stderr)
            ))));
        }
        if let Err(err) = fs::rename(&tmp_cache, &cache_file) {
            let _ = fs::remove_file(&tmp_cache);
            if !cache_file.is_file() {
                return Err(err.into());
            }
        }
    }

    #[derive(Deserialize)]
    struct StdlibRow {
        module: String,
        is_package: bool,
        rel_py_path: String,
        pyc_path: String,
        b64: String,
    }
    let text = fs::read_to_string(&cache_file)?;
    let rows: Vec<StdlibRow> = serde_json::from_str(&text)?;
    let total_rows = rows.len();
    let mut out = Vec::with_capacity(match allowed_modules {
        Some(allowed) => allowed.len().min(total_rows),
        None => total_rows,
    });
    let is_py310 = runtime.major_minor() == "3.10";
    for row in rows {
        if let Some(allowed) = allowed_modules
            && row.module != "encodings"
            && !row.module.starts_with("encodings.")
            && !(is_py310 && matches!(row.module.as_str(), "abc" | "codecs" | "io"))
            && !allowed.contains(&row.module)
        {
            continue;
        }
        let bytes = decode_base64(&row.b64)?;
        out.push(InputEntry {
            path: format!("_stdlib/{}", row.pyc_path),
            kind: EntryKind::Bytecode,
            codec_hint: Codec::Zstd,
            source: InputSource::Bytes(bytes),
            executable: false,
            module_name: Some(row.module),
            is_package: row.is_package,
            rel_py_path: Some(row.rel_py_path),
        });
    }
    Ok((out, total_rows))
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &b in bytes {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' => continue,
            _ => {
                return Err(RuntimeError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid base64 in stdlib bytecode cache",
                )));
            }
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Collect trimmed runtime files for Level 2 embedded mode (no `python.exe`, no `python3XX.zip`).
pub fn collect_runtime_entries_embedded(
    runtime: &ResolvedRuntime,
    trim: RuntimeTrimOptions,
) -> Result<Vec<InputEntry>> {
    let mut entries = Vec::new();
    for entry_res in WalkDir::new(&runtime.root_dir).follow_links(false) {
        let entry = entry_res.map_err(io::Error::other)?;
        let path = entry.path();
        if path == runtime.root_dir {
            continue;
        }
        let rel = path
            .strip_prefix(&runtime.root_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if should_trim_runtime_path_embedded(&rel, trim) {
            continue;
        }
        let ft = entry.file_type();
        if ft.is_dir() {
            continue;
        }
        if ft.is_symlink() {
            let link_target = fs::read_link(path)?.to_string_lossy().replace('\\', "/");
            entries.push(InputEntry {
                path: rel,
                kind: EntryKind::Runtime,
                codec_hint: Codec::Raw,
                source: InputSource::Symlink(link_target),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            });
            continue;
        }
        let exec = is_executable_file(path, &rel);
        entries.push(InputEntry {
            path: rel,
            kind: EntryKind::Runtime,
            codec_hint: Codec::Zstd,
            source: InputSource::File(path.to_path_buf()),
            executable: exec,
            module_name: None,
            is_package: false,
            rel_py_path: None,
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// Copy trimmed runtime files for `--onedir` Level 2 embedded mode (no `python.exe`, no `python3XX.zip`).
pub fn copy_runtime_embedded(
    runtime: &ResolvedRuntime,
    dest_dir: &Path,
    trim: RuntimeTrimOptions,
) -> Result<()> {
    fs::create_dir_all(dest_dir)?;
    for entry_res in WalkDir::new(&runtime.root_dir).follow_links(false) {
        let entry = entry_res.map_err(io::Error::other)?;
        let path = entry.path();
        if path == runtime.root_dir {
            continue;
        }
        let rel = path
            .strip_prefix(&runtime.root_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if should_trim_runtime_path_embedded(&rel, trim) {
            continue;
        }
        let ft = entry.file_type();
        if ft.is_dir() {
            continue;
        }
        let out_path = dest_dir.join(&rel);
        if ft.is_symlink() {
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            let target = fs::read_link(path)?.to_string_lossy().into_owned();
            create_runtime_symlink(&out_path, &target)?;
        } else {
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            fs::copy(path, &out_path)?;
            #[cfg(unix)]
            if is_executable_file(path, &rel) {
                let _ = fast_onepack_archive::set_executable_bit(&out_path);
            }
        }
    }
    Ok(())
}

/// Collect trimmed runtime files (with stdlib `.py` sources replaced by `stdlib_zip`) as
/// `InputEntry` records ready for an FOPK archive.
pub fn collect_runtime_entries(
    runtime: &ResolvedRuntime,
    stdlib_zip: &Path,
    trim: RuntimeTrimOptions,
) -> Result<Vec<InputEntry>> {
    let mut entries = Vec::new();
    for entry_res in WalkDir::new(&runtime.root_dir).follow_links(false) {
        let entry = entry_res.map_err(io::Error::other)?;
        let path = entry.path();
        if path == runtime.root_dir {
            continue;
        }
        let rel = path
            .strip_prefix(&runtime.root_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if should_trim_runtime_path_with_zip(&rel, trim) {
            continue;
        }
        let ft = entry.file_type();
        if ft.is_dir() {
            continue;
        }
        if ft.is_symlink() {
            let link_target = fs::read_link(path)?.to_string_lossy().replace('\\', "/");
            entries.push(InputEntry {
                path: rel,
                kind: EntryKind::Runtime,
                codec_hint: Codec::Raw,
                source: InputSource::Symlink(link_target),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            });
            continue;
        }
        let exec = is_executable_file(path, &rel);
        entries.push(InputEntry {
            path: rel,
            kind: EntryKind::Runtime,
            codec_hint: Codec::Zstd,
            source: InputSource::File(path.to_path_buf()),
            executable: exec,
            module_name: None,
            is_package: false,
            rel_py_path: None,
        });
    }
    entries.push(InputEntry {
        path: runtime.stdlib_zip_rel_path(),
        kind: EntryKind::Runtime,
        codec_hint: Codec::Zstd,
        source: InputSource::File(stdlib_zip.to_path_buf()),
        executable: false,
        module_name: None,
        is_package: false,
        rel_py_path: None,
    });
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}

/// Copy a trimmed runtime into `dest_dir` (for `--onedir` mode), replacing stdlib `.py` sources
/// with the compiled `python3XX.zip` bytecode archive.
pub fn copy_runtime_trimmed(
    runtime: &ResolvedRuntime,
    stdlib_zip: &Path,
    dest_dir: &Path,
    trim: RuntimeTrimOptions,
) -> Result<()> {
    fs::create_dir_all(dest_dir)?;
    // Copy non-dir files only so we never leave behind empty stdlib directories.
    for entry_res in WalkDir::new(&runtime.root_dir).follow_links(false) {
        let entry = entry_res.map_err(io::Error::other)?;
        let path = entry.path();
        if path == runtime.root_dir {
            continue;
        }
        let rel = path
            .strip_prefix(&runtime.root_dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if should_trim_runtime_path_with_zip(&rel, trim) {
            continue;
        }
        let ft = entry.file_type();
        if ft.is_dir() {
            continue;
        }
        let out_path = dest_dir.join(&rel);
        if ft.is_symlink() {
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            let target = fs::read_link(path)?.to_string_lossy().into_owned();
            create_runtime_symlink(&out_path, &target)?;
        } else {
            if let Some(p) = out_path.parent() {
                fs::create_dir_all(p)?;
            }
            fs::copy(path, &out_path)?;
            #[cfg(unix)]
            if is_executable_file(path, &rel) {
                let _ = fast_onepack_archive::set_executable_bit(&out_path);
            }
        }
    }

    let zip_dst = dest_dir.join(
        runtime
            .stdlib_zip_rel_path()
            .replace('/', std::path::MAIN_SEPARATOR_STR),
    );
    if let Some(p) = zip_dst.parent() {
        fs::create_dir_all(p)?;
    }
    fs::copy(stdlib_zip, &zip_dst)?;
    Ok(())
}

/// List all cached runtimes currently stored on disk.
pub fn list_cached_runtimes() -> Result<Vec<(String, String, String, PathBuf)>> {
    let base = runtime_cache_dir();
    let mut out = Vec::new();
    if !base.is_dir() {
        return Ok(out);
    }
    for target_entry in fs::read_dir(&base)?.flatten() {
        let target_path = target_entry.path();
        if !target_path.is_dir() {
            continue;
        }
        let target = target_entry.file_name().to_string_lossy().into_owned();
        for rt_entry in fs::read_dir(&target_path)?.flatten() {
            let rt_path = rt_entry.path();
            if !rt_path.is_dir() || !rt_path.join(".ready").is_file() {
                continue;
            }
            let name = rt_entry.file_name().to_string_lossy().into_owned();
            let (ver, tag) = name
                .split_once('+')
                .map(|(v, t)| (v.to_string(), t.to_string()))
                .unwrap_or((name, String::new()));
            out.push((target.clone(), ver, tag, rt_path));
        }
    }
    out.sort();
    Ok(out)
}

pub fn cached_runtime_stats() -> HashMap<String, u64> {
    let mut stats = HashMap::new();
    let root = default_cache_root();
    if !root.is_dir() {
        return stats;
    }
    let mut bytes = 0u64;
    let mut files = 0u64;
    for entry in WalkDir::new(&root).into_iter().flatten() {
        if entry.file_type().is_file() {
            files += 1;
            bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    stats.insert("bytes".to_string(), bytes);
    stats.insert("files".to_string(), files);
    stats
}

#[cfg(unix)]
fn is_executable_file(path: &Path, rel_slash: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if rel_slash.starts_with("bin/") {
        return true;
    }
    fs::metadata(path)
        .map(|m| (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(_path: &Path, rel_slash: &str) -> bool {
    let lower = rel_slash.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".dll") || lower.ends_with(".pyd")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pbs_filenames() {
        let (v, t) = parse_pbs_filename(
            "cpython-3.12.16+20261215-x86_64-pc-windows-msvc-install_only_stripped.tar.gz",
        )
        .unwrap();
        assert_eq!(v, "3.12.16");
        assert_eq!(t, "20261215");

        let (v310, t310) = parse_pbs_filename(
            "cpython-3.10.22+20261009-x86_64-pc-windows-msvc-install_only_stripped.tar.gz",
        )
        .unwrap();
        assert_eq!(v310, "3.10.22");
        assert_eq!(t310, "20261009");

        let (v314t, t314t) = parse_pbs_filename(
            "cpython-3.14.11+20261215-x86_64-pc-windows-msvc-freethreaded-install_only_stripped.tar.gz",
        )
        .unwrap();
        assert_eq!(v314t, "3.14.11t");
        assert_eq!(t314t, "20261215");

        let (v315t, t315t) = parse_pbs_filename(
            "cpython-3.15.3+20261215-aarch64-apple-darwin-freethreaded-install_only_stripped.tar.gz",
        )
        .unwrap();
        assert_eq!(v315t, "3.15.3t");
        assert_eq!(t315t, "20261215");

        let (vfull, tfull) = parse_pbs_filename(
            "cpython-3.14.10+20261215-x86_64-pc-windows-msvc-freethreaded+pgo-full.tar.zst",
        )
        .unwrap();
        assert_eq!(vfull, "3.14.10t");
        assert_eq!(tfull, "20261215");
    }

    #[test]
    fn split_abi_fallbacks_and_version_matching_isolate_freethreaded() {
        assert_eq!(split_python_version_abi("3.14"), ("3.14", ""));
        assert_eq!(split_python_version_abi("3.14t"), ("3.14", "t"));
        assert_eq!(split_python_version_abi("3.14.11t"), ("3.14.11", "t"));
        assert_eq!(default_fallback_tag_for("3.10"), "20261009");
        assert_eq!(default_fallback_tag_for("3.10.22"), "20261009");
        assert_eq!(default_fallback_tag_for("3.14"), "20261215");
        assert_eq!(default_fallback_tag_for("3.14t"), "20261215");
        assert_eq!(default_fallback_tag_for("3.15t"), "20261215");
        assert_eq!(fallback_full_version("3.10"), Some("3.10.22"));
        assert_eq!(fallback_full_version("3.14"), Some("3.14.11"));
        assert_eq!(fallback_full_version("3.14t"), Some("3.14.11t"));
        assert_eq!(fallback_full_version("3.15"), Some("3.15.3"));
        assert_eq!(fallback_full_version("3.15t"), Some("3.15.3t"));
        assert_eq!(fallback_full_version("3.10t"), None);

        assert!(version_matches_request("3.14.11", "3.14"));
        assert!(!version_matches_request("3.14.11t", "3.14"));
        assert!(version_matches_request("3.14.11t", "3.14t"));
        assert!(!version_matches_request("3.14.11", "3.14t"));
        assert!(version_matches_request("3.14.11t", "3.14.11t"));
        assert!(!version_matches_request("3.14.10t", "3.14.11t"));
        assert!(version_matches_request("3.10.22", "3.10"));
    }

    #[test]
    fn trims_dev_and_gui_bloat() {
        assert!(should_trim_runtime_path("include"));
        assert!(should_trim_runtime_path("include/Python.h"));
        assert!(should_trim_runtime_path("Lib/tkinter/__init__.py"));
        assert!(should_trim_runtime_path("Lib/site-packages"));
        assert!(should_trim_runtime_path("lib/python3.12/test/foo.py"));
        assert!(should_trim_runtime_path("lib/thread2.8.9/libthread.so"));
        assert!(should_trim_runtime_path(
            "Lib/site-packages/pip/__init__.py"
        ));
        assert!(!should_trim_runtime_path("Lib/threading.py"));
        assert!(!should_trim_runtime_path("lib/python3.12/threading.py"));
        assert!(!should_trim_runtime_path("Lib/encodings/__init__.py"));
        assert!(!should_trim_runtime_path(
            "lib/python3.12/encodings/__init__.py"
        ));
        assert!(!should_trim_runtime_path("python.exe"));
        assert!(!should_trim_runtime_path("bin/python3.12"));

        let default_trim = RuntimeTrimOptions::default();
        assert!(should_trim_runtime_path_with_zip(
            "Lib/threading.py",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "lib/python3.12/os.py",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "pythonw.exe",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "DLLs/_ctypes_test.pyd",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "DLLs/sqlite3.dll",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "DLLs/pyexpat.pyd",
            default_trim
        ));
        assert!(!should_trim_runtime_path_with_zip(
            "DLLs/sqlite3.dll",
            RuntimeTrimOptions::keep_all()
        ));
        assert!(!should_trim_runtime_path_with_zip(
            "DLLs/pyexpat.pyd",
            RuntimeTrimOptions::keep_all()
        ));
        assert!(should_trim_runtime_path_with_zip(
            "Lib/ctypes/macholib/fetch_macholib",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "lib/python3.12/lib-dynload/_ssl.cpython-312-x86_64-linux-gnu.so",
            default_trim
        ));
        assert!(should_trim_runtime_path_with_zip(
            "DLLs/_ssl.pyd",
            default_trim
        ));
        assert!(!should_trim_runtime_path_with_zip(
            "lib/python3.12/lib-dynload/_ssl.cpython-312-x86_64-linux-gnu.so",
            RuntimeTrimOptions::keep_all()
        ));
        assert!(!should_trim_runtime_path_with_zip(
            "DLLs/_ssl.pyd",
            RuntimeTrimOptions::keep_all()
        ));
        assert!(!should_trim_runtime_path_with_zip(
            "python.exe",
            default_trim
        ));
    }

    #[test]
    fn supported_targets_include_windows_linux_and_macos() {
        for target in [
            "x86_64-pc-windows-msvc",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
        ] {
            assert!(is_supported_target(target), "expected supported: {target}");
        }
        assert!(!is_supported_target("wasm32-unknown-unknown"));
        assert!(host_target().is_ok());

        for name in [
            "cpython-3.11.18+20261215-aarch64-unknown-linux-gnu-install_only_stripped.tar.gz",
            "cpython-3.13.18+20261215-aarch64-apple-darwin-install_only_stripped.tar.gz",
            "cpython-3.12.16+20261215-x86_64-apple-darwin-install_only_stripped.tar.gz",
        ] {
            assert!(parse_pbs_filename(name).is_some(), "failed to parse {name}");
        }
    }

    #[test]
    fn embedded_trim_drops_python_exe_and_preserves_runtime_libs() {
        let trim = RuntimeTrimOptions::default();
        assert!(should_trim_runtime_path_embedded("python.exe", trim));
        assert!(should_trim_runtime_path_embedded("pythonw.exe", trim));
        assert!(should_trim_runtime_path_embedded("bin/python3", trim));
        assert!(should_trim_runtime_path_embedded("bin/python3.12", trim));
        assert!(should_trim_runtime_path_embedded("DLLs/sqlite3.dll", trim));
        assert!(should_trim_runtime_path_embedded(
            "lib/libsqlite3.so.0",
            trim
        ));
        assert!(!should_trim_runtime_path_embedded("python312.dll", trim));
        assert!(!should_trim_runtime_path_embedded(
            "lib/libpython3.12.so.1.0",
            trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/libpython3.12.dylib",
            trim
        ));
        assert!(should_trim_runtime_path_embedded("DLLs/_ssl.pyd", trim));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/libcrypto-3-x64.dll",
            trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/libssl-3-x64.dll",
            trim
        ));
        assert!(should_trim_runtime_path_embedded("DLLs/_hashlib.pyd", trim));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/unicodedata.pyd",
            trim
        ));
        assert!(should_trim_runtime_path_embedded("DLLs/_decimal.pyd", trim));
        assert!(should_trim_runtime_path_embedded("DLLs/_lzma.pyd", trim));
        assert!(should_trim_runtime_path_embedded("DLLs/_bz2.pyd", trim));
        assert!(should_trim_runtime_path_embedded("DLLs/_ctypes.pyd", trim));
        assert!(should_trim_runtime_path_embedded("DLLs/libffi-8.dll", trim));
        assert!(should_trim_runtime_path_embedded(
            "lib/python3.12/lib-dynload/_ssl.cpython-312-aarch64-linux-gnu.so",
            trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "DLLs/_ssl.pyd",
            RuntimeTrimOptions::keep_all()
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/python3.12/lib-dynload/_ssl.cpython-312-aarch64-linux-gnu.so",
            RuntimeTrimOptions::keep_all()
        ));
    }

    #[test]
    fn major_minor_compact_and_stdlib_paths_per_platform() {
        let win = ResolvedRuntime {
            python_version: "3.12.16".into(),
            release_tag: "20261215".into(),
            target: "x86_64-pc-windows-msvc".into(),
            root_dir: PathBuf::from("rt"),
            python_rel_exe: "python.exe".into(),
        };
        assert_eq!(win.major_minor(), "3.12");
        assert_eq!(win.compact_version(), "312");
        assert_eq!(win.stdlib_zip_rel_path(), "python312.zip");
        assert_eq!(win.stdlib_dir(), PathBuf::from("rt").join("Lib"));

        let mac = ResolvedRuntime {
            target: "aarch64-apple-darwin".into(),
            python_rel_exe: "bin/python3".into(),
            ..win
        };
        assert_eq!(mac.stdlib_zip_rel_path(), "lib/python312.zip");
        assert_eq!(
            mac.stdlib_dir(),
            PathBuf::from("rt").join("lib").join("python3.12")
        );

        let win_310 = ResolvedRuntime {
            python_version: "3.10.22".into(),
            release_tag: "20261009".into(),
            target: "x86_64-pc-windows-msvc".into(),
            root_dir: PathBuf::from("rt"),
            python_rel_exe: "python.exe".into(),
        };
        assert_eq!(win_310.abi_suffix(), "");
        assert_eq!(win_310.major_minor(), "3.10");
        assert_eq!(win_310.compact_version(), "310");
        assert_eq!(win_310.stdlib_zip_rel_path(), "python310.zip");

        let win_314t = ResolvedRuntime {
            python_version: "3.14.11t".into(),
            release_tag: "20261215".into(),
            target: "x86_64-pc-windows-msvc".into(),
            root_dir: PathBuf::from("rt"),
            python_rel_exe: "python.exe".into(),
        };
        assert_eq!(win_314t.abi_suffix(), "t");
        assert_eq!(win_314t.major_minor(), "3.14t");
        assert_eq!(win_314t.compact_version(), "314t");
        assert_eq!(win_314t.stdlib_zip_rel_path(), "python314t.zip");

        let linux_315t = ResolvedRuntime {
            python_version: "3.15.3t".into(),
            release_tag: "20261215".into(),
            target: "x86_64-unknown-linux-gnu".into(),
            root_dir: PathBuf::from("rt"),
            python_rel_exe: "bin/python3".into(),
        };
        assert_eq!(linux_315t.abi_suffix(), "t");
        assert_eq!(linux_315t.stdlib_zip_rel_path(), "lib/python315t.zip");
        assert_eq!(
            linux_315t.stdlib_dir(),
            PathBuf::from("rt").join("lib").join("python3.15t")
        );
    }

    #[test]
    fn trim_handles_310_and_freethreaded_layouts() {
        let default_trim = RuntimeTrimOptions::default();
        assert!(should_trim_runtime_path("lib/python3.10/test/foo.py"));
        assert!(should_trim_runtime_path("lib/python3.14t/test/foo.py"));
        assert!(should_trim_runtime_path("lib/python3.15t/idlelib/a.py"));
        assert!(should_trim_runtime_path_embedded(
            "lib/python3.14t/os.py",
            default_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "lib/python3.15t/lib-dynload/_ssl.cpython-315t-x86_64-linux-gnu.so",
            default_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/python3.15t/lib-dynload/_ssl.cpython-315t-x86_64-linux-gnu.so",
            RuntimeTrimOptions::keep_all()
        ));
        assert!(!should_trim_runtime_path_embedded(
            "python310.dll",
            default_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "python314t.dll",
            default_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "python315t.dll",
            default_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/libpython3.14t.so.1.0",
            default_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/libpython3.15t.dylib",
            default_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "DLLs/python314t.dll",
            default_trim
        ));
    }

    #[test]
    fn decode_base64_valid_and_invalid() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("YWJj\nZA==").unwrap(), b"abcd");
        assert!(decode_base64("invalid!@#").is_err());
    }

    #[test]
    fn find_cached_runtime_prefers_latest_matching_tag_and_exact_version() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-rt-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        for dir in [
            "3.12.10+20260101",
            "3.12.16+20261215",
            "3.13.1+20261215",
            "3.14.9+20261215",
            "3.14.11+20261215",
            "3.14.11t+20261215",
        ] {
            let p = tmp.join(dir);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join(".ready"), b"ok").unwrap();
        }
        let latest = find_cached_runtime(&tmp, "3.12", None, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(latest.python_version, "3.12.16");
        assert_eq!(latest.release_tag, "20261215");

        let pinned =
            find_cached_runtime(&tmp, "3.12", Some("20260101"), "x86_64-unknown-linux-gnu")
                .unwrap();
        assert_eq!(pinned.python_version, "3.12.10");

        let exact = find_cached_runtime(&tmp, "3.13.1", None, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(exact.python_version, "3.13.1");

        let gil_314 = find_cached_runtime(&tmp, "3.14", None, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(gil_314.python_version, "3.14.11");
        assert_eq!(gil_314.abi_suffix(), "");

        let ft_314 = find_cached_runtime(&tmp, "3.14t", None, "x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(ft_314.python_version, "3.14.11t");
        assert_eq!(ft_314.abi_suffix(), "t");

        assert!(find_cached_runtime(&tmp, "3.11", None, "x86_64-unknown-linux-gnu").is_none());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_runtime_entries_embedded_filters_bloat_and_sorts() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-rt-collect-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        for rel in [
            "python.exe",
            "pythonw.exe",
            "python312.dll",
            "DLLs/sqlite3.dll",
            "DLLs/_ssl.pyd",
            "Lib/os.py",
            "include/Python.h",
        ] {
            let p = tmp.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, b"dummy").unwrap();
        }
        let rt = ResolvedRuntime {
            python_version: "3.12.16".into(),
            release_tag: "20261215".into(),
            target: "x86_64-pc-windows-msvc".into(),
            root_dir: tmp.clone(),
            python_rel_exe: "python.exe".into(),
        };
        let entries = collect_runtime_entries_embedded(&rt, RuntimeTrimOptions::default()).unwrap();
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["python312.dll"]);

        let entries_ssl = collect_runtime_entries_embedded(
            &rt,
            RuntimeTrimOptions {
                keep_ssl: true,
                ..Default::default()
            },
        )
        .unwrap();
        let ssl_paths: Vec<&str> = entries_ssl.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(ssl_paths, vec!["DLLs/_ssl.pyd", "python312.dll"]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn keep_tkinter_preserves_tcl_tk_and_drops_dev_scripts() {
        let default_trim = RuntimeTrimOptions::default();
        assert!(should_trim_runtime_path_embedded(
            "tcl/tcl8.6/init.tcl",
            default_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/tcl86t.dll",
            default_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/tk86t.dll",
            default_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/_tkinter.pyd",
            default_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "lib/python3.12/lib-dynload/_tkinter.cpython-312-x86_64-linux-gnu.so",
            default_trim
        ));
        assert!(should_trim_runtime_path_opts(
            "Lib/tkinter/__init__.py",
            false
        ));

        let tk_trim = RuntimeTrimOptions {
            keep_tkinter: true,
            ..Default::default()
        };
        assert!(!should_trim_runtime_path_embedded(
            "tcl/tcl8.6/init.tcl",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "tcl/tk8.6/tk.tcl",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/tcl8.6/init.tcl",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/tk8.6/tk.tcl",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "DLLs/tcl86t.dll",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "DLLs/tk86t.dll",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "DLLs/_tkinter.pyd",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "lib/python3.12/lib-dynload/_tkinter.cpython-312-x86_64-linux-gnu.so",
            tk_trim
        ));
        assert!(!should_trim_runtime_path_opts(
            "Lib/tkinter/__init__.py",
            true
        ));
        assert!(!should_trim_runtime_path_opts(
            "lib/python3.12/tkinter/__init__.py",
            true
        ));
        assert!(should_trim_runtime_path_embedded(
            "tcl/nmake/rules.vc",
            tk_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "tcl/tclConfig.sh",
            tk_trim
        ));
        assert!(should_trim_runtime_path_embedded("tcl/tcl86t.lib", tk_trim));
        assert!(should_trim_runtime_path_embedded(
            "DLLs/_testclinic.pyd",
            tk_trim
        ));
        // `tix8.4.3` is pruned unless `keep_tix` is explicitly set.
        assert!(should_trim_runtime_path_embedded(
            "tcl/tix8.4.3/WmDefault.py",
            tk_trim
        ));
        assert!(should_trim_runtime_path_embedded(
            "lib/tix8.4.3/Tix.tcl",
            tk_trim
        ));
        let tix_trim = RuntimeTrimOptions {
            keep_tkinter: true,
            keep_tix: true,
            ..Default::default()
        };
        assert!(!should_trim_runtime_path_embedded(
            "tcl/tix8.4.3/WmDefault.py",
            tix_trim
        ));
        assert!(!should_trim_runtime_path_embedded(
            "tcl/tix8.4.3/Tix.tcl",
            RuntimeTrimOptions::keep_all()
        ));
    }

    #[test]
    fn granular_native_ext_flags_match_windows_and_posix_layouts() {
        let base = RuntimeTrimOptions::default();
        let cases: &[(RuntimeTrimOptions, &[&str], &[&str])] = &[
            (
                RuntimeTrimOptions {
                    keep_ssl: true,
                    ..base
                },
                &[
                    "DLLs/libcrypto-3-x64.dll",
                    "DLLs/libssl-3-x64.dll",
                    "DLLs/_ssl.pyd",
                    "DLLs/_hashlib.pyd",
                    "lib/libcrypto.so.3",
                    "lib/libssl.3.dylib",
                    "lib/python3.12/lib-dynload/_ssl.cpython-312-x86_64-linux-gnu.so",
                    "lib/python3.12/lib-dynload/_hashlib.cpython-312-x86_64-linux-gnu.so",
                ],
                &["DLLs/_decimal.pyd", "DLLs/unicodedata.pyd"],
            ),
            (
                RuntimeTrimOptions {
                    keep_decimal: true,
                    ..base
                },
                &[
                    "DLLs/_decimal.pyd",
                    "lib/python3.12/lib-dynload/_decimal.cpython-312-x86_64-linux-gnu.so",
                ],
                &["DLLs/_lzma.pyd", "DLLs/_ctypes.pyd"],
            ),
            (
                RuntimeTrimOptions {
                    keep_compression: true,
                    ..base
                },
                &[
                    "DLLs/_lzma.pyd",
                    "DLLs/_bz2.pyd",
                    "lib/python3.12/lib-dynload/_lzma.cpython-312-x86_64-linux-gnu.so",
                    "lib/python3.12/lib-dynload/_bz2.cpython-312-x86_64-linux-gnu.so",
                    "lib/liblzma.so.5",
                    "lib/libbz2.so.1",
                ],
                &["DLLs/unicodedata.pyd", "DLLs/_ssl.pyd"],
            ),
            (
                RuntimeTrimOptions {
                    keep_unicodedata: true,
                    ..base
                },
                &[
                    "DLLs/unicodedata.pyd",
                    "lib/python3.12/lib-dynload/unicodedata.cpython-312-x86_64-linux-gnu.so",
                ],
                &["DLLs/_bz2.pyd", "DLLs/libffi-8.dll"],
            ),
            (
                RuntimeTrimOptions {
                    keep_ctypes: true,
                    ..base
                },
                &[
                    "DLLs/_ctypes.pyd",
                    "DLLs/libffi-8.dll",
                    "lib/python3.12/lib-dynload/_ctypes.cpython-312-x86_64-linux-gnu.so",
                    "lib/libffi.so.8",
                ],
                &["DLLs/_ctypes_test.pyd", "DLLs/_decimal.pyd"],
            ),
        ];

        for (opts, kept, dropped) in cases {
            for p in *kept {
                assert!(
                    !should_trim_runtime_path_embedded(p, *opts),
                    "expected kept: {p}"
                );
            }
            for p in *dropped {
                assert!(
                    should_trim_runtime_path_embedded(p, *opts),
                    "expected dropped: {p}"
                );
            }
        }
    }
}
