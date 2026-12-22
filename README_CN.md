# fast-onepack

[English](README.md) | **简体中文**

面向 **Windows、Linux 与 macOS** 的 Rust 高性能通用 Python 打包器，覆盖 **桌面 GUI（Tkinter / CustomTkinter / PySide6 / PyQt6）**、**Web 与云后端（FastAPI / Flask / Django / boto3 / SQLAlchemy / psycopg / asyncpg）**、**数据科学/图像（NumPy / pandas / SciPy / Matplotlib / OpenCV / Pillow）** 以及 **脚本/CLI**。基于进程内嵌 `libpython`（`3.14+` 使用 `PyInitConfig`，`3.10`–`3.13` 使用 `PyPreConfig`/`PyConfig`）、零 `python.exe`/零 `python3XX.zip`/业务与标准库零 `.py`/`.pyc` 落盘、`dist-info`/`tzdata` 内存直读、46 条内置规则、`fast-onepack.toml` 配置、`init` / `doctor` 诊断命令、并行 `zstd` 压缩、`zstd` 压缩 `FOPK` 清单与 `astral-sh/python-build-standalone` 自动拉取。

## 核心设计（Level 2 进程内嵌架构）

- **零 Python→C 编译后端**：跳过 `gcc`/`cl.exe`/LTO 慢编译，聚焦极速静态分析、依赖收集与并行打包。
- **双启动器支持（控制台 + Windows GUI 无黑窗）**：
  - `fast-onepack-stub`（控制台子系统）与 `fast-onepack-stubw.exe`（Windows `windows_subsystem = "windows"`，通过 `--windowed` 启用，无控制台弹窗，分离模式下自动兜底空 `stdout`/`stderr`）；
  - 启动器通过 `libloading` 动态加载 `python3XX(t).dll` / `libpython3.XX(t).so` / `libpython3.XX(t).dylib`，支持 Python **`3.10`–`3.15`** 与无 GIL **`3.14t`/`3.15t`**（适配 `3.10`/`3.11–3.12`/`3.13+` 的 `struct _frozen` 布局；`3.10` 自动使用 PBS 回退标签 `20261009` 并额外冻结 `abc`/`codecs`/`io`；`3.14t`/`3.15t` 通过独立缓存、`Py_GIL_DISABLED` `PyModuleDef` 布局及 `PyUnstable_Module_SetGIL` 保持 GIL 关闭，且 `--venv` 会自动识别 `Py_GIL_DISABLED`）；`3.14+`（含无 GIL）采用不透明 PEP 741 `PyInitConfig` 初始化，`3.10`–`3.13` 采用 `PyPreConfig`/`PyConfig`，完全移除 7 个已弃用全局初始化 API（`Py_SetProgramName`、`Py_SetPythonHome`、`PySys_SetArgvEx`、`Py_UTF8Mode`、`Py_NoSiteFlag`、`Py_NoUserSiteDirectory`、`Py_UnbufferedStdioFlag`），并由 **31 项** CI 矩阵（`rust` 含 `windows-11-arm`、`gui` 覆盖 `ubuntu-latest`/`ubuntu-24.04-arm`/`windows-latest`/`windows-11-arm`/`macos-latest`、`smoke` 含 macOS Python `3.11`–`3.13` Tkinter `.app` 冒烟测试、`smoke-py-versions`、`stub-musl-x64` `alpine:3.23`、`cross-pack-build`/`cross-pack-run` Windows → Linux x64 以及 `cross-pack-musl-build`/`cross-pack-musl-run` Windows → Alpine `3.21`）与 **132** 个 Rust 单元测试（**121** 非 GUI + **11** GUI）覆盖（`v0.8.0` 已发布 **8** 个平台归档 + `SHA256SUMS`，共 **9** 个资产；下个版本将新增 **6** 个桌面 GUI 归档，共 **14** 个归档 + `SHA256SUMS` = **15** 个资产）；任务管理器与 `ps` 中主进程及 Worker 进程名均为应用本身。
- **零 `python3XX.zip`、零 `sitecustomize`、业务与标准库零 `.py`/`.pyc` 落盘**：
  - 所有标准库、依赖及业务 `.pyc` 字节码统一以 **`zstd`** 压缩保存在 `FOPK` 归档内，且 `FOPK` 清单 JSON 本身采用 `zstd` 压缩（`FOPK\x01\x01\x00\x00`，向后兼容旧版未压缩 `FOPK\x01\x00\x00\x00`，实测清单体积缩小 **86.2%–89.7%**）；
  - 启动前从 `FOPK` 解压 `encodings*` 注入 `PyImport_FrozenModules` 完成解释器冷启，并通过 `PyInitConfig_AddModule`（`3.14+`）/ `PyImport_AppendInittab`（`3.10`–`3.13`）注册纯 Rust 内置模块 `_fast_onepack` 在内存中直接解压加载（支持 PEP 420 命名空间包与混合 `.pyd`/`.so` 包）。启动路径不再预导入 `json` 或往返序列化完整清单（通过 `_fast_onepack.entry_info()` 直接读取入口元数据），复用单个 `zstd` `Decompressor`，并在 Windows 上基于清单 `.dll` 条目直接注册 `add_dll_directory`（替代每次热启 `os.walk(site/)`）。
