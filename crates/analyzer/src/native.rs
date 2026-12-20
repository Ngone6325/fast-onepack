use std::fs;
use std::path::Path;

use goblin::Object;

const VCREDIST_DLLS: &[&str] = &[
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "vcruntime140_threads.dll",
    "msvcp140.dll",
    "msvcp140_1.dll",
    "msvcp140_2.dll",
    "msvcp140_atomic_wait.dll",
    "msvcp140_codecvt_ids.dll",
    "concrt140.dll",
];

/// Return true if `name` matches one of the known MSVC++ 2015-2022 redistributable DLLs.
pub fn is_vcredist_dll(name: &str) -> bool {
    VCREDIST_DLLS
        .iter()
        .any(|dll| dll.eq_ignore_ascii_case(name))
}

/// Inspect a PE binary and return sorted unique lowercase direct VC++ redistributable DLL imports.
pub fn list_vcredist_deps(path: &Path) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(Object::PE(pe)) = Object::parse(&bytes) else {
        return Vec::new();
    };
    let mut deps: Vec<String> = pe
        .libraries
        .into_iter()
        .filter(|lib| is_vcredist_dll(lib))
        .map(str::to_ascii_lowercase)
        .collect();
    deps.sort();
    deps.dedup();
    deps
}

/// Parse a GNU symbol version tag like `GLIBC_2.17` or `GLIBC_2.3.4` into `(major, minor, patch)`.
/// Returns `None` for non-glibc tags (`GLIBCXX_3.4.30`, `CXXABI_1.3`, etc.) or `GLIBC_PRIVATE`.
pub fn parse_glibc_version_tag(tag: &str) -> Option<(u32, u32, u32)> {
    let rest = tag.strip_prefix("GLIBC_")?;
    let mut parts = rest.split('.');
    let major = parse_ascii_u32(parts.next()?)?;
    let minor = parse_ascii_u32(parts.next()?)?;
    let patch = match parts.next() {
        Some(p) => parse_ascii_u32(p)?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_ascii_u32(part: &str) -> Option<u32> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

/// Return the highest `GLIBC_X.Y(.Z)` version required in an ELF binary's `SHT_GNU_VERNEED` table.
pub fn max_glibc_version_from_bytes(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    let Ok(Object::Elf(elf)) = Object::parse(bytes) else {
        return None;
    };
    let verneed = elf.verneed?;
    let mut max_ver: Option<(u32, u32, u32)> = None;
    for need_file in verneed.iter() {
        for need_ver in need_file.iter() {
            if let Some(name) = elf.dynstrtab.get_at(need_ver.vna_name)
                && let Some(ver) = parse_glibc_version_tag(name)
            {
                max_ver = Some(max_ver.map_or(ver, |cur| cur.max(ver)));
            }
        }
    }
    max_ver
}

/// Read an ELF binary from disk and return its highest required `GLIBC_X.Y(.Z)` version.
pub fn max_glibc_version(path: &Path) -> Option<(u32, u32, u32)> {
    let bytes = fs::read(path).ok()?;
    max_glibc_version_from_bytes(&bytes)
}

/// Normalize a dynamic library dependency name for basename matching, stripping Mach-O
/// `@rpath/`, `@loader_path/`, and `@executable_path/` prefixes as well as directory components.
pub fn normalize_dep_name(dep: &str) -> String {
    let stripped = dep
        .strip_prefix("@rpath/")
        .or_else(|| dep.strip_prefix("@loader_path/"))
        .or_else(|| dep.strip_prefix("@executable_path/"))
        .unwrap_or(dep);
    stripped
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(stripped)
        .to_ascii_lowercase()
}

/// Inspect a PE (`.dll`/`.pyd`), ELF (`.so`), or Mach-O (`.dylib`) binary and return
/// its direct dynamic library dependency names (excluding common OS system libraries).
pub fn list_dynamic_deps(path: &Path) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(obj) = Object::parse(&bytes) else {
        return Vec::new();
    };
    match obj {
        Object::PE(pe) => pe
            .libraries
            .into_iter()
            .filter(|lib| !is_windows_system_dll(lib))
            .map(str::to_string)
            .collect(),
        Object::Elf(elf) => elf
            .libraries
            .into_iter()
            .filter(|lib| !is_linux_system_so(lib))
            .map(str::to_string)
            .collect(),
        Object::Mach(goblin::mach::Mach::Binary(macho)) => macho
            .libs
            .into_iter()
            .skip(1)
            .filter(|lib| !lib.starts_with("/usr/lib/") && !lib.starts_with("/System/Library/"))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn is_windows_system_dll(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("api-ms-win-")
        || lower.starts_with("ext-ms-win-")
        || lower.starts_with("python3")
    {
        return true;
    }
    matches!(
        lower.as_str(),
        "kernel32.dll"
            | "user32.dll"
            | "gdi32.dll"
            | "advapi32.dll"
            | "ws2_32.dll"
            | "ntdll.dll"
            | "ole32.dll"
            | "oleaut32.dll"
            | "shell32.dll"
            | "shlwapi.dll"
            | "bcrypt.dll"
            | "bcryptprimitives.dll"
            | "crypt32.dll"
            | "secur32.dll"
            | "iphlpapi.dll"
            | "userenv.dll"
            | "msvcrt.dll"
            | "ucrtbase.dll"
            | "vcruntime140.dll"
            | "vcruntime140_1.dll"
            | "msvcp140.dll"
            | "dbghelp.dll"
            | "rpcrt4.dll"
            | "combase.dll"
            | "imm32.dll"
            | "version.dll"
            | "psapi.dll"
            | "netapi32.dll"
            | "winhttp.dll"
            | "winmm.dll"
            | "setupapi.dll"
            | "dxgi.dll"
            | "pdh.dll"
            | "powrprof.dll"
            | "webservices.dll"
            | "mscoree.dll"
            | "wsock32.dll"
            | "wininet.dll"
            | "ncrypt.dll"
            | "wintrust.dll"
            | "imagehlp.dll"
    )
}

fn is_linux_system_so(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("libc.so")
        || lower.starts_with("libc.musl-")
        || lower.starts_with("ld-musl-")
        || lower.starts_with("libm.so")
        || lower.starts_with("libdl.so")
        || lower.starts_with("librt.so")
        || lower.starts_with("libpthread.so")
        || lower.starts_with("libgcc_s.so")
        || lower.starts_with("libstdc++.so")
        || lower.starts_with("ld-linux")
        || lower.starts_with("libutil.so")
        || lower.starts_with("libpython")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_glibc_version_tag_parses_valid_versions_and_ignores_others() {
        assert_eq!(parse_glibc_version_tag("GLIBC_2.17"), Some((2, 17, 0)));
        assert_eq!(parse_glibc_version_tag("GLIBC_2.34"), Some((2, 34, 0)));
        assert_eq!(parse_glibc_version_tag("GLIBC_2.3.4"), Some((2, 3, 4)));

        assert_eq!(parse_glibc_version_tag("GLIBC_PRIVATE"), None);
        assert_eq!(parse_glibc_version_tag("GLIBCXX_3.4.30"), None);
        assert_eq!(parse_glibc_version_tag("CXXABI_1.3.9"), None);
        assert_eq!(parse_glibc_version_tag("GLIBC_"), None);
        assert_eq!(parse_glibc_version_tag("GLIBC_2"), None);
        assert_eq!(parse_glibc_version_tag("GLIBC_2.3.4.5"), None);
        assert_eq!(parse_glibc_version_tag("GLIBC_2.3a"), None);
        assert_eq!(parse_glibc_version_tag("glibc_2.17"), None);
    }

    #[test]
    fn max_glibc_version_from_bytes_returns_none_for_non_elf() {
        assert_eq!(max_glibc_version_from_bytes(b""), None);
        assert_eq!(max_glibc_version_from_bytes(b"not an elf binary"), None);
        assert_eq!(max_glibc_version_from_bytes(b"MZ\x90\x00"), None);
    }

    #[test]
    fn is_vcredist_dll_matches_known_vc_runtime_dlls_case_insensitively() {
        for dll in [
            "vcruntime140.dll",
            "VCRUNTIME140_1.DLL",
            "vcruntime140_threads.dll",
            "msvcp140.dll",
            "MSVCP140_1.dll",
            "msvcp140_2.dll",
            "msvcp140_atomic_wait.dll",
            "msvcp140_codecvt_ids.dll",
            "CONCRT140.DLL",
        ] {
            assert!(is_vcredist_dll(dll), "expected VC++ DLL match for {dll}");
        }
        for other in [
            "kernel32.dll",
            "ucrtbase.dll",
            "python312.dll",
            "msvcp120.dll",
            "vcruntime140d.dll",
        ] {
            assert!(!is_vcredist_dll(other), "unexpected match for {other}");
        }
    }

    #[test]
    fn normalize_dep_name_strips_macho_prefixes_and_paths() {
        assert_eq!(
            normalize_dep_name("@rpath/libQt6Core.6.dylib"),
            "libqt6core.6.dylib"
        );
        assert_eq!(
            normalize_dep_name("@loader_path/../lib/libssl.3.dylib"),
            "libssl.3.dylib"
        );
        assert_eq!(
            normalize_dep_name("@executable_path/libfoo.dylib"),
            "libfoo.dylib"
        );
        assert_eq!(
            normalize_dep_name("/usr/local/lib/libz.dylib"),
            "libz.dylib"
        );
        assert_eq!(normalize_dep_name("C:\\Windows\\foo.dll"), "foo.dll");
        assert_eq!(normalize_dep_name("libopenblas.so.0"), "libopenblas.so.0");
    }

    #[test]
    fn is_linux_system_so_matches_glibc_and_musl_runtime_libs() {
        for lib in [
            "libc.so.6",
            "ld-linux-x86-64.so.2",
            "libc.musl-x86_64.so.1",
            "libc.musl-aarch64.so.1",
            "ld-musl-x86_64.so.1",
            "ld-musl-aarch64.so.1",
            "LIBC.MUSL-X86_64.SO.1",
            "libgcc_s.so.1",
            "libstdc++.so.6",
            "libpython3.12.so.1.0",
        ] {
            assert!(is_linux_system_so(lib), "expected system SO: {lib}");
        }
        for other in ["libopenblas.so.0", "libssl.so.3", "libz.so.1"] {
            assert!(!is_linux_system_so(other), "unexpected system SO: {other}");
        }
    }

    #[test]
    fn is_windows_system_dll_matches_wave3a_system_dlls() {
        for dll in [
            "setupapi.dll",
            "SETUPAPI.DLL",
            "dxgi.dll",
            "pdh.dll",
            "powrprof.dll",
            "webservices.dll",
            "mscoree.dll",
            "wsock32.dll",
            "WSOCK32.dll",
            "wininet.dll",
            "WININET.dll",
            "ncrypt.dll",
            "wintrust.dll",
            "WINTRUST.DLL",
            "imagehlp.dll",
            "IMAGEHLP.DLL",
        ] {
            assert!(is_windows_system_dll(dll), "expected system DLL: {dll}");
        }
        assert!(!is_windows_system_dll("mupdfcpp64.dll"));
        assert!(!is_windows_system_dll("vcomp140.dll"));
    }
}
