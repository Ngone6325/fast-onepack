use std::fs;
use std::path::Path;

use goblin::Object;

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
    )
}

fn is_linux_system_so(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("libc.so")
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