- **按需裁剪运行时 + GUI 自动配置**：
  - 自动匹配目标平台与 Python 版本，校验 `SHA256SUMS` 并本地缓存；基于导入依赖闭包按需裁剪标准库 `.pyc`（保留启动依赖、全部 `encodings.*` 及 `stringprep`/`unicodedata`）与可选原生/GUI 库（`OpenSSL`/`_ssl`/`_hashlib`、`_decimal`、`_lzma`/`_bz2`、`_ctypes`/`libffi`、`sqlite3`、`xml`/`pyexpat`、`tcl/tix8.4.3`），并省略清单 JSON 中的默认 `false` 布尔字段；
  - 检测到 `tkinter` / `_tkinter` / `turtle` / `customtkinter` 时自动保留 `tcl/`、`tk`、`_tkinter` 与 `Lib/tkinter` 并使用独立的 `-tk` 字节码缓存，启动时自动设置 `TCL_LIBRARY`、`TK_LIBRARY`；
  - 检测到 `PySide6` / `PyQt6` 时自动收集完整包与插件，并在启动时自动配置 `QT_PLUGIN_PATH`、`QML2_IMPORT_PATH` 与 Windows DLL 搜索路径。
- **多进程与声明式规则**：原生接管 `--multiprocessing-fork`（`uvicorn --workers N`）；使用通用 `.pth` 解析器扫描 `site-packages`（跳过空行、`#` 注释、可执行 `import` 行、绝对路径与 `..` 越界并去重）；内置 **46** 条 TOML 规则（原 30 条：`tkinter`、`customtkinter`、`pyside6`、`pyqt6`、`pillow`、`requests`、`certifi`、`numpy`、`pandas`、`scipy`、`matplotlib`、`opencv`/`cv2`、`boto3`、`flask`、`django`、`sqlalchemy`、`psycopg`、`asyncpg`、`greenlet`、`tzdata`、`cryptography`、`pywin32`、`fastapi`、`starlette`、`pydantic`、`uvicorn`、`anyio`、`httptools`、`fast_logd`、`fast_gmssld`；**Wave 3A 新增 13 条**：`openpyxl`、`lxml`、`python-docx`、`pymupdf`、`onnxruntime`、`tokenizers`、`tiktoken`、`scikit-learn`、`pywebview`/`pywebview_win`（`target_os = ["windows"]`）、`celery`、`gunicorn`（`target_os = ["linux", "macos"]`）、`pyarrow`，并自动剔除 `.map`/`.pdb` 调试文件且保留 `cffi/*.h`；**Wave 3B 新增 3 条**：`streamlit`、`torch`（CPU，全局剔除 `.lib` 导入库以在 `torch/lib/` 节省 `-102.50 MiB` 原始体积，自动补齐 `vcruntime140_threads.dll`/`msvcp140_atomic_wait.dll`，将 `wintrust.dll`/`imagehlp.dll` 纳入 Windows 系统 DLL，并通过 `include_source_assets` 保留 9 个调用 `install_config_module` 的配置 `.py`）与 `playwright`（保留 `driver/node.exe` + `cli.js`，裁剪 `types/` 与 `__pyinstaller/`））；Windows `onefile --verify` 零额外依赖参数实测：**Wave 3A** `eco3a-office-ai.exe` **`102.90 MiB`** / 内部 **`3.48s`**、`eco3a-ml-web.exe` **`89.89 MiB`** / 内部 **`6.11s`**；**Wave 3B**（CPython `3.12`）：`wave3b-playwright.exe`（`playwright==1.66.1`、`greenlet==3.5.6`）**`47.24 MiB`** / 内部 **`1.07s`**（含 `--verify` 墙钟 `2.07s`，冷启 `561.9 ms` / 热启 **`165.0 ms`**）；`wave3b-streamlit.exe`（`streamlit==1.68.0`）**`76.07 MiB`** / 内部 **`5.64s`**（含 `--verify` 墙钟 `7.43s`，冷启 `899.7 ms` / 热启 **`588.4 ms`**）；`wave3b-torch.exe`（`torch==2.16.0+cpu`）**`123.69 MiB`** / 内部 **`14.75s`**（含 `--verify` 墙钟 `18.94s`，冷启 `2,644.4 ms` / 热启 **`1,814.5 ms`**，零 `.lib` 文件、零误报 `wintrust.dll`/`imagehlp.dll` 告警）。注意：`playwright` 在 `sys.frozen` 为 `True` 时会默认设置 `PLAYWRIGHT_BROWSERS_PATH=0`，如需复用系统浏览器缓存请显式设置 `PLAYWRIGHT_BROWSERS_PATH`；仅需 eager 模式的 `torch` 应用可重复传入 `--exclude sympy --exclude networkx --exclude jinja2 --exclude fsspec --exclude filelock --exclude mpmath`（体积由 `123.69 MiB` 降至 **`113.90 MiB`**，`-9.79 MiB`，字节码 `3,627` → `2,596`，内部 `11.95s`）。支持 `include_libs_dirs` 自动收集 `numpy.libs/`、`pandas.libs/`、`scipy.libs/`、`pillow.libs/`、`cryptography.libs/`、`opencv_*python*.libs/`、`psycopg_binary.libs/`、`pydantic_core.libs/` 等同级原生库目录（大小写不敏感匹配）；支持 `include_source_assets` 按需将加载器直读的 `.py` 配置保留在磁盘（如 `cv2/config.py`、`cv2/config-*.py`），并配合 `FastOnepackFinder.find_spec` 的 `sys.OpenCV_LOADER` 保护支持 `cv2` 原生扩展重入加载；默认启用内存虚拟数据（`virtual_data = true`），将 `*.dist-info/` 与 `tzdata/` 打包进 `FOPK`（`virtual_data` 条目）并通过 `_fast_onepack.read_data` 内存直读（`importlib.metadata` / `importlib.resources.files()` / `zoneinfo` 在 `--onefile` 与 `--onedir` 下均零落盘；例如 `nuitka-fastapi-bench` 的 `onedir` 文件数由 `930` 降至 **`75`**，`onefile` `site-cache` 仅提取 **`45`** 个文件）；原生库、`certifi/cacert.pem` 与 `--add-data` 保持落盘并通过 `FileReader` / 混合回退正常解析。
- **紧凑 `--mode onedir` 目录布局**：输出 `<app>.exe`（及 `--extra-bin`）与 `_internal/{runtime,site,app.fopk}`（macOS `.app` 位于 `Contents/MacOS/_internal/`）；当不存在 `_internal/app.fopk` 时，启动器仍向后兼容旧版平铺 `exe_dir/{runtime,site,app.fopk}` 布局。
- **声明式项目配置文件（`fast-onepack.toml` / `pyproject.toml`）**：支持 `--config <PATH>` 与 `--profile <NAME>`，省略 `--config` 时按顺序自动发现 `cwd/fast-onepack.toml` → `entry_dir/fast-onepack.toml` → `cwd/pyproject.toml`（仅含 `[tool.fast-onepack]`）→ `entry_dir/pyproject.toml`；支持所有 `BuildArgs` 字段（含 `site_dir`/`src`/`hidden_import`/`include_package`/`exclude`/`rules`/`copyright`/`extra_bin`/`requirement`/`dep` 别名）并拒绝未知键；跨平台 TOML 键包括 `requirements`（相对配置文件目录解析）、`dependencies`、`index_url`、`manylinux`（默认 `"2_28"`）、`stub_version`（默认 `"v<version>"`）与 `tar_gz`，且 `venv` 与 `requirements`/`dependencies` 互斥；配置内相对路径（含 `add_data` 的 SRC）按配置文件目录解析；CLI 参数始终优先且默认参数不会覆盖配置，配置已指定 `entry_file` 时可零位置参数直接执行 `fast-onepack build`。示例见 [examples/tkinter_demo/fast-onepack.toml](examples/tkinter_demo/fast-onepack.toml)。

