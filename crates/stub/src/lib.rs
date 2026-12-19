use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

use fast_onepack_archive::{ArchiveEntry, ArchiveReader, EntryKind};
use libloading::Library;

mod splash;

const EMBED_BOOT_PY: &str = include_str!("embed_boot.py");
const PYTHON_API_VERSION: c_int = 1013;
const METH_O: c_int = 0x0008;
const METH_NOARGS: c_int = 0x0004;
const PY_STATICALLY_ALLOCATED_FLAG: u16 = 4;
const PY_IMMORTAL_REFCNT_LOCAL: u32 = u32::MAX;
const PY_MOD_GIL_NOT_USED: *mut c_void = ptr::without_provenance_mut(1);
#[cfg(target_pointer_width = "64")]
const PY_STATIC_IMMORTAL_INITIAL_REFCNT_314: isize = 0x0005_0000_C000_0000;

#[cfg(windows)]
type WChar = u16;
#[cfg(not(windows))]
type WChar = i32;

// Minimal GIL-enabled CPython structs (`PyObject` 16B, `PyModuleDef_Base` 40B, `PyModuleDef` 104B on 64-bit).
#[repr(C)]
struct PyObjectHead {
    ob_refcnt: isize,
    ob_type: *mut c_void,
}

#[repr(C)]
struct PyModuleDefBase {
    ob_base: PyObjectHead,
    m_init: Option<unsafe extern "C" fn() -> *mut c_void>,
    m_index: isize,
    m_copy: *mut c_void,
}

#[repr(C)]
struct PyMethodDef {
    ml_name: *const c_char,
    ml_meth: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void>,
    ml_flags: c_int,
    ml_doc: *const c_char,
}

#[repr(C)]
struct PyModuleDef {
    m_base: PyModuleDefBase,
    m_name: *const c_char,
    m_doc: *const c_char,
    m_size: isize,
    m_methods: *mut PyMethodDef,
    m_slots: *mut c_void,
    m_traverse: *mut c_void,
    m_clear: *mut c_void,
    m_free: *mut c_void,
}

// Free-threaded (`Py_GIL_DISABLED`, Python 3.13t/3.14t/3.15t) CPython structs:
// `PyObject` 32B, `PyModuleDef_Base` 56B, `PyModuleDef` 120B on 64-bit.
#[repr(C)]
struct PyObjectHeadFt {
    ob_tid: usize,
    ob_flags: u16,
    ob_mutex: u8,
    ob_gc_bits: u8,
    ob_ref_local: u32,
    ob_ref_shared: isize,
    ob_type: *mut c_void,
}

#[repr(C)]
struct PyModuleDefBaseFt {
    ob_base: PyObjectHeadFt,
    m_init: Option<unsafe extern "C" fn() -> *mut c_void>,
    m_index: isize,
    m_copy: *mut c_void,
}

#[repr(C)]
struct PyModuleDefFt {
    m_base: PyModuleDefBaseFt,
    m_name: *const c_char,
    m_doc: *const c_char,
    m_size: isize,
    m_methods: *mut PyMethodDef,
    m_slots: *mut c_void,
    m_traverse: *mut c_void,
    m_clear: *mut c_void,
    m_free: *mut c_void,
}

// Python 3.10 `struct _frozen` (3 fields; negative `size` marks packages).
#[repr(C)]
#[derive(Clone, Copy)]
struct Frozen310 {
    name: *const c_char,
    code: *const u8,
    size: c_int,
}

// Python 3.11 & 3.12 `struct _frozen` (5 fields, includes `get_code`).
#[repr(C)]
#[derive(Clone, Copy)]
struct Frozen312 {
    name: *const c_char,
    code: *const u8,
    size: c_int,
    is_package: c_int,
    get_code: *mut c_void,
}

