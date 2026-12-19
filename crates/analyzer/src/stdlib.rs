use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use walkdir::WalkDir;

use crate::imports::{parse_imports, resolve_import_targets};

/// Top-level stdlib subdirectories that are unconditionally stripped (must stay aligned with
/// `crates/runtime/src/lib.rs::is_stdlib_bloat`).
const UNCONDITIONAL_BLOAT_DIRS: &[&str] = &[
    "test",
    "tests",
    "idlelib",
    "turtledemo",
    "ensurepip",
    "site-packages",
    "lib2to3",
    "pydoc_data",
    "venv",
    "__pycache__",
];

/// Modules unconditionally imported by `crates/stub/src/embed_boot.py` at startup.
const BOOT_STDLIB_SEEDS: &[&str] = &[
    "importlib",
    "importlib.machinery",
    "importlib.util",
    "importlib.resources.readers",
    "json",
    "os",
    "runpy",
    "encodings",
    // Boot calls `multiprocessing.set_executable(_EXE_PATH)` without needing pool/pipe/sharedctypes.
    "multiprocessing",
    "multiprocessing.context",
    "multiprocessing.process",
    "multiprocessing.reduction",
    "multiprocessing.spawn",
    "multiprocessing.util",
    "multiprocessing.resource_tracker",
];

struct StdlibModule {
    path: PathBuf,
    is_package: bool,
}