- **常用新增参数**：
  - `init [PATH]`（`--entry` / `--name` / `--kind <script|asgi|gui>` / `--force`）：自动探测入口、`asgi`/`gui`/`script` 类型、目录名、`.venv`、`requirements.txt` 与 `pyproject.toml`，生成严格匹配配置结构的带注释 `fast-onepack.toml`（未传 `--force` 时拒绝覆盖已有文件）；
  - `doctor [--json] [--target <TRIPLE>]`：纯本地检查 CLI 版本、目标三元组支持、缓存目录、已缓存 PBS 运行时与 stub、`uv`、`.venv` Python 版本与 ABI，以及宿主平台工具链（Windows `signtool.exe`/VC++ 运行库 DLL；Linux `appimagetool`/`docker`/`ldd`；macOS `codesign`/`xcrun`/`hdiutil`），支持 `[ok]`/`[warn]`/`[info]`/`[miss]` 或 `--json` 输出；
  - `inspect <PATH> [--json]`：查看归档体积构成、条目分类与内容哈希（`--json` 输出结构化 JSON，供 `fast-onepack-gui` 调用）；
  - `--config <PATH>` / `--profile <NAME>`：指定配置文件并应用 `[profiles.<name>]` 覆盖配置；
  - `--windowed`（别名 `--noconsole`、`--gui`）/ `--console`：互斥切换无黑窗 GUI 与控制台子系统；
  - `--icon <PATH>`：Windows 写入 PE `.ico` 资源（`RT_ICON` / `RT_GROUP_ICON`），macOS `.app` 拷入 `.icns`；
  - `--splash <PATH>`：Windows 原生启动闪屏（`.bmp`/`.png`/`.jpg`，内置 Win32 + GDI+ 零额外依赖；业务就绪后可调用 `_fast_onepack.close_splash()` 关闭，退出自动关闭，自动跳过 `--multiprocessing-fork` 子进程）；
  - `--file-version` / `--product-version` / `--file-description` / `--company-name` / `--product-name` / `--copyright`：写入 Windows `VS_VERSIONINFO` 文件属性详细信息；
  - `--uac-admin` / `--dpi-aware <per-monitor-v2|system|unaware>`：在追加 `FOPK` 前写入 Windows `RT_MANIFEST`（类型 `24`、ID `1`），配置 `requireAdministrator` / `asInvoker` 与 `dpiAware` / `dpiAwareness`；
  - `--sign-pfx <PATH>` / `--sign-thumbprint <SHA1>` / `--sign-timestamp <URL>` / `--sign-password-env <NAME>` / `--signtool <PATH>`：调用 `signtool.exe` 为 Windows 产物执行 Authenticode 签名（`/fd sha256`、可选 RFC 3161 `/tr` + `/td sha256`，PFX 密码仅从环境变量读取，默认 `FAST_ONEPACK_PFX_PASSWORD` 并在错误输出中脱敏；需 Windows 宿主）；`FOPK` 读取器支持跳过 PE32/PE32+ 尾部 `WIN_CERTIFICATE` 签名块（兼容 `0..=7` 字节零填充），签名后仍可直接读取并启动；
  - `--deb` / `--desktop-categories` / `--desktop-comment` / `--deb-maintainer` / `--deb-depends`：纯 Rust 跨平台生成 Linux Debian `.deb` 安装包（GNU `ar` + `control.tar.gz` + `data.tar.gz`，可在 Windows/macOS 直接跨平台输出，保留 `0755`/`0644` 权限、`onedir` `/opt/<pkg>/` + `/usr/bin/<pkg>` 符号链接，并支持可选 `.desktop` 启动项与 PNG 图标；针对 `musl` 目标会提示通过 `apt install musl` 安装运行库）；
  - `--appimage` / `--appimagetool`：Linux 宿主 `AppImage` 封装（复用 `.desktop` 生成逻辑，缺省图标时回退为内置 1×1 透明 PNG，`.DirIcon -> {pkg}.png`，`AppRun` 权限 `0o755`，调用 `appimagetool --no-appstream`）；注：`.rpm` 仍暂缓（避免 `rpmbuild` 的 `strip` 破坏尾部 `FOPK` 归档）；
  - `--macos-bundle` / `--bundle-id`：生成 macOS `.app` bundle（macOS 目标配合 `--windowed` 时自动启用，已由 CI `macos-latest` Python `3.11`–`3.13` Tkinter `.app` 冒烟测试验证）；
  - `--codesign <ID>` / `--entitlements <PATH>` / `--notarize-profile <NAME>` / `--dmg`：在 macOS 宿主上对 `.app` 执行签名、公证/装订（`xcrun notarytool` + `stapler`）及压缩 UDZO `.dmg` 打包（`--codesign` 需搭配 `--mode onedir --macos-bundle`，拒绝原始 `onefile` Mach-O 叠加产物；非 ad-hoc 身份自动附加 `--options runtime`）；
  - `--keep-all-stdlib`：关闭标准库 `.pyc` 与可选原生/GUI 库（`OpenSSL`/`unicodedata`/`_decimal`/`_lzma`/`_bz2`/`_ctypes`/`sqlite3`/`xml`/`tkinter`/`tix8.4.3`）按需裁剪；
  - `--keep-tix`：在使用 `tkinter` 时保留 `tcl/tix8.4.3` 组件（默认剔除，消除 Tkinter `onedir` 最后 1 个残留 `WmDefault.py`）；
  - `--no-virtual-data`（配置 `virtual_data = false`）：关闭默认的内存虚拟数据打包，将 `*.dist-info/` 与 `tzdata/` 改回落盘提取；
  - `--no-bundle-vcredist`（配置 `bundle_vcredist = false`）：关闭 Windows 目标下缺失 MSVC++ 运行库 DLL（`msvcp140*.dll`、`vcruntime140_threads.dll`、`concrt140.dll` 等）的自动回退打包（默认开启；自动跳过运行时与依赖已包含的 DLL，优先检索 `site-packages` 子目录，并在 `target == host` 时回退检索宿主 `System32`）；
  - `--verify`（配置 `verify = true`）：构建后在临时 `FAST_ONEPACK_CACHE_DIR` 下以 `FAST_ONEPACK_VERIFY=1` 执行自检（30s 超时、跳过闪屏），强制要求退出码为 `0` 且 stdout 含以 `[fast-onepack-verify] ok:` 开头的行，以验证入口模块导入及 ASGI 属性路径存在且不启动 uvicorn 或 GUI 事件循环（跨平台目标自动跳过）；
  - **Linux `GLIBC` 兼容性检查**：Linux 目标构建时自动扫描原生 `.so` 的 `SHT_GNU_VERNEED` 最高 `GLIBC_X.Y(.Z)` 依赖版本，高于 `GLIBC_2.28`（RHEL 8/CentOS 8/Debian 10 基线）时输出告警；
  - `--small`：以最小体积为目标打包（未显式传入 `--zstd-level` 时默认使用 zstd level `19`，显式传入时以 `--zstd-level` 为准；复用线程局部压缩器，`nuitka-fastapi-bench` `--small` 构建峰值自身工作集 **`158.32 MiB`**）；
  - `-r, --requirements <PATH>` / `--dep <SPEC>`：可重复传入依赖文件或包名，由 `uv pip install --only-binary :all: --link-mode=copy` 拉取目标平台 wheel 并缓存于 `<cache>/xplat-site/<sha256-24>/site-packages`（与 `--venv` 互斥）；
  - `--index-url <URL>` / `--manylinux <TAG>`：透传自定义 PyPI 源与 Linux manylinux 标签（默认 `2_28`）；
  - `--stub-path <PATH>`（别名 `--stub`）/ `--stub-version <TAG>`：自定义目标启动器（经 `goblin` 校验格式与架构），或指定从 GitHub Releases 自动拉取并缓存至 `<cache>/stubs/{tag}/{target}/` 的发布标签（默认 `v<crate-version>`）；`SHA256SUMS` 在 HTTP `200` 时强制校验（`v0.8.0` 已发布 8 个平台归档 + `SHA256SUMS`）、HTTP `404` 时告警放行（兼容 `v0.4.1` 等早期标签）；
  - `--tar-gz`：输出保留 POSIX `0755`/`0644` 权限与符号链接的 `<name>.tar.gz`（或 `<name>.app.tar.gz`）；在 Windows 上未加 `--tar-gz` 构建 Unix 目标时会提示在目标系统执行 `chmod +x`；
  - `rules/pyside6.toml` 与 `rules/pyqt6.toml` 默认结合 `exclude_asset_prefixes` 与 `goblin` 动态库依赖闭包做**按需模块裁剪**（`PySide6` 纯 `QtWidgets` 单文件由 `85.13 MiB` 压至 `31.61 MiB`，叠加导入闭包与 `--small` 后进一步压至 `26.44 MiB` / `22.13 MiB`）；可通过 `--keep-all-qt`、`--keep-translations`、`--keep-opengl-sw` 按需保留。

