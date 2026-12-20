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


def _to_virtual_rel(path: str, site_dir: str) -> str | None:
    norm_path = path.replace("\\", "/")
    norm_root = site_dir.replace("\\", "/").rstrip("/")
    prefix = norm_root + "/"
    if sys.platform == "win32":
        if not norm_path.lower().startswith(prefix.lower()):
            return None
    elif not norm_path.startswith(prefix):
        return None
    return norm_path[len(prefix) :]


def _parse_virtual_data_index(text: str) -> tuple[set[str], dict[str, set[str]]]:
    files: set[str] = set()
    children: dict[str, set[str]] = {}
    for raw in text.splitlines():
        rel = raw.strip("/")
        if not rel:
            continue
        files.add(rel)
        parent = ""
        for part in rel.split("/"):
            bucket = children.get(parent)
            if bucket is None:
                bucket = set()
                children[parent] = bucket
            bucket.add(part)
            parent = part if not parent else parent + "/" + part
    return files, children


_VIRTUAL_DIST_CLASS = None


def _normalize_dist_rel(dist_rel: str, filename: str) -> str | None:
    if not filename:
        return dist_rel
    norm = filename.replace("\\", "/")
    if norm.startswith("/") or (len(norm) >= 2 and norm[1] == ":" and norm[0].isalpha()):
        return None
    parts: list[str] = []
    for seg in norm.split("/"):
        if not seg or seg == ".":
            continue
        if seg == "..":
            if not parts:
                return None
            parts.pop()
        else:
            parts.append(seg)
    return f"{dist_rel}/{'/'.join(parts)}" if parts else dist_rel


def _get_virtual_dist_class():
    global _VIRTUAL_DIST_CLASS
    if _VIRTUAL_DIST_CLASS is not None:
        return _VIRTUAL_DIST_CLASS
    import importlib.metadata
    import pathlib

    class _FastOnepackDistribution(importlib.metadata.Distribution):
        def __init__(self, dist_dir_rel: str, site_dir: str) -> None:
            self._dist_rel = dist_dir_rel
            self._site_dir = site_dir

        def read_text(self, filename: str) -> str | None:
            rel = _normalize_dist_rel(self._dist_rel, filename)
            if rel is None or rel not in _VIRTUAL_DATA:
                return None
            return _fast_onepack.read_data(rel).decode("utf-8", errors="replace")

        def locate_file(self, path):
            return pathlib.Path(self._site_dir) / path

        @property
        def _normalized_name(self):
            stem = self._dist_rel[: -len(".dist-info")]
            pkg_part = stem.partition("-")[0]
            if pkg_part:
                return importlib.metadata.Prepared.normalize(pkg_part)
            return super()._normalized_name

    _VIRTUAL_DIST_CLASS = _FastOnepackDistribution
    return _VIRTUAL_DIST_CLASS


