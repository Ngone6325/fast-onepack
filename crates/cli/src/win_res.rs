//! Pure-Rust PE icon (`.ico`), `VS_VERSIONINFO`, and `RT_MANIFEST` builders plus Windows resource updater.

use std::path::Path;

use anyhow::Result;
#[cfg(any(windows, test))]
use anyhow::{Context, bail};

/// DPI awareness mode embedded into Windows `RT_MANIFEST` (`dpiAware` / `dpiAwareness`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiAwareMode {
    PerMonitorV2,
    System,
    Unaware,
}

impl DpiAwareMode {
    /// Parse a CLI/config string into a [`DpiAwareMode`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "per-monitor-v2" | "per_monitor_v2" | "permonitorv2" => Ok(Self::PerMonitorV2),
            "system" => Ok(Self::System),
            "unaware" => Ok(Self::Unaware),
            other => anyhow::bail!(
                "invalid --dpi-aware value '{other}' (expected per-monitor-v2, system, or unaware)"
            ),
        }
    }
}

/// Build a UTF-8 Windows assembly manifest v1 XML payload (`RT_MANIFEST`, type 24, id 1).
pub fn build_manifest_xml(uac_admin: bool, dpi_aware: Option<DpiAwareMode>) -> String {
    let exec_level = if uac_admin {
        "requireAdministrator"
    } else {
        "asInvoker"
    };
    let dpi_section = match dpi_aware {
        Some(mode) => {
            let (legacy, modern) = match mode {
                DpiAwareMode::PerMonitorV2 => ("true/pm", "PerMonitorV2"),
                DpiAwareMode::System => ("true", "System"),
                DpiAwareMode::Unaware => ("false", "Unaware"),
            };
            format!(
                r#"
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">{legacy}</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">{modern}</dpiAwareness>
    </windowsSettings>
  </application>"#
            )
        }
        None => String::new(),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="{exec_level}" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>{dpi_section}
</assembly>
"#
    )
}

/// Version metadata embedded into Windows PE `RT_VERSION` (`VS_VERSIONINFO`) resources.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Debug, Clone, Default)]
pub struct VersionInfo {
    pub file_version: String,
    pub product_version: String,
    pub file_description: String,
    pub company_name: String,
    pub product_name: String,
    pub internal_name: String,
    pub original_filename: String,
    pub legal_copyright: String,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
impl VersionInfo {
    pub fn is_empty(&self) -> bool {
        self.file_version.is_empty()
            && self.product_version.is_empty()
            && self.file_description.is_empty()
            && self.company_name.is_empty()
            && self.product_name.is_empty()
            && self.legal_copyright.is_empty()
    }
}

/// Parsed icon payload ready for `UpdateResourceW` (`RT_ICON` entries + `RT_GROUP_ICON` directory).
#[cfg(any(windows, test))]
#[derive(Debug, Clone)]
pub struct IconResources {
    pub images: Vec<(u16, Vec<u8>)>,
    pub group_dir: Vec<u8>,
}

/// Parse a Windows `.ico` file into individual `RT_ICON` blobs and a matching `RT_GROUP_ICON` block.
#[cfg(any(windows, test))]
pub fn build_icon_resources(ico_bytes: &[u8]) -> Result<IconResources> {
    if ico_bytes.len() < 6 {
        bail!("invalid .ico file: smaller than 6-byte ICONDIR header");
    }
    let reserved = u16::from_le_bytes([ico_bytes[0], ico_bytes[1]]);
    let res_type = u16::from_le_bytes([ico_bytes[2], ico_bytes[3]]);
    let count = u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]);
    if reserved != 0 || res_type != 1 || count == 0 {
        bail!(
            "invalid .ico header (reserved={reserved}, type={res_type}, count={count}); expected ICON resource"
        );
    }
    let table_end = 6usize
        .checked_add(usize::from(count).checked_mul(16).context("ico overflow")?)
        .context("ico overflow")?;
    if ico_bytes.len() < table_end {
        bail!("invalid .ico file: truncated ICONDIRENTRY table");
    }

    let mut group_dir = Vec::with_capacity(6 + usize::from(count) * 14);
    group_dir.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group_dir.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (icon)
    group_dir.extend_from_slice(&count.to_le_bytes()); // idCount

    let mut images = Vec::with_capacity(usize::from(count));
    for idx in 0..usize::from(count) {
        let base = 6 + idx * 16;
        let entry = &ico_bytes[base..base + 16];
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let image_offset =
            u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let img_end = image_offset
            .checked_add(bytes_in_res)
            .context("ico image offset overflow")?;
        if bytes_in_res == 0 || img_end > ico_bytes.len() {
            bail!(
                "invalid .ico image #{idx}: offset={image_offset} len={bytes_in_res} exceeds file size {}",
                ico_bytes.len()
            );
        }
        let icon_id = (idx + 1) as u16;
        // GRPICONDIRENTRY copies the first 12 bytes of ICONDIRENTRY and appends `u16` resource ID.
        group_dir.extend_from_slice(&entry[..12]);
        group_dir.extend_from_slice(&icon_id.to_le_bytes());
        images.push((icon_id, ico_bytes[image_offset..img_end].to_vec()));
    }

    Ok(IconResources { images, group_dir })
}