## 一条命令 `uv` 跨平台打包

无需预先准备目标平台 virtualenv，即可在 Windows 上直接打包 Linux glibc（`x86_64-unknown-linux-gnu`、`aarch64-unknown-linux-gnu`）、Linux `musl`/Alpine（`x86_64-unknown-linux-musl`、`aarch64-unknown-linux-musl`）或 macOS（`aarch64-apple-darwin`）产物（反之亦然）：

- **Linux `musl` / Alpine 动态启动器**：`musl` 启动器需以 `RUSTFLAGS="-C target-feature=-crt-static"` 动态编译以支持 `libloading`/`dlopen` 加载 `libpython`；`uv` 直接按 `musl` 三元组拉取 `musllinux` wheel（忽略 `--manylinux`），`pydantic_core.libs` 自动打包 auditwheel 内置的 `libgcc_s-*.so.1`；`validate_stub_binary` 会校验 `PT_INTERP` 含 `ld-musl-` 且跳过 `GLIBC` 版本扫描；`v0.8.0` 已提供 `alpine:3.23` 构建的两个 `musl` 目标（共 **8** 个归档 + `SHA256SUMS`，**9** 个资产）。精简 Alpine 容器需执行 `apk add --no-cache libgcc` 提供 `libgcc_s.so.1`（`-C target-feature=-crt-static` 下 Rust `unwind` 仍动态链接该库）。

