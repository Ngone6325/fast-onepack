"""Level 2 in-process bootstrap executed directly inside the embedded CPython interpreter.

Uses ONLY frozen/built-in modules (`sys`, `marshal`, `_frozen_importlib`, `_fast_onepack`) until
`FastOnepackFinder` is mounted at `sys.meta_path[0]`, then loads ALL stdlib, dependency, and user
`.pyc` bytecode straight from the `FOPK` archive with native Rust `zstd` decompression.
"""

import _fast_onepack
import _frozen_importlib
import marshal
import sys

_SEP = "\\" if sys.platform == "win32" else "/"


def _join(base: str, rel: str) -> str:
    rel_os = rel.replace("/", _SEP)
    if not rel_os:
        return base
    if base.endswith(_SEP):
        return base + rel_os
    return base + _SEP + rel_os


def _dirname(rel: str) -> str:
    idx = rel.rfind("/")
    return "" if idx == -1 else rel[:idx]


class FastOnepackLoader:
    def __init__(self, fullname: str, is_pkg: bool, rel_py_path: str, site_dir: str) -> None:
        self._fullname = fullname
        self._is_pkg = is_pkg
        self._rel_py_path = rel_py_path
        self.path = _join(site_dir, rel_py_path)

    def create_module(self, spec):
        return None

    def exec_module(self, module) -> None:
        raw = _fast_onepack.load_pyc(self._fullname)
        # PEP 552 .pyc files (Python 3.7+) have a 16-byte header.
        exec(marshal.loads(raw[16:]), module.__dict__)

    def get_code(self, fullname: str):
        if fullname != self._fullname:
            raise ImportError(fullname)
        raw = _fast_onepack.load_pyc(fullname)
        return marshal.loads(raw[16:])

    def is_package(self, fullname: str) -> bool:
        if fullname != self._fullname:
            raise ImportError(fullname)
        return self._is_pkg

    def get_data(self, path: str) -> bytes:
        with open(path, "rb") as fh:
            return fh.read()

    def get_resource_reader(self, fullname: str):
        if not self._is_pkg or fullname != self._fullname:
            return None
        from importlib.resources.readers import FileReader

        return FileReader(self)


class FastOnepackFinder:
    def __init__(self, site_dir: str, modules: dict) -> None:
        self._site_dir = site_dir
        self._modules = modules
        namespaces = set()
        for mod_name in modules:
            idx = mod_name.find(".")
            while idx != -1:
                parent = mod_name[:idx]
                if parent not in modules:
                    namespaces.add(parent)
                idx = mod_name.find(".", idx + 1)
        self._namespaces = namespaces

    def find_spec(self, fullname: str, path=None, target=None):
        info = self._modules.get(fullname)
        if info is None:
            if fullname in self._namespaces:
                spec = _frozen_importlib.ModuleSpec(fullname, None, is_package=True)
                ns_dir = _join(self._site_dir, fullname.replace(".", "/"))
                spec.submodule_search_locations = [ns_dir]
                return spec
            return None
        is_pkg, rel_py_path = info
        origin = _join(self._site_dir, rel_py_path)
        loader = FastOnepackLoader(fullname, is_pkg, rel_py_path, self._site_dir)
        spec = _frozen_importlib.ModuleSpec(
            fullname,
            loader,
            origin=origin,
            is_package=is_pkg,
        )
        spec.has_location = True
        if is_pkg:
            pkg_rel_dir = _dirname(rel_py_path)
            spec.submodule_search_locations = [_join(self._site_dir, pkg_rel_dir)]
        return spec


def _parse_index_tsv(text: str) -> dict:
    modules = {}
    for line in text.splitlines():
        if not line:
            continue
        mod_name, flag, rel_py_path = line.split("\t", 2)
        modules[mod_name] = (flag == "1", rel_py_path)
    return modules


# 1. Mount `FastOnepackFinder` BEFORE importing any non-frozen stdlib module.
_SITE_DIR = _fast_onepack.site_dir()
_RUNTIME_DIR = _fast_onepack.runtime_dir()
_EXE_PATH = _fast_onepack.exe_path()

_MODULES = _parse_index_tsv(_fast_onepack.index_tsv())
if _SITE_DIR not in sys.path:
    sys.path.insert(0, _SITE_DIR)
sys.meta_path.insert(0, FastOnepackFinder(_SITE_DIR, _MODULES))

# 2. Now all stdlib modules load transparently from `FOPK` via Rust `zstd`.
import importlib  # noqa: E402
import json  # noqa: E402
import multiprocessing  # noqa: E402
import os  # noqa: E402
import runpy  # noqa: E402


class _NullWriter:
    encoding = "utf-8"
    errors = "replace"
    closed = False

    def write(self, data) -> int:
        return len(data) if data is not None else 0

    def writelines(self, lines) -> None:
        pass

    def flush(self) -> None:
        pass

    def isatty(self) -> bool:
        return False

    def writable(self) -> bool:
        return True

    def readable(self) -> bool:
        return False

    def seekable(self) -> bool:
        return False

    def close(self) -> None:
        self.closed = True