// Python 3.13+ `struct _frozen` (4 fields, `get_code` removed; unchanged on 3.14/3.15/3.14t/3.15t).
#[repr(C)]
#[derive(Clone, Copy)]
struct Frozen313 {
    name: *const c_char,
    code: *const u8,
    size: c_int,
    is_package: c_int,
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static MODULE_METHODS: SyncCell<[PyMethodDef; 11]> = SyncCell(UnsafeCell::new([
    PyMethodDef {
        ml_name: c"load_pyc".as_ptr(),
        ml_meth: Some(py_load_pyc),
        ml_flags: METH_O,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"index_tsv".as_ptr(),
        ml_meth: Some(py_index_tsv),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"read_data".as_ptr(),
        ml_meth: Some(py_read_data),
        ml_flags: METH_O,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"data_index".as_ptr(),
        ml_meth: Some(py_data_index),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"manifest_json".as_ptr(),
        ml_meth: Some(py_manifest_json),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"exe_path".as_ptr(),
        ml_meth: Some(py_exe_path),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"site_dir".as_ptr(),
        ml_meth: Some(py_site_dir),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"runtime_dir".as_ptr(),
        ml_meth: Some(py_runtime_dir),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"set_exit_code".as_ptr(),
        ml_meth: Some(py_set_exit_code),
        ml_flags: METH_O,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"close_splash".as_ptr(),
        ml_meth: Some(py_close_splash),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: ptr::null(),
        ml_meth: None,
        ml_flags: 0,
        ml_doc: ptr::null(),
    },
]));

static MODULE_DEF: SyncCell<PyModuleDef> = SyncCell(UnsafeCell::new(PyModuleDef {
    m_base: PyModuleDefBase {
        ob_base: PyObjectHead {
            ob_refcnt: 1,
            ob_type: ptr::null_mut(),
        },
        m_init: None,
        m_index: 0,
        m_copy: ptr::null_mut(),
    },
    m_name: c"_fast_onepack".as_ptr(),
    m_doc: c"fast-onepack built-in zstd bytecode importer".as_ptr(),
    m_size: -1,
    m_methods: ptr::null_mut(),
    m_slots: ptr::null_mut(),
    m_traverse: ptr::null_mut(),
    m_clear: ptr::null_mut(),
    m_free: ptr::null_mut(),
}));

static MODULE_DEF_FT: SyncCell<PyModuleDefFt> = SyncCell(UnsafeCell::new(PyModuleDefFt {
    m_base: PyModuleDefBaseFt {
        ob_base: PyObjectHeadFt {
            ob_tid: 0,
            ob_flags: PY_STATICALLY_ALLOCATED_FLAG,
            ob_mutex: 0,
            ob_gc_bits: 0,
            ob_ref_local: PY_IMMORTAL_REFCNT_LOCAL,
            ob_ref_shared: 0,
            ob_type: ptr::null_mut(),
        },
        m_init: None,
        m_index: 0,
        m_copy: ptr::null_mut(),
    },
    m_name: c"_fast_onepack".as_ptr(),
    m_doc: c"fast-onepack built-in zstd bytecode importer".as_ptr(),
    m_size: -1,
    m_methods: ptr::null_mut(),
    m_slots: ptr::null_mut(),
    m_traverse: ptr::null_mut(),
    m_clear: ptr::null_mut(),
    m_free: ptr::null_mut(),
}));

struct PyApi {
    py_set_program_name: unsafe extern "C" fn(*const WChar),
    py_set_python_home: unsafe extern "C" fn(*const WChar),
    py_import_append_inittab:
        unsafe extern "C" fn(*const c_char, Option<unsafe extern "C" fn() -> *mut c_void>) -> c_int,
    py_import_frozen_modules_ptr: *mut *const c_void,
    py_initialize_ex: unsafe extern "C" fn(c_int),
    py_finalize_ex: unsafe extern "C" fn() -> c_int,
    py_sys_set_argv_ex: unsafe extern "C" fn(c_int, *mut *mut WChar, c_int),
    py_run_simple_string: unsafe extern "C" fn(*const c_char) -> c_int,
    py_module_create2: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    py_unstable_module_set_gil: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    py_bytes_from_string_and_size: unsafe extern "C" fn(*const c_char, isize) -> *mut c_void,
    py_unicode_from_string_and_size: unsafe extern "C" fn(*const c_char, isize) -> *mut c_void,
    py_unicode_as_utf8: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    py_long_as_long: unsafe extern "C" fn(*mut c_void) -> std::ffi::c_long,
    py_err_set_string: unsafe extern "C" fn(*mut c_void, *const c_char),
    py_err_occurred: unsafe extern "C" fn() -> *mut c_void,
    py_err_clear: unsafe extern "C" fn(),
    py_exc_key_error_ptr: *const *mut c_void,
    py_exc_runtime_error_ptr: *const *mut c_void,
    py_none_ptr: *mut c_void,
    py_inc_ref: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: `PyApi` stores function pointers and immutable global CPython data addresses valid for
// the lifetime of the loaded `libpython` shared library.
unsafe impl Send for PyApi {}
unsafe impl Sync for PyApi {}

struct FrozenStorage {
    _names: Vec<CString>,
    _blobs: Vec<Vec<u8>>,
    _table310: Vec<Frozen310>,
    _table312: Vec<Frozen312>,
    _table313: Vec<Frozen313>,
}

// SAFETY: Owned buffers are immutable once installed into `PyImport_FrozenModules` before Python init.
unsafe impl Send for FrozenStorage {}
unsafe impl Sync for FrozenStorage {}

struct StubState {
    reader: ArchiveReader,
    archive_file: Mutex<File>,
    bytecode_map: HashMap<String, ArchiveEntry>,
    index_tsv: String,
    virtual_data_map: HashMap<String, ArchiveEntry>,
    virtual_data_index: String,
    manifest_json: String,
    exe_path: String,
    site_dir: String,
    runtime_dir: String,
    exit_code: AtomicI32,
    is_freethreaded: bool,
    use_immortal_refcnt: bool,
    api: PyApi,
}

static STATE: OnceLock<StubState> = OnceLock::new();
static FROZEN_STORAGE: OnceLock<FrozenStorage> = OnceLock::new();

fn default_cache_root() -> PathBuf {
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

#[cfg(windows)]
fn to_wchar_vec(s: &str) -> Vec<WChar> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(not(windows))]
fn to_wchar_vec(s: &str) -> Vec<WChar> {
    s.chars()
        .map(|c| c as i32)
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn py_str(api: &PyApi, s: &str) -> *mut c_void {
    unsafe { (api.py_unicode_from_string_and_size)(s.as_ptr() as *const c_char, s.len() as isize) }
}

unsafe fn py_return_none(api: &PyApi) -> *mut c_void {
    unsafe {
        (api.py_inc_ref)(api.py_none_ptr);
        api.py_none_ptr
    }
}

unsafe extern "C" fn pyinit_fast_onepack() -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe {
        if state.is_freethreaded {
            let def = MODULE_DEF_FT.0.get();
            (*def).m_methods = MODULE_METHODS.0.get() as *mut PyMethodDef;
            let module = (state.api.py_module_create2)(def as *mut c_void, PYTHON_API_VERSION);
            if !module.is_null()
                && let Some(set_gil) = state.api.py_unstable_module_set_gil
                && set_gil(module, PY_MOD_GIL_NOT_USED) < 0
            {
                return ptr::null_mut();
            }
            module
        } else {
            let def = MODULE_DEF.0.get();
            #[cfg(target_pointer_width = "64")]
            if state.use_immortal_refcnt {
                (*def).m_base.ob_base.ob_refcnt = PY_STATIC_IMMORTAL_INITIAL_REFCNT_314;
            }
            (*def).m_methods = MODULE_METHODS.0.get() as *mut PyMethodDef;
            (state.api.py_module_create2)(def as *mut c_void, PYTHON_API_VERSION)
        }
    }
}

unsafe fn py_read_mapped_entry(
    state: &StubState,
    map: &HashMap<String, ArchiveEntry>,
    arg: *mut c_void,
    non_utf8_msg: &CStr,
) -> *mut c_void {
    unsafe {
        let name_ptr = (state.api.py_unicode_as_utf8)(arg);
        if name_ptr.is_null() {
            return ptr::null_mut();
        }
        let Ok(name) = CStr::from_ptr(name_ptr).to_str() else {
            (state.api.py_err_set_string)(*state.api.py_exc_key_error_ptr, non_utf8_msg.as_ptr());
            return ptr::null_mut();
        };
        let Some(entry) = map.get(name) else {
            let msg = CString::new(name).unwrap_or_default();
            (state.api.py_err_set_string)(*state.api.py_exc_key_error_ptr, msg.as_ptr());
            return ptr::null_mut();
        };
        let read_res = state
            .archive_file
            .lock()
            .map_err(|_| "archive mutex poisoned".to_string())
            .and_then(|mut file| {
                state
                    .reader
                    .read_entry_with_file(&mut file, entry)
                    .map_err(|e| format!("failed to load {name}: {e}"))
            });
        match read_res {
            Ok(bytes) => (state.api.py_bytes_from_string_and_size)(
                bytes.as_ptr() as *const c_char,
                bytes.len() as isize,
            ),
            Err(err) => {
                let msg = CString::new(err).unwrap_or_default();
                (state.api.py_err_set_string)(*state.api.py_exc_runtime_error_ptr, msg.as_ptr());
                ptr::null_mut()
            }
        }
    }
}

unsafe extern "C" fn py_load_pyc(_self: *mut c_void, arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_read_mapped_entry(state, &state.bytecode_map, arg, c"non-utf8 module name") }
}

unsafe extern "C" fn py_index_tsv(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str(&state.api, &state.index_tsv) }
}