- **无 GIL（`3.14t`/`3.15t`）wheel 注意**：`uv` 不接受 `--python-version 3.14t`，`fast-onepack` 会自动解析匹配 ABI 的宿主无 GIL 解释器（依次检查 `--venv`、本地缓存宿主 PBS、`uv python find --no-project`、自动拉取宿主 PBS）并直接传入 `--python <compiler_python>`。
- **Unix 符号链接与权限侧车**：在非 Unix 宿主解压 Unix PBS 时记录 `.symlinks.json` / `.modes.json` 侧车（不会打入 `FOPK`），配合 `--tar-gz` 完整保留权限与符号链接。
- **按目标 OS 过滤分析与 Windows ARM64**：支持 Windows ARM64（`aarch64-pc-windows-msvc`，已加入 `ci.yml` `rust` 与 `release.yml`）；规则支持 `target_os`（如 `rules/pywin32.toml` 设为 `["windows"]`），`.pth` 去重遵循目标平台大小写规则，无扩展名 ELF/Mach-O 辅助程序通过文件头识别，原生依赖检查会剥离 `@rpath/` / `@loader_path/` / `@executable_path/` 前缀；跨目标构建时自动跳过 `--verify` 并给出告警。

实测（Windows 11 x64 宿主，`examples/fastapi_demo/app.py`）：