def _ensure_std_streams() -> None:
    if sys.stdout is None:
        sys.stdout = _NullWriter()  # type: ignore[assignment]
    if sys.stderr is None:
        sys.stderr = _NullWriter()  # type: ignore[assignment]


def _find_versioned_dir(parent: str, prefix: str, marker_file: str) -> str | None:
    if not os.path.isdir(parent):
        return None
    matches = []
    try:
        names = os.listdir(parent)
    except OSError:
        return None
    for name in names:
        lower = name.lower()
        if not lower.startswith(prefix):
            continue
        suffix = lower[len(prefix) :]
        if not suffix or not suffix[0].isdigit():
            continue
        candidate = os.path.join(parent, name)
        if os.path.isfile(os.path.join(candidate, marker_file)):
            matches.append((name, candidate))
    if not matches:
        return None
    matches.sort(key=lambda item: item[0], reverse=True)
    return matches[0][1]


def _configure_gui_env(runtime_dir: str, site_dir: str) -> None:
    # Configure Tcl/Tk library directories when bundled in the runtime.
    tcl_roots = (
        (os.path.join(runtime_dir, "tcl"), os.path.join(runtime_dir, "lib"))
        if os.name == "nt"
        else (os.path.join(runtime_dir, "lib"), os.path.join(runtime_dir, "tcl"))
    )
    existing_tcl = os.environ.get("TCL_LIBRARY")
    if not existing_tcl or not os.path.isfile(os.path.join(existing_tcl, "init.tcl")):
        for root in tcl_roots:
            found = _find_versioned_dir(root, "tcl", "init.tcl")
            if found:
                os.environ["TCL_LIBRARY"] = found
                break

    existing_tk = os.environ.get("TK_LIBRARY")
    if not existing_tk or not os.path.isfile(os.path.join(existing_tk, "tk.tcl")):
        for root in tcl_roots:
            found = _find_versioned_dir(root, "tk", "tk.tcl")
            if found:
                os.environ["TK_LIBRARY"] = found
                break

    # Configure Qt plugin & QML paths when PySide6 / PyQt6 / PyQt5 are bundled.
    qt_plugin_candidates = (
        "PySide6/plugins",
        "PySide6/Qt/plugins",
        "PyQt6/Qt6/plugins",
        "PyQt5/Qt5/plugins",
    )
    for rel in qt_plugin_candidates:
        cand = os.path.join(site_dir, rel.replace("/", _SEP))
        if os.path.isdir(cand):
            os.environ.setdefault("QT_PLUGIN_PATH", cand)
            break

    qt_qml_candidates = (
        "PySide6/qml",
        "PySide6/Qt/qml",
        "PyQt6/Qt6/qml",
        "PyQt5/Qt5/qml",
    )
    for rel in qt_qml_candidates:
        cand = os.path.join(site_dir, rel.replace("/", _SEP))
        if os.path.isdir(cand):
            os.environ.setdefault("QML2_IMPORT_PATH", cand)
            break

    if os.name == "nt":
        extra_paths = []
        for rel in ("PySide6", "shiboken6", "PyQt6/Qt6/bin", "PyQt5/Qt5/bin"):
            cand = os.path.join(site_dir, rel.replace("/", _SEP))
            if os.path.isdir(cand):
                extra_paths.append(cand)
        if extra_paths:
            cur_path = os.environ.get("PATH", "")
            os.environ["PATH"] = ";".join(extra_paths) + (";" + cur_path if cur_path else "")


def _register_windows_dll_dirs(site_dir: str, runtime_dir: str) -> None:
    if os.name != "nt" or not hasattr(os, "add_dll_directory"):
        return
    for candidate in (runtime_dir, os.path.join(runtime_dir, "DLLs")):
        if os.path.isdir(candidate):
            try:
                os.add_dll_directory(candidate)
            except OSError:
                pass
    if not os.path.isdir(site_dir):
        return
    seen = set()
    for root, _dirs, files in os.walk(site_dir):
        if any(name.lower().endswith(".dll") for name in files):
            if root not in seen:
                seen.add(root)
                try:
                    os.add_dll_directory(root)
                except OSError:
                    pass


