use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use flate2::Compression as FlateCompression;
use flate2::write::ZlibEncoder;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Archive trailer magic bytes (version 1, uncompressed JSON manifest).
pub const FOOTER_MAGIC: &[u8; 8] = b"FOPK\x01\x00\x00\x00";
/// Archive trailer magic bytes (version 1, zstd-compressed JSON manifest flag).
pub const FOOTER_MAGIC_ZSTD: &[u8; 8] = b"FOPK\x01\x01\x00\x00";
/// Fixed archive footer size in bytes.
pub const FOOTER_LEN: u64 = 32;
/// Hard ceiling on decompressed manifest JSON size to guard against corrupt/hostile frames.
const MAX_MANIFEST_BYTES: u64 = 128 * 1024 * 1024;
/// Minimum payload size worth compressing.
const MIN_COMPRESS_LEN: usize = 64;
/// Default zstd compression level (fast build + strong ratio).
pub const DEFAULT_ZSTD_LEVEL: i32 = 3;
/// zstd levels at or above this threshold allocate large `CCtx` tables.
const HIGH_LEVEL_ZSTD_MIN: i32 = 15;
/// Bound parallel workers for zstd levels 15–19 with tuned `W=22, C=22, H=21` tables (~28 MiB/thread).
const HIGH_LEVEL_ZSTD_THREADS: usize = 4;
/// Bound parallel workers for ultra levels (>= 20) where default window/chain tables remain unmodified.
const ULTRA_LEVEL_ZSTD_THREADS: usize = 2;
/// Bound parallel workers for default/fast zstd levels (< 15) to avoid 16x concurrent `CCtx` + raw DLL spikes.
const DEFAULT_ZSTD_THREADS: usize = 4;

thread_local! {
    static ZSTD_COMPRESSOR: RefCell<Option<(i32, zstd::bulk::Compressor<'static>)>> =
        const { RefCell::new(None) };
}

fn compress_zstd(raw: &[u8], level: i32) -> io::Result<Vec<u8>> {
    ZSTD_COMPRESSOR.with(|slot| {
        let mut guard = slot.borrow_mut();
        let needs_init = !matches!(guard.as_ref(), Some((cached, _)) if *cached == level);
        if needs_init {
            let mut comp = zstd::bulk::Compressor::new(level)?;
            if (HIGH_LEVEL_ZSTD_MIN..=19).contains(&level) {
                // Keep level 15-19 strategy/search depth while trimming `btultra2` tables from
                // W=23/C=24/H=22 (~88 MiB/thread) to W=22/C=22/H=21 (~28 MiB/thread).
                use zstd::zstd_safe::CParameter;
                comp.set_parameter(CParameter::WindowLog(22))?;
                comp.set_parameter(CParameter::ChainLog(22))?;
                comp.set_parameter(CParameter::HashLog(21))?;
            }
            *guard = Some((level, comp));
        }
        let (_, compressor) = guard.as_mut().unwrap();
        let mut comp = compressor.compress(raw)?;
        if comp.len() < raw.len() {
            comp.shrink_to_fit();
        }
        Ok(comp)
    })
}

fn zstd_worker_cap(zstd_level: i32) -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let max_threads = if zstd_level >= 20 {
        ULTRA_LEVEL_ZSTD_THREADS
    } else if zstd_level >= HIGH_LEVEL_ZSTD_MIN {
        HIGH_LEVEL_ZSTD_THREADS
    } else {
        DEFAULT_ZSTD_THREADS
    };
    cpus.min(max_threads)
}

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid archive footer (magic mismatch or file too small)")]
    InvalidFooter,
    #[error("corrupt archive layout: {0}")]
    CorruptLayout(String),
    #[error("unsafe archive entry path: {0}")]
    UnsafePath(String),
}