| 目标平台 | 参数 / 模式 | 构建耗时 | 体积 | 校验结果 |
|---|---|---:|---:|---|
| `x86_64-unknown-linux-gnu` | Python `3.12`，`--dep fastapi --dep pydantic --dep uvicorn --dep orjson --tar-gz` | 冷构建 `28.13s` / 缓存 **`1.66s`**（`--hidden-import orjson`） | `20.94 MiB`（`.tar.gz` `20.12 MiB`） | ELF `EM_X86_64`、`861` 条目、`0` 侧车、`glibc max: GLIBC_2.14`、tar 模式 `0o755`、不含 `pywin32`、`orjson`/`pydantic_core` `.so` 均带执行位；**CI `cross-pack-run` 实机通过**（`50580828970`，**22/22**：`test -x`、`[fast-onepack-verify] ok: asgi app:app`、`/health` 返回正常） |
| `x86_64-unknown-linux-musl` | Python `3.12`，`--dep fastapi --dep pydantic --dep uvicorn --dep orjson --tar-gz` | CI `33s`（`cross-pack-musl-build`） | — | 动态 `ld-musl-x86_64.so.1` 启动器（`alpine:3.23`）+ `musllinux` wheel + `pydantic_core.libs`；**CI `cross-pack-musl-run` 在 `alpine:3.21` 实机通过**（`50585965218`，**26/26**：`apk add --no-cache curl libgcc`、`test -x`、`[fast-onepack-verify] ok: asgi app:app`、`GET /health` 与 `POST /items` 均 `200 OK`） |
| `aarch64-apple-darwin` | Python `3.12`，`--dep fastapi --dep pydantic --dep uvicorn --macos-bundle --tar-gz` | `23.54s` | `15.65 MiB` `.app`（`.app.tar.gz` `14.96 MiB`） | Mach-O `CPU_TYPE_ARM64`、`853` 条目、`0` 侧车、不含 `pywin32`、`.app.tar.gz` 模式 `0o755`（`Contents/MacOS/xplat-mac`）/ `0o644`（`Info.plist`） |

## 桌面端 GUI（`fast-onepack-gui`）

可选跨平台桌面客户端位于 `crates/gui`，基于 `gpui-kit = "1.1.0"` 构建，直接调用 `fast-onepack` CLI（不依赖 `fast-onepack-*` crate、`zstd-sys`、`ureq` 或 `ring`，**CLI 与 `musl` 产物零膨胀**：`fast-onepack.exe` 保持 **`6.24 MiB`**，Windows 下 `fast-onepack-gui.exe` 为 **`23.04 MiB`**）。

- **视觉与交互**：参考 `magpie` 的极简风格，默认 **浅色** 主题并支持实时 **浅/深色切换**；沉浸式无边框 **`42px`** 标题栏（Windows/Linux 自绘窗口控制按钮，macOS 预留交通灯间距）；可折叠侧边栏、`zh-CN`/`EN` 双语切换；渐进式披露（**`高级选项`** 默认折叠，展开后按 `通用`/`Windows`/`Linux`/`macOS` 标签页覆盖全部 `BuildConfig` 字段）。
- **5 个可滚动视图**：**快速打包**、**项目配置**、**包检查器**（调用 `fast-onepack inspect --json`）、**环境诊断**（调用 `fast-onepack doctor --json`）与 **设置** 页面均支持完整纵向滚动，内置预设、实时构建日志流与取消操作。
- **本地持久化**：设置与最近构建记录（最多 20 条）保存在 `<data_local>/fast-onepack/gui-settings.json` 与 `gui-history.json`。
- **独立发布归档**：`release.yml` 在 CLI 与 `musl` 构建中排除 `fast-onepack-gui`，并单独构建 6 平台桌面归档（`fast-onepack-gui-<target>.{zip|tar.gz}`，覆盖 Windows/Linux-glibc/macOS `x86_64` 与 `aarch64`），下个版本共 **14** 个归档 + `SHA256SUMS`（**15** 个资产）。

