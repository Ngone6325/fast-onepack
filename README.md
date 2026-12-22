# fast-onepack

**English** | [简体中文](README_CN.md)

Fast Rust-powered general Python packager for **desktop GUIs (Tkinter, CustomTkinter, PySide6, PyQt6)**, **web/cloud backends (FastAPI, Flask, Django, boto3, SQLAlchemy, psycopg, asyncpg)**, **data/CV apps (NumPy, pandas, SciPy, Matplotlib, OpenCV, Pillow)**, and **scripts/CLIs** on **Windows, Linux, and macOS**. Embeds `libpython` in-process via `libloading` (`PyInitConfig` on `3.14+`, `PyPreConfig`/`PyConfig` on `3.10`–`3.13`) with zero `python.exe`, zero `python3XX.zip`, zero app/stdlib `.py`/`.pyc` on disk, in-memory `dist-info`/`tzdata`, `fast-onepack.toml` / `pyproject.toml` config, `init` / `doctor` DX commands, 46 built-in rules, automatic `astral-sh/python-build-standalone` fetching, parallel `zstd` compression, `zstd`-compressed `FOPK` manifests, and a built-in Rust `_fast_onepack` importer (including `--multiprocessing-fork` for `uvicorn --workers N`).

## Supported Python Versions

- **Standard (GIL)**: Python **`3.10`–`3.15`** (`3.10` automatically resolves from PBS fallback tag `20261009` since PBS dropped `3.10` after that release, freezing `abc`/`codecs`/`io` alongside `encodings*` for zero-file boot and falling back to `_VirtualResourceReader` where `importlib.resources.readers` is absent).
- **Free-threaded (no-GIL)**: Python **`3.14t`** and **`3.15t`** (isolated cache dirs and `python3XXt` / `libpython3.XXt` resolution, `--venv` auto-detection via `Py_GIL_DISABLED`, `Py_GIL_DISABLED` `PyModuleDef` ABI layout, and `PyUnstable_Module_SetGIL` keeping `sys._is_gil_enabled() == False`).
- **Embedding ABI & CI matrix (`v0.4.0+`)**: Initializes `3.14+` (incl. `3.14t`/`3.15t`) via opaque PEP 741 `PyInitConfig` (`PyInitConfig_AddModule`, `Py_InitializeFromInitConfig`) and `3.10`–`3.13` via `PyPreConfig`/`PyConfig` (`Py_PreInitialize`, `Py_InitializeFromConfig`) with zero deprecated global init APIs (`Py_SetProgramName`, `Py_SetPythonHome`, `PySys_SetArgvEx`, `Py_UTF8Mode`, `Py_NoSiteFlag`, `Py_NoUserSiteDirectory`, `Py_UnbufferedStdioFlag`). Tested across a **31-job** CI matrix (`rust` incl. `windows-11-arm`, `gui` on `ubuntu-latest`/`ubuntu-24.04-arm`/`windows-latest`/`windows-11-arm`/`macos-latest`, `smoke` on `3.11`–`3.13` incl. macOS Tkinter `.app` bundle smoke tests, `smoke-py-versions` on `3.10`/`3.14`/`3.15`/`3.14t`/`3.15t`, `stub-musl-x64` on `alpine:3.23`, `cross-pack-build` & `cross-pack-run` Windows → Linux x64, plus `cross-pack-musl-build` & `cross-pack-musl-run` Windows → Alpine `3.21`) with **132** Rust unit tests (**121** non-GUI + **11** GUI) covering Windows x64, Windows ARM64 (`aarch64-pc-windows-msvc`), Linux x64/ARM64 (`glibc` & `musl`), and macOS ARM64 (`v0.8.0` is live with **8** platform archives + `SHA256SUMS` — **9** assets total; the next release adds **6** desktop GUI archives for **14** archives + `SHA256SUMS` = **15** assets).

## Workspace Layout