pub type Result<T> = std::result::Result<T, ArchiveError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackMode {
    Onefile,
    Onedir,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Runtime,
    Native,
    Data,
    VirtualData,
    Bytecode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    Raw,
    Zstd,
    Zlib,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntrypointKind {
    Asgi,
    Script,
    Module,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEntry {
    /// Slash-normalized relative path inside its logical root (runtime root, site root, or virtual pyc root).
    pub path: String,
    pub kind: EntryKind,
    pub codec: Codec,
    /// Offset relative to `archive_start_offset`.
    pub offset: u64,
    pub compressed_len: u64,
    pub uncompressed_len: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub executable: bool,
    /// Relative symlink target (used primarily for Linux python-build-standalone runtimes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_package: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_py_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format_version: u32,
    pub app_name: String,
    pub mode: PackMode,
    pub target: String,
    pub python_version: String,
    pub python_rel_exe: String,
    /// Content hash covering only `EntryKind::Runtime` entries.
    pub runtime_hash: String,
    /// Content hash covering only `EntryKind::Native` and `EntryKind::Data` entries.
    pub extract_hash: String,
    pub entry_kind: EntrypointKind,
    pub entry: String,
    #[serde(default = "default_host")]
    pub default_host: String,
    #[serde(default = "default_port")]
    pub default_port: u16,
    #[serde(default)]
    pub uvicorn_options: Vec<String>,
    /// Optional relative path inside `site/` for a startup splash image (PNG/BMP).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub splash_image: Option<String>,
    pub entries: Vec<ArchiveEntry>,
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    8000
}

#[derive(Debug, Clone)]
pub struct InputEntry {
    pub path: String,
    pub kind: EntryKind,
    pub codec_hint: Codec,
    pub source: InputSource,
    pub executable: bool,
    pub module_name: Option<String>,
    pub is_package: bool,
    pub rel_py_path: Option<String>,
}

#[derive(Debug, Clone)]
pub enum InputSource {
    File(PathBuf),
    Bytes(Vec<u8>),
    Symlink(String),
}

struct PreparedChunk {
    entry: ArchiveEntry,
    bytes: Vec<u8>,
    sha256: [u8; 32],
}

/// Write an FOPK archive to `output_path`, optionally prepending a stub executable (`--onefile`).
pub fn write_archive(
    output_path: &Path,
    stub_path: Option<&Path>,
    mut manifest_template: Manifest,
    inputs: Vec<InputEntry>,
    zstd_level: i32,
) -> Result<Manifest> {
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    // Validate all logical paths up front before doing expensive compression work.
    for input in &inputs {
        validate_relative_path(&input.path)?;
    }

    let has_zstd = inputs.iter().any(|i| i.codec_hint == Codec::Zstd);
    let prepared: Vec<PreparedChunk> = if has_zstd {
        let cap = zstd_worker_cap(zstd_level);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(cap)
            .build()
            .map_err(io::Error::other)?;
        pool.install(|| {
            inputs
                .into_par_iter()
                .map(|item| prepare_chunk(item, zstd_level))
                .collect::<Result<Vec<_>>>()
        })?
    } else {
        inputs
            .into_par_iter()
            .map(|item| prepare_chunk(item, zstd_level))
            .collect::<Result<Vec<_>>>()?
    };

    // Compute deterministic hashes separately for runtime and extractable site/data payloads.
    let mut rt_items: Vec<(&str, &[u8; 32], bool, Option<&str>)> = Vec::new();
    let mut ext_items: Vec<(&str, &[u8; 32], bool, Option<&str>)> = Vec::new();
    for ch in &prepared {
        match ch.entry.kind {
            EntryKind::Runtime => rt_items.push((
                &ch.entry.path,
                &ch.sha256,
                ch.entry.executable,
                ch.entry.symlink_target.as_deref(),
            )),
            EntryKind::Native | EntryKind::Data => ext_items.push((
                &ch.entry.path,
                &ch.sha256,
                ch.entry.executable,
                ch.entry.symlink_target.as_deref(),
            )),
            EntryKind::Bytecode | EntryKind::VirtualData => {}
        }
    }
    rt_items.sort_unstable_by_key(|t| t.0);
    ext_items.sort_unstable_by_key(|t| t.0);

    manifest_template.runtime_hash = hash_items(&rt_items);
    manifest_template.extract_hash = hash_items(&ext_items);

    let mut out = io::BufWriter::with_capacity(1 << 20, File::create(output_path)?);
    let mut archive_start_offset: u64 = 0;
    if let Some(stub) = stub_path {
        let mut stub_file = File::open(stub)?;
        archive_start_offset = io::copy(&mut stub_file, &mut out)?;
    }

    let mut rel_offset: u64 = 0;
    let mut final_entries = Vec::with_capacity(prepared.len());
    for mut chunk in prepared {
        chunk.entry.offset = rel_offset;
        if !chunk.bytes.is_empty() {
            out.write_all(&chunk.bytes)?;
            rel_offset += chunk.bytes.len() as u64;
        }
        final_entries.push(chunk.entry);
    }

    manifest_template.entries = final_entries;
    let raw_manifest = serde_json::to_vec(&manifest_template)?;
    let (footer_magic, manifest_bytes) = encode_manifest_bytes(&raw_manifest, zstd_level);
    let manifest_offset = archive_start_offset + rel_offset;
    let manifest_len = manifest_bytes.len() as u64;
    out.write_all(&manifest_bytes)?;

    let mut footer = [0u8; 32];
    footer[0..8].copy_from_slice(footer_magic);
    footer[8..16].copy_from_slice(&archive_start_offset.to_le_bytes());
    footer[16..24].copy_from_slice(&manifest_offset.to_le_bytes());
    footer[24..32].copy_from_slice(&manifest_len.to_le_bytes());
    out.write_all(&footer)?;
    out.flush()?;

    drop(out);
    if stub_path.is_some() {
        set_executable_bit(output_path)?;
    }
    Ok(manifest_template)
}

fn prepare_chunk(item: InputEntry, zstd_level: i32) -> Result<PreparedChunk> {
    if let InputSource::Symlink(target) = item.source {
        let mut hasher = Sha256::new();
        hasher.update(b"symlink:");
        hasher.update(target.as_bytes());
        let digest: [u8; 32] = hasher.finalize().into();
        return Ok(PreparedChunk {
            entry: ArchiveEntry {
                path: item.path,
                kind: item.kind,
                codec: Codec::Raw,
                offset: 0,
                compressed_len: 0,
                uncompressed_len: 0,
                executable: false,
                symlink_target: Some(target),
                module_name: item.module_name,
                is_package: item.is_package,
                rel_py_path: item.rel_py_path,
            },
            bytes: Vec::new(),
            sha256: digest,
        });
    }

    let raw = match item.source {
        InputSource::File(p) => fs::read(&p)?,
        InputSource::Bytes(b) => b,
        InputSource::Symlink(_) => unreachable!(),
    };
    let digest: [u8; 32] = Sha256::digest(&raw).into();
    let uncompressed_len = raw.len() as u64;

    let (codec, bytes) = if raw.len() < MIN_COMPRESS_LEN || item.codec_hint == Codec::Raw {
        (Codec::Raw, raw)
    } else {
        match item.codec_hint {
            Codec::Zstd => {
                let comp = compress_zstd(&raw, zstd_level).map_err(io::Error::other)?;
                if comp.len() < raw.len() {
                    (Codec::Zstd, comp)
                } else {
                    (Codec::Raw, raw)
                }
            }
            Codec::Zlib => {
                let mut enc = ZlibEncoder::new(
                    Vec::with_capacity(raw.len() / 2),
                    FlateCompression::default(),
                );
                enc.write_all(&raw)?;
                let comp = enc.finish()?;
                if comp.len() < raw.len() {
                    (Codec::Zlib, comp)
                } else {
                    (Codec::Raw, raw)
                }
            }
            Codec::Raw => (Codec::Raw, raw),
        }
    };

    Ok(PreparedChunk {
        entry: ArchiveEntry {
            path: item.path,
            kind: item.kind,
            codec,
            offset: 0,
            compressed_len: bytes.len() as u64,
            uncompressed_len,
            executable: item.executable,
            symlink_target: None,
            module_name: item.module_name,
            is_package: item.is_package,
            rel_py_path: item.rel_py_path,
        },
        bytes,
        sha256: digest,
    })
}

fn hash_items(items: &[(&str, &[u8; 32], bool, Option<&str>)]) -> String {
    let mut hasher = Sha256::new();
    for (path, digest, exec, sym) in items {
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        hasher.update(digest);
        hasher.update([u8::from(*exec)]);
        if let Some(target) = sym {
            hasher.update([1u8]);
            hasher.update(target.as_bytes());
        } else {
            hasher.update([0u8]);
        }
        hasher.update([0xffu8]);
    }
    let full = hasher.finalize();
    hex::encode(&full[..8])
}

/// Reusable zstd decompression context and read scratch buffer for sequential archive reads.
pub struct EntryDecompressor {
    zstd: zstd::bulk::Decompressor<'static>,
    scratch: Vec<u8>,
}

impl EntryDecompressor {
    /// Allocate a reusable `ZSTD_DCtx` and scratch buffer.
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            zstd: zstd::bulk::Decompressor::new()?,
            scratch: Vec::new(),
        })
    }
}

/// Reader for standalone `.fopk` archives and self-contained `--onefile` executables.
#[derive(Debug)]
pub struct ArchiveReader {
    path: PathBuf,
    archive_start_offset: u64,
    pub manifest: Manifest,
}

impl ArchiveReader {
    /// Open an FOPK archive if the file ends with a valid footer, returning the open read handle
    /// alongside the reader so callers avoid opening the file a second time.
    pub fn try_open_with_file(path: &Path) -> Result<Option<(Self, File)>> {
        let mut file = File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len < FOOTER_LEN {
            return Ok(None);
        }
        let pe_cert_off = pe_authenticode_data_end(&mut file, file_len)?;
        let Some(footer) = locate_footer(&mut file, file_len, pe_cert_off)? else {
            return Ok(None);
        };
        if footer.archive_start_offset > footer.manifest_offset
            || footer.manifest_offset.saturating_add(footer.manifest_len) != footer.footer_start
        {
            return Err(ArchiveError::CorruptLayout(
                "footer offsets do not match file length".to_string(),
            ));
        }
        file.seek(SeekFrom::Start(footer.manifest_offset))?;
        let mut buf = vec![0u8; footer.manifest_len as usize];
        file.read_exact(&mut buf)?;
        let json_bytes = if footer.manifest_is_zstd {
            decode_zstd_manifest(&buf)?
        } else {
            buf
        };
        let manifest: Manifest = serde_json::from_slice(&json_bytes)?;
        Ok(Some((
            Self {
                path: path.to_path_buf(),
                archive_start_offset: footer.archive_start_offset,
                manifest,
            },
            file,
        )))
    }