## 常用命令

```powershell
# 1. 编译 CLI 与双 Stub（控制台 + Windows GUI）
cargo build --workspace --release

# 2. 打包无黑窗 Tkinter GUI 单文件并附带资源目录
.\target\release\fast-onepack.exe build examples/tkinter_demo/app.py `
  --windowed --mode onefile --name tk-demo `
  --add-data examples/tkinter_demo/assets=assets

# 3. 打包无黑窗 PySide6 GUI 单文件（自动配置 Qt 插件路径）
.\target\release\fast-onepack.exe build examples/pyside6_demo/app.py `
  --venv .venv-gui --windowed --mode onefile --name qt-demo

# 4. 打包 FastAPI + Pydantic 服务（`--entry` 含 `:` 时自动识别为 `asgi`，否则默认为 `script`）
.\target\release\fast-onepack.exe build examples/fastapi_demo/app.py `
  --entry app:app --venv .venv --mode onefile --name demo-api

# 5. 一条命令跨平台打包（无需目标 venv，自动拉取 wheel 与 stub）
.\target\release\fast-onepack.exe build examples/fastapi_demo/app.py `
  --entry app:app --target x86_64-unknown-linux-gnu --python 3.12 `
  --dep fastapi --dep pydantic --dep uvicorn --dep orjson --hidden-import orjson `
  --tar-gz --name xplat-linux

.\target\release\fast-onepack.exe build examples/fastapi_demo/app.py `
  --entry app:app --target aarch64-apple-darwin --python 3.12 `
  --dep fastapi --dep pydantic --dep uvicorn `
  --macos-bundle --tar-gz --name xplat-mac

# 6. 使用配置文件零参数构建或切换 profile
Push-Location examples/tkinter_demo; ..\..\target\release\fast-onepack.exe build; Pop-Location
.\target\release\fast-onepack.exe build --config examples/tkinter_demo/fast-onepack.toml --profile dev

# 7. 初始化配置文件与环境诊断
.\target\release\fast-onepack.exe init
.\target\release\fast-onepack.exe doctor
.\target\release\fast-onepack.exe doctor --json

# 8. 查看归档结构与压缩率（支持 --json）
.\target\release\fast-onepack.exe inspect dist\demo-api.exe
.\target\release\fast-onepack.exe inspect --json dist\demo-api.exe

# 9. 编译并启动可选桌面 GUI
cargo build -p fast-onepack-gui --release
.\target\release\fast-onepack-gui.exe

# 10. 运行时与缓存管理
.\target\release\fast-onepack.exe runtime fetch --python 3.12
.\target\release\fast-onepack.exe runtime list
.\target\release\fast-onepack.exe cache info
.\target\release\fast-onepack.exe cache clean
```

## 基准对比（Windows 11 x64）

测试环境：Windows 11 x64，Python 3.12.10 venv / PBS `3.12.16+20261215`（本地缓存），PyInstaller `6.22.3`，PySide6 `6.12.1`：

| 应用 / 模式 | 工具 | 首次构建 | 1 行增量 | 体积 (MiB) | 冷启 (ms) | 热启中位 (ms) | Onedir 残留 (`py`/`pyc`/`zip`, 文件数) |
|---|---|---:|---:|---:|---:|---:|---:|
| Tkinter `onefile` | PyInstaller | 9.26s | 7.66s | 10.57 | 2116.3 | 2063.1 | — |
| Tkinter `onefile` | **fast-onepack** | **0.50s** | **0.39s** | 14.59 | **1144.1** | **1069.6** | — |
| Tkinter `onedir` | PyInstaller | 5.72s | 7.01s | 26.80 | 1108.1 | **1017.3** | 0 / 0 / 1 (981) |
| Tkinter `onedir` | **fast-onepack** | **1.55s** | **2.49s** | 32.76 | **1024.3** | 1023.6 | 1* / 0 / 0 (1290) |
| PySide6 `onefile` | PyInstaller | 81.26s | — | 35.96 | 2057.0 | 2034.4 | — |
| PySide6 `onefile` | **fast-onepack**（按需裁剪） | **0.68s** | — | **31.61** | **1242.7** | **1120.4** | — |
| PySide6 `onedir` | PyInstaller | 57.00s | — | 94.16 | 1205.2 | 1015.3 | 0 / 0 / 1 (197) |
| PySide6 `onedir` | **fast-onepack**（按需裁剪） | **1.40s** | — | **77.22** | **1036.8** | **1013.5** | **0 / 0 / 0 (89)** |