/// Parse a dotted version string like `"1.2.3"` or `"1.2.3.4"` into 4 `u16` components.
#[cfg(any(windows, test))]
pub fn parse_version_quad(raw: &str) -> [u16; 4] {
    let mut parts = [0u16; 4];
    for (slot, seg) in parts.iter_mut().zip(raw.split('.')) {
        let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
        *slot = digits.parse::<u16>().unwrap_or(0);
    }
    parts
}

#[cfg(any(windows, test))]
fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for unit in s.encode_utf16() {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
}

#[cfg(any(windows, test))]
fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

#[cfg(any(windows, test))]
fn begin_ver_block(buf: &mut Vec<u8>, w_value_len: u16, w_type: u16, key: &str) -> usize {
    pad4(buf);
    let start = buf.len();
    buf.extend_from_slice(&0u16.to_le_bytes()); // wLength placeholder
    buf.extend_from_slice(&w_value_len.to_le_bytes());
    buf.extend_from_slice(&w_type.to_le_bytes());
    push_utf16_nul(buf, key);
    pad4(buf);
    start
}

#[cfg(any(windows, test))]
fn end_ver_block(buf: &mut [u8], start: usize) {
    let len = (buf.len() - start) as u16;
    buf[start..start + 2].copy_from_slice(&len.to_le_bytes());
}