    /// Open an FOPK archive if the file ends with a valid footer, otherwise return `Ok(None)`.
    pub fn try_open(path: &Path) -> Result<Option<Self>> {
        Ok(Self::try_open_with_file(path)?.map(|(reader, _)| reader))
    }

    /// Open an FOPK archive and return its open read handle alongside the reader.
    pub fn open_with_file(path: &Path) -> Result<(Self, File)> {
        Self::try_open_with_file(path)?.ok_or(ArchiveError::InvalidFooter)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::try_open(path)?.ok_or(ArchiveError::InvalidFooter)
    }

    pub fn archive_start_offset(&self) -> u64 {
        self.archive_start_offset
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read and decompress a single entry from the archive.
    pub fn read_entry(&self, entry: &ArchiveEntry) -> Result<Vec<u8>> {
        let mut file = File::open(&self.path)?;
        self.read_entry_with_file(&mut file, entry)
    }

    /// Read and decompress a single entry using a caller-owned file handle (avoids repeated opens).
    pub fn read_entry_with_file(&self, file: &mut File, entry: &ArchiveEntry) -> Result<Vec<u8>> {
        let abs_offset = self
            .archive_start_offset
            .checked_add(entry.offset)
            .ok_or_else(|| ArchiveError::CorruptLayout("entry offset overflow".into()))?;
        file.seek(SeekFrom::Start(abs_offset))?;
        let mut comp = vec![0u8; entry.compressed_len as usize];
        file.read_exact(&mut comp)?;
        decompress_entry(entry, &comp)
    }

    /// Read and decompress a single entry reusing a caller-owned file handle, zstd `DCtx`, and
    /// compressed-input scratch buffer.
    pub fn read_entry_with_file_and_decompressor(
        &self,
        file: &mut File,
        entry: &ArchiveEntry,
        dec: &mut EntryDecompressor,
    ) -> Result<Vec<u8>> {
        let abs_offset = self
            .archive_start_offset
            .checked_add(entry.offset)
            .ok_or_else(|| ArchiveError::CorruptLayout("entry offset overflow".into()))?;
        file.seek(SeekFrom::Start(abs_offset))?;
        let comp_len = usize::try_from(entry.compressed_len)
            .map_err(|_| ArchiveError::CorruptLayout("entry size exceeds address space".into()))?;
        dec.scratch.resize(comp_len, 0);
        file.read_exact(&mut dec.scratch)?;
        match entry.codec {
            Codec::Raw => Ok(dec.scratch.clone()),
            Codec::Zstd => {
                let capacity = usize::try_from(entry.uncompressed_len).map_err(|_| {
                    ArchiveError::CorruptLayout("entry size exceeds address space".into())
                })?;
                dec.zstd
                    .decompress(&dec.scratch, capacity.max(1))
                    .map_err(|e| {
                        ArchiveError::CorruptLayout(format!("zstd error on {}: {e}", entry.path))
                    })
            }
            Codec::Zlib => decompress_entry(entry, &dec.scratch),
        }
    }

    /// Extract all entries matching `predicate` into `dest_dir` using parallel decompression
    /// and an atomic `.tmp-<pid>` swap guarded by a `.ready` marker file.
    ///
    /// Returns `true` if extracted freshly, `false` if already present and ready in cache.
    pub fn extract_matching_cached<F>(&self, dest_dir: &Path, predicate: F) -> Result<bool>
    where
        F: Fn(&ArchiveEntry) -> bool + Sync,
    {
        let marker = dest_dir.join(".ready");
        if marker.is_file() {
            return Ok(false);
        }

        let entries: Vec<&ArchiveEntry> = self
            .manifest
            .entries
            .iter()
            .filter(|e| predicate(e))
            .collect();
        if entries.is_empty() {
            fs::create_dir_all(dest_dir)?;
            fs::write(&marker, b"ok")?;
            return Ok(true);
        }

        let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let dir_name = dest_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("extract");
        let tmp_dir = parent.join(format!("{dir_name}.tmp-{}", std::process::id()));
        if tmp_dir.exists() {
            let _ = fs::remove_dir_all(&tmp_dir);
        }
        fs::create_dir_all(&tmp_dir)?;

        let result = (|| -> Result<()> {
            // Ensure parent directories exist cleanly first, then extract regular files in parallel.
            let (symlinks, files): (Vec<&ArchiveEntry>, Vec<&ArchiveEntry>) = entries
                .into_iter()
                .partition(|e| e.symlink_target.is_some());

            for entry in &files {
                let target = safe_join(&tmp_dir, &entry.path)?;
                if let Some(p) = target.parent() {
                    fs::create_dir_all(p)?;
                }
            }
            for entry in &symlinks {
                let target = safe_join(&tmp_dir, &entry.path)?;
                if let Some(p) = target.parent() {
                    fs::create_dir_all(p)?;
                }
            }

            // Use thread-local read handles or positional reads (open per worker chunk batch cleanly).
            let archive_path = &self.path;
            let base_offset = self.archive_start_offset;
            files.par_iter().try_for_each(|entry| -> Result<()> {
                let mut f = File::open(archive_path)?;
                let abs_offset = base_offset
                    .checked_add(entry.offset)
                    .ok_or_else(|| ArchiveError::CorruptLayout("entry offset overflow".into()))?;
                f.seek(SeekFrom::Start(abs_offset))?;
                let mut comp = vec![0u8; entry.compressed_len as usize];
                f.read_exact(&mut comp)?;
                let raw = decompress_entry(entry, &comp)?;
                let out_path = safe_join(&tmp_dir, &entry.path)?;
                fs::write(&out_path, &raw)?;
                if entry.executable {
                    set_executable_bit(&out_path)?;
                }
                Ok(())
            })?;

            for entry in symlinks {
                let link_path = safe_join(&tmp_dir, &entry.path)?;
                let target = entry.symlink_target.as_deref().unwrap_or("");
                create_symlink(&link_path, target)?;
            }

            fs::write(tmp_dir.join(".ready"), b"ok")?;
            Ok(())
        })();

        if let Err(err) = result {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(err);
        }

        // Retry briefly on Windows where antivirus/indexers may transiently hold newly extracted DLLs/EXEs.
        let mut rename_err = None;
        for attempt in 0..15u64 {
            match fs::rename(&tmp_dir, dest_dir) {
                Ok(()) => {
                    rename_err = None;
                    break;
                }
                Err(err) => {
                    if marker.is_file() {
                        let _ = fs::remove_dir_all(&tmp_dir);
                        return Ok(false);
                    }
                    let raw = err.raw_os_error();
                    let transient = err.kind() == io::ErrorKind::PermissionDenied
                        || matches!(raw, Some(5 | 32));
                    if transient && attempt < 14 {
                        std::thread::sleep(std::time::Duration::from_millis(25 + attempt * 15));
                        rename_err = Some(err);
                        continue;
                    }
                    rename_err = Some(err);
                    break;
                }
            }
        }
        if let Some(err) = rename_err {
            let _ = fs::remove_dir_all(&tmp_dir);
            if marker.is_file() {
                return Ok(false);
            }
            return Err(err.into());
        }
        Ok(true)
    }
}

fn pe_authenticode_data_end(file: &mut File, file_len: u64) -> io::Result<Option<u64>> {
    // Minimum DOS header size containing `e_lfanew` at offset 0x3C.
    if file_len < 64 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut mz = [0u8; 2];
    file.read_exact(&mut mz)?;
    if &mz != b"MZ" {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0x3C))?;
    let mut lfanew_buf = [0u8; 4];
    file.read_exact(&mut lfanew_buf)?;
    let e_lfanew = u64::from(u32::from_le_bytes(lfanew_buf));
    let opt_off = match e_lfanew.checked_add(24) {
        Some(v) if v <= file_len => v,
        _ => return Ok(None),
    };
    file.seek(SeekFrom::Start(e_lfanew))?;
    let mut pe_hdr = [0u8; 24];
    file.read_exact(&mut pe_hdr)?;
    if &pe_hdr[0..4] != b"PE\0\0" {
        return Ok(None);
    }
    let size_of_opt = u64::from(u16::from_le_bytes([pe_hdr[20], pe_hdr[21]]));
    if size_of_opt < 2
        || opt_off
            .checked_add(size_of_opt)
            .is_none_or(|e| e > file_len)
    {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(opt_off))?;
    let mut magic_buf = [0u8; 2];
    file.read_exact(&mut magic_buf)?;
    let magic = u16::from_le_bytes(magic_buf);
    // Relative offsets inside PE optional header for DataDirectory count and directory table.
    let (num_rva_rel, data_dir_rel) = match magic {
        0x010B => (92u64, 96u64),   // PE32
        0x020B => (108u64, 112u64), // PE32+
        _ => return Ok(None),
    };
    // `IMAGE_DIRECTORY_ENTRY_SECURITY` is entry index 4 (8 bytes each).
    let sec_rel = data_dir_rel + 4 * 8;
    if size_of_opt < sec_rel + 8 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(opt_off + num_rva_rel))?;
    let mut rva_count_buf = [0u8; 4];
    file.read_exact(&mut rva_count_buf)?;
    if u32::from_le_bytes(rva_count_buf) <= 4 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(opt_off + sec_rel))?;
    let mut sec_buf = [0u8; 8];
    file.read_exact(&mut sec_buf)?;
    let cert_off = u64::from(u32::from_le_bytes(sec_buf[0..4].try_into().unwrap()));
    let cert_len = u64::from(u32::from_le_bytes(sec_buf[4..8].try_into().unwrap()));
    if cert_off > 0 && cert_len > 0 && cert_off.checked_add(cert_len) == Some(file_len) {
        Ok(Some(cert_off))
    } else {
        Ok(None)
    }
}

