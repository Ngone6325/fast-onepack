//! Windows Authenticode `signtool.exe` discovery and signing wrapper.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// Default environment variable holding the PFX certificate password.
pub const DEFAULT_SIGN_PASSWORD_ENV: &str = "FAST_ONEPACK_PFX_PASSWORD";

/// Configuration passed to `signtool.exe sign`.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct SignOptions<'a> {
    pub pfx: Option<&'a Path>,
    pub thumbprint: Option<&'a str>,
    pub password_env: &'a str,
    pub timestamp_url: Option<&'a str>,
    pub signtool: Option<&'a Path>,
    pub target: &'a str,
}

impl SignOptions<'_> {
    pub fn is_requested(&self) -> bool {
        self.pfx.is_some() || self.thumbprint.is_some()
    }
}

/// Map a Rust target triple to the Windows Kits `signtool.exe` architecture directory.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn target_signtool_arch(target: &str) -> &'static str {
    if target.starts_with("aarch64") {
        "arm64"
    } else if target.starts_with("i686") {
        "x86"
    } else {
        "x64"
    }
}

/// Parse a Windows SDK version directory name (e.g. `"10.0.22000.0"`) for descending sorting.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn parse_kit_version(name: &str) -> Option<Vec<u32>> {
    let mut parts = Vec::new();
    for seg in name.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts.push(seg.parse::<u32>().ok()?);
    }
    (!parts.is_empty()).then_some(parts)
}

/// Find the newest `<kits_bin_dir>/<version>/<arch>/signtool.exe` (falling back to `<kits_bin_dir>/<arch>/signtool.exe`).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn find_signtool_in_kits_dir(kits_bin_dir: &Path, arch: &str) -> Option<PathBuf> {
    let mut candidates: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(kits_bin_dir) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Some(ver) = parse_kit_version(&name) else {
                continue;
            };
            let exe = entry.path().join(arch).join("signtool.exe");
            if exe.is_file() {
                candidates.push((ver, exe));
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    if let Some((_, best)) = candidates.into_iter().next() {
        return Some(best);
    }
    let flat = kits_bin_dir.join(arch).join("signtool.exe");
    flat.is_file().then_some(flat)
}

/// Locate `signtool.exe` via explicit `--signtool`, `PATH`, or newest installed Windows Kits `bin` directory.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn find_signtool(explicit: Option<&Path>, target: &str) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if !p.is_file() {
            bail!("explicit --signtool not found: {}", p.display());
        }
        return Ok(p.to_path_buf());
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            let cand = dir.join("signtool.exe");
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    let arch = target_signtool_arch(target);
    let mut kit_roots = Vec::new();
    if let Some(pf86) = std::env::var_os("ProgramFiles(x86)") {
        kit_roots.push(
            PathBuf::from(pf86)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    } else {
        kit_roots.push(PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        kit_roots.push(
            PathBuf::from(pf)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    } else {
        kit_roots.push(PathBuf::from(r"C:\Program Files\Windows Kits\10\bin"));
    }
    for root in kit_roots {
        if let Some(found) = find_signtool_in_kits_dir(&root, arch) {
            return Ok(found);
        }
    }
    bail!(
        "signtool.exe not found in PATH or Windows Kits\\10\\bin\\*\\{arch}; install the Windows SDK or pass --signtool <PATH>"
    )
}

/// Build `signtool.exe` CLI arguments. `pfx_password` is never formatted into error messages.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn build_signtool_args(
    exe_path: &Path,
    opts: &SignOptions<'_>,
    pfx_password: Option<&str>,
) -> Result<Vec<OsString>> {
    match (opts.pfx, opts.thumbprint) {
        (Some(_), Some(_)) => {
            bail!("--sign-pfx and --sign-thumbprint are mutually exclusive")
        }
        (None, None) => {
            bail!("signing requires either --sign-pfx or --sign-thumbprint")
        }
        (Some(pfx), None) => {
            let mut args: Vec<OsString> = vec!["sign".into(), "/fd".into(), "sha256".into()];
            args.push("/f".into());
            args.push(pfx.as_os_str().to_os_string());
            if let Some(pw) = pfx_password.filter(|s| !s.is_empty()) {
                args.push("/p".into());
                args.push(pw.into());
            }
            if let Some(ts) = opts.timestamp_url.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("/tr".into());
                args.push(ts.into());
                args.push("/td".into());
                args.push("sha256".into());
            }
            args.push(exe_path.as_os_str().to_os_string());
            Ok(args)
        }
        (None, Some(tp)) => {
            let clean = tp.trim();
            if clean.is_empty() {
                bail!("--sign-thumbprint must not be empty");
            }
            let mut args: Vec<OsString> = vec!["sign".into(), "/fd".into(), "sha256".into()];
            args.push("/sha1".into());
            args.push(clean.into());
            if let Some(ts) = opts.timestamp_url.map(str::trim).filter(|s| !s.is_empty()) {
                args.push("/tr".into());
                args.push(ts.into());
                args.push("/td".into());
                args.push("sha256".into());
            }
            args.push(exe_path.as_os_str().to_os_string());
            Ok(args)
        }
    }
}

/// Format `signtool` arguments for diagnostics with any `/p` password value redacted.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn format_signtool_args_redacted(args: &[OsString]) -> String {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;
    for arg in args {
        if redact_next {
            out.push("<redacted>".to_string());
            redact_next = false;
            continue;
        }
        let s = arg.to_string_lossy();
        if s.eq_ignore_ascii_case("/p") {
            redact_next = true;
        }
        out.push(s.into_owned());
    }
    out.join(" ")
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn scrub_secret(text: &str, secret: Option<&str>) -> String {
    match secret.filter(|s| !s.is_empty()) {
        Some(s) => text.replace(s, "<redacted>"),
        None => text.to_string(),
    }
}

