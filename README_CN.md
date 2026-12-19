# fast-onepack

[English](README.md) | **简体中文**

面向 **Windows 与 Linux** 的 Rust 高性能 Python 打包器（首发主打 **FastAPI + Pydantic v2 + Uvicorn**），支持自动拉取 `astral-sh/python-build-standalone`、并行 `zstd` 分块压缩、内容哈希持久化缓存以及纯 Python `.pyc` 内存直载。

## 核心设计（Level 2 进程内嵌架构）

- **零 Python→C 编译后端**：跳过 `gcc`/`cl.exe`/LTO 慢编译，聚焦极速静态分析、依赖收集与并行打包。
- **进程内嵌 `libpython`（零 `python.exe`）**：启动器（约 732 KB）通过 `libloading` 动态加载 `python3XX.dll` / `libpython3.XX.so`（不锁死单一 Python 小版本，适配 `3.11`/`3.12`/`3.13+` 的 `struct _frozen` 布局），任务管理器与 `ps` 中主进程及所有 Worker 进程名均为应用本身（如 `demo-api.exe`）。
- **零 `python3XX.zip`、零 `sitecustomize`、全目录零 `.py`/`.pyc`**：
  - 所有标准库、依赖及业务 `.pyc` 字节码统一以 **`zstd`** 压缩保存在 `FOPK` 归档内；
  - 启动前从 `FOPK` 解压 `encodings*` 注入 `PyImport_FrozenModules` 完成解释器冷启，并通过 `PyImport_AppendInittab` 注册纯 Rust 内置模块 `_fast_onepack`，直接由 Rust 在内存中 `zstd` 解压加载全部模块（含 PEP 420 命名空间包与混合 `.pyd`/`.so` 包）。
- **自动拉取并安全裁剪运行时**：从 `astral-sh/python-build-standalone` 自动匹配目标平台与 Python 版本（支持 `x86_64-pc-windows-msvc`、`x86_64-unknown-linux-gnu`、`aarch64-unknown-linux-gnu`），校验 `SHA256SUMS` 并本地缓存；自动剔除 `python.exe`、`pythonw.exe`、`_ctypes_test`、`include/`、`tkinter`、`test/`、`ensurepip` 及未引用的 `sqlite3`/`pyexpat`/`_elementtree`（可通过 `--keep-all-stdlib` 保留）。
- **多进程与声明式规则**：原生接管 `--multiprocessing-fork`，`uvicorn --workers N`（Windows/Linux `spawn`）可直接拉起多进程原生二进制 Worker；内置 `fastapi`、`starlette`、`pydantic`（处理 `_dynamic_imports`）、`uvicorn`、`anyio`、`httptools` TOML 规则。

## 常用命令

```powershell
# 1. 编译 CLI 与 Stub
cargo build --workspace --release

# 2. 打包单文件 FastAPI + Pydantic 服务（自动拉取对应版本 python-build-standalone）
.\target\release\fast-onepack.exe build examples/fastapi_demo/app.py `
  --entry app:app --venv .venv --mode onefile --name demo-api

# 3. 打包目录模式（首次启动零解压）
.\target\release\fast-onepack.exe build examples/fastapi_demo/app.py `
  --entry app:app --venv .venv --mode onedir --name demo-api

# 4. 查看归档结构与压缩率
.\target\release\fast-onepack.exe inspect dist\demo-api.exe

# 5. 运行时与缓存管理
.\target\release\fast-onepack.exe runtime fetch --python 3.12
.\target\release\fast-onepack.exe runtime list
.\target\release\fast-onepack.exe cache info
.\target\release\fast-onepack.exe cache clean
```

## 开源协议

MIT License，详见 [LICENSE](LICENSE)。