struct FooterInfo {
    manifest_is_zstd: bool,
    archive_start_offset: u64,
    manifest_offset: u64,
    manifest_len: u64,
    footer_start: u64,
}

fn read_footer_at(file: &mut File, archive_end: u64) -> io::Result<Option<FooterInfo>> {
    if archive_end < FOOTER_LEN {
        return Ok(None);
    }
    let footer_start = archive_end - FOOTER_LEN;
    file.seek(SeekFrom::Start(footer_start))?;
    let mut footer = [0u8; 32];
    file.read_exact(&mut footer)?;
    let magic = &footer[0..8];
    let manifest_is_zstd = if magic == FOOTER_MAGIC {
        false
    } else if magic == FOOTER_MAGIC_ZSTD {
        true
    } else {
        return Ok(None);
    };
    let archive_start_offset = u64::from_le_bytes(footer[8..16].try_into().unwrap());
    let manifest_offset = u64::from_le_bytes(footer[16..24].try_into().unwrap());
    let manifest_len = u64::from_le_bytes(footer[24..32].try_into().unwrap());
    Ok(Some(FooterInfo {
        manifest_is_zstd,
        archive_start_offset,
        manifest_offset,
        manifest_len,
        footer_start,
    }))
}

fn locate_footer(
    file: &mut File,
    file_len: u64,
    pe_cert_off: Option<u64>,
) -> io::Result<Option<FooterInfo>> {
    let Some(cert_off) = pe_cert_off else {
        return read_footer_at(file, file_len);
    };
    // Authenticode pads the PE overlay with 0..=7 zero bytes to 8-byte align `WIN_CERTIFICATE`.
    // Try `pad = 0` first so zero high bytes of `manifest_len` are never stripped mistakenly.
    if let Some(found) = read_footer_at(file, cert_off)? {
        return Ok(Some(found));
    }
    let max_pad = 7u64.min(cert_off.saturating_sub(FOOTER_LEN));
    if max_pad == 0 {
        return Ok(None);
    }
    let mut tail = [0u8; 7];
    file.seek(SeekFrom::Start(cert_off - max_pad))?;
    file.read_exact(&mut tail[..max_pad as usize])?;
    for pad in 1..=max_pad {
        let idx = (max_pad - pad) as usize;
        if tail[idx] != 0 {
            break;
        }
        if let Some(found) = read_footer_at(file, cert_off - pad)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn encode_manifest_bytes(raw_json: &[u8], zstd_level: i32) -> (&'static [u8; 8], Vec<u8>) {
    if raw_json.len() >= MIN_COMPRESS_LEN
        && let Ok(comp) = compress_zstd(raw_json, zstd_level)
        && comp.len() < raw_json.len()
    {
        return (FOOTER_MAGIC_ZSTD, comp);
    }
    (FOOTER_MAGIC, raw_json.to_vec())
}

fn decode_zstd_manifest(comp: &[u8]) -> Result<Vec<u8>> {
    let decoder = zstd::stream::read::Decoder::new(io::Cursor::new(comp))
        .map_err(|e| ArchiveError::CorruptLayout(format!("zstd manifest init failed: {e}")))?;
    let mut out = Vec::new();
    decoder
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| ArchiveError::CorruptLayout(format!("zstd manifest decode failed: {e}")))?;
    if out.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(ArchiveError::CorruptLayout(
            "decompressed manifest exceeds size limit".to_string(),
        ));
    }
    Ok(out)
}

fn decompress_entry(entry: &ArchiveEntry, comp: &[u8]) -> Result<Vec<u8>> {
    match entry.codec {
        Codec::Raw => Ok(comp.to_vec()),
        Codec::Zstd => {
            let capacity = usize::try_from(entry.uncompressed_len).map_err(|_| {
                ArchiveError::CorruptLayout("entry size exceeds address space".into())
            })?;
            let decoded = zstd::bulk::decompress(comp, capacity.max(1)).map_err(|e| {
                ArchiveError::CorruptLayout(format!("zstd error on {}: {e}", entry.path))
            })?;
            Ok(decoded)
        }
        Codec::Zlib => {
            use flate2::read::ZlibDecoder;
            let mut dec = ZlibDecoder::new(comp);
            let mut out = Vec::with_capacity(entry.uncompressed_len as usize);
            dec.read_to_end(&mut out)?;
            Ok(out)
        }
    }
}