unsafe extern "C" fn py_read_data(_self: *mut c_void, arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_read_mapped_entry(state, &state.virtual_data_map, arg, c"non-utf8 data path") }
}

unsafe extern "C" fn py_data_index(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str(&state.api, &state.virtual_data_index) }
}

unsafe extern "C" fn py_manifest_json(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str(&state.api, &state.manifest_json) }
}

unsafe extern "C" fn py_exe_path(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str(&state.api, &state.exe_path) }
}

unsafe extern "C" fn py_site_dir(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str(&state.api, &state.site_dir) }
}

unsafe extern "C" fn py_runtime_dir(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str(&state.api, &state.runtime_dir) }
}

unsafe extern "C" fn py_set_exit_code(_self: *mut c_void, arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe {
        let val = (state.api.py_long_as_long)(arg);
        if !(state.api.py_err_occurred)().is_null() {
            (state.api.py_err_clear)();
            state.exit_code.store(1, Ordering::Relaxed);
        } else {
            #[allow(clippy::unnecessary_cast)]
            state.exit_code.store(val as i32, Ordering::Relaxed);
        }
        py_return_none(&state.api)
    }
}

unsafe extern "C" fn py_close_splash(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    splash::close_splash();
    unsafe { py_return_none(&state.api) }
}

fn parse_version_parts(python_version: &str) -> (&str, &str, &'static str) {
    let trimmed = python_version.trim();
    let (base, abi) = if let Some(b) = trimmed.strip_suffix('t')
        && !b.is_empty()
        && b.bytes().all(|ch| ch.is_ascii_digit() || ch == b'.')
    {
        (b, "t")
    } else {
        (trimmed, "")
    };
    let mut parts = base.split('.');
    let maj = parts.next().unwrap_or("3");
    let min = parts.next().unwrap_or("12");
    (maj, min, abi)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrozenLayout {
    V310,
    V312,
    V313,
}

fn frozen_layout_for(major: u32, minor: u32) -> FrozenLayout {
    if major < 3 || (major == 3 && minor <= 10) {
        FrozenLayout::V310
    } else if major == 3 && minor <= 12 {
        FrozenLayout::V312
    } else {
        FrozenLayout::V313
    }
}

fn find_libpython_path(runtime_dir: &Path, python_version: &str) -> Result<PathBuf, String> {
    let (maj, min, abi) = parse_version_parts(python_version);

    #[cfg(windows)]
    {
        let p = runtime_dir.join(format!("python{maj}{min}{abi}.dll"));
        if p.is_file() {
            return Ok(p);
        }
        Err(format!("libpython DLL not found: {}", p.display()))
    }
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            runtime_dir
                .join("lib")
                .join(format!("libpython{maj}.{min}{abi}.dylib")),
            runtime_dir
                .join("lib")
                .join(format!("libpython{maj}.{min}{abi}.so")),
        ];
        for c in candidates {
            if c.is_file() {
                return Ok(c);
            }
        }
        Err(format!(
            "libpython dylib not found in {}/lib",
            runtime_dir.display()
        ))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let candidates = [
            runtime_dir
                .join("lib")
                .join(format!("libpython{maj}.{min}{abi}.so.1.0")),
            runtime_dir
                .join("lib")
                .join(format!("libpython{maj}.{min}{abi}.so")),
        ];
        for c in candidates {
            if c.is_file() {
                return Ok(c);
            }
        }
        Err(format!(
            "libpython shared library not found in {}/lib",
            runtime_dir.display()
        ))
    }
}

