# fast-onepack

[English](README.md) | **简体中文**

面向 **Windows、Linux 与 macOS** 的 Rust 高性能通用 Python 打包器，覆盖 **桌面 GUI（Tkinter / CustomTkinter / PySide6 / PyQt6）**、**脚本/CLI** 以及 **FastAPI + Pydantic v2 + Uvicorn** 服务。支持自动拉取 `astral-sh/python-build-standalone`、并行 `zstd` 分块压缩、内容哈希持久化缓存与纯 `.pyc` 内存直载。

## 核心设计（Level 2 进程内嵌架构）

- **零 Python→C 编译后端**：跳过 `gcc`/`cl.exe`/LTO 慢编译，聚焦极速静态分析、依赖收集与并行打包。
- **双启动器支持（控制台 + Windows GUI 无黑窗）**：
  - `fast-onepack-stub`（控制台子系统）与 `fast-onepack-stubw.exe`（Windows `windows_subsystem = "windows"`，通过 `--windowed` 启用，无控制台弹窗，分离模式下自动兜底空 `stdout`/`stderr`）；
  - 启动器通过 `libloading` 动态加载 `python3XX.dll` / `libpython3.XX.so` / `libpython3.XX.dylib`（适配 `3.11`/`3.12`/`3.13+` 的 `struct _frozen` 布局），任务管理器与 `ps` 中主进程及 Worker 进程名均为应用本身。
- **零 `python3XX.zip`、零 `sitecustomize`、业务与标准库零 `.py`/`.pyc` 落盘**：
  - 所有标准库、依赖及业务 `.pyc` 字节码统一以 **`zstd`** 压缩保存在 `FOPK` 归档内；
  - 启动前从 `FOPK` 解压 `encodings*` 注入 `PyImport_FrozenModules` 完成解释器冷启，并通过 `PyImport_AppendInittab` 注册纯 Rust 内置模块 `_fast_onepack` 在内存中直接解压加载（支持 PEP 420 命名空间包与混合 `.pyd`/`.so` 包）。
- **按需裁剪运行时 + GUI 自动配置**：
  - 自动匹配目标平台与 Python 版本，校验 `SHA256SUMS` 并本地缓存；非 GUI 服务继续剔除 Tcl/Tk（FastAPI 示例维持 ~15.2 MiB）；
  - 检测到 `tkinter` / `_tkinter` / `turtle` / `customtkinter` 时自动保留 `tcl/`、`tk`、`_tkinter` 与 `Lib/tkinter` 并使用独立的 `-tk` 字节码缓存，启动时自动设置 `TCL_LIBRARY`、`TK_LIBRARY`；
  - 检测到 `PySide6` / `PyQt6` 时自动收集完整包与插件，并在启动时自动配置 `QT_PLUGIN_PATH`、`QML2_IMPORT_PATH` 与 Windows DLL 搜索路径。
- **多进程与声明式规则**：原生接管 `--multiprocessing-fork`（`uvicorn --workers N`）；内置 `tkinter`、`customtkinter`、`pyside6`、`pyqt6`、`fastapi`、`starlette`、`pydantic`、`uvicorn`、`anyio`、`httptools`、`fast_logd`、`fast_gmssld` TOML 规则。

- **常用新增参数**：
  - `--windowed`（别名 `--noconsole`、`--gui`）/ `--console`：互斥切换无黑窗 GUI 与控制台子系统；
  - `--icon <PATH>`：Windows 写入 PE `.ico` 资源（`RT_ICON` / `RT_GROUP_ICON`），macOS `.app` 拷入 `.icns`；
  - `--splash <PATH>`：Windows 原生启动闪屏（`.bmp`/`.png`/`.jpg`，内置 Win32 + GDI+ 零额外依赖；业务就绪后可调用 `_fast_onepack.close_splash()` 关闭，退出自动关闭，自动跳过 `--multiprocessing-fork` 子进程）；
  - `--file-version` / `--product-version` / `--file-description` / `--company-name` / `--product-name` / `--copyright`：写入 Windows `VS_VERSIONINFO` 文件属性详细信息；
  - `--macos-bundle` / `--bundle-id`：生成 macOS `.app` bundle（macOS 目标配合 `--windowed` 时自动启用）；
  - `rules/pyside6.toml` 与 `rules/pyqt6.toml` 默认结合 `exclude_asset_prefixes` 与 `goblin` 动态库依赖闭包做**按需模块裁剪**（`PySide6` 纯 `QtWidgets` 单文件由 `85.13 MiB` 压至 `31.61 MiB`）；可通过 `--keep-all-qt`、`--keep-translations`、`--keep-opengl-sw` 按需保留。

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

# 5. 查看归档结构与压缩率
.\target\release\fast-onepack.exe inspect dist\demo-api.exe

# 6. 运行时与缓存管理
.\target\release\fast-onepack.exe runtime fetch --python 3.12
.\target\release\fast-onepack.exe runtime list
.\target\release\fast-onepack.exe cache info
.\target\release\fast-onepack.exe cache clean
```

## 开源协议

MIT License，详见 [LICENSE](LICENSE)。
