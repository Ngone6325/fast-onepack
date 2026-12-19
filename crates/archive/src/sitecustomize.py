"""In-memory FOPK bytecode loader and multi-worker entrypoint runner for fast-onepack.

Installed as `sitecustomize.py` inside `site_dir` (passed via `PYTHONPATH`) so both the parent
process and every `multiprocessing.spawn` worker (used by `uvicorn --workers N` on both Windows
and Linux) automatically mount `FastOnepackFinder` before unpickling or importing modules.
"""

import importlib
import importlib.abc
import importlib.machinery
import json
import marshal
import os
import runpy
import struct
import sys
import threading
import zlib

FOOTER_MAGIC = b"FOPK\x01\x00\x00\x00"
FOOTER_LEN = 32


class FastOnepackArchive:
    __slots__ = (
        "path",
        "archive_start",
        "_lock",
        "_fh",
        "modules",
        "namespaces",
        "site_dir",
        "manifest",
    )

    def __init__(self, archive_path: str, site_dir: str) -> None:
        self.path = archive_path
        self.site_dir = site_dir
        self._lock = threading.Lock()
        self._fh = open(archive_path, "rb")
        self._fh.seek(-FOOTER_LEN, os.SEEK_END)
        footer = self._fh.read(FOOTER_LEN)
        if len(footer) != FOOTER_LEN or footer[:8] != FOOTER_MAGIC:
            raise RuntimeError(f"invalid FOPK footer in {archive_path}")
        archive_start, manifest_offset, manifest_len = struct.unpack("<QQQ", footer[8:])
        self.archive_start = archive_start
        self._fh.seek(manifest_offset)
        self.manifest = json.loads(self._fh.read(manifest_len))

        modules = {}
        namespaces = set()
        for entry in self.manifest["entries"]:
            if entry.get("kind") == "bytecode" and entry.get("module_name"):
                mod_name = entry["module_name"]
                modules[mod_name] = (
                    entry["offset"],
                    entry["compressed_len"],
                    entry["codec"],
                    bool(entry.get("is_package", False)),
                    entry.get("rel_py_path") or "",
                )
        # Compute PEP 420 namespace packages (dotted parents without `__init__.pyc`).
        for mod_name in modules:
            idx = mod_name.find(".")
            while idx != -1:
                parent = mod_name[:idx]
                if parent not in modules:
                    namespaces.add(parent)
                idx = mod_name.find(".", idx + 1)
        self.modules = modules
        self.namespaces = namespaces

    def load_code(self, fullname: str):
        offset, comp_len, codec, _is_pkg, _rel = self.modules[fullname]
        with self._lock:
            self._fh.seek(self.archive_start + offset)
            comp = self._fh.read(comp_len)
        if codec == "zlib":
            raw = zlib.decompress(comp)
        elif codec == "raw":
            raw = comp
        else:
            raise RuntimeError(f"unsupported bytecode codec '{codec}' for {fullname}")
        # PEP 552 .pyc files (Python 3.7+) have a 16-byte header.
        return marshal.loads(raw[16:])


class FastOnepackLoader(importlib.abc.Loader):
    def __init__(
        self,
        archive: FastOnepackArchive,
        fullname: str,
        is_pkg: bool,
        rel_py_path: str,
    ) -> None:
        self._archive = archive
        self._fullname = fullname
        self._is_pkg = is_pkg
        self._rel_py_path = rel_py_path

    def create_module(self, spec):
        return None

    def exec_module(self, module) -> None:
        code = self._archive.load_code(self._fullname)
        exec(code, module.__dict__)

    def get_code(self, fullname: str):
        if fullname != self._fullname:
            raise ImportError(fullname)
        return self._archive.load_code(fullname)

    def is_package(self, fullname: str) -> bool:
        if fullname != self._fullname:
            raise ImportError(fullname)
        return self._is_pkg

    def get_data(self, path: str) -> bytes:
        with open(path, "rb") as fh:
            return fh.read()


class FastOnepackFinder(importlib.abc.MetaPathFinder):
    def __init__(self, archive: FastOnepackArchive) -> None:
        self._archive = archive

    def find_spec(self, fullname: str, path=None, target=None):
        # `cv2/__init__.py` pops itself from `sys.modules`, sets `sys.OpenCV_LOADER = True`,
        # and re-imports `"cv2"` to load the native extension from `site/cv2/` via `PathFinder`.
        if fullname == "cv2" and getattr(sys, "OpenCV_LOADER", False):
            return None
        info = self._archive.modules.get(fullname)
        if info is None:
            if fullname in self._archive.namespaces:
                spec = importlib.machinery.ModuleSpec(fullname, None, is_package=True)
                ns_dir = os.path.join(self._archive.site_dir, fullname.replace(".", os.sep))
                spec.submodule_search_locations = [ns_dir]
                return spec
            return None
        _offset, _comp_len, _codec, is_pkg, rel_py_path = info
        origin = os.path.join(self._archive.site_dir, rel_py_path.replace("/", os.sep))
        loader = FastOnepackLoader(self._archive, fullname, is_pkg, rel_py_path)
        spec = importlib.machinery.ModuleSpec(
            fullname,
            loader,
            origin=origin,
            is_package=is_pkg,
        )
        spec.has_location = True
        if is_pkg:
            pkg_rel_dir = os.path.dirname(rel_py_path).replace("/", os.sep)
            spec.submodule_search_locations = [os.path.join(self._archive.site_dir, pkg_rel_dir)]
        return spec


def _register_windows_dll_dirs(site_dir: str) -> None:
    if os.name != "nt" or not hasattr(os, "add_dll_directory"):
        return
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


def install():
    """Idempotently mount `FastOnepackFinder` in the current Python process."""
    existing = getattr(sys, "_fast_onepack_archive", None)
    if existing is not None:
        return existing

    archive_path = os.environ.get("FAST_ONEPACK_ARCHIVE")
    site_dir = os.environ.get("FAST_ONEPACK_SITE_DIR")
    if not archive_path or not site_dir:
        return None

    exe_path = os.environ.get("FAST_ONEPACK_EXE", archive_path)
    os.makedirs(site_dir, exist_ok=True)
    if site_dir not in sys.path:
        sys.path.insert(0, site_dir)
    _register_windows_dll_dirs(site_dir)

    archive = FastOnepackArchive(archive_path, site_dir)
    sys.meta_path.insert(0, FastOnepackFinder(archive))

    # Intentionally do NOT set `sys.frozen = True`: `sys.executable` is the real bundled CPython
    # binary, so `multiprocessing.spawn` must invoke `-c "from multiprocessing.spawn import ..."`
    # rather than PyInstaller's `--multiprocessing-fork` flag.
    sys._fast_onepack_exe = exe_path  # type: ignore[attr-defined]
    sys._fast_onepack_site = site_dir  # type: ignore[attr-defined]
    sys._fast_onepack_archive = archive  # type: ignore[attr-defined]
    return archive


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


def main() -> None:
    archive = install()
    if archive is None:
        raise RuntimeError("FAST_ONEPACK_ARCHIVE and FAST_ONEPACK_SITE_DIR must be set")

    exe_path = os.environ.get("FAST_ONEPACK_EXE", archive.path)
    sys.argv[0] = exe_path

    manifest = archive.manifest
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
            # Uvicorn's Multiprocess supervisor requires an import string so spawned workers
            # import the app cleanly via `sitecustomize` + `FastOnepackFinder`.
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


install()