#[cfg(windows)]
fn load_libpython(runtime_dir: &Path, lib_path: &Path) -> Result<Library, String> {
    // Ensure sibling vcruntime*.dll and OpenSSL DLLs resolve seamlessly.
    let dlls = runtime_dir.join("DLLs");
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let new_path = format!(
        "{};{};{}",
        runtime_dir.display(),
        dlls.display(),
        existing.to_string_lossy()
    );
    // SAFETY: Executed single-threaded before Python or worker threads start.
    unsafe {
        std::env::set_var("PATH", new_path);
    }
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
    unsafe {
        libloading::os::windows::Library::load_with_flags(lib_path, LOAD_WITH_ALTERED_SEARCH_PATH)
            .map(Library::from)
            .map_err(|e| format!("LoadLibrary failed for {}: {e}", lib_path.display()))
    }
}

#[cfg(not(windows))]
fn load_libpython(_runtime_dir: &Path, lib_path: &Path) -> Result<Library, String> {
    // Open with RTLD_GLOBAL so C extensions (.so) resolve Python C-API symbols cleanly.
    const RTLD_LAZY: c_int = libloading::os::unix::RTLD_LAZY;
    const RTLD_GLOBAL: c_int = libloading::os::unix::RTLD_GLOBAL;
    unsafe {
        libloading::os::unix::Library::open(Some(lib_path), RTLD_LAZY | RTLD_GLOBAL)
            .map(Library::from)
            .map_err(|e| format!("dlopen failed for {}: {e}", lib_path.display()))
    }
}

unsafe fn load_api(lib: &Library) -> Result<PyApi, String> {
    macro_rules! sym {
        ($name:expr, $ty:ty) => {{
            let s = unsafe { lib.get::<$ty>($name) }
                .map_err(|e| format!("missing symbol {}: {e}", String::from_utf8_lossy($name)))?;
            *s
        }};
    }
    Ok(PyApi {
        py_set_program_name: sym!(b"Py_SetProgramName\0", unsafe extern "C" fn(*const WChar)),
        py_set_python_home: sym!(b"Py_SetPythonHome\0", unsafe extern "C" fn(*const WChar)),
        py_import_append_inittab: sym!(
            b"PyImport_AppendInittab\0",
            unsafe extern "C" fn(
                *const c_char,
                Option<unsafe extern "C" fn() -> *mut c_void>,
            ) -> c_int
        ),
        py_import_frozen_modules_ptr: sym!(b"PyImport_FrozenModules\0", *mut *const c_void),
        py_initialize_ex: sym!(b"Py_InitializeEx\0", unsafe extern "C" fn(c_int)),
        py_finalize_ex: sym!(b"Py_FinalizeEx\0", unsafe extern "C" fn() -> c_int),
        py_sys_set_argv_ex: sym!(
            b"PySys_SetArgvEx\0",
            unsafe extern "C" fn(c_int, *mut *mut WChar, c_int)
        ),
        py_run_simple_string: sym!(
            b"PyRun_SimpleString\0",
            unsafe extern "C" fn(*const c_char) -> c_int
        ),
        py_module_create2: sym!(
            b"PyModule_Create2\0",
            unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void
        ),
        py_unstable_module_set_gil: unsafe {
            lib.get::<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>(
                b"PyUnstable_Module_SetGIL\0",
            )
        }
        .ok()
        .map(|s| *s),
        py_bytes_from_string_and_size: sym!(
            b"PyBytes_FromStringAndSize\0",
            unsafe extern "C" fn(*const c_char, isize) -> *mut c_void
        ),
        py_unicode_from_string_and_size: sym!(
            b"PyUnicode_FromStringAndSize\0",
            unsafe extern "C" fn(*const c_char, isize) -> *mut c_void
        ),
        py_unicode_as_utf8: sym!(
            b"PyUnicode_AsUTF8\0",
            unsafe extern "C" fn(*mut c_void) -> *const c_char
        ),
        py_long_as_long: sym!(
            b"PyLong_AsLong\0",
            unsafe extern "C" fn(*mut c_void) -> std::ffi::c_long
        ),
        py_err_set_string: sym!(
            b"PyErr_SetString\0",
            unsafe extern "C" fn(*mut c_void, *const c_char)
        ),
        py_err_occurred: sym!(b"PyErr_Occurred\0", unsafe extern "C" fn() -> *mut c_void),
        py_err_clear: sym!(b"PyErr_Clear\0", unsafe extern "C" fn()),
        py_exc_key_error_ptr: sym!(b"PyExc_KeyError\0", *const *mut c_void),
        py_exc_runtime_error_ptr: sym!(b"PyExc_RuntimeError\0", *const *mut c_void),
        py_none_ptr: {
            let p = unsafe { lib.get::<*mut c_void>(b"_Py_NoneStruct\0") }
                .map_err(|e| format!("missing _Py_NoneStruct: {e}"))?;
            *p
        },
        py_inc_ref: sym!(b"Py_IncRef\0", unsafe extern "C" fn(*mut c_void)),
    })
}