/// Compute the transitive stdlib module closure needed for `seeds` plus `embed_boot.py` runtime
/// bootstrap and all `encodings.*` codecs inside `stdlib_dir`.
///
/// Only top-level stdlib imports (outside `def` / `async def` and `if __name__ == "__main__":`
/// blocks) are traversed so dead self-test/optional-codec edges (e.g. `pickle._test -> doctest`,
/// `heapq -> doctest`, `zipfile -> lzma/bz2`, `random -> hashlib`) do not drag in unused `.pyc`
/// bytecode or heavy native extensions. `encodings.idna` keeps `stringprep` and `unicodedata` so
/// `traceback`, `idna` encoding, non-ASCII `urllib.parse`, and `re` `\N{...}` always work.
pub fn compute_stdlib_closure(stdlib_dir: &Path, seeds: &BTreeSet<String>) -> BTreeSet<String> {
    if !stdlib_dir.is_dir() {
        return BTreeSet::new();
    }

    let index = index_stdlib_modules(stdlib_dir);
    let user_uses_mp = seeds
        .iter()
        .any(|s| s == "multiprocessing" || s.starts_with("multiprocessing."));
    let user_uses_bz2 = seeds
        .iter()
        .any(|s| matches!(s.as_str(), "bz2" | "_bz2" | "encodings.bz2_codec"));
    let user_uses_lzma = seeds.iter().any(|s| matches!(s.as_str(), "lzma" | "_lzma"));
    let user_uses_hashlib = seeds
        .iter()
        .any(|s| matches!(s.as_str(), "hashlib" | "_hashlib" | "ssl" | "_ssl"));

    let mut queue: VecDeque<String> = VecDeque::new();
    let mut queued: BTreeSet<String> = BTreeSet::new();
    let mut closure: BTreeSet<String> = BTreeSet::new();

    for &seed in BOOT_STDLIB_SEEDS {
        enqueue(seed, &mut queued, &mut queue);
    }
    // Always keep every `encodings.*` module so frozen encodings and CJK codecs never break.
    for mod_name in index.keys() {
        if mod_name.starts_with("encodings.") {
            enqueue(mod_name, &mut queued, &mut queue);
        }
    }
    // If user/dep code imports `multiprocessing`, include all `multiprocessing.*` submodules plus
    // the lazy helper deps (`logging`, `shutil`, `tempfile`) referenced inside `context`/`util`.
    if user_uses_mp {
        for mod_name in index.keys() {
            if mod_name.starts_with("multiprocessing.") {
                enqueue(mod_name, &mut queued, &mut queue);
            }
        }
        for lazy in ["logging", "shutil", "tempfile"] {
            enqueue(lazy, &mut queued, &mut queue);
        }
    }
    for seed in seeds {
        enqueue(seed, &mut queued, &mut queue);
    }

    while !queue.is_empty() {
        let mut batch: Vec<(String, PathBuf, bool)> = Vec::new();
        while let Some(mod_name) = queue.pop_front() {
            if closure.contains(&mod_name) {
                continue;
            }
            // Always enqueue parent packages so `__init__.py` stays present.
            let parts: Vec<&str> = mod_name.split('.').collect();
            for depth in 1..parts.len() {
                let parent = parts[..depth].join(".");
                if index.contains_key(&parent) && !closure.contains(&parent) {
                    enqueue(&parent, &mut queued, &mut queue);
                }
            }
            if let Some(info) = index.get(&mod_name) {
                closure.insert(mod_name.clone());
                // `sysconfig._init_posix()` dynamically calls `__import__("_sysconfigdata_...")`,
                // and macOS `_init_config_vars()` / `get_platform()` lazily import `_osx_support`.
                if mod_name == "sysconfig" {
                    for candidate in index.keys() {
                        if candidate.starts_with("_sysconfigdata") {
                            enqueue(candidate, &mut queued, &mut queue);
                        }
                    }
                    if index.contains_key("_osx_support") {
                        enqueue("_osx_support", &mut queued, &mut queue);
                    }
                }
                // `concurrent.futures.__init__` lazily imports `.thread` and `.process` inside
                // PEP 562 `__getattr__`, which `strip_non_toplevel_stdlib_blocks` skips.
                if mod_name == "concurrent.futures" {
                    for sub in ["concurrent.futures.thread", "concurrent.futures.process"] {
                        if index.contains_key(sub) {
                            enqueue(sub, &mut queued, &mut queue);
                        }
                    }
                }
                // `importlib.metadata` calls `email.message_from_string()` (which lazily imports
                // `email.parser`, and `email.feedparser` lazily imports `email.message`).
                // On Python 3.14+, `importlib.metadata._assemble_message()` also lazily imports
                // `._adapters` (which imports `email.policy` on 3.15+).
                if mod_name == "importlib.metadata" {
                    for sub in [
                        "importlib.metadata._adapters",
                        "email.parser",
                        "email.feedparser",
                        "email.message",
                    ] {
                        if index.contains_key(sub) {
                            enqueue(sub, &mut queued, &mut queue);
                        }
                    }
                }
                batch.push((mod_name, info.path.clone(), info.is_package));
            }
        }

        if batch.is_empty() {
            break;
        }

        let discovered: Vec<(String, Vec<String>)> = batch
            .into_par_iter()
            .map(|(mod_name, path, is_pkg)| {
                let Ok(src) = fs::read_to_string(&path) else {
                    return (mod_name, Vec::new());
                };
                let stripped = strip_non_toplevel_stdlib_blocks(&src);
                let mut targets = Vec::new();
                for stmt in parse_imports(&stripped) {
                    targets.extend(resolve_import_targets(&stmt, &mod_name, is_pkg));
                }
                (mod_name, targets)
            })
            .collect();

        for (mod_name, targets) in discovered {
            for target in targets {
                if should_skip_optional_stdlib_edge(
                    &mod_name,
                    &target,
                    user_uses_bz2,
                    user_uses_lzma,
                    user_uses_hashlib,
                ) {
                    continue;
                }
                if index.contains_key(&target) && !closure.contains(&target) {
                    enqueue(&target, &mut queued, &mut queue);
                }
            }
        }
    }

    closure
}

