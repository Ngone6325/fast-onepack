# fast-onepack

**English** | [简体中文](README_CN.md)

Fast Rust-powered Python packager for **desktop GUIs (Tkinter, CustomTkinter, PySide6, PyQt6)**, **scripts/CLIs**, and **FastAPI + Pydantic** services on **Windows, Linux, and macOS**. Embeds `libpython` in-process via `libloading` with zero `python.exe`, zero `python3XX.zip`, zero app/stdlib `.py`/`.pyc` on disk, automatic `astral-sh/python-build-standalone` fetching, parallel `zstd` compression, and a built-in Rust `_fast_onepack` importer (including `--multiprocessing-fork` for `uvicorn --workers N`).

## Workspace Layout

```text
crates/
├── archive/   # FOPK indexed archive + parallel zstd/zlib + SHA-256 cached extraction
├── runtime/   # Auto downloader, SHA256SUMS verifier, cache, and import-aware trimmer for python-build-standalone
├── analyzer/  # Parallel Python import scanner + TOML declarative rules + PE/ELF/Mach-O dep inspector (goblin)
├── stub/      # Embedded-CPython Rust launchers: console (`fast-onepack-stub`) & Windows GUI (`fast-onepack-stubw`)
└── cli/       # `fast-onepack` CLI (`build`, `inspect`, `runtime`, `cache`)
rules/         # Embedded rules for Tkinter, CustomTkinter, PySide6, PyQt6, FastAPI, Starlette, Pydantic v2, Uvicorn, anyio, httptools, fast-logd, fast-gmssld
```

## Quick Start

```bash
# Build workspace (CLI + console stub + Windows GUI stub)
cargo build --workspace --release

# 1. Package a windowed Tkinter GUI app with bundled assets (auto-keeps Tcl/Tk)
fast-onepack build examples/tkinter_demo/app.py --windowed --mode onefile --name tk-demo \
  --add-data examples/tkinter_demo/assets=assets

# 2. Package a PySide6 GUI app (auto-sets QT_PLUGIN_PATH / QML2_IMPORT_PATH)
fast-onepack build examples/pyside6_demo/app.py --venv .venv-gui --windowed --mode onefile --name qt-demo

# 3. Package a FastAPI + Pydantic service (entry-kind auto-detected as `asgi` when `--entry` has `:`)
fast-onepack build examples/fastapi_demo/app.py --entry app:app --venv .venv --mode onefile --name demo-api

# Or directory mode (zero first-run extraction)
fast-onepack build examples/fastapi_demo/app.py --entry app:app --venv .venv --mode onedir --name demo-api

# Run with multiple uvicorn workers (Windows & Linux spawn-safe via native --multiprocessing-fork)
./dist/demo-api.exe --host 127.0.0.1 --port 8000 --workers 4 --no-access-log

# Inspect archive size breakdown & content hashes
fast-onepack inspect dist/demo-api.exe
```

## Key Flags

- `--windowed` (aliases `--noconsole`, `--gui`): Uses `fast-onepack-stubw.exe` (PE GUI subsystem, no console window) on Windows and installs safe no-op `stdout`/`stderr` writers when streams are detached.
- `--add-data SRC=DEST`: Repeatable flag to bundle extra data files or directories into `site/` (accessible via `Path(__file__).resolve().parent / "DEST"`).
- `--entry-kind`: Auto-detected (`asgi` if `--entry` contains `:`, otherwise `script`). Can still be forced to `asgi`, `script`, or `module`.
- `--keep-all-stdlib`: Disable import-aware pruning of `sqlite3`, `xml`/`pyexpat`, and `tkinter`/Tcl/Tk.
- `--extra-bin PATH`: Copy companion executables beside the output binary.

## License

MIT — see [LICENSE](LICENSE).