- `*` Tkinter `onedir` 中唯一 `.py` 来自 CPython 自带 `runtime/tcl/tix8.4.3/pref/WmDefault.py`（业务与 `site/` 目录为 0）。PySide6 `fast-onepack` 保留 31 / 裁剪 2140 个文件（`platform="windows"`，`qt_plugin_path_set=true`）。
- 核心提升：Tkinter `onefile` 构建快 **18.5x**（增量 **19.6x**）、热启快 **1.93x**；PySide6 `onefile` 构建快 **119.5x**、体积小 **12.1%**、热启快 **1.82x**；PySide6 `onedir` 构建快 **40.7x**、体积小 **18.0%**、少 108 个文件。

### 导入闭包裁剪与 `--small` 对比（优化前后）

| 应用 / 模式 | v0.1.0 基线 | 默认裁剪 (zstd=3) | `--small` (zstd=19) | 保留标准库 | 构建耗时 (默认 / small) |
|---|---:|---:|---:|---:|---:|
| Tkinter `onefile` | 14.60 MiB | **8.50 MiB** (-41.8%) | **7.35 MiB** (-49.7%) | 222 / 529 | 0.20s / 1.85s |
| Tkinter `onedir` | 32.76 MiB (`1/0/0`) | **18.78 MiB** (**`0/0/0`**) | — | 222 / 529 | 1.01s |
| PySide6 `onefile` | 31.61 MiB | **26.44 MiB** (-16.4%) | **22.13 MiB** (-30.0%) | 256 / 515 | 0.43s / 4.05s |
| FastAPI `onefile` | 15.26 MiB | **13.54 MiB** (-11.2%) | **11.65 MiB** (-23.6%) | 344 / 515 | 1.26s / 3.21s |

### 紧凑 `FOPK` 清单与 `virtual_data` 实测（Windows 11 x64，Python 3.12.16）

基于 `FOPK\x01\x01\x00\x00`（`zstd` 压缩清单）、`virtual_data = true` 与 `_internal/` 紧凑 `onedir` 布局重建实测：

| 产物 | 模式 | 体积 | 构建耗时 | 清单（原始 → 压缩） | `onedir` 文件数 |
|---|---|---:|---:|---:|---:|
| `tk-demo.exe` | `onefile --windowed --small` | **7.26 MiB** | 2.37s | `186,102 B` → `19,144 B` (-89.7%) | — |
| `tk-demo-dir` | `onedir --windowed` | **18.81 MiB** | 1.04s | `45,582 B` → `6,098 B` (-86.6%) | 1,038（`_internal/`） |
| `demo-api.exe` | `onefile --small` | **11.59 MiB** | 4.41s | `163,041 B` → `17,800 B` (-89.1%) | — |
| `demo-api-dir` | `onedir` | **29.23 MiB** | 1.42s | `159,600 B` → `22,084 B` (-86.2%) | **26**（`_internal/`） |
| `nuitka-bench.exe` | `onefile --small` | **29.03 MiB** | 15.30s | `505,244 B` → `52,129 B` (-89.7%) | —（`site-cache`：**45** 个，内存虚拟 `801` 个） |
| `nuitka-bench-dir` | `onedir` | **68.02 MiB** | 5.17s | `494,274 B` → `65,982 B` (-86.7%) | **75**（相对旧平铺 `930` 个） |

### 常用库实测（`libs-smoke.exe`）

单个 Windows `onefile` 产物同时打包 `pillow` `13.0.0`、`numpy` `2.5.5`、`cryptography` `51.0.1`、`certifi` `2026.11.20`、`requests` `2.34.2`（`urllib3` `2.8.1`、`charset_normalizer` `3.5.3`、`idna` `3.22`）：

- **构建与体积**：墙钟 `2.24s`（内部 `2.17s`：runtime `0.09s`、analyze `0.08s`、compile `1.67s`、pack `0.33s`），**30.38 MiB**（`31,860,188 B`）。
- **触发规则**：`certifi, cryptography, numpy, pillow, requests`（共 1120 条目；压缩后 runtime 6.04 MiB、native 16.01 MiB、data 0.33 MiB、bytecode 7.02 MiB；stub offset `760320 B`）。
- **实测结果（`exit=0`）**：Pillow PNG/JPEG 往返、`numpy` `np.dot` + `np.linalg.svd`（加载 `numpy.libs/` DLL，`max err 7.55e-15`）、`cryptography` Fernet/SHA256/EC X509、`certifi.where()` 经 `importlib.resources` 解析 `cacert.pem`（`223,646 B`）且 `ssl_ctx_ok=true`、`local_http_ok=true`。
- **启动耗时**：重建后首次 `1701.2 ms`（复用 `extract_hash=2e862daad87fab5c`），热启中位 `972.4 ms`。

## 开源协议

MIT License，详见 [LICENSE](LICENSE)。