fn set_optional_flag(lib: &Library, name: &[u8], val: c_int) {
    if let Ok(sym) = unsafe { lib.get::<*mut c_int>(name) } {
        unsafe {
            **sym = val;
        }
    }
}

fn is_bootstrap_frozen_module(name: &str, layout: FrozenLayout) -> bool {
    name == "encodings"
        || name.starts_with("encodings.")
        // Python 3.11+ freezes `abc`, `codecs`, and `io` in core CPython; 3.10 does not.
        || (layout == FrozenLayout::V310 && matches!(name, "abc" | "codecs" | "io"))
}

/// Prepend `encodings` and `encodings.*` (plus `abc`, `codecs`, `io` on Python 3.10) raw marshaled
/// bytecode into `PyImport_FrozenModules` so `Py_InitializeEx(0)` boots with ZERO `.py` files and
/// ZERO `python3XX.zip` on disk.
fn install_frozen_encodings(state: &StubState) -> Result<(), String> {
    let (maj_s, min_s, _) = parse_version_parts(&state.reader.manifest.python_version);
    let major: u32 = maj_s.parse().unwrap_or(3);
    let minor: u32 = min_s.parse().unwrap_or(12);
    let layout = frozen_layout_for(major, minor);

    if layout == FrozenLayout::V310 {
        for req in ["abc", "codecs", "io"] {
            if !state.bytecode_map.contains_key(req) {
                return Err(format!(
                    "missing required Python 3.10 bootstrap module: {req}"
                ));
            }
        }
    }

    let mut enc_entries: Vec<(&str, &ArchiveEntry)> = state
        .bytecode_map
        .iter()
        .filter(|(name, _)| is_bootstrap_frozen_module(name, layout))
        .map(|(n, e)| (n.as_str(), e))
        .collect();
    enc_entries.sort_unstable_by_key(|(n, _)| *n);

    let mut names = Vec::with_capacity(enc_entries.len());
    let mut blobs = Vec::with_capacity(enc_entries.len());
    let mut is_pkgs = Vec::with_capacity(enc_entries.len());
    {
        let mut fh = state
            .archive_file
            .lock()
            .map_err(|_| "archive mutex poisoned".to_string())?;
        for (mod_name, entry) in enc_entries {
            let pyc = state
                .reader
                .read_entry_with_file(&mut fh, entry)
                .map_err(|e| format!("failed to decompress bootstrap module {mod_name}: {e}"))?;
            if pyc.len() <= 16 {
                return Err(format!("corrupt pyc for bootstrap module {mod_name}"));
            }
            names.push(CString::new(mod_name).map_err(|e| e.to_string())?);
            blobs.push(pyc[16..].to_vec());
            is_pkgs.push(c_int::from(entry.is_package));
        }
    }

    let mut storage = FrozenStorage {
        _names: names,
        _blobs: blobs,
        _table310: Vec::new(),
        _table312: Vec::new(),
        _table313: Vec::new(),
    };

    unsafe {
        let orig_ptr = *state.api.py_import_frozen_modules_ptr;
        match layout {
            FrozenLayout::V310 => {
                let mut table = Vec::with_capacity(storage._names.len() + 64);
                for ((name, blob), is_pkg) in storage
                    ._names
                    .iter()
                    .zip(storage._blobs.iter())
                    .zip(is_pkgs.iter())
                {
                    let raw_size = blob.len() as c_int;
                    table.push(Frozen310 {
                        name: name.as_ptr(),
                        code: blob.as_ptr(),
                        size: if *is_pkg != 0 { -raw_size } else { raw_size },
                    });
                }
                let mut cur = orig_ptr as *const Frozen310;
                while !cur.is_null() && !(*cur).name.is_null() {
                    table.push(*cur);
                    cur = cur.add(1);
                }
                table.push(Frozen310 {
                    name: ptr::null(),
                    code: ptr::null(),
                    size: 0,
                });
                storage._table310 = table;
                let _ = FROZEN_STORAGE.set(storage);
                let stored = FROZEN_STORAGE.get().unwrap();
                *state.api.py_import_frozen_modules_ptr =
                    stored._table310.as_ptr() as *const c_void;
            }
            FrozenLayout::V312 => {
                let mut table = Vec::with_capacity(storage._names.len() + 64);
                for ((name, blob), is_pkg) in storage
                    ._names
                    .iter()
                    .zip(storage._blobs.iter())
                    .zip(is_pkgs.iter())
                {
                    table.push(Frozen312 {
                        name: name.as_ptr(),
                        code: blob.as_ptr(),
                        size: blob.len() as c_int,
                        is_package: *is_pkg,
                        get_code: ptr::null_mut(),
                    });
                }
                let mut cur = orig_ptr as *const Frozen312;
                while !cur.is_null() && !(*cur).name.is_null() {
                    table.push(*cur);
                    cur = cur.add(1);
                }
                table.push(Frozen312 {
                    name: ptr::null(),
                    code: ptr::null(),
                    size: 0,
                    is_package: 0,
                    get_code: ptr::null_mut(),
                });
                storage._table312 = table;
                let _ = FROZEN_STORAGE.set(storage);
                let stored = FROZEN_STORAGE.get().unwrap();
                *state.api.py_import_frozen_modules_ptr =
                    stored._table312.as_ptr() as *const c_void;
            }
            FrozenLayout::V313 => {
                let mut table = Vec::with_capacity(storage._names.len() + 64);
                for ((name, blob), is_pkg) in storage
                    ._names
                    .iter()
                    .zip(storage._blobs.iter())
                    .zip(is_pkgs.iter())
                {
                    table.push(Frozen313 {
                        name: name.as_ptr(),
                        code: blob.as_ptr(),
                        size: blob.len() as c_int,
                        is_package: *is_pkg,
                    });
                }
                let mut cur = orig_ptr as *const Frozen313;
                while !cur.is_null() && !(*cur).name.is_null() {
                    table.push(*cur);
                    cur = cur.add(1);
                }
                table.push(Frozen313 {
                    name: ptr::null(),
                    code: ptr::null(),
                    size: 0,
                    is_package: 0,
                });
                storage._table313 = table;
                let _ = FROZEN_STORAGE.set(storage);
                let stored = FROZEN_STORAGE.get().unwrap();
                *state.api.py_import_frozen_modules_ptr =
                    stored._table313.as_ptr() as *const c_void;
            }
        }
    }
    Ok(())
}

