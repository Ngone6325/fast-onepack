# fast-onepack

**English** | [简体中文](README_CN.md)

Fast Rust-powered packager for **FastAPI + Pydantic** services on **Windows & Linux**, embedding `libpython` in-process via `libloading` with zero `python.exe`, zero `python3XX.zip`, zero `.py`/`.pyc` on disk, automatic `astral-sh/python-build-standalone` fetching, parallel `zstd` compression, and a built-in Rust `_fast_onepack` importer (including `--multiprocessing-fork` for `uvicorn --workers N`).

## Workspace Layout

```text
crates/
├── archive/   # FOPK indexed archive + parallel zstd/zlib + SHA-256 cached extraction
├── runtime/   # Auto downloader, SHA256SUMS verifier, cache, and trimmer for python-build-standalone
├── analyzer/  # Parallel Python import scanner + TOML declarative rules + PE/ELF dep inspector (goblin)
├── stub/      # Lightweight Rust launcher (Linux execv / Windows spawn + in-memory .pyc MetaPathFinder)
└── cli/       # `fast-onepack` CLI (`build`, `inspect`, `runtime`, `cache`)
rules/         # Embedded declarative rules for FastAPI, Starlette, Pydantic v2, Uvicorn, anyio, httptools
```

## Quick Start

```bash
# Build workspace (CLI + stub)
cargo build --workspace --release

# Create a clean FastAPI + Pydantic venv
uv venv .venv --python 3.12
uv pip install --python .venv/bin/python fastapi uvicorn pydantic  # or .venv\Scripts\python.exe

# Package into a self-contained single binary (auto-fetches python-build-standalone)
fast-onepack build examples/fastapi_demo/app.py --entry app:app --venv .venv --mode onefile --name demo-api

# Or directory mode (zero first-run extraction)
fast-onepack build examples/fastapi_demo/app.py --entry app:app --venv .venv --mode onedir --name demo-api

# Run with multiple uvicorn workers (Windows & Linux spawn-safe via sitecustomize.py)
./dist/demo-api.exe --host 127.0.0.1 --port 8000 --workers 4 --no-access-log

# Inspect archive size breakdown & content hashes
fast-onepack inspect dist/demo-api.exe
```

## License

MIT — see [LICENSE](LICENSE).