```text
crates/
├── archive/   # FOPK indexed archive (zstd-compressed manifest) + parallel zstd/zlib + SHA-256 cached extraction
├── runtime/   # Auto downloader, SHA256SUMS verifier, cache, and import-aware trimmer for python-build-standalone
├── analyzer/  # Parallel Python import scanner + TOML declarative rules + PE/ELF/Mach-O dep inspector (goblin)
├── stub/      # Embedded-CPython Rust launchers: console (`fast-onepack-stub`) & Windows GUI (`fast-onepack-stubw`)
├── cli/       # `fast-onepack` CLI (`build`, `inspect [--json]`, `runtime`, `cache`, `init`, `doctor [--json]`)
└── gui/       # `fast-onepack-gui` desktop app (`gpui-kit = "1.1.0"`, standalone wrapper around the CLI)
rules/         # 46 embedded rules (GUI, web/cloud, office/PDF, AI/ML, data/CV, DB, crypto, Win32, browser)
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

# Or directory mode (zero first-run extraction; outputs `<app>.exe` + `_internal/{runtime,site,app.fopk}`)
fast-onepack build examples/fastapi_demo/app.py --entry app:app --venv .venv --mode onedir --name demo-api

# Run with multiple uvicorn workers (Windows & Linux spawn-safe via native --multiprocessing-fork)
./dist/demo-api.exe --host 127.0.0.1 --port 8000 --workers 4 --no-access-log

# 4. Cross-compile Windows -> Linux x64 or macOS ARM64 in one command via `uv` (no target venv needed)
fast-onepack build examples/fastapi_demo/app.py --entry app:app \
  --target x86_64-unknown-linux-gnu --python 3.12 \
  --dep fastapi --dep pydantic --dep uvicorn --dep orjson --hidden-import orjson \
  --tar-gz --name xplat-linux

fast-onepack build examples/fastapi_demo/app.py --entry app:app \
  --target aarch64-apple-darwin --python 3.12 \
  --dep fastapi --dep pydantic --dep uvicorn \
  --macos-bundle --tar-gz --name xplat-mac

# 5. Build declaratively from `fast-onepack.toml` (auto-discovered in cwd or entry dir,
#    falling back to `[tool.fast-onepack]` in `pyproject.toml`; supports zero positional args)
cd examples/tkinter_demo && fast-onepack build
fast-onepack build --config examples/tkinter_demo/fast-onepack.toml --profile dev

# 6. Scaffold a commented `fast-onepack.toml` (auto-detects entry, kind, .venv, requirements.txt)
fast-onepack init

# Check host toolchain, cached runtimes/stubs, .venv ABI, and platform tools (optional --json)
fast-onepack doctor
fast-onepack doctor --json

# Inspect archive size breakdown & content hashes (optional --json)
fast-onepack inspect dist/demo-api.exe
fast-onepack inspect --json dist/demo-api.exe

# Build and launch the optional desktop GUI
cargo build -p fast-onepack-gui --release
./target/release/fast-onepack-gui
```

## Desktop GUI (`fast-onepack-gui`)

Optional cross-platform desktop frontend in `crates/gui`, built with `gpui-kit = "1.1.0"` as a thin wrapper invoking the `fast-onepack` CLI (zero `fast-onepack-*`, `zstd-sys`, `ureq`, or `ring` dependencies; **zero CLI/`musl` bloat** — `fast-onepack.exe` stays **`6.24 MiB`** while `fast-onepack-gui.exe` is **`23.04 MiB`** on Windows).

- **Design & layout**: Calm `magpie`-inspired minimal UI defaulting to **Light** theme with instant **Light/Dark** toggle, immersive frameless **`42px`** titlebar (client-side window controls on Windows/Linux, traffic-light inset on macOS), collapsible sidebar, **`zh-CN`/`EN`** switcher, and progressive disclosure (**Advanced Options** / `高级选项` collapsed by default, exposing all `BuildConfig` options under `General`/`Windows`/`Linux`/`macOS` tabs).
- **5 scrollable views**: Full vertical scrolling across **Build**, **Config**, **Inspect** (via `fast-onepack inspect --json`), **Doctor** (via `fast-onepack doctor --json`), and **Settings**, plus presets, live streaming logs with cancel, and persistent recent-build history.
- **Local state**: Persists preferences and up to 20 recent builds to `<data_local>/fast-onepack/gui-settings.json` and `gui-history.json`.
- **Separate release packaging**: `release.yml` excludes `fast-onepack-gui` from CLI/`musl` builds and ships separate 6-platform desktop archives (`fast-onepack-gui-<target>.{zip|tar.gz}` for Windows/Linux-glibc/macOS `x86_64` & `aarch64`), giving **14** archives + `SHA256SUMS` (**15** assets) on the next release.

## One-Command Cross-Platform Packaging (`uv`)

Pack Linux glibc (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`), Linux `musl` / Alpine (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`), or macOS (`aarch64-apple-darwin`) binaries directly from Windows (or vice versa) without pre-building a target virtualenv:

- **Wheel staging via `uv`**: Pass `-r/--requirements <PATH>` and/or `--dep <SPEC>` (mutually exclusive with `--venv`). Wheels are staged with `--only-binary :all: --link-mode=copy` and cached under `<cache>/xplat-site/<sha256-24>/site-packages` keyed on target, Python version/ABI, `--manylinux`, `--index-url`, normalized requirements contents, and deps. For `musl` targets, `uv` uses the target triple directly to pull `musllinux` wheels (`--manylinux` is ignored) and `pydantic_core.libs` is bundled automatically for auditwheel-vendored `libgcc_s-*.so.1`.
- **Linux `musl` / Alpine dynamic stub**: `musl` stubs must be built dynamically (`RUSTFLAGS="-C target-feature=-crt-static"`) so `libloading`/`dlopen` can load `libpython`. `validate_stub_binary` checks for an `ld-musl-` `PT_INTERP` header on `musl` targets, `scan_max_glibc_version` is skipped, and `v0.8.0` ships both `musl` targets built on `alpine:3.23` (**8** archives + `SHA256SUMS`, **9** release assets). Minimal Alpine containers need `apk add --no-cache libgcc` for `libgcc_s.so.1` (linked by Rust `unwind` under `-C target-feature=-crt-static`).
- **Free-threaded (`3.14t`/`3.15t`) wheels**: Because `uv` rejects `--python-version 3.14t`, `fast-onepack` automatically resolves the matching host free-threaded interpreter (checking `--venv` ABI, cached host PBS, `uv python find --no-project`, then auto-fetching host PBS) and passes `--python <compiler_python>` directly.
- **Automatic stub download & `SHA256SUMS` verification**: When no target stub is provided via `--stub-path`/`--stub` (validated with `goblin` format + arch check) or found beside the CLI, `fast-onepack` downloads the release archive for `--stub-version` (default `v<crate-version>`) from GitHub Releases into `<cache>/stubs/{tag}/{target}/`. `SHA256SUMS` verification is strictly enforced on HTTP `200` (live in `v0.8.0` with 8 platform archives + `SHA256SUMS`) and warns-and-proceeds on HTTP `404` (older tags such as `v0.4.1`).
- **POSIX permissions & symlinks on Windows**: Extracting Unix PBS tarballs on non-Unix hosts records `.symlinks.json` / `.modes.json` sidecars (never packed into `FOPK`). Pass `--tar-gz` to emit `<name>.tar.gz` (or `<name>.app.tar.gz`) with `0755`/`0644` modes and symlinks intact; without `--tar-gz`, run `chmod +x` on the target OS.
- **Target-aware analysis & Windows ARM64**: Supports native and release builds for Windows ARM64 (`aarch64-pc-windows-msvc` in `ci.yml` `rust` and `release.yml`), rules declare optional `target_os` (e.g. `pywin32.toml` is `["windows"]`), `.pth` dedup follows `target_os`, extensionless ELF/Mach-O helper binaries are detected by header magic, and `@rpath/` / `@loader_path/` / `@executable_path/` prefixes are normalized in native dependency checks. `--verify` is skipped with a warning when `target != host`.

Verified cross-pack results (Windows 11 x64 host → target, `examples/fastapi_demo/app.py`):

| Target | Command / Mode | Build | Size | Verification |
|---|---|---:|---:|---|
| `x86_64-unknown-linux-gnu` | Python `3.12`, `--dep fastapi --dep pydantic --dep uvicorn --dep orjson --tar-gz` | `28.13s` cold / **`1.66s`** cached (`--hidden-import orjson`) | `20.94 MiB` (`20.12 MiB` `.tar.gz`) | ELF `EM_X86_64`, `861` entries, `0` sidecars, `glibc max: GLIBC_2.14`, `0o755` tar mode, `pywin32` absent, `orjson` & `pydantic_core` `.so` executable; **live CI `cross-pack-run` passed** (`50580828970`, **22/22**: `test -x`, `[fast-onepack-verify] ok: asgi app:app`, `/health` OK) |
| `x86_64-unknown-linux-musl` | Python `3.12`, `--dep fastapi --dep pydantic --dep uvicorn --dep orjson --tar-gz` | CI `33s` (`cross-pack-musl-build`) | — | Dynamic `ld-musl-x86_64.so.1` stub (`alpine:3.23`) + `musllinux` wheels + `pydantic_core.libs`; **live CI `cross-pack-musl-run` passed on `alpine:3.21`** (`50585965218`, **26/26**: `apk add --no-cache curl libgcc`, `test -x`, `[fast-onepack-verify] ok: asgi app:app`, `GET /health` & `POST /items` `200 OK`) |
| `aarch64-apple-darwin` | Python `3.12`, `--dep fastapi --dep pydantic --dep uvicorn --macos-bundle --tar-gz` | `23.54s` | `15.65 MiB` `.app` (`14.96 MiB` `.app.tar.gz`) | Mach-O `CPU_TYPE_ARM64`, `853` entries, `0` sidecars, `pywin32` absent, `.app.tar.gz` modes `0o755` (`Contents/MacOS/xplat-mac`) / `0o644` (`Info.plist`) |

## Project Configuration (`fast-onepack.toml` / `pyproject.toml`)