/// Sign a generated Windows executable with Authenticode via `signtool.exe`.
#[cfg(windows)]
pub fn sign_windows_binary(exe_path: &Path, opts: &SignOptions<'_>) -> Result<()> {
    use anyhow::Context;
    use std::process::Command;

    if let Some(pfx) = opts.pfx
        && !pfx.is_file()
    {
        bail!("--sign-pfx file not found: {}", pfx.display());
    }
    let password = if opts.pfx.is_some() {
        std::env::var(opts.password_env)
            .ok()
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    let args = build_signtool_args(exe_path, opts, password.as_deref())?;
    let signtool = find_signtool(opts.signtool, opts.target)?;
    let output = Command::new(&signtool)
        .args(&args)
        .output()
        .with_context(|| format!("failed to execute {}", signtool.display()))?;
    if !output.status.success() {
        let redacted_args = format_signtool_args_redacted(&args);
        let stdout = scrub_secret(
            &String::from_utf8_lossy(&output.stdout),
            password.as_deref(),
        );
        let stderr = scrub_secret(
            &String::from_utf8_lossy(&output.stderr),
            password.as_deref(),
        );
        bail!(
            "signtool failed ({}) for command: {} {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            signtool.display(),
            redacted_args,
            stdout.trim_end(),
            stderr.trim_end()
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn sign_windows_binary(_exe_path: &Path, opts: &SignOptions<'_>) -> Result<()> {
    if opts.is_requested() {
        bail!(
            "Windows Authenticode signing (--sign-pfx / --sign-thumbprint) requires a Windows host"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_signtool_args_for_pfx_and_thumbprint_and_redacts_secret() {
        let exe = Path::new("dist/app.exe");
        let pfx = Path::new("certs/dev.pfx");
        let secret = "super-secret-pfx-password-123";

        let opts_pfx = SignOptions {
            pfx: Some(pfx),
            thumbprint: None,
            password_env: DEFAULT_SIGN_PASSWORD_ENV,
            timestamp_url: Some("http://timestamp.example/rfc3161"),
            signtool: None,
            target: "x86_64-pc-windows-msvc",
        };
        let args = build_signtool_args(exe, &opts_pfx, Some(secret)).unwrap();
        let raw_strs: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            raw_strs,
            vec![
                "sign",
                "/fd",
                "sha256",
                "/f",
                "certs/dev.pfx",
                "/p",
                secret,
                "/tr",
                "http://timestamp.example/rfc3161",
                "/td",
                "sha256",
                "dist/app.exe",
            ]
        );
        let redacted = format_signtool_args_redacted(&args);
        assert!(!redacted.contains(secret));
        assert!(redacted.contains("/p <redacted>"));
        assert!(!scrub_secret(&format!("bad pw {secret}"), Some(secret)).contains(secret));

        // Offline PFX without timestamp or password omits `/p`, `/tr`, `/td`.
        let opts_offline = SignOptions {
            timestamp_url: None,
            ..opts_pfx
        };
        let args_offline = build_signtool_args(exe, &opts_offline, None).unwrap();
        assert_eq!(
            args_offline
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec![
                "sign",
                "/fd",
                "sha256",
                "/f",
                "certs/dev.pfx",
                "dist/app.exe"
            ]
        );

        // Thumbprint mode uses `/sha1` without `/f` or `/p`.
        let opts_tp = SignOptions {
            pfx: None,
            thumbprint: Some("  DEADBEEF0123  "),
            password_env: DEFAULT_SIGN_PASSWORD_ENV,
            timestamp_url: None,
            signtool: None,
            target: "aarch64-pc-windows-msvc",
        };
        let args_tp = build_signtool_args(exe, &opts_tp, Some(secret)).unwrap();
        let tp_strs: Vec<String> = args_tp
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            tp_strs,
            vec![
                "sign",
                "/fd",
                "sha256",
                "/sha1",
                "DEADBEEF0123",
                "dist/app.exe"
            ]
        );
        assert!(!format_signtool_args_redacted(&args_tp).contains(secret));

        // Reject both or neither.
        let opts_both = SignOptions {
            pfx: Some(pfx),
            thumbprint: Some("ABC"),
            ..opts_tp
        };
        assert!(build_signtool_args(exe, &opts_both, None).is_err());
        let opts_none = SignOptions {
            pfx: None,
            thumbprint: None,
            ..opts_tp
        };
        assert!(build_signtool_args(exe, &opts_none, None).is_err());
    }

    #[test]
    fn sorts_windows_kits_versions_and_maps_arch() {
        assert_eq!(target_signtool_arch("x86_64-pc-windows-msvc"), "x64");
        assert_eq!(target_signtool_arch("aarch64-pc-windows-msvc"), "arm64");
        assert_eq!(target_signtool_arch("i686-pc-windows-msvc"), "x86");

        let tmp =
            std::env::temp_dir().join(format!("fast-onepack-kits-sort-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        for (ver, arch) in [
            ("10.0.9999.0", "x64"),
            ("10.0.22000.0", "x64"),
            ("10.0.26100.0", "x64"),
            ("10.0.22000.0", "arm64"),
            ("not-a-version", "x64"),
        ] {
            let dir = tmp.join(ver).join(arch);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("signtool.exe"), b"stub").unwrap();
        }
        assert_eq!(
            find_signtool_in_kits_dir(&tmp, "x64"),
            Some(tmp.join("10.0.26100.0").join("x64").join("signtool.exe"))
        );
        assert_eq!(
            find_signtool_in_kits_dir(&tmp, "arm64"),
            Some(tmp.join("10.0.22000.0").join("arm64").join("signtool.exe"))
        );
        assert_eq!(find_signtool_in_kits_dir(&tmp, "x86"), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