fn resolve_onedir_layout(exe_dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let internal_dir = exe_dir.join("_internal");
    let base_dir = if internal_dir.join("app.fopk").is_file() {
        internal_dir
    } else {
        exe_dir.to_path_buf()
    };
    (
        base_dir.join("app.fopk"),
        base_dir.join("runtime"),
        base_dir.join("site"),
    )
}

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let exe_path = std::env::current_exe()?;
    let exe_dir = exe_path
        .parent()
        .ok_or("cannot determine executable directory")?;

    let (reader, archive_path, runtime_dir, site_dir) =
        if let Some(reader) = ArchiveReader::try_open(&exe_path)? {
            // Self-contained `--onefile`: extract minimal runtime DLLs/SOs and native/data site cache.
            let cache_root = default_cache_root();
            let rt_dir = cache_root
                .join("runtime-cache")
                .join(&reader.manifest.runtime_hash);
            let st_dir = cache_root
                .join("site-cache")
                .join(&reader.manifest.extract_hash);

            reader.extract_matching_cached(&rt_dir, |e| e.kind == EntryKind::Runtime)?;
            reader.extract_matching_cached(&st_dir, |e| {
                matches!(e.kind, EntryKind::Native | EntryKind::Data)
            })?;

            (reader, exe_path.clone(), rt_dir, st_dir)
        } else {
            // `--onedir`: prefer `_internal/{runtime,site,app.fopk}`, falling back to legacy `exe_dir`.
            let (fopk_path, rt_dir, st_dir) = resolve_onedir_layout(exe_dir);
            let reader = ArchiveReader::open(&fopk_path).map_err(|e| {
                format!(
                    "failed to open sibling archive {}: {e}",
                    fopk_path.display()
                )
            })?;
            (reader, fopk_path, rt_dir, st_dir)
        };

    // Strip stray host PYTHON* variables so the embedded interpreter runs cleanly isolated.
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str()
            && name.starts_with("PYTHON")
        {
            unsafe {
                std::env::remove_var(&k);
            }
        }
    }
    unsafe {
        std::env::set_var("PYTHONUTF8", "1");
        std::env::set_var("PYTHONNOUSERSITE", "1");
        std::env::set_var("PYTHONSAFEPATH", "1");
    }

    let is_mp_internal = std::env::args_os().any(|a| {
        a == "--multiprocessing-fork" || a.to_string_lossy().starts_with("from multiprocessing.")
    });
    let is_verify = std::env::var_os("FAST_ONEPACK_VERIFY").is_some_and(|v| v == "1");
    if !is_mp_internal
        && !is_verify
        && let Some(splash_rel) = reader.manifest.splash_image.as_deref()
    {
        let splash_path = site_dir.join(splash_rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        splash::show_splash(&splash_path);
    }

    let lib_path = find_libpython_path(&runtime_dir, &reader.manifest.python_version)?;
    let lib = load_libpython(&runtime_dir, &lib_path)?;
    let api = unsafe { load_api(&lib)? };

    // Disable `site.py`, user-site, and stdio buffering; enable UTF-8 mode.
    set_optional_flag(&lib, b"Py_NoSiteFlag\0", 1);
    set_optional_flag(&lib, b"Py_NoUserSiteDirectory\0", 1);
    set_optional_flag(&lib, b"Py_UTF8Mode\0", 1);
    set_optional_flag(&lib, b"Py_UnbufferedStdioFlag\0", 1);

    let archive_file = File::open(&archive_path)?;
    let mut bytecode_map = HashMap::new();
    let mut index_tsv = String::new();
    let mut virtual_data_map = HashMap::new();
    let mut virtual_data_index = String::new();
    for entry in &reader.manifest.entries {
        if entry.kind == EntryKind::Bytecode
            && let Some(mod_name) = &entry.module_name
        {
            let flag = if entry.is_package { '1' } else { '0' };
            let rel = entry.rel_py_path.as_deref().unwrap_or("");
            index_tsv.push_str(mod_name);
            index_tsv.push('\t');
            index_tsv.push(flag);
            index_tsv.push('\t');
            index_tsv.push_str(rel);
            index_tsv.push('\n');
            bytecode_map.insert(mod_name.clone(), entry.clone());
        } else if entry.kind == EntryKind::VirtualData {
            virtual_data_index.push_str(&entry.path);
            virtual_data_index.push('\n');
            virtual_data_map.insert(entry.path.clone(), entry.clone());
        }
    }
    let manifest_json = serde_json::to_string(&reader.manifest)?;

    let (maj_s, min_s, ver_abi) = parse_version_parts(&reader.manifest.python_version);
    let major: u32 = maj_s.parse().unwrap_or(3);
    let minor: u32 = min_s.parse().unwrap_or(12);
    let is_freethreaded = ver_abi == "t" || api.py_unstable_module_set_gil.is_some();
    let use_immortal_refcnt = major > 3 || (major == 3 && minor >= 14);

    let _ = STATE.set(StubState {
        reader,
        archive_file: Mutex::new(archive_file),
        bytecode_map,
        index_tsv,
        virtual_data_map,
        virtual_data_index,
        manifest_json,
        exe_path: exe_path.to_string_lossy().into_owned(),
        site_dir: site_dir.to_string_lossy().into_owned(),
        runtime_dir: runtime_dir.to_string_lossy().into_owned(),
        exit_code: AtomicI32::new(0),
        is_freethreaded,
        use_immortal_refcnt,
        api,
    });
    let state = STATE.get().unwrap();

    // Register built-in Rust `_fast_onepack` importer module & frozen `encodings*` before init.
    let rc = unsafe {
        (state.api.py_import_append_inittab)(c"_fast_onepack".as_ptr(), Some(pyinit_fast_onepack))
    };
    if rc != 0 {
        return Err("PyImport_AppendInittab failed".into());
    }
    install_frozen_encodings(state)?;

    let prog_wide = to_wchar_vec(&state.exe_path);
    let home_wide = to_wchar_vec(&state.runtime_dir);
    let mut argv_wides: Vec<Vec<WChar>> = std::env::args_os()
        .map(|a| to_wchar_vec(&a.to_string_lossy()))
        .collect();
    if argv_wides.is_empty() {
        argv_wides.push(prog_wide.clone());
    } else {
        argv_wides[0] = prog_wide.clone();
    }
    let mut argv_ptrs: Vec<*mut WChar> = argv_wides.iter_mut().map(|v| v.as_mut_ptr()).collect();

    let boot_cstr = CString::new(EMBED_BOOT_PY)?;
    let run_rc = unsafe {
        (state.api.py_set_program_name)(prog_wide.as_ptr());
        (state.api.py_set_python_home)(home_wide.as_ptr());
        (state.api.py_initialize_ex)(0);
        (state.api.py_sys_set_argv_ex)(argv_ptrs.len() as c_int, argv_ptrs.as_mut_ptr(), 0);
        let r = (state.api.py_run_simple_string)(boot_cstr.as_ptr());
        let _ = (state.api.py_finalize_ex)();
        r
    };

    // Ensure any active splash screen closes cleanly before exiting.
    splash::close_splash();

    // Keep libpython loaded cleanly until process exit so destructors never unmap active DLLs.
    std::mem::forget(lib);

    if run_rc != 0 {
        return Ok(1);
    }
    Ok(state.exit_code.load(Ordering::Relaxed))
}