/// Build a binary Win32 `VS_VERSIONINFO` resource payload (`RT_VERSION`, ID 1).
#[cfg(any(windows, test))]
pub fn build_version_info_resource(info: &VersionInfo) -> Vec<u8> {
    let fv = parse_version_quad(if info.file_version.is_empty() {
        "0.1.0.0"
    } else {
        &info.file_version
    });
    let pv = parse_version_quad(if info.product_version.is_empty() {
        if info.file_version.is_empty() {
            "0.1.0.0"
        } else {
            &info.file_version
        }
    } else {
        &info.product_version
    });
    let fv_str = if info.file_version.is_empty() {
        format!("{}.{}.{}.{}", fv[0], fv[1], fv[2], fv[3])
    } else {
        info.file_version.clone()
    };
    let pv_str = if info.product_version.is_empty() {
        fv_str.clone()
    } else {
        info.product_version.clone()
    };

    let mut buf = Vec::with_capacity(512);
    // VS_VERSIONINFO root (wValueLength = 52 bytes for VS_FIXEDFILEINFO, wType = 0 binary).
    let root = begin_ver_block(&mut buf, 52, 0, "VS_VERSION_INFO");
    let fv_ms = (u32::from(fv[0]) << 16) | u32::from(fv[1]);
    let fv_ls = (u32::from(fv[2]) << 16) | u32::from(fv[3]);
    let pv_ms = (u32::from(pv[0]) << 16) | u32::from(pv[1]);
    let pv_ls = (u32::from(pv[2]) << 16) | u32::from(pv[3]);
    buf.extend_from_slice(&0xFEEF_04BDu32.to_le_bytes()); // dwSignature
    buf.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // dwStrucVersion
    buf.extend_from_slice(&fv_ms.to_le_bytes());
    buf.extend_from_slice(&fv_ls.to_le_bytes());
    buf.extend_from_slice(&pv_ms.to_le_bytes());
    buf.extend_from_slice(&pv_ls.to_le_bytes());
    buf.extend_from_slice(&0x0000_003Fu32.to_le_bytes()); // dwFileFlagsMask
    buf.extend_from_slice(&0u32.to_le_bytes()); // dwFileFlags
    buf.extend_from_slice(&0x0004_0004u32.to_le_bytes()); // dwFileOS = VOS_NT_WINDOWS32
    buf.extend_from_slice(&0x0000_0001u32.to_le_bytes()); // dwFileType = VFT_APP
    buf.extend_from_slice(&0u32.to_le_bytes()); // dwFileSubtype
    buf.extend_from_slice(&0u32.to_le_bytes()); // dwFileDateMS
    buf.extend_from_slice(&0u32.to_le_bytes()); // dwFileDateLS

    // StringFileInfo -> StringTable("040904B0") -> Strings.
    let sfi = begin_ver_block(&mut buf, 0, 1, "StringFileInfo");
    let st = begin_ver_block(&mut buf, 0, 1, "040904B0");
    let pairs = [
        ("CompanyName", info.company_name.as_str()),
        ("FileDescription", info.file_description.as_str()),
        ("FileVersion", fv_str.as_str()),
        ("InternalName", info.internal_name.as_str()),
        ("LegalCopyright", info.legal_copyright.as_str()),
        ("OriginalFilename", info.original_filename.as_str()),
        ("ProductName", info.product_name.as_str()),
        ("ProductVersion", pv_str.as_str()),
    ];
    for (k, v) in pairs {
        if v.is_empty() {
            continue;
        }
        let val_units = (v.encode_utf16().count() + 1) as u16;
        let entry = begin_ver_block(&mut buf, val_units, 1, k);
        push_utf16_nul(&mut buf, v);
        end_ver_block(&mut buf, entry);
    }
    end_ver_block(&mut buf, st);
    end_ver_block(&mut buf, sfi);

    // VarFileInfo -> Translation [0x0409 (EN-US), 0x04B0 (Unicode)].
    let vfi = begin_ver_block(&mut buf, 0, 1, "VarFileInfo");
    let var = begin_ver_block(&mut buf, 4, 0, "Translation");
    buf.extend_from_slice(&0x0409u16.to_le_bytes());
    buf.extend_from_slice(&0x04B0u16.to_le_bytes());
    end_ver_block(&mut buf, var);
    end_ver_block(&mut buf, vfi);

    end_ver_block(&mut buf, root);
    buf
}

