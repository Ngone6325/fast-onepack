use std::cell::UnsafeCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_ulong, c_void};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

use fast_onepack_archive::{ArchiveReader, EntryDecompressor, EntryKind, EntrypointKind};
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

// --- CPython 3.10–3.13 initialization structs (matching `include/cpython/initconfig.h`) ---

const PY_STATUS_OK: c_int = 0;
const PY_STATUS_ERROR: c_int = 1;
const PY_STATUS_EXIT: c_int = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct PyStatus {
    _type: c_int,
    func: *const c_char,
    err_msg: *const c_char,
    exitcode: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PyWideStringList {
    length: isize,
    items: *mut *mut WChar,
}

#[repr(C)]
struct PyPreConfig {
    _config_init: c_int,
    parse_argv: c_int,
    isolated: c_int,
    use_environment: c_int,
    configure_locale: c_int,
    coerce_c_locale: c_int,
    coerce_c_locale_warn: c_int,
    #[cfg(windows)]
    legacy_windows_fs_encoding: c_int,
    utf8_mode: c_int,
    dev_mode: c_int,
    allocator: c_int,
}

/// Tail padding keeps `Py_STATS` / `Py_DEBUG` builds (e.g. `_pystats`, `run_presite`) from
/// overflowing the stack when `PyConfig_InitIsolatedConfig` writes past the release struct end.
#[repr(C)]
struct PaddedConfig<T> {
    cfg: T,
    _tail_pad: [u64; 8],
}

#[repr(C)]
struct PyConfig310 {
    _config_init: c_int,
    isolated: c_int,
    use_environment: c_int,
    dev_mode: c_int,
    install_signal_handlers: c_int,
    use_hash_seed: c_int,
    hash_seed: c_ulong,
    faulthandler: c_int,
    tracemalloc: c_int,
    import_time: c_int,
    show_ref_count: c_int,
    dump_refs: c_int,
    malloc_stats: c_int,
    filesystem_encoding: *mut WChar,
    filesystem_errors: *mut WChar,
    pycache_prefix: *mut WChar,
    parse_argv: c_int,
    orig_argv: PyWideStringList,
    argv: PyWideStringList,
    xoptions: PyWideStringList,
    warnoptions: PyWideStringList,
    site_import: c_int,
    bytes_warning: c_int,
    warn_default_encoding: c_int,
    inspect: c_int,
    interactive: c_int,
    optimization_level: c_int,
    parser_debug: c_int,
    write_bytecode: c_int,
    verbose: c_int,
    quiet: c_int,
    user_site_directory: c_int,
    configure_c_stdio: c_int,
    buffered_stdio: c_int,
    stdio_encoding: *mut WChar,
    stdio_errors: *mut WChar,
    #[cfg(windows)]
    legacy_windows_stdio: c_int,
    check_hash_pycs_mode: *mut WChar,
    pathconfig_warnings: c_int,
    program_name: *mut WChar,
    pythonpath_env: *mut WChar,
    home: *mut WChar,
    platlibdir: *mut WChar,
    module_search_paths_set: c_int,
    module_search_paths: PyWideStringList,
    executable: *mut WChar,
    base_executable: *mut WChar,
    prefix: *mut WChar,
    base_prefix: *mut WChar,
    exec_prefix: *mut WChar,
    base_exec_prefix: *mut WChar,
    skip_source_first_line: c_int,
    run_command: *mut WChar,
    run_module: *mut WChar,
    run_filename: *mut WChar,
    _install_importlib: c_int,
    _init_main: c_int,
    _isolated_interpreter: c_int,
}

#[repr(C)]
struct PyConfig311 {
    _config_init: c_int,
    isolated: c_int,
    use_environment: c_int,
    dev_mode: c_int,
    install_signal_handlers: c_int,
    use_hash_seed: c_int,
    hash_seed: c_ulong,
    faulthandler: c_int,
    tracemalloc: c_int,
    import_time: c_int,
    code_debug_ranges: c_int,
    show_ref_count: c_int,
    dump_refs: c_int,
    dump_refs_file: *mut WChar,
    malloc_stats: c_int,
    filesystem_encoding: *mut WChar,
    filesystem_errors: *mut WChar,
    pycache_prefix: *mut WChar,
    parse_argv: c_int,
    orig_argv: PyWideStringList,
    argv: PyWideStringList,
    xoptions: PyWideStringList,
    warnoptions: PyWideStringList,
    site_import: c_int,
    bytes_warning: c_int,
    warn_default_encoding: c_int,
    inspect: c_int,
    interactive: c_int,
    optimization_level: c_int,
    parser_debug: c_int,
    write_bytecode: c_int,
    verbose: c_int,
    quiet: c_int,
    user_site_directory: c_int,
    configure_c_stdio: c_int,
    buffered_stdio: c_int,
    stdio_encoding: *mut WChar,
    stdio_errors: *mut WChar,
    #[cfg(windows)]
    legacy_windows_stdio: c_int,
    check_hash_pycs_mode: *mut WChar,
    use_frozen_modules: c_int,
    safe_path: c_int,
    pathconfig_warnings: c_int,
    program_name: *mut WChar,
    pythonpath_env: *mut WChar,
    home: *mut WChar,
    platlibdir: *mut WChar,
    module_search_paths_set: c_int,
    module_search_paths: PyWideStringList,
    stdlib_dir: *mut WChar,
    executable: *mut WChar,
    base_executable: *mut WChar,
    prefix: *mut WChar,
    base_prefix: *mut WChar,
    exec_prefix: *mut WChar,
    base_exec_prefix: *mut WChar,
    skip_source_first_line: c_int,
    run_command: *mut WChar,
    run_module: *mut WChar,
    run_filename: *mut WChar,
    _install_importlib: c_int,
    _init_main: c_int,
    _isolated_interpreter: c_int,
    _is_python_build: c_int,
}

#[repr(C)]
struct PyConfig312 {
    _config_init: c_int,
    isolated: c_int,
    use_environment: c_int,
    dev_mode: c_int,
    install_signal_handlers: c_int,
    use_hash_seed: c_int,
    hash_seed: c_ulong,
    faulthandler: c_int,
    tracemalloc: c_int,
    perf_profiling: c_int,
    import_time: c_int,
    code_debug_ranges: c_int,
    show_ref_count: c_int,
    dump_refs: c_int,
    dump_refs_file: *mut WChar,
    malloc_stats: c_int,
    filesystem_encoding: *mut WChar,
    filesystem_errors: *mut WChar,
    pycache_prefix: *mut WChar,
    parse_argv: c_int,
    orig_argv: PyWideStringList,
    argv: PyWideStringList,
    xoptions: PyWideStringList,
    warnoptions: PyWideStringList,
    site_import: c_int,
    bytes_warning: c_int,
    warn_default_encoding: c_int,
    inspect: c_int,
    interactive: c_int,
    optimization_level: c_int,
    parser_debug: c_int,
    write_bytecode: c_int,
    verbose: c_int,
    quiet: c_int,
    user_site_directory: c_int,
    configure_c_stdio: c_int,
    buffered_stdio: c_int,
    stdio_encoding: *mut WChar,
    stdio_errors: *mut WChar,
    #[cfg(windows)]
    legacy_windows_stdio: c_int,
    check_hash_pycs_mode: *mut WChar,
    use_frozen_modules: c_int,
    safe_path: c_int,
    int_max_str_digits: c_int,
    pathconfig_warnings: c_int,
    program_name: *mut WChar,
    pythonpath_env: *mut WChar,
    home: *mut WChar,
    platlibdir: *mut WChar,
    module_search_paths_set: c_int,
    module_search_paths: PyWideStringList,
    stdlib_dir: *mut WChar,
    executable: *mut WChar,
    base_executable: *mut WChar,
    prefix: *mut WChar,
    base_prefix: *mut WChar,
    exec_prefix: *mut WChar,
    base_exec_prefix: *mut WChar,
    skip_source_first_line: c_int,
    run_command: *mut WChar,
    run_module: *mut WChar,
    run_filename: *mut WChar,
    _install_importlib: c_int,
    _init_main: c_int,
    _is_python_build: c_int,
}

#[repr(C)]
struct PyConfig313 {
    _config_init: c_int,
    isolated: c_int,
    use_environment: c_int,
    dev_mode: c_int,
    install_signal_handlers: c_int,
    use_hash_seed: c_int,
    hash_seed: c_ulong,
    faulthandler: c_int,
    tracemalloc: c_int,
    perf_profiling: c_int,
    import_time: c_int,
    code_debug_ranges: c_int,
    show_ref_count: c_int,
    dump_refs: c_int,
    dump_refs_file: *mut WChar,
    malloc_stats: c_int,
    filesystem_encoding: *mut WChar,
    filesystem_errors: *mut WChar,
    pycache_prefix: *mut WChar,
    parse_argv: c_int,
    orig_argv: PyWideStringList,
    argv: PyWideStringList,
    xoptions: PyWideStringList,
    warnoptions: PyWideStringList,
    site_import: c_int,
    bytes_warning: c_int,
    warn_default_encoding: c_int,
    inspect: c_int,
    interactive: c_int,
    optimization_level: c_int,
    parser_debug: c_int,
    write_bytecode: c_int,
    verbose: c_int,
    quiet: c_int,
    user_site_directory: c_int,
    configure_c_stdio: c_int,
    buffered_stdio: c_int,
    stdio_encoding: *mut WChar,
    stdio_errors: *mut WChar,
    #[cfg(windows)]
    legacy_windows_stdio: c_int,
    check_hash_pycs_mode: *mut WChar,
    use_frozen_modules: c_int,
    safe_path: c_int,
    int_max_str_digits: c_int,
    cpu_count: c_int,
    pathconfig_warnings: c_int,
    program_name: *mut WChar,
    pythonpath_env: *mut WChar,
    home: *mut WChar,
    platlibdir: *mut WChar,
    module_search_paths_set: c_int,
    module_search_paths: PyWideStringList,
    stdlib_dir: *mut WChar,
    executable: *mut WChar,
    base_executable: *mut WChar,
    prefix: *mut WChar,
    base_prefix: *mut WChar,
    exec_prefix: *mut WChar,
    base_exec_prefix: *mut WChar,
    skip_source_first_line: c_int,
    run_command: *mut WChar,
    run_module: *mut WChar,
    run_filename: *mut WChar,
    sys_path_0: *mut WChar,
    _install_importlib: c_int,
    _init_main: c_int,
    _is_python_build: c_int,
}

#[repr(C)]
struct PyConfig313Ft {
    _config_init: c_int,
    isolated: c_int,
    use_environment: c_int,
    dev_mode: c_int,
    install_signal_handlers: c_int,
    use_hash_seed: c_int,
    hash_seed: c_ulong,
    faulthandler: c_int,
    tracemalloc: c_int,
    perf_profiling: c_int,
    import_time: c_int,
    code_debug_ranges: c_int,
    show_ref_count: c_int,
    dump_refs: c_int,
    dump_refs_file: *mut WChar,
    malloc_stats: c_int,
    filesystem_encoding: *mut WChar,
    filesystem_errors: *mut WChar,
    pycache_prefix: *mut WChar,
    parse_argv: c_int,
    orig_argv: PyWideStringList,
    argv: PyWideStringList,
    xoptions: PyWideStringList,
    warnoptions: PyWideStringList,
    site_import: c_int,
    bytes_warning: c_int,
    warn_default_encoding: c_int,
    inspect: c_int,
    interactive: c_int,
    optimization_level: c_int,
    parser_debug: c_int,
    write_bytecode: c_int,
    verbose: c_int,
    quiet: c_int,
    user_site_directory: c_int,
    configure_c_stdio: c_int,
    buffered_stdio: c_int,
    stdio_encoding: *mut WChar,
    stdio_errors: *mut WChar,
    #[cfg(windows)]
    legacy_windows_stdio: c_int,
    check_hash_pycs_mode: *mut WChar,
    use_frozen_modules: c_int,
    safe_path: c_int,
    int_max_str_digits: c_int,
    cpu_count: c_int,
    enable_gil: c_int,
    pathconfig_warnings: c_int,
    program_name: *mut WChar,
    pythonpath_env: *mut WChar,
    home: *mut WChar,
    platlibdir: *mut WChar,
    module_search_paths_set: c_int,
    module_search_paths: PyWideStringList,
    stdlib_dir: *mut WChar,
    executable: *mut WChar,
    base_executable: *mut WChar,
    prefix: *mut WChar,
    base_prefix: *mut WChar,
    exec_prefix: *mut WChar,
    base_exec_prefix: *mut WChar,
    skip_source_first_line: c_int,
    run_command: *mut WChar,
    run_module: *mut WChar,
    run_filename: *mut WChar,
    sys_path_0: *mut WChar,
    _install_importlib: c_int,
    _init_main: c_int,
    _is_python_build: c_int,
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static MODULE_METHODS: SyncCell<[PyMethodDef; 12]> = SyncCell(UnsafeCell::new([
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
        ml_name: c"entry_info".as_ptr(),
        ml_meth: Some(py_entry_info),
        ml_flags: METH_NOARGS,
        ml_doc: ptr::null(),
    },
    PyMethodDef {
        ml_name: c"dll_dirs".as_ptr(),
        ml_meth: Some(py_dll_dirs),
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
    py_import_frozen_modules_ptr: *mut *const c_void,
    py_finalize_ex: unsafe extern "C" fn() -> c_int,
    py_run_simple_string: unsafe extern "C" fn(*const c_char) -> c_int,
    py_module_create2: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    py_unstable_module_set_gil: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    py_bytes_from_string_and_size: unsafe extern "C" fn(*const c_char, isize) -> *mut c_void,
    py_unicode_from_string_and_size: unsafe extern "C" fn(*const c_char, isize) -> *mut c_void,
    py_unicode_as_utf8: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    py_long_as_long: unsafe extern "C" fn(*mut c_void) -> c_long,
    py_long_from_long: unsafe extern "C" fn(c_long) -> *mut c_void,
    py_tuple_new: unsafe extern "C" fn(isize) -> *mut c_void,
    py_tuple_set_item: unsafe extern "C" fn(*mut c_void, isize, *mut c_void) -> c_int,
    py_err_set_string: unsafe extern "C" fn(*mut c_void, *const c_char),
    py_err_occurred: unsafe extern "C" fn() -> *mut c_void,
    py_err_clear: unsafe extern "C" fn(),
    py_exc_key_error_ptr: *const *mut c_void,
    py_exc_runtime_error_ptr: *const *mut c_void,
    py_none_ptr: *mut c_void,
    py_inc_ref: unsafe extern "C" fn(*mut c_void),
    py_dec_ref: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: `PyApi` stores function pointers and immutable global CPython data addresses valid for
// the lifetime of the loaded `libpython` shared library.
unsafe impl Send for PyApi {}
unsafe impl Sync for PyApi {}

struct PyInitConfigApi {
    create: unsafe extern "C" fn() -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    get_error: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    get_exit_code: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    set_int: unsafe extern "C" fn(*mut c_void, *const c_char, i64) -> c_int,
    set_str: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    set_str_list:
        unsafe extern "C" fn(*mut c_void, *const c_char, usize, *const *const c_char) -> c_int,
    add_module: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        Option<unsafe extern "C" fn() -> *mut c_void>,
    ) -> c_int,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
}

struct LegacyInitApi {
    import_append_inittab:
        unsafe extern "C" fn(*const c_char, Option<unsafe extern "C" fn() -> *mut c_void>) -> c_int,
    pre_init_isolated: unsafe extern "C" fn(*mut PyPreConfig),
    pre_initialize: unsafe extern "C" fn(*const PyPreConfig) -> PyStatus,
    config_init_isolated: unsafe extern "C" fn(*mut c_void),
    config_clear: unsafe extern "C" fn(*mut c_void),
    config_set_string: unsafe extern "C" fn(*mut c_void, *mut *mut WChar, *const WChar) -> PyStatus,
    config_set_argv: unsafe extern "C" fn(*mut c_void, isize, *const *mut WChar) -> PyStatus,
    config_set_wide_string_list: unsafe extern "C" fn(
        *mut c_void,
        *mut PyWideStringList,
        isize,
        *mut *mut WChar,
    ) -> PyStatus,
    initialize_from_config: unsafe extern "C" fn(*const c_void) -> PyStatus,
}

struct ArchiveHandle {
    file: File,
    decompressor: EntryDecompressor,
}

struct FrozenStorage {
    _names: Vec<CString>,
    /// Full `.pyc` buffers (with the 16-byte PEP 552 header); frozen entries point at `+16`.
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
    archive_handle: Mutex<ArchiveHandle>,
    bytecode_map: HashMap<String, usize>,
    index_tsv: String,
    virtual_data_map: HashMap<String, usize>,
    virtual_data_index: String,
    dll_dirs: Vec<String>,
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

unsafe fn py_str_tuple(api: &PyApi, items: &[String]) -> *mut c_void {
    unsafe {
        let tup = (api.py_tuple_new)(items.len() as isize);
        if tup.is_null() {
            return ptr::null_mut();
        }
        for (i, s) in items.iter().enumerate() {
            let obj = py_str(api, s);
            if obj.is_null() {
                (api.py_dec_ref)(tup);
                return ptr::null_mut();
            }
            if (api.py_tuple_set_item)(tup, i as isize, obj) != 0 {
                (api.py_dec_ref)(tup);
                return ptr::null_mut();
            }
        }
        tup
    }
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
    map: &HashMap<String, usize>,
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
        let Some(&idx) = map.get(name) else {
            let msg = CString::new(name).unwrap_or_default();
            (state.api.py_err_set_string)(*state.api.py_exc_key_error_ptr, msg.as_ptr());
            return ptr::null_mut();
        };
        let entry = &state.reader.manifest.entries[idx];
        let read_res = state
            .archive_handle
            .lock()
            .map_err(|_| "archive mutex poisoned".to_string())
            .and_then(|mut handle| {
                let ArchiveHandle { file, decompressor } = &mut *handle;
                state
                    .reader
                    .read_entry_with_file_and_decompressor(file, entry, decompressor)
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

fn entry_kind_str(kind: EntrypointKind) -> &'static str {
    match kind {
        EntrypointKind::Asgi => "asgi",
        EntrypointKind::Script => "script",
        EntrypointKind::Module => "module",
    }
}

unsafe extern "C" fn py_entry_info(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    let manifest = &state.reader.manifest;
    let api = &state.api;
    unsafe {
        let tup = (api.py_tuple_new)(5);
        if tup.is_null() {
            return ptr::null_mut();
        }
        let items = [
            py_str(api, entry_kind_str(manifest.entry_kind)),
            py_str(api, &manifest.entry),
            py_str_tuple(api, &manifest.uvicorn_options),
            py_str(api, &manifest.default_host),
            (api.py_long_from_long)(c_long::from(manifest.default_port)),
        ];
        let mut failed = false;
        for (i, item) in items.into_iter().enumerate() {
            if item.is_null() {
                failed = true;
                continue;
            }
            if failed {
                (api.py_dec_ref)(item);
            } else if (api.py_tuple_set_item)(tup, i as isize, item) != 0 {
                failed = true;
            }
        }
        if failed {
            (api.py_dec_ref)(tup);
            return ptr::null_mut();
        }
        tup
    }
}

unsafe extern "C" fn py_dll_dirs(_self: *mut c_void, _arg: *mut c_void) -> *mut c_void {
    let Some(state) = STATE.get() else {
        return ptr::null_mut();
    };
    unsafe { py_str_tuple(&state.api, &state.dll_dirs) }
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

macro_rules! load_sym {
    ($lib:expr, $name:expr, $ty:ty) => {{
        let s = unsafe { $lib.get::<$ty>($name) }
            .map_err(|e| format!("missing symbol {}: {e}", String::from_utf8_lossy($name)))?;
        *s
    }};
}

unsafe fn load_api(lib: &Library) -> Result<PyApi, String> {
    Ok(PyApi {
        py_import_frozen_modules_ptr: load_sym!(
            lib,
            b"PyImport_FrozenModules\0",
            *mut *const c_void
        ),
        py_finalize_ex: load_sym!(lib, b"Py_FinalizeEx\0", unsafe extern "C" fn() -> c_int),
        py_run_simple_string: load_sym!(
            lib,
            b"PyRun_SimpleString\0",
            unsafe extern "C" fn(*const c_char) -> c_int
        ),
        py_module_create2: load_sym!(
            lib,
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
        py_bytes_from_string_and_size: load_sym!(
            lib,
            b"PyBytes_FromStringAndSize\0",
            unsafe extern "C" fn(*const c_char, isize) -> *mut c_void
        ),
        py_unicode_from_string_and_size: load_sym!(
            lib,
            b"PyUnicode_FromStringAndSize\0",
            unsafe extern "C" fn(*const c_char, isize) -> *mut c_void
        ),
        py_unicode_as_utf8: load_sym!(
            lib,
            b"PyUnicode_AsUTF8\0",
            unsafe extern "C" fn(*mut c_void) -> *const c_char
        ),
        py_long_as_long: load_sym!(
            lib,
            b"PyLong_AsLong\0",
            unsafe extern "C" fn(*mut c_void) -> c_long
        ),
        py_long_from_long: load_sym!(
            lib,
            b"PyLong_FromLong\0",
            unsafe extern "C" fn(c_long) -> *mut c_void
        ),
        py_tuple_new: load_sym!(
            lib,
            b"PyTuple_New\0",
            unsafe extern "C" fn(isize) -> *mut c_void
        ),
        py_tuple_set_item: load_sym!(
            lib,
            b"PyTuple_SetItem\0",
            unsafe extern "C" fn(*mut c_void, isize, *mut c_void) -> c_int
        ),
        py_err_set_string: load_sym!(
            lib,
            b"PyErr_SetString\0",
            unsafe extern "C" fn(*mut c_void, *const c_char)
        ),
        py_err_occurred: load_sym!(
            lib,
            b"PyErr_Occurred\0",
            unsafe extern "C" fn() -> *mut c_void
        ),
        py_err_clear: load_sym!(lib, b"PyErr_Clear\0", unsafe extern "C" fn()),
        py_exc_key_error_ptr: load_sym!(lib, b"PyExc_KeyError\0", *const *mut c_void),
        py_exc_runtime_error_ptr: load_sym!(lib, b"PyExc_RuntimeError\0", *const *mut c_void),
        py_none_ptr: {
            let p = unsafe { lib.get::<*mut c_void>(b"_Py_NoneStruct\0") }
                .map_err(|e| format!("missing _Py_NoneStruct: {e}"))?;
            *p
        },
        py_inc_ref: load_sym!(lib, b"Py_IncRef\0", unsafe extern "C" fn(*mut c_void)),
        py_dec_ref: load_sym!(lib, b"Py_DecRef\0", unsafe extern "C" fn(*mut c_void)),
    })
}

unsafe fn try_load_init_config_api(lib: &Library) -> Result<Option<PyInitConfigApi>, String> {
    let Ok(create) =
        (unsafe { lib.get::<unsafe extern "C" fn() -> *mut c_void>(b"PyInitConfig_Create\0") })
    else {
        return Ok(None);
    };
    Ok(Some(PyInitConfigApi {
        create: *create,
        free: load_sym!(
            lib,
            b"PyInitConfig_Free\0",
            unsafe extern "C" fn(*mut c_void)
        ),
        get_error: load_sym!(
            lib,
            b"PyInitConfig_GetError\0",
            unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int
        ),
        get_exit_code: load_sym!(
            lib,
            b"PyInitConfig_GetExitCode\0",
            unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int
        ),
        set_int: load_sym!(
            lib,
            b"PyInitConfig_SetInt\0",
            unsafe extern "C" fn(*mut c_void, *const c_char, i64) -> c_int
        ),
        set_str: load_sym!(
            lib,
            b"PyInitConfig_SetStr\0",
            unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int
        ),
        set_str_list: load_sym!(
            lib,
            b"PyInitConfig_SetStrList\0",
            unsafe extern "C" fn(*mut c_void, *const c_char, usize, *const *const c_char) -> c_int
        ),
        add_module: load_sym!(
            lib,
            b"PyInitConfig_AddModule\0",
            unsafe extern "C" fn(
                *mut c_void,
                *const c_char,
                Option<unsafe extern "C" fn() -> *mut c_void>,
            ) -> c_int
        ),
        initialize: load_sym!(
            lib,
            b"Py_InitializeFromInitConfig\0",
            unsafe extern "C" fn(*mut c_void) -> c_int
        ),
    }))
}

unsafe fn load_legacy_init_api(lib: &Library) -> Result<LegacyInitApi, String> {
    Ok(LegacyInitApi {
        import_append_inittab: load_sym!(
            lib,
            b"PyImport_AppendInittab\0",
            unsafe extern "C" fn(
                *const c_char,
                Option<unsafe extern "C" fn() -> *mut c_void>,
            ) -> c_int
        ),
        pre_init_isolated: load_sym!(
            lib,
            b"PyPreConfig_InitIsolatedConfig\0",
            unsafe extern "C" fn(*mut PyPreConfig)
        ),
        pre_initialize: load_sym!(
            lib,
            b"Py_PreInitialize\0",
            unsafe extern "C" fn(*const PyPreConfig) -> PyStatus
        ),
        config_init_isolated: load_sym!(
            lib,
            b"PyConfig_InitIsolatedConfig\0",
            unsafe extern "C" fn(*mut c_void)
        ),
        config_clear: load_sym!(lib, b"PyConfig_Clear\0", unsafe extern "C" fn(*mut c_void)),
        config_set_string: load_sym!(
            lib,
            b"PyConfig_SetString\0",
            unsafe extern "C" fn(*mut c_void, *mut *mut WChar, *const WChar) -> PyStatus
        ),
        config_set_argv: load_sym!(
            lib,
            b"PyConfig_SetArgv\0",
            unsafe extern "C" fn(*mut c_void, isize, *const *mut WChar) -> PyStatus
        ),
        config_set_wide_string_list: load_sym!(
            lib,
            b"PyConfig_SetWideStringList\0",
            unsafe extern "C" fn(
                *mut c_void,
                *mut PyWideStringList,
                isize,
                *mut *mut WChar,
            ) -> PyStatus
        ),
        initialize_from_config: load_sym!(
            lib,
            b"Py_InitializeFromConfig\0",
            unsafe extern "C" fn(*const c_void) -> PyStatus
        ),
    })
}

enum InitOutcome {
    Ready,
    Exit(i32),
}

struct InitConfigGuard {
    cfg: *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
}

impl Drop for InitConfigGuard {
    fn drop(&mut self) {
        if !self.cfg.is_null() {
            unsafe { (self.free)(self.cfg) };
        }
    }
}

struct PyConfigGuard {
    cfg: *mut c_void,
    clear: unsafe extern "C" fn(*mut c_void),
}

impl Drop for PyConfigGuard {
    fn drop(&mut self) {
        if !self.cfg.is_null() {
            unsafe { (self.clear)(self.cfg) };
        }
    }
}

fn check_py_status(status: PyStatus, context: &str) -> Result<InitOutcome, String> {
    match status._type {
        PY_STATUS_OK => Ok(InitOutcome::Ready),
        PY_STATUS_EXIT => Ok(InitOutcome::Exit(status.exitcode)),
        PY_STATUS_ERROR => {
            let func = if status.func.is_null() {
                context
            } else {
                unsafe { CStr::from_ptr(status.func) }
                    .to_str()
                    .unwrap_or(context)
            };
            let msg = if status.err_msg.is_null() {
                "unknown error"
            } else {
                unsafe { CStr::from_ptr(status.err_msg) }
                    .to_str()
                    .unwrap_or("non-utf8 error message")
            };
            Err(format!("{func}: {msg}"))
        }
        other => Err(format!(
            "{context} returned unexpected PyStatus type {other}"
        )),
    }
}

fn check_init_config_rc(
    ic: &PyInitConfigApi,
    cfg: *mut c_void,
    rc: c_int,
    context: &str,
) -> Result<InitOutcome, String> {
    if rc == 0 {
        return Ok(InitOutcome::Ready);
    }
    let mut err_msg: *const c_char = ptr::null();
    let mut exitcode: c_int = 1;
    unsafe {
        if (ic.get_error)(cfg, &mut err_msg) != 0 && !err_msg.is_null() {
            let msg = CStr::from_ptr(err_msg)
                .to_str()
                .unwrap_or("non-utf8 error message");
            return Err(format!("{context}: {msg}"));
        }
        if (ic.get_exit_code)(cfg, &mut exitcode) != 0 {
            return Ok(InitOutcome::Exit(exitcode));
        }
    }
    Err(format!("{context} failed (code {rc})"))
}

fn build_argv_strings(exe_path: &str) -> Vec<String> {
    let mut args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if args.is_empty() {
        args.push(exe_path.to_owned());
    } else {
        args[0] = exe_path.to_owned();
    }
    args
}

/// Initialize CPython 3.14+ (including free-threaded builds) via opaque PEP 741 `PyInitConfig`.
fn initialize_with_init_config(
    ic: &PyInitConfigApi,
    state: &StubState,
) -> Result<InitOutcome, String> {
    let cfg = unsafe { (ic.create)() };
    if cfg.is_null() {
        return Err("PyInitConfig_Create returned null".into());
    }
    let guard = InitConfigGuard { cfg, free: ic.free };

    let exe_c = CString::new(state.exe_path.as_str())
        .map_err(|e| format!("invalid executable path for PyInitConfig: {e}"))?;
    let home_c = CString::new(state.runtime_dir.as_str())
        .map_err(|e| format!("invalid runtime dir for PyInitConfig: {e}"))?;
    let argv_c: Vec<CString> = build_argv_strings(&state.exe_path)
        .into_iter()
        .map(|s| CString::new(s).map_err(|e| format!("invalid argv entry for PyInitConfig: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    let argv_ptrs: Vec<*const c_char> = argv_c.iter().map(|s| s.as_ptr()).collect();

    macro_rules! set_str {
        ($opt:expr, $val:expr) => {
            let rc = unsafe { (ic.set_str)(guard.cfg, $opt.as_ptr(), $val.as_ptr()) };
            check_init_config_rc(
                ic,
                guard.cfg,
                rc,
                concat!("PyInitConfig_SetStr(", stringify!($opt), ")"),
            )?;
        };
    }
    macro_rules! set_int {
        ($opt:expr, $val:expr) => {
            let rc = unsafe { (ic.set_int)(guard.cfg, $opt.as_ptr(), $val) };
            check_init_config_rc(
                ic,
                guard.cfg,
                rc,
                concat!("PyInitConfig_SetInt(", stringify!($opt), ")"),
            )?;
        };
    }
    macro_rules! set_str_list {
        ($opt:expr, $ptrs:expr) => {
            let rc =
                unsafe { (ic.set_str_list)(guard.cfg, $opt.as_ptr(), $ptrs.len(), $ptrs.as_ptr()) };
            check_init_config_rc(
                ic,
                guard.cfg,
                rc,
                concat!("PyInitConfig_SetStrList(", stringify!($opt), ")"),
            )?;
        };
    }

    set_str!(c"program_name", exe_c);
    set_str!(c"executable", exe_c);
    set_str!(c"base_executable", exe_c);
    set_str!(c"home", home_c);
    set_str_list!(c"argv", argv_ptrs);
    set_str_list!(c"orig_argv", argv_ptrs);

    set_int!(c"site_import", 0);
    set_int!(c"user_site_directory", 0);
    set_int!(c"utf8_mode", 1);
    set_int!(c"buffered_stdio", 0);
    set_int!(c"write_bytecode", 0);
    set_int!(c"isolated", 1);
    set_int!(c"use_environment", 0);
    set_int!(c"parse_argv", 0);
    set_int!(c"safe_path", 1);
    set_int!(c"configure_c_stdio", 0);

    let rc = unsafe {
        (ic.add_module)(
            guard.cfg,
            c"_fast_onepack".as_ptr(),
            Some(pyinit_fast_onepack),
        )
    };
    check_init_config_rc(ic, guard.cfg, rc, "PyInitConfig_AddModule(_fast_onepack)")?;

    install_frozen_encodings(state)?;

    let init_rc = unsafe { (ic.initialize)(guard.cfg) };
    check_init_config_rc(ic, guard.cfg, init_rc, "Py_InitializeFromInitConfig")
}

macro_rules! init_legacy_pyconfig {
    ($leg:expr, $cfg_ty:ty, $has_safe_path:tt, $prog_wide:expr, $home_wide:expr, $argv_ptrs:expr) => {{
        let mut padded: PaddedConfig<$cfg_ty> = unsafe { std::mem::zeroed() };
        let cfg_ptr = (&mut padded.cfg as *mut $cfg_ty).cast::<c_void>();
        unsafe { ($leg.config_init_isolated)(cfg_ptr) };
        let _guard = PyConfigGuard {
            cfg: cfg_ptr,
            clear: $leg.config_clear,
        };

        padded.cfg.site_import = 0;
        padded.cfg.user_site_directory = 0;
        padded.cfg.buffered_stdio = 0;
        padded.cfg.write_bytecode = 0;
        padded.cfg.isolated = 1;
        padded.cfg.use_environment = 0;
        padded.cfg.parse_argv = 0;
        padded.cfg.configure_c_stdio = 0;
        init_legacy_pyconfig!(@safe_path padded.cfg, $has_safe_path);

        macro_rules! set_cfg_str {
            ($field:ident, $wide:expr) => {
                let status = unsafe {
                    ($leg.config_set_string)(cfg_ptr, &mut padded.cfg.$field, $wide.as_ptr())
                };
                match check_py_status(status, concat!("PyConfig_SetString(", stringify!($field), ")"))? {
                    InitOutcome::Ready => {}
                    InitOutcome::Exit(code) => return Ok(InitOutcome::Exit(code)),
                }
            };
        }

        set_cfg_str!(program_name, $prog_wide);
        set_cfg_str!(executable, $prog_wide);
        set_cfg_str!(base_executable, $prog_wide);
        set_cfg_str!(home, $home_wide);

        let argv_status = unsafe {
            ($leg.config_set_argv)(cfg_ptr, $argv_ptrs.len() as isize, $argv_ptrs.as_ptr())
        };
        match check_py_status(argv_status, "PyConfig_SetArgv")? {
            InitOutcome::Ready => {}
            InitOutcome::Exit(code) => return Ok(InitOutcome::Exit(code)),
        }

        let orig_argv_status = unsafe {
            ($leg.config_set_wide_string_list)(
                cfg_ptr,
                &mut padded.cfg.orig_argv,
                $argv_ptrs.len() as isize,
                $argv_ptrs.as_mut_ptr(),
            )
        };
        match check_py_status(orig_argv_status, "PyConfig_SetWideStringList(orig_argv)")? {
            InitOutcome::Ready => {}
            InitOutcome::Exit(code) => return Ok(InitOutcome::Exit(code)),
        }

        let init_status = unsafe { ($leg.initialize_from_config)(cfg_ptr) };
        check_py_status(init_status, "Py_InitializeFromConfig")
    }};
    (@safe_path $cfg:expr, true) => {
        $cfg.safe_path = 1;
    };
    (@safe_path $cfg:expr, false) => {};
}

/// Initialize CPython 3.10–3.13 (including 3.13t) via version-exact `PyPreConfig` + `PyConfig`.
fn initialize_with_legacy_config(
    leg: &LegacyInitApi,
    state: &StubState,
    major: u32,
    minor: u32,
) -> Result<InitOutcome, String> {
    let mut pre: PyPreConfig = unsafe { std::mem::zeroed() };
    unsafe { (leg.pre_init_isolated)(&mut pre) };
    pre.utf8_mode = 1;
    pre.isolated = 1;
    pre.use_environment = 0;
    pre.parse_argv = 0;
    pre.configure_locale = 0;
    pre.coerce_c_locale = 0;
    match check_py_status(unsafe { (leg.pre_initialize)(&pre) }, "Py_PreInitialize")? {
        InitOutcome::Ready => {}
        InitOutcome::Exit(code) => return Ok(InitOutcome::Exit(code)),
    }

    let rc = unsafe {
        (leg.import_append_inittab)(c"_fast_onepack".as_ptr(), Some(pyinit_fast_onepack))
    };
    if rc != 0 {
        return Err("PyImport_AppendInittab failed".into());
    }
    install_frozen_encodings(state)?;

    let prog_wide = to_wchar_vec(&state.exe_path);
    let home_wide = to_wchar_vec(&state.runtime_dir);
    let mut argv_wides: Vec<Vec<WChar>> = build_argv_strings(&state.exe_path)
        .into_iter()
        .map(|s| to_wchar_vec(&s))
        .collect();
    let mut argv_ptrs: Vec<*mut WChar> = argv_wides.iter_mut().map(|v| v.as_mut_ptr()).collect();

    match (major, minor, state.is_freethreaded) {
        (3, 10, _) => {
            init_legacy_pyconfig!(leg, PyConfig310, false, prog_wide, home_wide, argv_ptrs)
        }
        (3, 11, _) => {
            init_legacy_pyconfig!(leg, PyConfig311, true, prog_wide, home_wide, argv_ptrs)
        }
        (3, 12, _) => {
            init_legacy_pyconfig!(leg, PyConfig312, true, prog_wide, home_wide, argv_ptrs)
        }
        (3, 13, false) => {
            init_legacy_pyconfig!(leg, PyConfig313, true, prog_wide, home_wide, argv_ptrs)
        }
        (3, 13, true) => {
            init_legacy_pyconfig!(leg, PyConfig313Ft, true, prog_wide, home_wide, argv_ptrs)
        }
        _ => Err(format!(
            "unsupported CPython version {major}.{minor} without PyInitConfig"
        )),
    }
}

fn is_bootstrap_frozen_module(name: &str, layout: FrozenLayout) -> bool {
    name == "encodings"
        || name.starts_with("encodings.")
        // Python 3.11+ freezes `abc`, `codecs`, and `io` in core CPython; 3.10 does not.
        || (layout == FrozenLayout::V310 && matches!(name, "abc" | "codecs" | "io"))
}

/// Prepend `encodings` and `encodings.*` (plus `abc`, `codecs`, `io` on Python 3.10) raw marshaled
/// bytecode into `PyImport_FrozenModules` so interpreter initialization boots with ZERO `.py` files
/// and ZERO `python3XX.zip` on disk.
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

    let mut enc_entries: Vec<(&str, usize)> = state
        .bytecode_map
        .iter()
        .filter(|(name, _)| is_bootstrap_frozen_module(name, layout))
        .map(|(n, &idx)| (n.as_str(), idx))
        .collect();
    enc_entries.sort_unstable_by_key(|(n, _)| *n);

    let mut names = Vec::with_capacity(enc_entries.len());
    let mut blobs = Vec::with_capacity(enc_entries.len());
    let mut is_pkgs = Vec::with_capacity(enc_entries.len());
    {
        let mut handle = state
            .archive_handle
            .lock()
            .map_err(|_| "archive mutex poisoned".to_string())?;
        let ArchiveHandle { file, decompressor } = &mut *handle;
        for (mod_name, idx) in enc_entries {
            let entry = &state.reader.manifest.entries[idx];
            let pyc = state
                .reader
                .read_entry_with_file_and_decompressor(file, entry, decompressor)
                .map_err(|e| format!("failed to decompress bootstrap module {mod_name}: {e}"))?;
            if pyc.len() <= 16 {
                return Err(format!("corrupt pyc for bootstrap module {mod_name}"));
            }
            names.push(CString::new(mod_name).map_err(|e| e.to_string())?);
            blobs.push(pyc);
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
                    let raw_size = c_int::try_from(blob.len() - 16)
                        .map_err(|_| "frozen module exceeds c_int size")?;
                    table.push(Frozen310 {
                        name: name.as_ptr(),
                        code: blob.as_ptr().add(16),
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
                    let raw_size = c_int::try_from(blob.len() - 16)
                        .map_err(|_| "frozen module exceeds c_int size")?;
                    table.push(Frozen312 {
                        name: name.as_ptr(),
                        code: blob.as_ptr().add(16),
                        size: raw_size,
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
                    let raw_size = c_int::try_from(blob.len() - 16)
                        .map_err(|_| "frozen module exceeds c_int size")?;
                    table.push(Frozen313 {
                        name: name.as_ptr(),
                        code: blob.as_ptr().add(16),
                        size: raw_size,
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

    let (reader, archive_file, runtime_dir, site_dir) = if let Some((reader, archive_file)) =
        ArchiveReader::try_open_with_file(&exe_path)?
    {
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

        (reader, archive_file, rt_dir, st_dir)
    } else {
        // `--onedir`: prefer `_internal/{runtime,site,app.fopk}`, falling back to legacy `exe_dir`.
        let (fopk_path, rt_dir, st_dir) = resolve_onedir_layout(exe_dir);
        let (reader, archive_file) = ArchiveReader::open_with_file(&fopk_path).map_err(|e| {
            format!(
                "failed to open sibling archive {}: {e}",
                fopk_path.display()
            )
        })?;
        (reader, archive_file, rt_dir, st_dir)
    };

    // Strip stray host PYTHON* variables so child non-frozen subprocesses run cleanly isolated.
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str()
            && name.starts_with("PYTHON")
        {
            unsafe {
                std::env::remove_var(&k);
            }
        }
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
    let init_config_api = unsafe { try_load_init_config_api(&lib)? };

    let mut bytecode_map = HashMap::new();
    let mut index_tsv = String::new();
    let mut virtual_data_map = HashMap::new();
    let mut virtual_data_index = String::new();
    let mut dll_dir_map: BTreeMap<String, String> = BTreeMap::new();
    for (idx, entry) in reader.manifest.entries.iter().enumerate() {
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
            bytecode_map.insert(mod_name.clone(), idx);
        } else if entry.kind == EntryKind::VirtualData {
            virtual_data_index.push_str(&entry.path);
            virtual_data_index.push('\n');
            virtual_data_map.insert(entry.path.clone(), idx);
        } else if cfg!(windows)
            && matches!(entry.kind, EntryKind::Native | EntryKind::Data)
            && Path::new(&entry.path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            let rel_dir = entry.path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            dll_dir_map
                .entry(rel_dir.to_ascii_lowercase())
                .or_insert_with(|| rel_dir.to_string());
        }
    }
    let dll_dirs: Vec<String> = dll_dir_map.into_values().collect();
    let decompressor = EntryDecompressor::new()?;

    let (maj_s, min_s, ver_abi) = parse_version_parts(&reader.manifest.python_version);
    let major: u32 = maj_s.parse().unwrap_or(3);
    let minor: u32 = min_s.parse().unwrap_or(12);
    let is_freethreaded = ver_abi == "t" || api.py_unstable_module_set_gil.is_some();
    let use_immortal_refcnt = major > 3 || (major == 3 && minor >= 14);

    let _ = STATE.set(StubState {
        reader,
        archive_handle: Mutex::new(ArchiveHandle {
            file: archive_file,
            decompressor,
        }),
        bytecode_map,
        index_tsv,
        virtual_data_map,
        virtual_data_index,
        dll_dirs,
        exe_path: exe_path.to_string_lossy().into_owned(),
        site_dir: site_dir.to_string_lossy().into_owned(),
        runtime_dir: runtime_dir.to_string_lossy().into_owned(),
        exit_code: AtomicI32::new(0),
        is_freethreaded,
        use_immortal_refcnt,
        api,
    });
    let state = STATE.get().unwrap();

    // Initialize CPython 3.14+ via PEP 741 `PyInitConfig`, or 3.10–3.13 via `PyPreConfig`/`PyConfig`.
    let init_outcome = if let Some(ref ic) = init_config_api {
        initialize_with_init_config(ic, state)?
    } else {
        let leg = unsafe { load_legacy_init_api(&lib)? };
        initialize_with_legacy_config(&leg, state, major, minor)?
    };
    if let InitOutcome::Exit(code) = init_outcome {
        splash::close_splash();
        std::mem::forget(lib);
        return Ok(code);
    }

    let boot_cstr = CString::new(EMBED_BOOT_PY)?;
    let run_rc = unsafe {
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
    fn pyconfig_struct_layouts_match_cpython_abi() {
        #[cfg(all(windows, target_pointer_width = "64"))]
        {
            assert_eq!(std::mem::size_of::<PyStatus>(), 32);
            assert_eq!(std::mem::size_of::<PyWideStringList>(), 16);
            assert_eq!(std::mem::size_of::<PyPreConfig>(), 44);
            assert_eq!(
                std::mem::offset_of!(PyPreConfig, legacy_windows_fs_encoding),
                28
            );
            assert_eq!(std::mem::offset_of!(PyPreConfig, utf8_mode), 32);
            assert_eq!(std::mem::offset_of!(PyPreConfig, allocator), 40);

            assert_eq!(std::mem::size_of::<PyConfig310>(), 400);
            assert_eq!(std::mem::offset_of!(PyConfig310, isolated), 4);
            assert_eq!(std::mem::offset_of!(PyConfig310, use_environment), 8);
            assert_eq!(
                std::mem::offset_of!(PyConfig310, install_signal_handlers),
                16
            );
            assert_eq!(std::mem::offset_of!(PyConfig310, hash_seed), 24);
            assert_eq!(std::mem::offset_of!(PyConfig310, parse_argv), 80);
            assert_eq!(std::mem::offset_of!(PyConfig310, orig_argv), 88);
            assert_eq!(std::mem::offset_of!(PyConfig310, argv), 104);
            assert_eq!(std::mem::offset_of!(PyConfig310, site_import), 152);
            assert_eq!(std::mem::offset_of!(PyConfig310, write_bytecode), 180);
            assert_eq!(std::mem::offset_of!(PyConfig310, user_site_directory), 192);
            assert_eq!(std::mem::offset_of!(PyConfig310, configure_c_stdio), 196);
            assert_eq!(std::mem::offset_of!(PyConfig310, buffered_stdio), 200);
            assert_eq!(std::mem::offset_of!(PyConfig310, legacy_windows_stdio), 224);
            assert_eq!(std::mem::offset_of!(PyConfig310, pathconfig_warnings), 240);
            assert_eq!(std::mem::offset_of!(PyConfig310, program_name), 248);
            assert_eq!(std::mem::offset_of!(PyConfig310, home), 264);
            assert_eq!(
                std::mem::offset_of!(PyConfig310, module_search_paths_set),
                280
            );
            assert_eq!(std::mem::offset_of!(PyConfig310, module_search_paths), 288);
            assert_eq!(std::mem::offset_of!(PyConfig310, executable), 304);
            assert_eq!(std::mem::offset_of!(PyConfig310, base_executable), 312);
            assert_eq!(std::mem::offset_of!(PyConfig310, _install_importlib), 384);
            assert_eq!(std::mem::offset_of!(PyConfig310, _init_main), 388);
            assert_eq!(
                std::mem::offset_of!(PyConfig310, _isolated_interpreter),
                392
            );

            assert_eq!(std::mem::size_of::<PyConfig311>(), 432);
            assert_eq!(std::mem::offset_of!(PyConfig311, code_debug_ranges), 40);
            assert_eq!(std::mem::offset_of!(PyConfig311, dump_refs_file), 56);
            assert_eq!(std::mem::offset_of!(PyConfig311, parse_argv), 96);
            assert_eq!(std::mem::offset_of!(PyConfig311, orig_argv), 104);
            assert_eq!(std::mem::offset_of!(PyConfig311, argv), 120);
            assert_eq!(std::mem::offset_of!(PyConfig311, site_import), 168);
            assert_eq!(std::mem::offset_of!(PyConfig311, write_bytecode), 196);
            assert_eq!(std::mem::offset_of!(PyConfig311, user_site_directory), 208);
            assert_eq!(std::mem::offset_of!(PyConfig311, configure_c_stdio), 212);
            assert_eq!(std::mem::offset_of!(PyConfig311, buffered_stdio), 216);
            assert_eq!(std::mem::offset_of!(PyConfig311, legacy_windows_stdio), 240);
            assert_eq!(std::mem::offset_of!(PyConfig311, use_frozen_modules), 256);
            assert_eq!(std::mem::offset_of!(PyConfig311, safe_path), 260);
            assert_eq!(std::mem::offset_of!(PyConfig311, program_name), 272);
            assert_eq!(std::mem::offset_of!(PyConfig311, home), 288);
            assert_eq!(std::mem::offset_of!(PyConfig311, stdlib_dir), 328);
            assert_eq!(std::mem::offset_of!(PyConfig311, executable), 336);
            assert_eq!(std::mem::offset_of!(PyConfig311, base_executable), 344);
            assert_eq!(std::mem::offset_of!(PyConfig311, _install_importlib), 416);
            assert_eq!(std::mem::offset_of!(PyConfig311, _init_main), 420);
            assert_eq!(
                std::mem::offset_of!(PyConfig311, _isolated_interpreter),
                424
            );
            assert_eq!(std::mem::offset_of!(PyConfig311, _is_python_build), 428);

            assert_eq!(std::mem::size_of::<PyConfig312>(), 432);
            assert_eq!(std::mem::offset_of!(PyConfig312, perf_profiling), 36);
            assert_eq!(std::mem::offset_of!(PyConfig312, import_time), 40);
            assert_eq!(std::mem::offset_of!(PyConfig312, code_debug_ranges), 44);
            assert_eq!(std::mem::offset_of!(PyConfig312, dump_refs_file), 56);
            assert_eq!(std::mem::offset_of!(PyConfig312, int_max_str_digits), 264);
            assert_eq!(std::mem::offset_of!(PyConfig312, pathconfig_warnings), 268);
            assert_eq!(std::mem::offset_of!(PyConfig312, program_name), 272);
            assert_eq!(std::mem::offset_of!(PyConfig312, _install_importlib), 416);
            assert_eq!(std::mem::offset_of!(PyConfig312, _init_main), 420);
            assert_eq!(std::mem::offset_of!(PyConfig312, _is_python_build), 424);

            assert_eq!(std::mem::size_of::<PyConfig313>(), 448);
            assert_eq!(std::mem::offset_of!(PyConfig313, cpu_count), 268);
            assert_eq!(std::mem::offset_of!(PyConfig313, pathconfig_warnings), 272);
            assert_eq!(std::mem::offset_of!(PyConfig313, program_name), 280);
            assert_eq!(std::mem::offset_of!(PyConfig313, home), 296);
            assert_eq!(
                std::mem::offset_of!(PyConfig313, module_search_paths_set),
                312
            );
            assert_eq!(std::mem::offset_of!(PyConfig313, module_search_paths), 320);
            assert_eq!(std::mem::offset_of!(PyConfig313, stdlib_dir), 336);
            assert_eq!(std::mem::offset_of!(PyConfig313, executable), 344);
            assert_eq!(std::mem::offset_of!(PyConfig313, base_executable), 352);
            assert_eq!(std::mem::offset_of!(PyConfig313, sys_path_0), 424);
            assert_eq!(std::mem::offset_of!(PyConfig313, _install_importlib), 432);
            assert_eq!(std::mem::offset_of!(PyConfig313, _init_main), 436);
            assert_eq!(std::mem::offset_of!(PyConfig313, _is_python_build), 440);

            assert_eq!(std::mem::size_of::<PyConfig313Ft>(), 448);
            assert_eq!(std::mem::offset_of!(PyConfig313Ft, cpu_count), 268);
            assert_eq!(std::mem::offset_of!(PyConfig313Ft, enable_gil), 272);
            assert_eq!(
                std::mem::offset_of!(PyConfig313Ft, pathconfig_warnings),
                276
            );
            assert_eq!(std::mem::offset_of!(PyConfig313Ft, program_name), 280);
            assert_eq!(std::mem::offset_of!(PyConfig313Ft, _install_importlib), 432);
            assert_eq!(std::mem::offset_of!(PyConfig313Ft, _init_main), 436);
            assert_eq!(std::mem::offset_of!(PyConfig313Ft, _is_python_build), 440);
        }
        #[cfg(all(unix, target_pointer_width = "64"))]
        {
            assert_eq!(std::mem::size_of::<PyStatus>(), 32);
            assert_eq!(std::mem::size_of::<PyWideStringList>(), 16);
            assert_eq!(std::mem::size_of::<PyPreConfig>(), 40);
        }
    }

    #[test]
    fn no_deprecated_cpython_init_symbols_in_stub_source() {
        let src = include_str!("lib.rs");
        for sym in [
            "Py_SetProgramName",
            "Py_SetPythonHome",
            "PySys_SetArgvEx",
            "Py_UTF8Mode",
            "Py_NoSiteFlag",
            "Py_NoUserSiteDirectory",
            "Py_UnbufferedStdioFlag",
        ] {
            assert!(
                !src.contains(&format!("b\"{sym}")),
                "unexpected deprecated symbol lookup: {sym}"
            );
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