class _VirtualTraversable:
    def __init__(self, rel_path: str, site_dir: str) -> None:
        self._rel = rel_path.strip("/")
        self._site_dir = site_dir

    def _disk_path(self) -> str:
        return _join(self._site_dir, self._rel)

    @property
    def name(self) -> str:
        if not self._rel:
            idx = self._site_dir.rstrip(_SEP).rfind(_SEP)
            return self._site_dir if idx == -1 else self._site_dir.rstrip(_SEP)[idx + 1 :]
        idx = self._rel.rfind("/")
        return self._rel if idx == -1 else self._rel[idx + 1 :]

    def is_file(self) -> bool:
        if self._rel in _VIRTUAL_DATA:
            return True
        import os

        return os.path.isfile(self._disk_path())

    def is_dir(self) -> bool:
        if self._rel in _VIRTUAL_CHILDREN:
            return True
        import os

        return os.path.isdir(self._disk_path())

    def iterdir(self):
        names = set(_VIRTUAL_CHILDREN.get(self._rel, ()))
        disk = self._disk_path()
        import os

        if os.path.isdir(disk):
            try:
                names.update(os.listdir(disk))
            except OSError:
                pass
        for name in sorted(names):
            child_rel = name if not self._rel else self._rel + "/" + name
            yield _VirtualTraversable(child_rel, self._site_dir)

    def joinpath(self, *descendants):
        parts = [p for p in self._rel.split("/") if p]
        for raw in descendants:
            sub = str(raw).replace("\\", "/")
            for seg in sub.split("/"):
                if not seg or seg == ".":
                    continue
                if seg == "..":
                    if parts:
                        parts.pop()
                else:
                    parts.append(seg)
        return _VirtualTraversable("/".join(parts), self._site_dir)

    def __truediv__(self, other):
        return self.joinpath(other)

    def open(
        self,
        mode: str = "r",
        buffering: int = -1,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
        *args,
        **kwargs,
    ):
        if self._rel in _VIRTUAL_DATA:
            if any(ch in mode for ch in ("w", "a", "x", "+")):
                raise OSError(f"read-only virtual archive entry: {self._rel}")
            import io

            bio = io.BytesIO(_fast_onepack.read_data(self._rel))
            if "b" in mode:
                return bio
            if encoding is None:
                encoding = "utf-8"
            return io.TextIOWrapper(
                bio,
                encoding=encoding,
                errors=errors,
                newline=newline,
            )
        return open(
            self._disk_path(),
            mode,
            buffering,
            encoding,
            errors,
            newline,
            *args,
            **kwargs,
        )

    def read_bytes(self) -> bytes:
        if self._rel in _VIRTUAL_DATA:
            return _fast_onepack.read_data(self._rel)
        with open(self._disk_path(), "rb") as fh:
            return fh.read()

    def read_text(self, encoding: str | None = "utf-8", errors: str | None = None) -> str:
        with self.open("r", encoding=encoding, errors=errors) as fh:
            return fh.read()

    def __str__(self) -> str:
        return self._disk_path()

    def __repr__(self) -> str:
        return f"_VirtualTraversable({self._rel!r})"


class _VirtualResourceReader:
    def __init__(self, pkg_rel: str, site_dir: str) -> None:
        self._pkg_rel = pkg_rel
        self._site_dir = site_dir

    def files(self):
        return _VirtualTraversable(self._pkg_rel, self._site_dir)

    def open_resource(self, resource: str):
        return self.files().joinpath(resource).open("rb")

    def is_resource(self, path: str) -> bool:
        return self.files().joinpath(path).is_file()

    def contents(self):
        return (entry.name for entry in self.files().iterdir())

    def resource_path(self, resource: str) -> str:
        rel = f"{self._pkg_rel}/{resource}" if self._pkg_rel else resource
        rel = rel.replace("\\", "/").strip("/")
        if rel in _VIRTUAL_DATA:
            raise FileNotFoundError(rel)
        return _join(self._site_dir, rel)


class _VirtualNamespaceLoader:
    def __init__(self, pkg_rel: str, site_dir: str) -> None:
        self._pkg_rel = pkg_rel
        self._site_dir = site_dir

    def create_module(self, spec):
        return None

    def exec_module(self, module) -> None:
        pass

    def is_package(self, fullname: str) -> bool:
        return True

    def get_resource_reader(self, fullname: str):
        return _VirtualResourceReader(self._pkg_rel, self._site_dir)