/// Apply `.ico` icon, `VS_VERSIONINFO`, and/or `RT_MANIFEST` resources to a standalone Windows stub PE file
/// BEFORE any `FOPK` archive overlay is appended.
#[cfg(windows)]
pub fn apply_windows_resources(
    exe_path: &Path,
    icon_path: Option<&Path>,
    version_info: Option<&VersionInfo>,
    manifest_xml: Option<&str>,
) -> Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn BeginUpdateResourceW(p_file_name: *const u16, b_delete_existing: i32) -> *mut c_void;
        fn UpdateResourceW(
            h_update: *mut c_void,
            lp_type: *const u16,
            lp_name: *const u16,
            w_language: u16,
            lp_data: *const c_void,
            cb_data: u32,
        ) -> i32;
        fn EndUpdateResourceW(h_update: *mut c_void, f_discard: i32) -> i32;
    }

    const fn make_int_resource(id: u16) -> *const u16 {
        std::ptr::without_provenance(id as usize)
    }

    const RT_ICON: *const u16 = make_int_resource(3);
    const RT_GROUP_ICON: *const u16 = make_int_resource(14);
    const RT_VERSION: *const u16 = make_int_resource(16);
    const RT_MANIFEST: *const u16 = make_int_resource(24);
    const LANG_EN_US: u16 = 0x0409;

    let icon_res = match icon_path {
        Some(p) => {
            let bytes =
                std::fs::read(p).with_context(|| format!("failed to read icon {}", p.display()))?;
            Some(build_icon_resources(&bytes)?)
        }
        None => None,
    };
    let ver_bytes = version_info
        .filter(|v| !v.is_empty())
        .map(build_version_info_resource);
    let manifest_bytes = manifest_xml.filter(|s| !s.is_empty()).map(str::as_bytes);

    if icon_res.is_none() && ver_bytes.is_none() && manifest_bytes.is_none() {
        return Ok(());
    }

    let wide_path: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe { BeginUpdateResourceW(wide_path.as_ptr(), 0) };
    if handle.is_null() {
        bail!(
            "BeginUpdateResourceW failed for {}: {}",
            exe_path.display(),
            std::io::Error::last_os_error()
        );
    }

    let update_res = (|| -> Result<()> {
        if let Some(icon) = icon_res {
            for (id, data) in &icon.images {
                let ok = unsafe {
                    UpdateResourceW(
                        handle,
                        RT_ICON,
                        make_int_resource(*id),
                        LANG_EN_US,
                        data.as_ptr() as *const c_void,
                        data.len() as u32,
                    )
                };
                if ok == 0 {
                    bail!(
                        "UpdateResourceW(RT_ICON #{id}) failed: {}",
                        std::io::Error::last_os_error()
                    );
                }
            }
            let ok = unsafe {
                UpdateResourceW(
                    handle,
                    RT_GROUP_ICON,
                    make_int_resource(1),
                    LANG_EN_US,
                    icon.group_dir.as_ptr() as *const c_void,
                    icon.group_dir.len() as u32,
                )
            };
            if ok == 0 {
                bail!(
                    "UpdateResourceW(RT_GROUP_ICON) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        if let Some(bytes) = ver_bytes {
            let ok = unsafe {
                UpdateResourceW(
                    handle,
                    RT_VERSION,
                    make_int_resource(1),
                    LANG_EN_US,
                    bytes.as_ptr() as *const c_void,
                    bytes.len() as u32,
                )
            };
            if ok == 0 {
                bail!(
                    "UpdateResourceW(RT_VERSION) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        if let Some(bytes) = manifest_bytes {
            let ok = unsafe {
                UpdateResourceW(
                    handle,
                    RT_MANIFEST,
                    make_int_resource(1),
                    LANG_EN_US,
                    bytes.as_ptr() as *const c_void,
                    bytes.len() as u32,
                )
            };
            if ok == 0 {
                bail!(
                    "UpdateResourceW(RT_MANIFEST) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        Ok(())
    })();

    if let Err(err) = update_res {
        unsafe {
            let _ = EndUpdateResourceW(handle, 1);
        }
        return Err(err);
    }

    let commit = unsafe { EndUpdateResourceW(handle, 0) };
    if commit == 0 {
        bail!(
            "EndUpdateResourceW failed for {}: {}",
            exe_path.display(),
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn apply_windows_resources(
    _exe_path: &Path,
    icon_path: Option<&Path>,
    version_info: Option<&VersionInfo>,
    manifest_xml: Option<&str>,
) -> Result<()> {
    if icon_path.is_some()
        || version_info.is_some_and(|v| !v.is_empty())
        || manifest_xml.is_some_and(|s| !s.is_empty())
    {
        eprintln!(
            "[fast-onepack] warning: embedding Windows PE icon/version/manifest resources requires a Windows host; skipping"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ico_and_builds_group_dir() {
        // Minimal valid 1-image ICO header + 16-byte entry + 8-byte payload.
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // type = icon
        ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1
        ico.extend_from_slice(&[16, 16, 0, 0]); // w, h, colors, reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bit count
        ico.extend_from_slice(&8u32.to_le_bytes()); // bytes_in_res
        ico.extend_from_slice(&22u32.to_le_bytes()); // offset = 6 + 16
        ico.extend_from_slice(&[0x89, b'P', b'N', b'G', 1, 2, 3, 4]);

        let res = build_icon_resources(&ico).unwrap();
        assert_eq!(res.images.len(), 1);
        assert_eq!(res.images[0].0, 1);
        assert_eq!(res.images[0].1.len(), 8);
        assert_eq!(res.group_dir.len(), 6 + 14);
        assert_eq!(
            u16::from_le_bytes([res.group_dir[18], res.group_dir[19]]),
            1
        );
    }

    #[test]
    fn rejects_corrupt_ico_files() {
        assert!(build_icon_resources(&[0, 0]).is_err());
        // Cursor (type=2) instead of icon (type=1).
        assert!(build_icon_resources(&[0, 0, 2, 0, 1, 0]).is_err());
    }

    #[test]
    fn builds_aligned_version_info_resource() {
        let info = VersionInfo {
            file_version: "1.2.3".into(),
            product_version: "1.2.3.4".into(),
            file_description: "Demo GUI".into(),
            company_name: "Acme".into(),
            product_name: "DemoApp".into(),
            internal_name: "demo".into(),
            original_filename: "demo.exe".into(),
            legal_copyright: "Copyright (c) 2026".into(),
        };
        let bytes = build_version_info_resource(&info);
        let declared_len = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
        assert_eq!(declared_len, bytes.len());
        // Fixed file info signature `0xFEEF04BD` appears after aligned header.
        let sig = 0xFEEF_04BDu32.to_le_bytes();
        assert!(bytes.windows(4).any(|w| w == sig));
        assert_eq!(parse_version_quad("1.2.3"), [1, 2, 3, 0]);
        assert_eq!(parse_version_quad("2.5.10.99-beta"), [2, 5, 10, 99]);
    }

    #[test]
    fn parses_dpi_aware_modes() {
        assert_eq!(
            DpiAwareMode::parse("per-monitor-v2").unwrap(),
            DpiAwareMode::PerMonitorV2
        );
        assert_eq!(
            DpiAwareMode::parse("PerMonitorV2").unwrap(),
            DpiAwareMode::PerMonitorV2
        );
        assert_eq!(DpiAwareMode::parse("system").unwrap(), DpiAwareMode::System);
        assert_eq!(
            DpiAwareMode::parse("unaware").unwrap(),
            DpiAwareMode::Unaware
        );
        assert!(DpiAwareMode::parse("bogus").is_err());
    }

    #[test]
    fn builds_manifest_xml_for_all_uac_and_dpi_combinations() {
        let admin_only = build_manifest_xml(true, None);
        assert!(
            admin_only.starts_with(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#)
        );
        assert!(admin_only.contains(r#"level="requireAdministrator""#));
        assert!(!admin_only.contains("dpiAwareness"));

        let pm_v2 = build_manifest_xml(false, Some(DpiAwareMode::PerMonitorV2));
        assert!(pm_v2.contains(r#"level="asInvoker""#));
        assert!(pm_v2.contains(">true/pm</dpiAware>"));
        assert!(pm_v2.contains(">PerMonitorV2</dpiAwareness>"));

        let admin_sys = build_manifest_xml(true, Some(DpiAwareMode::System));
        assert!(admin_sys.contains(r#"level="requireAdministrator""#));
        assert!(admin_sys.contains(">true</dpiAware>"));
        assert!(admin_sys.contains(">System</dpiAwareness>"));

        let unaware = build_manifest_xml(false, Some(DpiAwareMode::Unaware));
        assert!(unaware.contains(r#"level="asInvoker""#));
        assert!(unaware.contains(">false</dpiAware>"));
        assert!(unaware.contains(">Unaware</dpiAwareness>"));
    }
}