/// Reject absolute paths, drive prefixes, and parent-dir (`..`) escapes.
pub fn validate_relative_path(rel: &str) -> Result<()> {
    if rel.is_empty() || rel.contains('\\') || rel.starts_with('/') {
        return Err(ArchiveError::UnsafePath(rel.to_string()));
    }
    let path = Path::new(rel);
    for comp in path.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(ArchiveError::UnsafePath(rel.to_string())),
        }
    }
    Ok(())
}

fn safe_join(root: &Path, rel: &str) -> Result<PathBuf> {
    validate_relative_path(rel)?;
    let mut out = root.to_path_buf();
    for part in rel.split('/') {
        out.push(part);
    }
    Ok(out)
}

#[cfg(unix)]
pub fn set_executable_bit(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    let mode = perms.mode();
    perms.set_mode(mode | 0o111);
    fs::set_permissions(path, perms)
}

#[cfg(not(unix))]
pub fn set_executable_bit(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn create_symlink(link_path: &Path, target: &str) -> io::Result<()> {
    if link_path.exists() || link_path.symlink_metadata().is_ok() {
        let _ = fs::remove_file(link_path);
    }
    std::os::unix::fs::symlink(target, link_path)
}

#[cfg(not(unix))]
fn create_symlink(link_path: &Path, target: &str) -> io::Result<()> {
    // Windows runtimes in python-build-standalone do not rely on POSIX symlinks; fall back cleanly.
    let target_path = link_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(target);
    if target_path.is_file() {
        fs::copy(&target_path, link_path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_with_stub_and_cache() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-arch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let stub = tmp.join("stub.bin");
        fs::write(&stub, b"FAKE-STUB-HEADER").unwrap();

        let out = tmp.join("bundle.bin");
        let manifest = Manifest {
            format_version: 1,
            app_name: "demo".into(),
            mode: PackMode::Onefile,
            target: "x86_64-pc-windows-msvc".into(),
            python_version: "3.12.16".into(),
            python_rel_exe: "python.exe".into(),
            runtime_hash: String::new(),
            extract_hash: String::new(),
            entry_kind: EntrypointKind::Asgi,
            entry: "app:app".into(),
            default_host: "127.0.0.1".into(),
            default_port: 8000,
            uvicorn_options: vec![],
            splash_image: None,
            entries: vec![],
        };

        let inputs = vec![
            InputEntry {
                path: "hello.txt".into(),
                kind: EntryKind::Data,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(b"hello fast-onepack! ".repeat(100)),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            },
            InputEntry {
                path: "mod.pyc".into(),
                kind: EntryKind::Bytecode,
                codec_hint: Codec::Zlib,
                source: InputSource::Bytes(b"0123456789abcdefPYC-DATA".repeat(20)),
                executable: false,
                module_name: Some("mod".into()),
                is_package: false,
                rel_py_path: Some("mod.py".into()),
            },
        ];

        let written = write_archive(&out, Some(&stub), manifest, inputs, 3).unwrap();
        assert!(!written.extract_hash.is_empty());

        let reader = ArchiveReader::open(&out).unwrap();
        assert_eq!(
            reader.archive_start_offset(),
            b"FAKE-STUB-HEADER".len() as u64
        );
        assert_eq!(reader.manifest.entries.len(), 2);

        let pyc = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::Bytecode)
            .unwrap();
        assert_eq!(
            reader.read_entry(pyc).unwrap(),
            b"0123456789abcdefPYC-DATA".repeat(20)
        );

        let extract_dir = tmp.join("cache");
        assert!(
            reader
                .extract_matching_cached(&extract_dir, |e| e.kind == EntryKind::Data)
                .unwrap()
        );
        assert!(
            !reader
                .extract_matching_cached(&extract_dir, |e| e.kind == EntryKind::Data)
                .unwrap()
        );
        assert_eq!(
            fs::read(extract_dir.join("hello.txt")).unwrap(),
            b"hello fast-onepack! ".repeat(100)
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(validate_relative_path("../evil").is_err());
        assert!(validate_relative_path("/etc/passwd").is_err());
        assert!(validate_relative_path("a\\b").is_err());
        assert!(validate_relative_path("Lib/site-packages/ok.py").is_ok());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fast-onepack-arch-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_manifest() -> Manifest {
        Manifest {
            format_version: 1,
            app_name: "demo".into(),
            mode: PackMode::Onefile,
            target: "x86_64-pc-windows-msvc".into(),
            python_version: "3.12.16".into(),
            python_rel_exe: "python.exe".into(),
            runtime_hash: String::new(),
            extract_hash: String::new(),
            entry_kind: EntrypointKind::Asgi,
            entry: "app:app".into(),
            default_host: "127.0.0.1".into(),
            default_port: 8000,
            uvicorn_options: vec![],
            splash_image: None,
            entries: vec![],
        }
    }

    #[test]
    fn codec_selection_raw_zlib_zstd_roundtrip() {
        let tmp = temp_dir("codecs");
        let out = tmp.join("all_codecs.fopk");
        let raw_small = b"tiny".to_vec();
        let zstd_payload = b"zstd-repeated-block-".repeat(120);
        let zlib_payload = b"zlib-repeated-block-".repeat(120);
        let inputs = vec![
            InputEntry {
                path: "small.bin".into(),
                kind: EntryKind::Data,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(raw_small.clone()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            },
            InputEntry {
                path: "big.zst".into(),
                kind: EntryKind::Runtime,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(zstd_payload.clone()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            },
            InputEntry {
                path: "mod.pyc".into(),
                kind: EntryKind::Bytecode,
                codec_hint: Codec::Zlib,
                source: InputSource::Bytes(zlib_payload.clone()),
                executable: false,
                module_name: Some("mod".into()),
                is_package: false,
                rel_py_path: Some("mod.py".into()),
            },
        ];

        write_archive(&out, None, sample_manifest(), inputs, 3).unwrap();
        let reader = ArchiveReader::open(&out).unwrap();
        assert_eq!(reader.archive_start_offset(), 0);

        let small = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "small.bin")
            .unwrap();
        assert_eq!(small.codec, Codec::Raw);
        assert_eq!(reader.read_entry(small).unwrap(), raw_small);

        let zst = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "big.zst")
            .unwrap();
        assert_eq!(zst.codec, Codec::Zstd);
        assert!(zst.compressed_len < zst.uncompressed_len);

        let zlb = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "mod.pyc")
            .unwrap();
        assert_eq!(zlb.codec, Codec::Zlib);
        assert!(zlb.compressed_len < zlb.uncompressed_len);

        let mut fh = File::open(&out).unwrap();
        assert_eq!(
            reader.read_entry_with_file(&mut fh, zst).unwrap(),
            zstd_payload
        );
        assert_eq!(
            reader.read_entry_with_file(&mut fh, zlb).unwrap(),
            zlib_payload
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hashes_separate_runtime_and_extract_and_ignore_bytecode_changes() {
        let tmp = temp_dir("hashes");
        let a = tmp.join("a.fopk");
        let b = tmp.join("b.fopk");
        let c = tmp.join("c.fopk");

        let mk_inputs = |rt: &[u8], native: &[u8], pyc: &[u8]| {
            vec![
                InputEntry {
                    path: "rt.dll".into(),
                    kind: EntryKind::Runtime,
                    codec_hint: Codec::Raw,
                    source: InputSource::Bytes(rt.to_vec()),
                    executable: true,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
                InputEntry {
                    path: "ext.pyd".into(),
                    kind: EntryKind::Native,
                    codec_hint: Codec::Raw,
                    source: InputSource::Bytes(native.to_vec()),
                    executable: true,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
                InputEntry {
                    path: "app.pyc".into(),
                    kind: EntryKind::Bytecode,
                    codec_hint: Codec::Raw,
                    source: InputSource::Bytes(pyc.to_vec()),
                    executable: false,
                    module_name: Some("app".into()),
                    is_package: false,
                    rel_py_path: Some("app.py".into()),
                },
            ]
        };

        let ma = write_archive(
            &a,
            None,
            sample_manifest(),
            mk_inputs(b"R1", b"N1", b"P1"),
            3,
        )
        .unwrap();
        let mb = write_archive(
            &b,
            None,
            sample_manifest(),
            mk_inputs(b"R1", b"N1", b"P2"),
            3,
        )
        .unwrap();
        let mc = write_archive(
            &c,
            None,
            sample_manifest(),
            mk_inputs(b"R1", b"N2", b"P2"),
            3,
        )
        .unwrap();

        assert_eq!(ma.runtime_hash, mb.runtime_hash);
        assert_eq!(ma.extract_hash, mb.extract_hash);
        assert_eq!(mb.runtime_hash, mc.runtime_hash);
        assert_ne!(mb.extract_hash, mc.extract_hash);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn virtual_data_is_ignored_by_hashes_and_skipped_during_extraction() {
        let tmp = temp_dir("virtual-data");
        let a = tmp.join("a.fopk");
        let b = tmp.join("b.fopk");

        let mk_inputs = |vdata: &[u8]| {
            vec![
                InputEntry {
                    path: "rt.dll".into(),
                    kind: EntryKind::Runtime,
                    codec_hint: Codec::Raw,
                    source: InputSource::Bytes(b"R1".to_vec()),
                    executable: true,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
                InputEntry {
                    path: "ext.pyd".into(),
                    kind: EntryKind::Native,
                    codec_hint: Codec::Raw,
                    source: InputSource::Bytes(b"N1".to_vec()),
                    executable: true,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
                InputEntry {
                    path: "certifi/cacert.pem".into(),
                    kind: EntryKind::Data,
                    codec_hint: Codec::Raw,
                    source: InputSource::Bytes(b"PEM".to_vec()),
                    executable: false,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
                InputEntry {
                    path: "demo-1.0.dist-info/METADATA".into(),
                    kind: EntryKind::VirtualData,
                    codec_hint: Codec::Zstd,
                    source: InputSource::Bytes(vdata.to_vec()),
                    executable: false,
                    module_name: None,
                    is_package: false,
                    rel_py_path: None,
                },
            ]
        };

        let payload_a = b"Name: demo\nVersion: 1.0\n".repeat(10);
        let payload_b = b"Name: demo\nVersion: 2.0\n".repeat(10);
        let ma = write_archive(&a, None, sample_manifest(), mk_inputs(&payload_a), 3).unwrap();
        let mb = write_archive(&b, None, sample_manifest(), mk_inputs(&payload_b), 3).unwrap();

        assert_eq!(ma.runtime_hash, mb.runtime_hash);
        assert_eq!(ma.extract_hash, mb.extract_hash);

        let reader = ArchiveReader::open(&a).unwrap();
        let v_entry = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::VirtualData)
            .unwrap();
        let json = serde_json::to_string(v_entry).unwrap();
        assert!(json.contains("\"kind\":\"virtual_data\""), "json={json}");
        assert_eq!(reader.read_entry(v_entry).unwrap(), payload_a);

        let extract_dir = tmp.join("site-cache");
        assert!(
            reader
                .extract_matching_cached(&extract_dir, |e| {
                    matches!(e.kind, EntryKind::Native | EntryKind::Data)
                })
                .unwrap()
        );
        assert!(extract_dir.join("ext.pyd").is_file());
        assert!(extract_dir.join("certifi").join("cacert.pem").is_file());
        assert!(!extract_dir.join("demo-1.0.dist-info").exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn symlink_entry_preserved_in_manifest_and_hashed() {
        let tmp = temp_dir("symlink");
        let a = tmp.join("a.fopk");
        let b = tmp.join("b.fopk");
        let mk = |target: &str| {
            vec![InputEntry {
                path: "lib/libpython3.12.so".into(),
                kind: EntryKind::Runtime,
                codec_hint: Codec::Raw,
                source: InputSource::Symlink(target.to_string()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            }]
        };
        let ma = write_archive(&a, None, sample_manifest(), mk("libpython3.12.so.1.0"), 3).unwrap();
        let mb = write_archive(&b, None, sample_manifest(), mk("libpython3.13.so.1.0"), 3).unwrap();
        assert_eq!(
            ma.entries[0].symlink_target.as_deref(),
            Some("libpython3.12.so.1.0")
        );
        assert_ne!(ma.runtime_hash, mb.runtime_hash);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn try_open_and_corrupt_footer_handling() {
        let tmp = temp_dir("footer");
        let short = tmp.join("short.bin");
        fs::write(&short, b"abc").unwrap();
        assert!(ArchiveReader::try_open(&short).unwrap().is_none());

        let plain = tmp.join("plain.bin");
        fs::write(&plain, vec![0u8; 64]).unwrap();
        assert!(ArchiveReader::try_open(&plain).unwrap().is_none());
        assert!(matches!(
            ArchiveReader::open(&plain),
            Err(ArchiveError::InvalidFooter)
        ));

        let corrupt = tmp.join("corrupt.bin");
        let mut bytes = vec![0u8; 64];
        bytes[32..40].copy_from_slice(FOOTER_MAGIC);
        bytes[40..48].copy_from_slice(&10u64.to_le_bytes());
        bytes[48..56].copy_from_slice(&5u64.to_le_bytes()); // archive_start > manifest_offset
        bytes[56..64].copy_from_slice(&10u64.to_le_bytes());
        fs::write(&corrupt, &bytes).unwrap();
        assert!(matches!(
            ArchiveReader::open(&corrupt),
            Err(ArchiveError::CorruptLayout(_))
        ));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reads_both_compressed_and_legacy_uncompressed_manifests() {
        let tmp = temp_dir("manifest-compat");
        let compressed_path = tmp.join("compressed.fopk");
        let legacy_path = tmp.join("legacy.fopk");

        let inputs: Vec<InputEntry> = (0..12)
            .map(|i| InputEntry {
                path: format!("pkg/module_{i}.pyc"),
                kind: EntryKind::Bytecode,
                codec_hint: Codec::Raw,
                source: InputSource::Bytes(format!("payload-{i}").into_bytes()),
                executable: false,
                module_name: Some(format!("pkg.module_{i}")),
                is_package: false,
                rel_py_path: Some(format!("pkg/module_{i}.py")),
            })
            .collect();

        let written = write_archive(&compressed_path, None, sample_manifest(), inputs, 3).unwrap();
        let file_bytes = fs::read(&compressed_path).unwrap();
        let footer = &file_bytes[file_bytes.len() - FOOTER_LEN as usize..];
        assert_eq!(&footer[0..8], FOOTER_MAGIC_ZSTD);
        let manifest_len = u64::from_le_bytes(footer[24..32].try_into().unwrap());
        let raw_json = serde_json::to_vec(&written).unwrap();
        assert!(
            manifest_len < raw_json.len() as u64,
            "expected compressed manifest ({manifest_len}) < raw JSON ({})",
            raw_json.len()
        );

        let reader = ArchiveReader::open(&compressed_path).unwrap();
        assert_eq!(reader.manifest.entries.len(), 12);
        assert_eq!(reader.manifest.app_name, "demo");
        assert_eq!(
            reader.read_entry(&reader.manifest.entries[0]).unwrap(),
            b"payload-0"
        );

        // Write a legacy uncompressed FOPK v1 archive using `FOOTER_MAGIC`.
        let mut legacy = Vec::new();
        legacy.extend_from_slice(&raw_json);
        let mut legacy_footer = [0u8; 32];
        legacy_footer[0..8].copy_from_slice(FOOTER_MAGIC);
        legacy_footer[8..16].copy_from_slice(&0u64.to_le_bytes());
        legacy_footer[16..24].copy_from_slice(&0u64.to_le_bytes());
        legacy_footer[24..32].copy_from_slice(&(raw_json.len() as u64).to_le_bytes());
        legacy.extend_from_slice(&legacy_footer);
        fs::write(&legacy_path, &legacy).unwrap();

        let legacy_reader = ArchiveReader::open(&legacy_path).unwrap();
        assert_eq!(legacy_reader.manifest.entries.len(), 12);
        assert_eq!(legacy_reader.manifest.runtime_hash, written.runtime_hash);

        // Corrupt zstd manifest must fail with CorruptLayout rather than panic or silently succeed.
        let bad_zstd = tmp.join("bad_zstd.fopk");
        let junk = b"not-a-valid-zstd-frame";
        let mut bad = Vec::new();
        bad.extend_from_slice(junk);
        let mut bad_footer = [0u8; 32];
        bad_footer[0..8].copy_from_slice(FOOTER_MAGIC_ZSTD);
        bad_footer[8..16].copy_from_slice(&0u64.to_le_bytes());
        bad_footer[16..24].copy_from_slice(&0u64.to_le_bytes());
        bad_footer[24..32].copy_from_slice(&(junk.len() as u64).to_le_bytes());
        bad.extend_from_slice(&bad_footer);
        fs::write(&bad_zstd, &bad).unwrap();
        assert!(matches!(
            ArchiveReader::open(&bad_zstd),
            Err(ArchiveError::CorruptLayout(_))
        ));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn archive_entry_omits_false_bools_and_reads_legacy_json() {
        let compact = ArchiveEntry {
            path: "a.pyc".into(),
            kind: EntryKind::Bytecode,
            codec: Codec::Zstd,
            offset: 0,
            compressed_len: 10,
            uncompressed_len: 20,
            executable: false,
            symlink_target: None,
            module_name: Some("a".into()),
            is_package: false,
            rel_py_path: Some("a.py".into()),
        };
        let json = serde_json::to_string(&compact).unwrap();
        assert!(!json.contains("\"executable\""), "json={json}");
        assert!(!json.contains("\"is_package\""), "json={json}");

        let roundtrip: ArchiveEntry = serde_json::from_str(&json).unwrap();
        assert!(!roundtrip.executable);
        assert!(!roundtrip.is_package);

        let full = ArchiveEntry {
            executable: true,
            is_package: true,
            ..compact
        };
        let full_json = serde_json::to_string(&full).unwrap();
        assert!(
            full_json.contains("\"executable\":true"),
            "json={full_json}"
        );
        assert!(
            full_json.contains("\"is_package\":true"),
            "json={full_json}"
        );

        // Legacy FOPK v1 manifest JSON with explicit `false` flags must remain readable.
        let legacy = r#"{"path":"b.py","kind":"data","codec":"raw","offset":0,"compressed_len":1,"uncompressed_len":1,"executable":false,"is_package":false}"#;
        let parsed: ArchiveEntry = serde_json::from_str(legacy).unwrap();
        assert!(!parsed.executable);
        assert!(!parsed.is_package);
    }

    #[test]
    fn high_level_zstd_reuses_compressor_and_falls_back_to_raw() {
        let tmp = temp_dir("zstd-high");
        let out = tmp.join("high.fopk");
        let p1 = b"high-level-zstd-payload-".repeat(200);
        let p2 = b"second-file-same-thread-pool-".repeat(150);
        // Deterministic pseudo-random bytes that cannot compress smaller than input.
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let incompressible: Vec<u8> = (0..256)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x & 0xff) as u8
            })
            .collect();

        let inputs = vec![
            InputEntry {
                path: "a.bin".into(),
                kind: EntryKind::Data,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(p1.clone()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            },
            InputEntry {
                path: "b.bin".into(),
                kind: EntryKind::Data,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(p2.clone()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            },
            InputEntry {
                path: "rand.bin".into(),
                kind: EntryKind::Data,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(incompressible.clone()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            },
        ];

        write_archive(&out, None, sample_manifest(), inputs, 19).unwrap();
        let reader = ArchiveReader::open(&out).unwrap();
        let a = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "a.bin")
            .unwrap();
        let b = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "b.bin")
            .unwrap();
        let rand = reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "rand.bin")
            .unwrap();

        assert_eq!(a.codec, Codec::Zstd);
        assert!(a.compressed_len < a.uncompressed_len);
        assert_eq!(reader.read_entry(a).unwrap(), p1);

        assert_eq!(b.codec, Codec::Zstd);
        assert!(b.compressed_len < b.uncompressed_len);
        assert_eq!(reader.read_entry(b).unwrap(), p2);

        assert_eq!(rand.codec, Codec::Raw);
        assert_eq!(rand.compressed_len, rand.uncompressed_len);
        assert_eq!(reader.read_entry(rand).unwrap(), incompressible);

        // Also exercise switching cached compressor level on the same thread (19 -> 3).
        let switched = compress_zstd(&p1, 3).unwrap();
        let restored = zstd::bulk::decompress(&switched, p1.len()).unwrap();
        assert_eq!(restored, p1);

        let _ = fs::remove_dir_all(&tmp);
    }

    fn make_synthetic_pe(is_pe32_plus: bool, cert_off: u32, cert_len: u32) -> Vec<u8> {
        let e_lfanew = 0x80usize;
        let opt_off = e_lfanew + 24;
        let (magic, size_of_opt, num_rva_rel, data_dir_rel) = if is_pe32_plus {
            (0x020Bu16, 240u16, 108usize, 112usize)
        } else {
            (0x010Bu16, 224u16, 92usize, 96usize)
        };
        let mut pe = vec![0u8; opt_off + size_of_opt as usize];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());
        pe[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");
        pe[e_lfanew + 20..e_lfanew + 22].copy_from_slice(&size_of_opt.to_le_bytes());
        pe[opt_off..opt_off + 2].copy_from_slice(&magic.to_le_bytes());
        pe[opt_off + num_rva_rel..opt_off + num_rva_rel + 4].copy_from_slice(&16u32.to_le_bytes());
        let sec_off = opt_off + data_dir_rel + 4 * 8;
        pe[sec_off..sec_off + 4].copy_from_slice(&cert_off.to_le_bytes());
        pe[sec_off + 4..sec_off + 8].copy_from_slice(&cert_len.to_le_bytes());
        pe
    }

    fn append_fake_win_certificate(path: &Path, is_pe32_plus: bool, pad_bytes: usize) {
        let mut bytes = fs::read(path).unwrap();
        bytes.resize(bytes.len() + pad_bytes, 0);
        let cert_off = bytes.len() as u32;
        let fake_cert_body = b"FAKE-PKCS7-SIGNATURE-BLOCK";
        let cert_len = (8 + fake_cert_body.len()) as u32;
        bytes.extend_from_slice(&cert_len.to_le_bytes()); // dwLength
        bytes.extend_from_slice(&0x0200u16.to_le_bytes()); // wRevision
        bytes.extend_from_slice(&0x0002u16.to_le_bytes()); // wCertificateType = PKCS_SIGNED_DATA
        bytes.extend_from_slice(fake_cert_body);

        let e_lfanew = 0x80usize;
        let opt_off = e_lfanew + 24;
        let data_dir_rel = if is_pe32_plus { 112usize } else { 96usize };
        let sec_off = opt_off + data_dir_rel + 4 * 8;
        bytes[sec_off..sec_off + 4].copy_from_slice(&cert_off.to_le_bytes());
        bytes[sec_off + 4..sec_off + 8].copy_from_slice(&cert_len.to_le_bytes());
        fs::write(path, &bytes).unwrap();
    }

    #[test]
    fn reads_unsigned_and_authenticode_signed_pe32_and_pe32_plus_fopk() {
        let tmp = temp_dir("pe-authenticode");

        let mk_inputs = |payload: &[u8]| {
            vec![InputEntry {
                path: "hello.txt".into(),
                kind: EntryKind::Data,
                codec_hint: Codec::Zstd,
                source: InputSource::Bytes(payload.to_vec()),
                executable: false,
                module_name: None,
                is_package: false,
                rel_py_path: None,
            }]
        };
        let payload = b"authenticode-safe-fopk-payload-".repeat(20);

        // 1. Unsigned PE32+ + FOPK (zstd manifest).
        let stub_pe64 = tmp.join("stub64.exe");
        let pe64_bytes = make_synthetic_pe(true, 0, 0);
        fs::write(&stub_pe64, &pe64_bytes).unwrap();
        let unsigned_out = tmp.join("unsigned64.exe");
        let many_inputs: Vec<InputEntry> = (0..10)
            .map(|i| InputEntry {
                path: format!("m/mod_{i}.pyc"),
                kind: EntryKind::Bytecode,
                codec_hint: Codec::Raw,
                source: InputSource::Bytes(format!("code-{i}").into_bytes()),
                executable: false,
                module_name: Some(format!("m.mod_{i}")),
                is_package: false,
                rel_py_path: Some(format!("m/mod_{i}.py")),
            })
            .chain(mk_inputs(&payload))
            .collect();
        write_archive(
            &unsigned_out,
            Some(&stub_pe64),
            sample_manifest(),
            many_inputs,
            3,
        )
        .unwrap();
        let unsigned_reader = ArchiveReader::open(&unsigned_out).unwrap();
        assert_eq!(
            unsigned_reader.archive_start_offset(),
            pe64_bytes.len() as u64
        );

        // 2. Signed PE32+ + FOPK (zstd manifest) + 3 zero-pad bytes + fake WIN_CERTIFICATE.
        let signed64_out = tmp.join("signed64.exe");
        fs::copy(&unsigned_out, &signed64_out).unwrap();
        append_fake_win_certificate(&signed64_out, true, 3);
        let signed64_reader = ArchiveReader::open(&signed64_out).unwrap();
        assert_eq!(
            signed64_reader.archive_start_offset(),
            pe64_bytes.len() as u64
        );
        assert_eq!(signed64_reader.manifest.entries.len(), 11);
        let data64 = signed64_reader
            .manifest
            .entries
            .iter()
            .find(|e| e.path == "hello.txt")
            .unwrap();
        assert_eq!(signed64_reader.read_entry(data64).unwrap(), payload);

        // 3. Signed PE32 + FOPK (uncompressed FOOTER_MAGIC) + 5 zero-pad bytes + fake WIN_CERTIFICATE.
        let pe32_bytes = make_synthetic_pe(false, 0, 0);
        let raw_json = serde_json::to_vec(&sample_manifest()).unwrap();
        let mut pe32_out_bytes = pe32_bytes.clone();
        let archive_start = pe32_out_bytes.len() as u64;
        pe32_out_bytes.extend_from_slice(&payload);
        let manifest_off = pe32_out_bytes.len() as u64;
        pe32_out_bytes.extend_from_slice(&raw_json);
        let mut footer = [0u8; 32];
        footer[0..8].copy_from_slice(FOOTER_MAGIC);
        footer[8..16].copy_from_slice(&archive_start.to_le_bytes());
        footer[16..24].copy_from_slice(&manifest_off.to_le_bytes());
        footer[24..32].copy_from_slice(&(raw_json.len() as u64).to_le_bytes());
        pe32_out_bytes.extend_from_slice(&footer);
        let signed32_out = tmp.join("signed32.exe");
        fs::write(&signed32_out, &pe32_out_bytes).unwrap();
        append_fake_win_certificate(&signed32_out, false, 5);
        let signed32_reader = ArchiveReader::open(&signed32_out).unwrap();
        assert_eq!(
            signed32_reader.archive_start_offset(),
            pe32_bytes.len() as u64
        );
        assert_eq!(signed32_reader.manifest.app_name, "demo");

        // 4. Signed PE32+ with valid pad=0 (already 8-byte aligned) and truncated security dir rejected safely.
        let aligned64_out = tmp.join("aligned64.exe");
        fs::copy(&unsigned_out, &aligned64_out).unwrap();
        append_fake_win_certificate(&aligned64_out, true, 0);
        let aligned_reader = ArchiveReader::open(&aligned64_out).unwrap();
        assert_eq!(aligned_reader.manifest.entries.len(), 11);

        let _ = fs::remove_dir_all(&tmp);
    }
}