pub fn run_main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from((code & 0xff) as u8),
        Err(err) => {
            eprintln!("[fast-onepack-stub] fatal: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_wchar_vec_is_null_terminated_and_preserves_unicode() {
        let w = to_wchar_vec("demo-中文");
        assert_eq!(w.last().copied(), Some(0));
        assert!(w.len() >= 8);
    }

    #[test]
    fn frozen_struct_sizes_match_cpython_abi() {
        let ptr_sz = std::mem::size_of::<*const u8>();
        // On 64-bit, `size: c_int` (4B) has 4B tail pad in `Frozen310` (24B);
        // `size: c_int` + `is_package: c_int` pack into 8B in `Frozen312` (32B) and `Frozen313` (24B).
        assert_eq!(std::mem::size_of::<Frozen310>(), ptr_sz * 2 + 8);
        assert_eq!(std::mem::size_of::<Frozen312>(), ptr_sz * 2 + 8 + ptr_sz);
        assert_eq!(std::mem::size_of::<Frozen313>(), ptr_sz * 2 + 8);

        assert_eq!(frozen_layout_for(3, 10), FrozenLayout::V310);
        assert_eq!(frozen_layout_for(3, 11), FrozenLayout::V312);
        assert_eq!(frozen_layout_for(3, 12), FrozenLayout::V312);
        assert_eq!(frozen_layout_for(3, 13), FrozenLayout::V313);
        assert_eq!(frozen_layout_for(3, 14), FrozenLayout::V313);
        assert_eq!(frozen_layout_for(3, 15), FrozenLayout::V313);

        for name in ["encodings", "encodings.utf_8", "abc", "codecs", "io"] {
            assert!(
                is_bootstrap_frozen_module(name, FrozenLayout::V310),
                "expected {name} frozen on 3.10"
            );
        }
        assert!(!is_bootstrap_frozen_module("os", FrozenLayout::V310));
        assert!(is_bootstrap_frozen_module("encodings", FrozenLayout::V312));
        assert!(is_bootstrap_frozen_module(
            "encodings.utf_8",
            FrozenLayout::V313
        ));
        assert!(!is_bootstrap_frozen_module("codecs", FrozenLayout::V312));
        assert!(!is_bootstrap_frozen_module("io", FrozenLayout::V313));
        assert!(!is_bootstrap_frozen_module("abc", FrozenLayout::V313));
    }

    #[test]
    fn module_def_struct_layouts_match_gil_and_freethreaded_abi() {
        assert_eq!(std::mem::size_of::<PyMethodDef>(), 32);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<PyObjectHead>(), 16);
            assert_eq!(std::mem::size_of::<PyModuleDefBase>(), 40);
            assert_eq!(std::mem::size_of::<PyModuleDef>(), 104);

            assert_eq!(std::mem::size_of::<PyObjectHeadFt>(), 32);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_tid), 0);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_flags), 8);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_mutex), 10);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_gc_bits), 11);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_ref_local), 12);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_ref_shared), 16);
            assert_eq!(std::mem::offset_of!(PyObjectHeadFt, ob_type), 24);

            assert_eq!(std::mem::size_of::<PyModuleDefBaseFt>(), 56);
            assert_eq!(std::mem::offset_of!(PyModuleDefBaseFt, m_init), 32);
            assert_eq!(std::mem::offset_of!(PyModuleDefBaseFt, m_index), 40);
            assert_eq!(std::mem::offset_of!(PyModuleDefBaseFt, m_copy), 48);

            assert_eq!(std::mem::size_of::<PyModuleDefFt>(), 120);
        }
    }

    #[test]
    fn find_libpython_path_matches_platform_layout() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-stub-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        for (ver, win_name, mac_name, linux_name) in [
            (
                "3.10.22",
                "python310.dll",
                "libpython3.10.dylib",
                "libpython3.10.so.1.0",
            ),
            (
                "3.12.16",
                "python312.dll",
                "libpython3.12.dylib",
                "libpython3.12.so.1.0",
            ),
            (
                "3.14.11",
                "python314.dll",
                "libpython3.14.dylib",
                "libpython3.14.so.1.0",
            ),
            (
                "3.14.11t",
                "python314t.dll",
                "libpython3.14t.dylib",
                "libpython3.14t.so.1.0",
            ),
            (
                "3.15.3",
                "python315.dll",
                "libpython3.15.dylib",
                "libpython3.15.so.1.0",
            ),
            (
                "3.15.3t",
                "python315t.dll",
                "libpython3.15t.dylib",
                "libpython3.15t.so.1.0",
            ),
        ] {
            let sub = tmp.join(ver);
            std::fs::create_dir_all(&sub).unwrap();
            assert!(find_libpython_path(&sub, ver).is_err());

            #[cfg(windows)]
            let expected = sub.join(win_name);
            #[cfg(target_os = "macos")]
            let expected = sub.join("lib").join(mac_name);
            #[cfg(all(not(windows), not(target_os = "macos")))]
            let expected = sub.join("lib").join(linux_name);

            #[cfg(not(windows))]
            let _ = win_name;
            #[cfg(not(target_os = "macos"))]
            let _ = mac_name;
            #[cfg(any(windows, target_os = "macos"))]
            let _ = linux_name;

            std::fs::create_dir_all(expected.parent().unwrap()).unwrap();
            std::fs::write(&expected, b"stub").unwrap();
            assert_eq!(find_libpython_path(&sub, ver).unwrap(), expected);
        }

        // Ensure `3.15.3` never picks `python3t.dll` and `3.14.11t` never falls back to `python314.dll`.
        let iso = tmp.join("iso");
        std::fs::create_dir_all(&iso).unwrap();
        std::fs::write(iso.join("python3t.dll"), b"stub").unwrap();
        std::fs::write(iso.join("python314.dll"), b"stub").unwrap();
        assert!(find_libpython_path(&iso, "3.15.3").is_err());
        assert!(find_libpython_path(&iso, "3.14.11t").is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_onedir_layout_prefers_internal_and_falls_back_to_legacy() {
        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-stub-onedir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Without `_internal/app.fopk`, fall back to legacy `exe_dir`.
        std::fs::write(tmp.join("app.fopk"), b"legacy").unwrap();
        let (fopk, rt, site) = resolve_onedir_layout(&tmp);
        assert_eq!(fopk, tmp.join("app.fopk"));
        assert_eq!(rt, tmp.join("runtime"));
        assert_eq!(site, tmp.join("site"));

        // With `_internal/app.fopk`, prefer `_internal`.
        let internal = tmp.join("_internal");
        std::fs::create_dir_all(&internal).unwrap();
        std::fs::write(internal.join("app.fopk"), b"new").unwrap();
        let (fopk, rt, site) = resolve_onedir_layout(&tmp);
        assert_eq!(fopk, internal.join("app.fopk"));
        assert_eq!(rt, internal.join("runtime"));
        assert_eq!(site, internal.join("site"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