`fast-onepack build` reads declarative TOML settings from `--config <PATH>`, or auto-discovers `fast-onepack.toml` (in the current directory, then the entry file's parent directory) before falling back to `[tool.fast-onepack]` in `pyproject.toml`.

- All `BuildArgs` options are supported (including aliases `site_dir`, `src`, `hidden_import`, `include_package`, `exclude`, `rules`, `copyright`, `extra_bin`, `requirement`, `dep`); unknown keys are rejected.
- Cross-platform TOML keys: `requirements` (relative to config dir), `dependencies`, `index_url`, `manylinux` (default `"2_28"`), `stub_version` (default `"v<version>"`), and `tar_gz`. `venv` cannot be combined with `requirements` or `dependencies`.
- Optional `[profiles.<name>]` (or `[tool.fast-onepack.profiles.<name>]`) tables override base values when selected via `--profile <NAME>`.
- Relative paths in config (`entry_file`, `venv`, `out_dir`, `icon`, `splash`, `extra_bins`, `rule_files`, `runtime_tarball`, `stub_path`, `extra_site_dirs`, `extra_src_dirs`, and `add_data` SRC) resolve relative to the config file's parent directory; CLI paths remain relative to cwd.
- Explicit CLI flags always override config values without defaults clobbering config settings, and `entry_file` may be omitted on the CLI when set in config.
- See [examples/tkinter_demo/fast-onepack.toml](examples/tkinter_demo/fast-onepack.toml) for a sample config with a `[profiles.dev]` override.

## Built-in Library Support

- **Rules (46 built-in)**: `tkinter`, `customtkinter`, `pyside6`, `pyqt6`, `pillow`, `requests`, `certifi`, `numpy`, `pandas`, `scipy`, `matplotlib`, `opencv` (`cv2`), `boto3`, `flask`, `django`, `sqlalchemy`, `psycopg`, `asyncpg`, `greenlet`, `tzdata`, `cryptography`, `pywin32`, `fastapi`, `starlette`, `pydantic`, `uvicorn`, `anyio`, `httptools`, `fast_logd`, `fast_gmssld`, **Wave 3A**: `openpyxl`, `lxml`, `python-docx`, `pymupdf`, `onnxruntime`, `tokenizers`, `tiktoken`, `scikit-learn`, `pywebview`/`pywebview_win` (`target_os = ["windows"]`), `celery`, `gunicorn` (`target_os = ["linux", "macos"]`), and `pyarrow` (also strips `.map`/`.pdb` dev artifacts while preserving `cffi/*.h`), plus **Wave 3B**: `streamlit`, `torch` (CPU; strips `.lib` import libraries globally for `-102.50 MiB` raw inside `torch/lib/`, bundles `vcruntime140_threads.dll`/`msvcp140_atomic_wait.dll`, marks `wintrust.dll`/`imagehlp.dll` as Windows system DLLs, and keeps 9 `install_config_module` config `.py` files via `include_source_assets`), and `playwright` (`driver/node.exe` + `cli.js`, trims `types/` & `__pyinstaller/`). Verified Windows `onefile --verify` smoke builds (zero extra dep flags):
  - **Wave 3A**: `eco3a-office-ai.exe` (`openpyxl`, `lxml`, `python-docx`, `pymupdf`, `tokenizers`, `tiktoken`, `onnxruntime`) **`102.90 MiB`** in **`3.48s`** internal (`4.78s` wall incl. `--verify`, `842.1 ms` direct run); `eco3a-ml-web.exe` (`scikit-learn`, `pyarrow`, `celery`, `pywebview`) **`89.89 MiB`** in **`6.11s`** internal (`8.77s` wall incl. `--verify`, `1,600.7 ms` direct run).
  - **Wave 3B** (CPython `3.12`): `wave3b-playwright.exe` (`playwright==1.66.1`, `greenlet==3.5.6`) **`47.24 MiB`** in **`1.07s`** internal (`2.07s` wall incl. `--verify`, cold `561.9 ms` / warm **`165.0 ms`**); `wave3b-streamlit.exe` (`streamlit==1.68.0`, Starlette + Uvicorn + `websockets` + `altair` + `pydeck` + `jsonschema`) **`76.07 MiB`** in **`5.64s`** internal (`7.43s` wall incl. `--verify`, cold `899.7 ms` / warm **`588.4 ms`**); `wave3b-torch.exe` (`torch==2.16.0+cpu`) **`123.69 MiB`** in **`14.75s`** internal (`18.94s` wall incl. `--verify`, cold `2,644.4 ms` / warm **`1,814.5 ms`**, zero `.lib` files, zero false `wintrust.dll`/`imagehlp.dll` warnings).
  - **Runtime notes**: `playwright`'s `_impl/transport.py` defaults `PLAYWRIGHT_BROWSERS_PATH=0` whenever `sys.frozen` is `True` — set `PLAYWRIGHT_BROWSERS_PATH` explicitly at runtime to use the system browser cache (`%LOCALAPPDATA%\ms-playwright` / `~/.cache/ms-playwright`). For eager-only `torch` apps (no `torch.compile`/`fx` symbolic deps), pass repeatable `--exclude sympy --exclude networkx --exclude jinja2 --exclude fsspec --exclude filelock --exclude mpmath` (`123.69 MiB` → **`113.90 MiB`**, `-9.79 MiB`, `2,596` vs `3,627` bytecode modules, internal `11.95s`).
- **Native sibling `*.libs/` directories & source assets**: Rules support `include_libs_dirs` (case-insensitive matching), bundling delvewheel/auditwheel directories such as `numpy.libs/`, `pandas.libs/`, `scipy.libs/`, `pillow.libs/`, `cryptography.libs/`, `opencv_*python*.libs/`, `psycopg_binary.libs/`, and `pydantic_core.libs/` alongside package data while trimming test/header/dev assets. Rules also support `include_source_assets` to keep required `.py` loader configs on disk (e.g. `cv2/config.py`, `cv2/config-*.py`), paired with a `sys.OpenCV_LOADER` guard in `FastOnepackFinder.find_spec` so `cv2` loads its native extension cleanly.
- **Compact `FOPK` manifests, generic `.pth`, and startup path**: Manifest JSON is `zstd`-compressed (`FOPK\x01\x01\x00\x00`, backward-compatible with legacy uncompressed `FOPK\x01\x00\x00\x00`), shrinking manifest bytes by **86.2%–89.7%** on current bundles. Site directories are scanned via a generic `.pth` parser (skips blanks, `#` comments, executable `import` lines, absolute paths, and `..` escapes; deduplicates relative dirs). Startup avoids pre-app `json` imports and full manifest round-trips (exposing entry metadata via `_fast_onepack.entry_info()`), reuses a single `zstd` `Decompressor` across frozen bootstrap and imports, and derives Windows `add_dll_directory` targets from manifest `.dll` entries instead of walking `site/`.
- **`importlib.resources` & virtual metadata/tzdata**: By default (`virtual_data = true`), `*.dist-info/` and `tzdata/` files are packed inside `FOPK` as `virtual_data` entries and served in-memory via `_fast_onepack.read_data` (`importlib.metadata` and `importlib.resources.files()` / `zoneinfo`) with zero disk extraction in both `--onefile` and `--onedir` (e.g. on `nuitka-fastapi-bench`: `onedir` drops from `930` to **`75` files**, and `onefile` `site-cache` extracts **`45` files**). Native libraries, `certifi/cacert.pem`, and `--add-data` files stay on disk so C APIs like `certifi.where()` keep working via `FileReader` / mixed disk fallback.
- **Consolidated `--mode onedir` layout**: Writes `<app>.exe` (and any `--extra-bin`) alongside `_internal/{runtime,site,app.fopk}` (`Contents/MacOS/_internal/` on macOS `.app` bundles), while the stub remains backward-compatible with the legacy flat `exe_dir/{runtime,site,app.fopk}` layout when `_internal/app.fopk` is absent.

## Key Flags

- `fast-onepack init [PATH] [--entry <PATH>] [--name <NAME>] [--kind <script|asgi|gui>] [--force]`: Scaffold a commented `fast-onepack.toml` strictly matching config schema (auto-detects entrypoint, `asgi`/`gui`/`script` kind, sanitized dir name, `.venv`, `requirements.txt`, and `pyproject.toml`; refuses overwrite without `--force`).
- `fast-onepack doctor [--json] [--target <TRIPLE>]`: Local environment check (`[ok]` / `[warn]` / `[info]` / `[miss]` or JSON via `--json`) covering CLI version, host/target triple support, cache root, cached PBS runtimes & stubs, `uv`, `.venv` Python version/ABI, and host toolchain (`signtool.exe` / VC++ redist DLLs on Windows; `appimagetool` / `docker` / `ldd` on Linux; `codesign` / `xcrun` / `hdiutil` on macOS).
- `fast-onepack inspect <PATH> [--json]`: Inspect archive size breakdown, entry kinds, and content hashes (structured JSON via `--json`, consumed by `fast-onepack-gui`).
- `--config PATH`: Explicit path to `fast-onepack.toml` or `pyproject.toml` (`[tool.fast-onepack]`).
- `--profile NAME`: Select a `[profiles.<name>]` override table from the active config file.
- `--windowed` (aliases `--noconsole`, `--gui`): Uses `fast-onepack-stubw.exe` (PE GUI subsystem, no console window) on Windows and installs safe no-op `stdout`/`stderr` writers when streams are detached.
- `--console`: Explicitly force console subsystem (mutually exclusive with `--windowed`).
- `--icon PATH`: Embed `.ico` into Windows PE resources (`RT_ICON` / `RT_GROUP_ICON`) or copy `.icns` into macOS `.app/Contents/Resources/`.
- `--splash PATH`: Show a centered borderless Windows startup splash image (`.bmp`/`.png`/`.jpg` via built-in Win32 + GDI+) while Python initializes; call `_fast_onepack.close_splash()` when ready (auto-closes on exit, skipped in `--multiprocessing-fork` workers).
- `--file-version`, `--product-version`, `--file-description`, `--company-name`, `--product-name`, `--copyright`: Embed Windows `VS_VERSIONINFO` metadata and populate macOS `Info.plist` version strings.
- `--uac-admin` / `--dpi-aware <per-monitor-v2|system|unaware>`: Embed a Windows `RT_MANIFEST` (type `24`, id `1`) before appending `FOPK`, setting `requireAdministrator` / `asInvoker` and `dpiAware` / `dpiAwareness`.
- `--sign-pfx PATH` / `--sign-thumbprint SHA1` / `--sign-timestamp URL` / `--sign-password-env NAME` / `--signtool PATH`: Authenticode-sign generated Windows executables via `signtool.exe` (`/fd sha256`, optional RFC 3161 `/tr` + `/td sha256`, PFX password read from env var defaulting to `FAST_ONEPACK_PFX_PASSWORD` and redacted from errors; Windows host required). The `FOPK` reader (`ArchiveReader`) is Authenticode-safe and locates the archive footer before trailing PE32/PE32+ `WIN_CERTIFICATE` tables (with `0..=7` zero-padding bytes).
- `--deb` / `--desktop-categories` / `--desktop-comment` / `--deb-maintainer` / `--deb-depends`: Pure-Rust cross-platform Debian `.deb` generator (GNU `ar` + `control.tar.gz` + `data.tar.gz`) for Linux targets — works directly from Windows/macOS with `0755`/`0644` modes, `onedir` `/opt/<pkg>/` + `/usr/bin/<pkg>` symlink layout, and optional FreeDesktop `.desktop` + PNG icon (warns on `musl` targets to ensure `musl` is installed via `apt install musl`).
- `--appimage` / `--appimagetool`: Linux-host `AppImage` wrapper reusing the `.desktop` generator with a 1×1 transparent PNG fallback icon (`.DirIcon -> {pkg}.png`, `AppRun` `0o755`, invokes `appimagetool --no-appstream`). Note: `.rpm` packaging remains deferred to avoid `rpmbuild`'s `strip` destroying appended `FOPK` overlays.
- `--macos-bundle` / `--bundle-id`: Generate a macOS `.app` bundle (auto-enabled on macOS targets with `--windowed`; verified by macOS Tkinter `.app` CI smoke tests on Python `3.11`–`3.13`).
- `--codesign ID` / `--entitlements PATH` / `--notarize-profile NAME` / `--dmg`: Sign, notarize/staple (`xcrun notarytool` + `stapler`), and package macOS `.app` bundles into compressed UDZO `.dmg` images on macOS hosts (use `--mode onedir --macos-bundle` for `--codesign`; raw `onefile` Mach-O overlays are rejected; `--options runtime` is added for non-ad-hoc identities).
- `--add-data SRC=DEST`: Repeatable flag to bundle extra data files or directories into `site/` (accessible via `Path(__file__).resolve().parent / "DEST"`).
- `--entry-kind`: Auto-detected (`asgi` if `--entry` contains `:`, otherwise `script`). Can still be forced to `asgi`, `script`, or `module`.
- `--keep-all-stdlib`: Disable import-graph stdlib `.pyc` pruning and granular native/GUI library pruning (`sqlite3`, `xml`/`pyexpat`, `tkinter`/Tcl/Tk, `tix8.4.3`, `OpenSSL`/`_hashlib`, `unicodedata`, `_decimal`, `_lzma`/`_bz2`, `_ctypes`/`libffi`).
- `--keep-tix`: Retain Tcl `tix8.4.3` widgets when bundling `tkinter` (pruned by default; removes the last stray `.py` `WmDefault.py` in Tkinter `onedir`).
- `--small`: Optimize output for smallest size (defaults `--zstd-level` to `19` when omitted; explicit `--zstd-level` overrides it; reuses TLS compressors so a `nuitka-fastapi-bench` `--small` build peaks at **`158.32 MiB`** self working set).
- `--keep-all-qt`: Disable on-demand `goblin` dependency-closure pruning of `PySide6` / `PyQt6`.
- `--keep-translations`: Retain Qt `translations/*.qm` files when pruning `PySide6` / `PyQt6`.
- `--keep-opengl-sw`: Retain software OpenGL fallback (`opengl32sw.dll`) when pruning `PySide6` / `PyQt6`.
- `--no-virtual-data` (config `virtual_data = false`): Extract `*.dist-info/` and `tzdata/` files to disk instead of packing them in-memory as `virtual_data` archive entries (virtual data is enabled by default).
- `--no-bundle-vcredist` (config `bundle_vcredist = false`): Disable automatic fallback bundling of missing MSVC++ redistributable DLLs (`msvcp140*.dll`, `vcruntime140_threads.dll`, `concrt140.dll`, etc.) on Windows targets (enabled by default; skips DLLs already present in runtime/assets, searches `site-packages` subdirs then host `System32` when `target == host`).
- `--verify` (config `verify = true`): Run a post-build self-check executing the built binary with `FAST_ONEPACK_VERIFY=1` against a temporary `FAST_ONEPACK_CACHE_DIR` (30s timeout, splash skipped), requiring both exit code `0` and a stdout line starting with `[fast-onepack-verify] ok:` to confirm entrypoint import and ASGI attribute resolution without starting uvicorn or GUI event loops; skipped on cross-target builds.
- **Linux `GLIBC` compatibility check**: On Linux targets, `fast-onepack build` automatically scans native `.so` assets' `SHT_GNU_VERNEED` entries for the highest required `GLIBC_X.Y(.Z)` version and warns when it exceeds `GLIBC_2.28` (RHEL 8/CentOS 8/Debian 10 baseline).
- `--extra-bin PATH`: Copy companion executables beside the output binary.
- `-r, --requirements PATH` / `--dep SPEC`: Repeatable dependency inputs staged for the target via `uv pip install --only-binary :all:` (mutually exclusive with `--venv`).
- `--index-url URL`: Custom PyPI index URL forwarded to `uv pip install --index-url`.
- `--manylinux TAG`: Manylinux tag version for Linux wheel selection (default: `2_28`, e.g. `2_17` or `2_28`).
- `--stub-path PATH` (alias `--stub`): Custom target stub executable (validated for format and CPU arch via `goblin`).
- `--stub-version TAG`: GitHub Releases tag used when auto-downloading target stub archives (default: `v<crate-version>`).
- `--tar-gz`: Emit `<name>.tar.gz` (or `<name>.app.tar.gz`) preserving POSIX `0755`/`0644` permissions and symlinks.

## Benchmarks (Windows 11 x64)

Measured on Windows 11 x64 with Python 3.12.10 venv / PBS `3.12.16+20261215` (cached), PyInstaller `6.22.3`, and PySide6 `6.12.1`:

| App / Mode | Tool | Clean Build | 1-line Inc | Size (MiB) | Cold (ms) | Warm Median (ms) | Onedir Strays (`py`/`pyc`/`zip`, total) |
|---|---|---:|---:|---:|---:|---:|---:|
| Tkinter `onefile` | PyInstaller | 9.26s | 7.66s | 10.57 | 2116.3 | 2063.1 | — |
| Tkinter `onefile` | **fast-onepack** | **0.50s** | **0.39s** | 14.59 | **1144.1** | **1069.6** | — |
| Tkinter `onedir` | PyInstaller | 5.72s | 7.01s | 26.80 | 1108.1 | **1017.3** | 0 / 0 / 1 (981) |
| Tkinter `onedir` | **fast-onepack** | **1.55s** | **2.49s** | 32.76 | **1024.3** | 1023.6 | 1* / 0 / 0 (1290) |
| PySide6 `onefile` | PyInstaller | 81.26s | — | 35.96 | 2057.0 | 2034.4 | — |
| PySide6 `onefile` | **fast-onepack** (slimmed) | **0.68s** | — | **31.61** | **1242.7** | **1120.4** | — |
| PySide6 `onedir` | PyInstaller | 57.00s | — | 94.16 | 1205.2 | 1015.3 | 0 / 0 / 1 (197) |
| PySide6 `onedir` | **fast-onepack** (slimmed) | **1.40s** | — | **77.22** | **1036.8** | **1013.5** | **0 / 0 / 0 (89)** |

- `*` The single `.py` in Tkinter `onedir` is CPython's own `runtime/tcl/tix8.4.3/pref/WmDefault.py` (0 in app/`site/`). PySide6 `fast-onepack` kept 31 / pruned 2140 files (`platform="windows"`, `qt_plugin_path_set=true`).
- Key deltas: Tkinter `onefile` build **18.5x** faster (inc **19.6x**), warm startup **1.93x** faster; PySide6 `onefile` build **119.5x** faster, **-12.1%** smaller, warm startup **1.82x** faster; PySide6 `onedir` build **40.7x** faster, **-18.0%** smaller, 108 fewer files.

### Import-Closure Stdlib & Native-Ext Pruning (Before → After)

Prunes unused stdlib `.pyc` bytecode (keeping boot modules, all `encodings.*`, and `stringprep`/`unicodedata` via `encodings.idna`), drops unused optional native/GUI libraries (`OpenSSL`/`_ssl`/`_hashlib`, `_decimal`, `_lzma`/`_bz2`, `_ctypes`/`libffi`, `sqlite3`, `xml`/`pyexpat`, `tcl/tix8.4.3`), and omits default `false` bools in manifest JSON (`--keep-all-stdlib` disables pruning; `--keep-tix` restores `tix8.4.3`; `--small` uses zstd level 19):

| App / Mode | v0.1.0 Baseline | Default (zstd=3) | `--small` (zstd=19) | Stdlib Kept | Build (def / small) |
|---|---:|---:|---:|---:|---:|
| Tkinter `onefile` | 14.60 MiB | **8.50 MiB** (-41.8%) | **7.35 MiB** (-49.7%) | 222 / 529 | 0.20s / 1.85s |
| Tkinter `onedir` | 32.76 MiB (`1/0/0`) | **18.78 MiB** (**`0/0/0`**) | — | 222 / 529 | 1.01s |
| PySide6 `onefile` | 31.61 MiB | **26.44 MiB** (-16.4%) | **22.13 MiB** (-30.0%) | 256 / 515 | 0.43s / 4.05s |
| FastAPI `onefile` | 15.26 MiB | **13.54 MiB** (-11.2%) | **11.65 MiB** (-23.6%) | 344 / 515 | 1.26s / 3.21s |

### Compact `FOPK` Manifest & `virtual_data` Layout (Windows 11 x64, Python 3.12.16)

Measured on rebuilt binaries with `FOPK\x01\x01\x00\x00` (`zstd`-compressed manifest), `virtual_data = true`, and consolidated `_internal/` `onedir` layout:

| Bundle | Mode | Size | Build | Manifest (raw → packed) | `onedir` Files |
|---|---|---:|---:|---:|---:|
| `tk-demo.exe` | `onefile --windowed --small` | **7.26 MiB** | 2.37s | `186,102 B` → `19,144 B` (-89.7%) | — |
| `tk-demo-dir` | `onedir --windowed` | **18.81 MiB** | 1.04s | `45,582 B` → `6,098 B` (-86.6%) | 1,038 (`_internal/`) |
| `demo-api.exe` | `onefile --small` | **11.59 MiB** | 4.41s | `163,041 B` → `17,800 B` (-89.1%) | — |
| `demo-api-dir` | `onedir` | **29.23 MiB** | 1.42s | `159,600 B` → `22,084 B` (-86.2%) | **26** (`_internal/`) |
| `nuitka-bench.exe` | `onefile --small` | **29.03 MiB** | 15.30s | `505,244 B` → `52,129 B` (-89.7%) | — (`site-cache`: **45** files, `801` virtual) |
| `nuitka-bench-dir` | `onedir` | **68.02 MiB** | 5.17s | `494,274 B` → `65,982 B` (-86.7%) | **75** (vs `930` flat pre-`virtual_data`) |

### Core Library Smoke Test (`libs-smoke.exe`)

Bundled `pillow` `13.0.0`, `numpy` `2.5.5`, `cryptography` `51.0.1`, `certifi` `2026.11.20`, and `requests` `2.34.2` (`urllib3` `2.8.1`, `charset_normalizer` `3.5.3`, `idna` `3.22`) into one Windows `onefile` binary:

- **Build & size**: `2.24s` wall (`2.17s` internal: runtime `0.09s`, analyze `0.08s`, compile `1.67s`, pack `0.33s`), **30.38 MiB** (`31,860,188 B`).
- **Triggered rules**: `certifi, cryptography, numpy, pillow, requests` (1120 archive entries; runtime 6.04 MiB, native 16.01 MiB, data 0.33 MiB, bytecode 7.02 MiB packed; stub offset `760320 B`).
- **Checks (`exit=0`)**: Pillow PNG/JPEG round-trip, `numpy` `np.dot` + `np.linalg.svd` via `numpy.libs/` DLLs (`max err 7.55e-15`), `cryptography` Fernet + SHA256 + EC X509, `certifi.where()` resolving `cacert.pem` (`223,646 B`) via `importlib.resources` with `ssl_ctx_ok=true` and `local_http_ok=true`.
- **Startup**: first run post-rebuild `1701.2 ms` (reusing `extract_hash=2e862daad87fab5c`), warm median `972.4 ms`.

## License

MIT — see [LICENSE](LICENSE).