fn should_skip_optional_stdlib_edge(
    from_mod: &str,
    target: &str,
    user_uses_bz2: bool,
    user_uses_lzma: bool,
    user_uses_hashlib: bool,
) -> bool {
    if from_mod == "encodings.bz2_codec" && !user_uses_bz2 && target == "bz2" {
        return true;
    }
    // `random.py` imports built-in `_sha2` first and only falls back to `hashlib` if missing.
    if from_mod == "random" && !user_uses_hashlib && target == "hashlib" {
        return true;
    }
    if matches!(from_mod, "zipfile" | "shutil") {
        if !user_uses_bz2 && target == "bz2" {
            return true;
        }
        if !user_uses_lzma && target == "lzma" {
            return true;
        }
    }
    false
}

fn enqueue(mod_name: &str, queued: &mut BTreeSet<String>, queue: &mut VecDeque<String>) {
    if queued.insert(mod_name.to_string()) {
        queue.push_back(mod_name.to_string());
    }
}

fn index_stdlib_modules(stdlib_dir: &Path) -> HashMap<String, StdlibModule> {
    let mut modules = HashMap::new();
    for entry in WalkDir::new(stdlib_dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if e.depth() == 1
                && e.file_type().is_dir()
                && UNCONDITIONAL_BLOAT_DIRS.contains(&name.as_str())
            {
                return false;
            }
            !(e.file_type().is_dir() && name == "__pycache__")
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
        let Ok(rel) = path.strip_prefix(stdlib_dir) else {
            continue;
        };
        let rel_slash = rel.to_string_lossy().replace('\\', "/");
        if rel_slash.contains("/__pycache__/") {
            continue;
        }
        let Some(without_ext) = rel_slash.strip_suffix(".py") else {
            continue;
        };
        let (mod_name, is_package) = if let Some(pkg) = without_ext.strip_suffix("/__init__") {
            (pkg.replace('/', "."), true)
        } else if without_ext == "__init__" {
            continue;
        } else {
            (without_ext.replace('/', "."), false)
        };
        modules.insert(
            mod_name,
            StdlibModule {
                path: path.to_path_buf(),
                is_package,
            },
        );
    }
    modules
}

/// Remove `def`, `async def`, and `if __name__ == "__main__":` blocks from Python stdlib source
/// while preserving top-level statements and top-level `if`/`elif`/`else`/`try`/`except`/`class`
/// blocks, plus tracking triple-quoted strings and parenthesized multiline headers accurately.
fn strip_non_toplevel_stdlib_blocks(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut skip_state: Option<(usize, usize)> = None; // (base_indent, paren_depth)
    let mut triple_quote: Option<&'static str> = None;

    for line in src.split_inclusive('\n') {
        if let Some(q) = triple_quote {
            if skip_state.is_none() {
                out.push_str(line);
            }
            triple_quote = scan_line_state(line, Some(q)).0;
            continue;
        }

        let indent = leading_indent(line);
        let trimmed = line.trim();

        if let Some((base_indent, mut paren_depth)) = skip_state {
            let (next_triple, next_depth) = scan_line_state_with_depth(line, None, paren_depth);
            if paren_depth > 0
                || trimmed.is_empty()
                || trimmed.starts_with('#')
                || indent > base_indent
            {
                triple_quote = next_triple;
                paren_depth = next_depth;
                skip_state = Some((base_indent, paren_depth));
                continue;
            }
            skip_state = None;
        }

        if is_skipped_stdlib_block_header(trimmed) {
            let (next_triple, next_depth) = scan_line_state_with_depth(line, None, 0);
            triple_quote = next_triple;
            skip_state = Some((indent, next_depth));
            continue;
        }

        triple_quote = scan_line_state(line, None).0;
        out.push_str(line);
    }

    out
}

fn leading_indent(line: &str) -> usize {
    let mut col = 0;
    for b in line.bytes() {
        match b {
            b' ' => col += 1,
            b'\t' => col += 4,
            _ => break,
        }
    }
    col
}

fn is_skipped_stdlib_block_header(trimmed: &str) -> bool {
    if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
        return true;
    }
    if trimmed.starts_with("if ")
        && trimmed.contains("__name__")
        && trimmed.contains("__main__")
        && trimmed.contains(':')
    {
        return true;
    }
    false
}