class FastOnepackLoader:
    def __init__(self, fullname: str, is_pkg: bool, rel_py_path: str, site_dir: str) -> None:
        self._fullname = fullname
        self._is_pkg = is_pkg
        self._rel_py_path = rel_py_path
        self._site_dir = site_dir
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
        rel = _to_virtual_rel(path, self._site_dir)
        if rel is not None and rel in _VIRTUAL_DATA:
            return _fast_onepack.read_data(rel)
        with open(path, "rb") as fh:
            return fh.read()

    def get_resource_reader(self, fullname: str):
        if not self._is_pkg or fullname != self._fullname:
            return None
        pkg_rel = _dirname(self._rel_py_path)
        if pkg_rel in _VIRTUAL_CHILDREN:
            return _VirtualResourceReader(pkg_rel, self._site_dir)
        try:
            from importlib.resources.readers import FileReader
        except ImportError:
            # Python 3.10 lacks `importlib.resources.readers`; reuse disk-backed virtual reader.
            return _VirtualResourceReader(pkg_rel, self._site_dir)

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
        # `cv2/__init__.py` pops itself from `sys.modules`, sets `sys.OpenCV_LOADER = True`,
        # and re-imports `"cv2"` to load the native extension from `site/cv2/` via `PathFinder`.
        if fullname == "cv2" and getattr(sys, "OpenCV_LOADER", False):
            return None
        info = self._modules.get(fullname)
        if info is None:
            ns_rel = fullname.replace(".", "/")
            in_virtual_ns = ns_rel in _VIRTUAL_CHILDREN and not any(
                seg.endswith(".dist-info") for seg in ns_rel.split("/")
            )
            if fullname in self._namespaces or in_virtual_ns:
                loader = (
                    _VirtualNamespaceLoader(ns_rel, self._site_dir) if in_virtual_ns else None
                )
                spec = _frozen_importlib.ModuleSpec(fullname, loader, is_package=True)
                ns_dir = _join(self._site_dir, ns_rel)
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

    def find_distributions(self, context=None):
        if not _VIRTUAL_DIST_DIRS:
            return
        import importlib.metadata

        if context is None:
            context = importlib.metadata.DistributionFinder.Context()
        paths = getattr(context, "path", None)
        if paths is not None and self._site_dir not in paths:
            norm_site = self._site_dir.replace("\\", "/").rstrip("/")
            if sys.platform == "win32":
                norm_site = norm_site.lower()
            matched_path = False
            for p in paths:
                norm_p = str(p).replace("\\", "/").rstrip("/")
                if sys.platform == "win32":
                    norm_p = norm_p.lower()
                if norm_p == norm_site:
                    matched_path = True
                    break
            if not matched_path:
                return
        dist_cls = _get_virtual_dist_class()
        target_name = getattr(context, "name", None)
        if target_name is None:
            for dist_dir in _VIRTUAL_DIST_DIRS:
                yield dist_cls(dist_dir, self._site_dir)
            return
        prepared = importlib.metadata.Prepared(target_name)
        for dist_dir in _VIRTUAL_DIST_DIRS:
            stem = dist_dir[: -len(".dist-info")]
            pkg_part = stem.partition("-")[0]
            if importlib.metadata.Prepared.normalize(pkg_part) == prepared.normalized:
                yield dist_cls(dist_dir, self._site_dir)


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
_VIRTUAL_DATA, _VIRTUAL_CHILDREN = _parse_virtual_data_index(_fast_onepack.data_index())
_VIRTUAL_DIST_DIRS = sorted(
    name for name in _VIRTUAL_CHILDREN.get("", ()) if name.endswith(".dist-info")
)
if _SITE_DIR not in sys.path:
    sys.path.insert(0, _SITE_DIR)
sys.meta_path.insert(0, FastOnepackFinder(_SITE_DIR, _MODULES))

# 2. Now all stdlib modules load transparently from `FOPK` via Rust `zstd`.
import importlib  # noqa: E402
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
    seen: set[str] = set()
    candidates = [site_dir]
    for rel in _fast_onepack.dll_dirs():
        candidates.append(_join(site_dir, rel) if rel else site_dir)
    pywin32_dir = os.path.join(site_dir, "pywin32_system32")
    if os.path.isdir(pywin32_dir):
        candidates.append(pywin32_dir)
    for root in candidates:
        key = os.path.normcase(root)
        if key in seen or not os.path.isdir(root):
            continue
        seen.add(key)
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


def _verify_entrypoint(entry_kind: str, entry: str) -> None:
    if entry_kind == "asgi":
        mod_name, _, attr_path = entry.partition(":")
        if not attr_path:
            attr_path = "app"
        mod = importlib.import_module(mod_name)
        app_obj = mod
        for part in attr_path.split("."):
            app_obj = getattr(app_obj, part)
    else:
        mod_name = entry.split(":", 1)[0]
        importlib.import_module(mod_name)
    print(f"[fast-onepack-verify] ok: {entry_kind} {entry}", flush=True)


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

    entry_kind, entry, default_opts, default_host, default_port = _fast_onepack.entry_info()

    if os.environ.get("FAST_ONEPACK_VERIFY") == "1":
        _verify_entrypoint(entry_kind, entry)
        return

    if entry_kind == "asgi":
        uvicorn_kwargs = _parse_uvicorn_options(
            list(default_opts) + sys.argv[1:],
            default_host,
            int(default_port),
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