def _parse_uvicorn_options(argv: list[str], default_host: str, default_port: int) -> dict:
    opts: dict = {
        "host": os.environ.get("HOST", default_host),
        "port": int(os.environ.get("PORT", str(default_port))),
        "log_level": os.environ.get("LOG_LEVEL", "info"),
    }
    env_workers = os.environ.get("WEB_CONCURRENCY")
    if env_workers:
        try:
            parsed_workers = int(env_workers)
            if parsed_workers > 0:
                opts["workers"] = parsed_workers
        except ValueError:
            pass

    i = 0
    while i < len(argv):
        arg = argv[i]
        key = None
        val = None
        if "=" in arg and arg.startswith("--"):
            key, val = arg.split("=", 1)
            step = 1
        elif arg.startswith("--") and i + 1 < len(argv):
            key = arg
            val = argv[i + 1]
            step = 2
        else:
            step = 1

        if arg == "--no-access-log":
            opts["access_log"] = False
            i += 1
        elif arg == "--access-log":
            opts["access_log"] = True
            i += 1
        elif arg == "--proxy-headers":
            opts["proxy_headers"] = True
            i += 1
        elif arg == "--no-proxy-headers":
            opts["proxy_headers"] = False
            i += 1
        elif key == "--host" and val is not None:
            opts["host"] = val
            i += step
        elif key == "--port" and val is not None:
            opts["port"] = int(val)
            i += step
        elif key == "--workers" and val is not None:
            opts["workers"] = max(1, int(val))
            i += step
        elif key == "--log-level" and val is not None:
            opts["log_level"] = val
            i += step
        elif key == "--backlog" and val is not None:
            opts["backlog"] = int(val)
            i += step
        elif key == "--limit-concurrency" and val is not None:
            opts["limit_concurrency"] = int(val)
            i += step
        elif key == "--timeout-keep-alive" and val is not None:
            opts["timeout_keep_alive"] = int(val)
            i += step
        elif key == "--forwarded-allow-ips" and val is not None:
            opts["forwarded_allow_ips"] = val
            i += step
        elif key == "--root-path" and val is not None:
            opts["root_path"] = val
            i += step
        else:
            i += 1

    return opts


def _run_multiprocessing_fork(args: list[str]) -> None:
    kwargs: dict = {}
    for item in args:
        if "=" not in item:
            continue
        k, v = item.split("=", 1)
        if v.lstrip("-").isdigit():
            kwargs[k] = int(v)
        else:
            kwargs[k] = v
    from multiprocessing.spawn import spawn_main

    spawn_main(**kwargs)


def _maybe_run_internal_multiprocessing(argv: list[str]) -> bool:
    if "--multiprocessing-fork" in argv:
        idx = argv.index("--multiprocessing-fork")
        _run_multiprocessing_fork(argv[idx + 1 :])
        return True
    # On POSIX, `multiprocessing.spawn` also launches `resource_tracker` via
    # `[sys.executable, "-c", "from multiprocessing.resource_tracker import main;main(fd)"]`.
    for i, arg in enumerate(argv):
        if arg == "-c" and i + 1 < len(argv):
            code = argv[i + 1]
            if code.startswith("from multiprocessing."):
                sys.argv = ["-c", *argv[i + 2 :]]
                exec(code, {"__name__": "__main__"})
                return True
            break
    return False


def _main() -> None:
    _ensure_std_streams()
    os.makedirs(_SITE_DIR, exist_ok=True)
    _register_windows_dll_dirs(_SITE_DIR, _RUNTIME_DIR)
    _configure_gui_env(_RUNTIME_DIR, _SITE_DIR)

    # `sys.executable` IS this native binary, so `sys.frozen = True` makes
    # `multiprocessing.spawn` invoke `[exe_path, "--multiprocessing-fork", ...]`.
    sys.frozen = True  # type: ignore[attr-defined]
    sys.executable = _EXE_PATH
    sys._fast_onepack_exe = _EXE_PATH  # type: ignore[attr-defined]
    sys._fast_onepack_site = _SITE_DIR  # type: ignore[attr-defined]
    multiprocessing.set_executable(_EXE_PATH)

    if _maybe_run_internal_multiprocessing(sys.argv[1:]):
        return

    manifest = json.loads(_fast_onepack.manifest_json())
    entry_kind = manifest.get("entry_kind", "asgi")
    entry = manifest["entry"]

    if entry_kind == "asgi":
        default_opts = list(manifest.get("uvicorn_options") or [])
        uvicorn_kwargs = _parse_uvicorn_options(
            default_opts + sys.argv[1:],
            manifest.get("default_host", "127.0.0.1"),
            int(manifest.get("default_port", 8000)),
        )
        workers = int(uvicorn_kwargs.get("workers", 1))
        import uvicorn

        if workers > 1:
            uvicorn.run(entry, **uvicorn_kwargs)
        else:
            mod_name, _, attr_path = entry.partition(":")
            if not attr_path:
                attr_path = "app"
            mod = importlib.import_module(mod_name)
            app_obj = mod
            for part in attr_path.split("."):
                app_obj = getattr(app_obj, part)
            uvicorn.run(app_obj, **uvicorn_kwargs)
    elif entry_kind == "module":
        runpy.run_module(entry, run_name="__main__", alter_sys=True)
    else:
        mod_name = entry.split(":", 1)[0]
        runpy.run_module(mod_name, run_name="__main__", alter_sys=True)


try:
    _main()
    _fast_onepack.set_exit_code(0)
except SystemExit as exc:
    code = exc.code
    if code is None:
        _fast_onepack.set_exit_code(0)
    elif isinstance(code, int):
        _fast_onepack.set_exit_code(code)
    else:
        _ensure_std_streams()
        print(code, file=sys.stderr)
        _fast_onepack.set_exit_code(1)