fn scan_line_state(line: &str, init_triple: Option<&'static str>) -> (Option<&'static str>, usize) {
    scan_line_state_with_depth(line, init_triple, 0)
}

fn scan_line_state_with_depth(
    line: &str,
    mut triple: Option<&'static str>,
    mut depth: usize,
) -> (Option<&'static str>, usize) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut single_quote: Option<u8> = None;

    while i < len {
        let b = bytes[i];
        if let Some(tq) = triple {
            let q = tq.as_bytes()[0];
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q && i + 2 < len && bytes[i + 1] == q && bytes[i + 2] == q {
                triple = None;
                i += 3;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(sq) = single_quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == sq {
                single_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'#' {
            break;
        }
        if b == b'"' && i + 2 < len && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
            triple = Some("\"\"\"");
            i += 3;
            continue;
        }
        if b == b'\'' && i + 2 < len && bytes[i + 1] == b'\'' && bytes[i + 2] == b'\'' {
            triple = Some("'''");
            i += 3;
            continue;
        }
        if b == b'"' || b == b'\'' {
            single_quote = Some(b);
            i += 1;
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }

    (triple, depth)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_stdlib(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fast-onepack-stdlib-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_py(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    #[test]
    fn closure_keeps_boot_encodings_parents_and_prunes_bloat_and_dead_lazy_imports() {
        let stdlib = temp_stdlib("basic");
        write_py(&stdlib, "os.py", "import stat\n");
        write_py(&stdlib, "stat.py", "");
        write_py(&stdlib, "json/__init__.py", "from . import decoder\n");
        write_py(&stdlib, "json/decoder.py", "");
        write_py(&stdlib, "runpy.py", "");
        write_py(&stdlib, "importlib/__init__.py", "");
        write_py(&stdlib, "importlib/machinery.py", "");
        write_py(&stdlib, "importlib/util.py", "");
        write_py(&stdlib, "importlib/resources/__init__.py", "");
        write_py(
            &stdlib,
            "importlib/resources/readers.py",
            "import zipfile\n",
        );
        write_py(
            &stdlib,
            "zipfile.py",
            "try:\n    import bz2\nexcept ImportError:\n    pass\nimport lzma\n",
        );
        write_py(&stdlib, "bz2.py", "");
        write_py(&stdlib, "lzma.py", "");
        write_py(&stdlib, "encodings/__init__.py", "");
        write_py(&stdlib, "encodings/utf_8.py", "");
        write_py(
            &stdlib,
            "encodings/idna.py",
            "import stringprep\nimport unicodedata\n",
        );
        write_py(&stdlib, "encodings/bz2_codec.py", "import bz2\n");
        write_py(&stdlib, "stringprep.py", "");
        write_py(&stdlib, "unicodedata.py", "");
        write_py(
            &stdlib,
            "multiprocessing/__init__.py",
            "from . import context\n",
        );
        write_py(
            &stdlib,
            "multiprocessing/context.py",
            "def Pipe():\n    import xmlrpc.client\n",
        );
        write_py(&stdlib, "xmlrpc/__init__.py", "");
        write_py(&stdlib, "xmlrpc/client.py", "import ssl\n");
        write_py(&stdlib, "ssl.py", "");
        write_py(
            &stdlib,
            "random.py",
            "try:\n    from _sha2 import sha512\nexcept ImportError:\n    from hashlib import sha512\n",
        );
        write_py(&stdlib, "hashlib.py", "");
        write_py(
            &stdlib,
            "heapq.py",
            "def _helper():\n    import pdb\nif __name__ == '__main__':\n    import doctest\n",
        );
        write_py(&stdlib, "pdb.py", "");
        write_py(&stdlib, "doctest.py", "");
        write_py(&stdlib, "test/secret.py", "");
        write_py(&stdlib, "unittest/__init__.py", "");
        write_py(&stdlib, "tkinter/__init__.py", "");
        write_py(&stdlib, "tkinter/ttk.py", "import tkinter\n");

        let seeds: BTreeSet<String> = ["heapq", "tkinter.ttk", "random"]
            .into_iter()
            .map(String::from)
            .collect();
        let closure = compute_stdlib_closure(&stdlib, &seeds);

        for expected in [
            "os",
            "stat",
            "json",
            "json.decoder",
            "encodings",
            "encodings.utf_8",
            "encodings.idna",
            "encodings.bz2_codec",
            "stringprep",
            "unicodedata",
            "importlib.resources",
            "importlib.resources.readers",
            "zipfile",
            "multiprocessing",
            "multiprocessing.context",
            "heapq",
            "tkinter",
            "tkinter.ttk",
        ] {
            assert!(
                closure.contains(expected),
                "missing {expected} in {closure:?}"
            );
        }
        for unexpected in [
            "bz2",
            "lzma",
            "xmlrpc.client",
            "ssl",
            "hashlib",
            "pdb",
            "doctest",
            "test.secret",
            "unittest",
        ] {
            assert!(
                !closure.contains(unexpected),
                "unexpected {unexpected} in {closure:?}"
            );
        }

        // When user explicitly imports `multiprocessing` or `bz2` or `idna`, real deps return.
        let active_seeds: BTreeSet<String> = ["multiprocessing", "bz2", "hashlib"]
            .into_iter()
            .map(String::from)
            .collect();
        write_py(&stdlib, "multiprocessing/pool.py", "");
        write_py(&stdlib, "logging.py", "");
        write_py(&stdlib, "shutil.py", "");
        write_py(&stdlib, "tempfile.py", "");
        write_py(
            &stdlib,
            "sysconfig.py",
            "def _init_posix(v):\n    __import__('_sysconfigdata__linux_x86_64-linux-gnu')\n",
        );
        write_py(
            &stdlib,
            "_sysconfigdata__linux_x86_64-linux-gnu.py",
            "build_time_vars = {}\n",
        );
        write_py(&stdlib, "_osx_support.py", "import os\n");
        let closure2 = compute_stdlib_closure(&stdlib, &active_seeds);
        assert!(closure2.contains("multiprocessing.pool"));
        assert!(closure2.contains("logging"));
        assert!(closure2.contains("bz2"));
        assert!(closure2.contains("hashlib"));
        assert!(!closure2.contains("_sysconfigdata__linux_x86_64-linux-gnu"));
        assert!(!closure2.contains("_osx_support"));

        let sysconfig_seeds: BTreeSet<String> =
            ["sysconfig"].into_iter().map(String::from).collect();
        let closure3 = compute_stdlib_closure(&stdlib, &sysconfig_seeds);
        assert!(closure3.contains("sysconfig"));
        assert!(closure3.contains("_sysconfigdata__linux_x86_64-linux-gnu"));
        assert!(closure3.contains("_osx_support"));

        let _ = fs::remove_dir_all(&stdlib);
    }

    #[test]
    fn strip_handles_multiline_def_and_docstrings_with_def_text() {
        let src = r#"
"""
def not_a_real_def():
    import fake_doc
"""
import real_top
def multiline(
    a,
    b,
):
    """
    keep skipping col 0
    """
    import inside_fn
if True:
    import inside_top_if
if __name__ == "__main__":
    import doctest
import after_all
"#;
        let stripped = strip_non_toplevel_stdlib_blocks(src);
        let mods: Vec<String> = parse_imports(&stripped)
            .into_iter()
            .map(|s| s.module)
            .collect();
        assert!(mods.contains(&"real_top".to_string()), "mods={mods:?}");
        assert!(mods.contains(&"inside_top_if".to_string()), "mods={mods:?}");
        assert!(mods.contains(&"after_all".to_string()), "mods={mods:?}");
        assert!(!mods.contains(&"fake_doc".to_string()), "mods={mods:?}");
        assert!(!mods.contains(&"inside_fn".to_string()), "mods={mods:?}");
        assert!(!mods.contains(&"doctest".to_string()), "mods={mods:?}");
    }

    #[test]
    fn concurrent_futures_expands_lazy_thread_and_process_submodules() {
        let stdlib = temp_stdlib("concurrent-futures");
        write_py(&stdlib, "concurrent/__init__.py", "");
        write_py(
            &stdlib,
            "concurrent/futures/__init__.py",
            r#"
def __getattr__(name):
    if name == "ThreadPoolExecutor":
        from .thread import ThreadPoolExecutor
        return ThreadPoolExecutor
    if name == "ProcessPoolExecutor":
        from .process import ProcessPoolExecutor
        return ProcessPoolExecutor
    raise AttributeError(name)
"#,
        );
        write_py(&stdlib, "concurrent/futures/thread.py", "import os\n");
        write_py(&stdlib, "concurrent/futures/process.py", "import os\n");
        write_py(&stdlib, "os.py", "");

        let empty_seeds: BTreeSet<String> = BTreeSet::new();
        let without_cf = compute_stdlib_closure(&stdlib, &empty_seeds);
        assert!(!without_cf.contains("concurrent.futures.thread"));
        assert!(!without_cf.contains("concurrent.futures.process"));

        let cf_seeds: BTreeSet<String> = ["concurrent.futures"]
            .into_iter()
            .map(String::from)
            .collect();
        let with_cf = compute_stdlib_closure(&stdlib, &cf_seeds);
        assert!(with_cf.contains("concurrent"));
        assert!(with_cf.contains("concurrent.futures"));
        assert!(with_cf.contains("concurrent.futures.thread"));
        assert!(with_cf.contains("concurrent.futures.process"));

        let _ = fs::remove_dir_all(&stdlib);
    }

    #[test]
    fn importlib_metadata_retains_lazy_email_parser_and_adapters() {
        let stdlib = temp_stdlib("importlib-metadata");
        write_py(&stdlib, "importlib/__init__.py", "");
        write_py(
            &stdlib,
            "importlib/metadata/__init__.py",
            r#"
import email
def _assemble_message(text):
    from . import _adapters
    return _adapters.Message(email.message_from_string(text))
"#,
        );
        write_py(
            &stdlib,
            "importlib/metadata/_adapters.py",
            "import email.message\nimport email.policy\n",
        );
        write_py(
            &stdlib,
            "email/__init__.py",
            r#"
def message_from_string(s):
    from email.parser import Parser
    return Parser().parsestr(s)
"#,
        );
        write_py(
            &stdlib,
            "email/parser.py",
            "from email.feedparser import FeedParser\n",
        );
        write_py(
            &stdlib,
            "email/feedparser.py",
            r#"
def _new_message():
    from email.message import Message
    return Message()
"#,
        );
        write_py(&stdlib, "email/message.py", "import email.errors\n");
        write_py(&stdlib, "email/errors.py", "");
        write_py(&stdlib, "email/policy.py", "");

        let empty_seeds: BTreeSet<String> = BTreeSet::new();
        let without_meta = compute_stdlib_closure(&stdlib, &empty_seeds);
        assert!(!without_meta.contains("email.parser"));
        assert!(!without_meta.contains("email.feedparser"));
        assert!(!without_meta.contains("email.message"));
        assert!(!without_meta.contains("importlib.metadata._adapters"));

        let meta_seeds: BTreeSet<String> = ["importlib.metadata"]
            .into_iter()
            .map(String::from)
            .collect();
        let with_meta = compute_stdlib_closure(&stdlib, &meta_seeds);
        for expected in [
            "importlib.metadata",
            "importlib.metadata._adapters",
            "email",
            "email.parser",
            "email.feedparser",
            "email.message",
            "email.errors",
            "email.policy",
        ] {
            assert!(
                with_meta.contains(expected),
                "missing {expected} in {with_meta:?}"
            );
        }

        let _ = fs::remove_dir_all(&stdlib);
    }
}
