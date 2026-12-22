//! CLI subprocess discovery, execution, live streaming, and artifact launching.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::model::{DoctorReport, InspectReport};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn cli_binary_name() -> &'static str {
    if cfg!(windows) {
        "fast-onepack.exe"
    } else {
        "fast-onepack"
    }
}

fn configure_hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Locate the `fast-onepack` CLI binary.
///
/// Order: explicit custom path -> sibling of GUI binary -> `cwd/target/release`
/// (dev convenience) -> `exe_dir/../release` -> `PATH`.
pub fn locate_cli(custom: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = custom
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }

    let bin = cli_binary_name();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin);
        if sibling.is_file() {
            return Some(sibling);
        }
        if let Some(parent) = dir.parent() {
            let rel_fallback = parent.join("release").join(bin);
            if rel_fallback.is_file() {
                return Some(rel_fallback);
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        let dev = cwd.join("target").join("release").join(bin);
        if dev.is_file() {
            return Some(dev);
        }
    }

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let cand = dir.join(bin);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Run `<cli> --version` and parse a concise version string (e.g. `v0.9.0`).
pub fn detect_cli_version(cli: &Path) -> Option<String> {
    let mut cmd = Command::new(cli);
    cmd.arg("--version");
    configure_hidden(&mut cmd);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let ver = line.split_whitespace().last().unwrap_or(line);
    if ver.starts_with('v') {
        Some(ver.to_string())
    } else {
        Some(format!("v{ver}"))
    }
}

/// Events emitted by a running build subprocess.
#[derive(Debug)]
pub enum BuildEvent {
    Log {
        is_stderr: bool,
        line: String,
    },
    Finished {
        success: bool,
        exit_code: Option<i32>,
        cancelled: bool,
        error: Option<String>,
    },
}

/// Handle to cancel a running `fast-onepack build` subprocess.
#[derive(Clone)]
pub struct BuildHandle {
    child: Arc<Mutex<Option<Child>>>,
    cancelled: Arc<AtomicBool>,
}

impl BuildHandle {
    /// Terminate the running build process tree.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.lock()
            && let Some(child) = guard.as_mut()
        {
            #[cfg(windows)]
            {
                let pid = child.id().to_string();
                let mut kill_cmd = Command::new("taskkill");
                kill_cmd.args(["/T", "/F", "/PID", &pid]);
                configure_hidden(&mut kill_cmd);
                let _ = kill_cmd.status();
            }
            let _ = child.kill();
        }
    }
}

/// Spawn `fast-onepack <args>` streaming stdout and stderr line-by-line into `tx`.
pub fn spawn_build(
    cli: &Path,
    args: &[String],
    cwd: Option<&Path>,
    tx: mpsc::Sender<BuildEvent>,
) -> Result<BuildHandle> {
    let mut cmd = Command::new(cli);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }
    configure_hidden(&mut cmd);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn {}", cli.display()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let child_arc = Arc::new(Mutex::new(Some(child)));
    let cancelled = Arc::new(AtomicBool::new(false));
    let handle = BuildHandle {
        child: Arc::clone(&child_arc),
        cancelled: Arc::clone(&cancelled),
    };

    let tx_out = tx.clone();
    let out_thread = stdout.map(|pipe| {
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if tx_out
                    .send(BuildEvent::Log {
                        is_stderr: false,
                        line,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    });

    let tx_err = tx.clone();
    let err_thread = stderr.map(|pipe| {
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if tx_err
                    .send(BuildEvent::Log {
                        is_stderr: true,
                        line,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    });

    thread::spawn(move || {
        let mut exit_status = None;
        let mut wait_err = None;
        loop {
            let poll = {
                let Ok(mut guard) = child_arc.lock() else {
                    wait_err = Some("process lock poisoned".to_string());
                    break;
                };
                match guard.as_mut() {
                    Some(c) => c.try_wait(),
                    None => break,
                }
            };
            match poll {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    if let Ok(mut guard) = child_arc.lock() {
                        *guard = None;
                    }
                    break;
                }
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(err) => {
                    wait_err = Some(err.to_string());
                    break;
                }
            }
        }
        if let Some(t) = out_thread {
            let _ = t.join();
        }
        if let Some(t) = err_thread {
            let _ = t.join();
        }
        let was_cancelled = cancelled.load(Ordering::SeqCst);
        let success = !was_cancelled && exit_status.is_some_and(|s| s.success());
        let exit_code = exit_status.and_then(|s| s.code());
        let _ = tx.send(BuildEvent::Finished {
            success,
            exit_code,
            cancelled: was_cancelled,
            error: wait_err,
        });
    });

    Ok(handle)
}

/// Run `fast-onepack doctor --json [--target <target>]`.
pub fn run_doctor(cli: &Path, target: Option<&str>) -> Result<DoctorReport> {
    let mut cmd = Command::new(cli);
    cmd.args(["doctor", "--json"]);
    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--target", t]);
    }
    configure_hidden(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {} doctor --json", cli.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("doctor failed: {}", stderr.trim());
    }
    serde_json::from_slice(&out.stdout).context("failed to parse doctor --json output")
}

/// Run `fast-onepack inspect <path> --json`.
pub fn run_inspect(cli: &Path, path: &Path) -> Result<InspectReport> {
    let mut cmd = Command::new(cli);
    cmd.arg("inspect").arg(path).arg("--json");
    configure_hidden(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {} inspect --json", cli.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("inspect failed: {}", stderr.trim());
    }
    serde_json::from_slice(&out.stdout).context("failed to parse inspect --json output")
}

/// Run `fast-onepack init <path> [--force]`.
pub fn run_init(cli: &Path, path: &Path, force: bool) -> Result<String> {
    let mut cmd = Command::new(cli);
    cmd.arg("init").arg(path);
    if force {
        cmd.arg("--force");
    }
    configure_hidden(&mut cmd);
    let out = cmd
        .output()
        .with_context(|| format!("failed to run {} init", cli.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("init failed: {}", stderr.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Launch a built artifact detached so closing the GUI does not terminate it.
pub fn launch_output(path: &Path) -> Result<()> {
    if !path.exists() {
        bail!("output not found: {}", path.display());
    }
    #[cfg(target_os = "macos")]
    {
        if path.extension().and_then(|e| e.to_str()) == Some("app") || path.is_dir() {
            Command::new("open")
                .arg(path)
                .spawn()
                .with_context(|| format!("failed to open {}", path.display()))?;
            return Ok(());
        }
    }
    #[cfg(target_os = "windows")]
    {
        if path.is_dir() {
            Command::new("explorer")
                .arg(path)
                .spawn()
                .with_context(|| format!("failed to open {}", path.display()))?;
            return Ok(());
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if path.is_dir() {
            Command::new("xdg-open")
                .arg(path)
                .spawn()
                .with_context(|| format!("failed to open {}", path.display()))?;
            return Ok(());
        }
    }
    Command::new(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to launch {}", path.display()))?;
    Ok(())
}
