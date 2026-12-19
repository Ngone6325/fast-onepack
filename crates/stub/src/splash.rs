//! Optional native startup splash screen (Windows Win32 + built-in GDI+, zero extra crates).
//!
//! Displays a borderless centered topmost BMP/PNG image while `libpython` initializes, and closes
//! immediately when Python calls `_fast_onepack.close_splash()` or when the process exits.

use std::path::Path;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::JoinHandle;

    #[repr(C)]
    struct GdiplusStartupInput {
        gdiplus_version: u32,
        debug_event_callback: *mut c_void,
        suppress_background_thread: i32,
        suppress_external_codecs: i32,
    }

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: *mut c_void,
        h_icon: *mut c_void,
        h_cursor: *mut c_void,
        hbr_background: *mut c_void,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    #[repr(C)]
    struct Bitmap {
        bm_type: i32,
        bm_width: i32,
        bm_height: i32,
        bm_width_bytes: i32,
        bm_planes: u16,
        bm_bits_pixel: u16,
        bm_bits: *mut c_void,
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: *mut c_void,
        f_erase: i32,
        rc_paint: [i32; 4],
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            hwnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(
            lp_msg: *mut Msg,
            hwnd: *mut c_void,
            min_filter: u32,
            max_filter: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const Msg) -> i32;
        fn DispatchMessageW(lp_msg: *const Msg) -> isize;
        fn PostMessageW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn PostQuitMessage(exit_code: i32);
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn BeginPaint(hwnd: *mut c_void, lp_paint: *mut PaintStruct) -> *mut c_void;
        fn EndPaint(hwnd: *mut c_void, lp_paint: *const PaintStruct) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn UpdateWindow(hwnd: *mut c_void) -> i32;
        fn LoadImageW(
            h_inst: *mut c_void,
            name: *const u16,
            image_type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> *mut c_void;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn GetObjectW(h: *mut c_void, c: i32, pv: *mut c_void) -> i32;
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn BitBlt(
            hdc: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            hdc_src: *mut c_void,
            x1: i32,
            y1: i32,
            rop: u32,
        ) -> i32;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn DeleteObject(ho: *mut c_void) -> i32;
    }

    #[link(name = "gdiplus")]
    unsafe extern "system" {
        fn GdiplusStartup(
            token: *mut usize,
            input: *const GdiplusStartupInput,
            output: *mut c_void,
        ) -> i32;
        fn GdiplusShutdown(token: usize);
        fn GdipCreateBitmapFromFile(filename: *const u16, bitmap: *mut *mut c_void) -> i32;
        fn GdipCreateHBITMAPFromBitmap(
            bitmap: *mut c_void,
            hbm_return: *mut *mut c_void,
            background: u32,
        ) -> i32;
        fn GdipDisposeImage(image: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    }

    const WM_DESTROY: u32 = 0x0002;
    const WM_PAINT: u32 = 0x000F;
    const WM_CLOSE: u32 = 0x0010;
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const IMAGE_BITMAP: u32 = 0;
    const LR_LOADFROMFILE: u32 = 0x0010;
    const SRCCOPY: u32 = 0x00CC_0020;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;

    static SPLASH_HWND: AtomicUsize = AtomicUsize::new(0);
    static SPLASH_HBITMAP: AtomicUsize = AtomicUsize::new(0);
    static CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);
    static SPLASH_THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

    unsafe extern "system" fn wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        match msg {
            WM_PAINT => unsafe {
                let mut ps = PaintStruct {
                    hdc: ptr::null_mut(),
                    f_erase: 0,
                    rc_paint: [0; 4],
                    f_restore: 0,
                    f_inc_update: 0,
                    rgb_reserved: [0; 32],
                };
                let hdc = BeginPaint(hwnd, &mut ps);
                let hbm = SPLASH_HBITMAP.load(Ordering::Relaxed) as *mut c_void;
                if !hbm.is_null() {
                    let mut bm = Bitmap {
                        bm_type: 0,
                        bm_width: 0,
                        bm_height: 0,
                        bm_width_bytes: 0,
                        bm_planes: 0,
                        bm_bits_pixel: 0,
                        bm_bits: ptr::null_mut(),
                    };
                    if GetObjectW(
                        hbm,
                        std::mem::size_of::<Bitmap>() as i32,
                        &mut bm as *mut _ as *mut c_void,
                    ) != 0
                    {
                        let mem_dc = CreateCompatibleDC(hdc);
                        let old = SelectObject(mem_dc, hbm);
                        let _ = BitBlt(hdc, 0, 0, bm.bm_width, bm.bm_height, mem_dc, 0, 0, SRCCOPY);
                        SelectObject(mem_dc, old);
                        DeleteDC(mem_dc);
                    }
                }
                EndPaint(hwnd, &ps);
                0
            },
            WM_CLOSE => unsafe {
                DestroyWindow(hwnd);
                0
            },
            WM_DESTROY => unsafe {
                SPLASH_HWND.store(0, Ordering::Release);
                PostQuitMessage(0);
                0
            },
            _ => unsafe { DefWindowProcW(hwnd, msg, w_param, l_param) },
        }
    }

    fn load_hbitmap(path: &Path) -> Option<(*mut c_void, i32, i32)> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let is_bmp = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("bmp"));

        let hbm = if is_bmp {
            unsafe {
                LoadImageW(
                    ptr::null_mut(),
                    wide.as_ptr(),
                    IMAGE_BITMAP,
                    0,
                    0,
                    LR_LOADFROMFILE,
                )
            }
        } else {
            let input = GdiplusStartupInput {
                gdiplus_version: 1,
                debug_event_callback: ptr::null_mut(),
                suppress_background_thread: 0,
                suppress_external_codecs: 0,
            };
            let mut token: usize = 0;
            let status = unsafe { GdiplusStartup(&mut token, &input, ptr::null_mut()) };
            if status != 0 {
                return None;
            }
            let mut gp_bmp: *mut c_void = ptr::null_mut();
            let mut out_hbm: *mut c_void = ptr::null_mut();
            unsafe {
                if GdipCreateBitmapFromFile(wide.as_ptr(), &mut gp_bmp) == 0 && !gp_bmp.is_null() {
                    let _ = GdipCreateHBITMAPFromBitmap(gp_bmp, &mut out_hbm, 0xFF00_0000);
                    let _ = GdipDisposeImage(gp_bmp);
                }
                GdiplusShutdown(token);
            }
            out_hbm
        };

        if hbm.is_null() {
            return None;
        }
        let mut bm = Bitmap {
            bm_type: 0,
            bm_width: 0,
            bm_height: 0,
            bm_width_bytes: 0,
            bm_planes: 0,
            bm_bits_pixel: 0,
            bm_bits: ptr::null_mut(),
        };
        let ok = unsafe {
            GetObjectW(
                hbm,
                std::mem::size_of::<Bitmap>() as i32,
                &mut bm as *mut _ as *mut c_void,
            )
        };
        if ok == 0 || bm.bm_width <= 0 || bm.bm_height <= 0 {
            unsafe {
                DeleteObject(hbm);
            }
            return None;
        }
        Some((hbm, bm.bm_width, bm.bm_height))
    }

    pub fn show(image_path: &Path) {
        if !image_path.is_file() {
            return;
        }
        CLOSE_REQUESTED.store(false, Ordering::Release);
        let owned = image_path.to_path_buf();
        let handle = std::thread::spawn(move || {
            let Some((hbm, width, height)) = load_hbitmap(&owned) else {
                return;
            };
            if CLOSE_REQUESTED.load(Ordering::Acquire) {
                unsafe {
                    DeleteObject(hbm);
                }
                return;
            }
            SPLASH_HBITMAP.store(hbm as usize, Ordering::Release);
            let class_name: Vec<u16> = "FastOnepackSplash"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let title: Vec<u16> = "Loading".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let h_inst = GetModuleHandleW(ptr::null());
                let wc = WndClassW {
                    style: 0,
                    lpfn_wnd_proc: Some(wnd_proc),
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: h_inst,
                    h_icon: ptr::null_mut(),
                    h_cursor: ptr::null_mut(),
                    hbr_background: ptr::null_mut(),
                    lpsz_menu_name: ptr::null(),
                    lpsz_class_name: class_name.as_ptr(),
                };
                let _ = RegisterClassW(&wc);
                let sx = GetSystemMetrics(SM_CXSCREEN);
                let sy = GetSystemMetrics(SM_CYSCREEN);
                let x = ((sx - width) / 2).max(0);
                let y = ((sy - height) / 2).max(0);
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP | WS_VISIBLE,
                    x,
                    y,
                    width,
                    height,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    h_inst,
                    ptr::null_mut(),
                );
                if hwnd.is_null() {
                    let old_bm = SPLASH_HBITMAP.swap(0, Ordering::AcqRel) as *mut c_void;
                    if !old_bm.is_null() {
                        DeleteObject(old_bm);
                    }
                    return;
                }
                SPLASH_HWND.store(hwnd as usize, Ordering::Release);
                if CLOSE_REQUESTED.load(Ordering::Acquire) {
                    let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                UpdateWindow(hwnd);

                let mut msg = Msg {
                    hwnd: ptr::null_mut(),
                    message: 0,
                    w_param: 0,
                    l_param: 0,
                    time: 0,
                    pt_x: 0,
                    pt_y: 0,
                };
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let old_bm = SPLASH_HBITMAP.swap(0, Ordering::AcqRel) as *mut c_void;
                if !old_bm.is_null() {
                    DeleteObject(old_bm);
                }
            }
        });
        if let Ok(mut slot) = SPLASH_THREAD.lock() {
            *slot = Some(handle);
        }
    }

    pub fn close() {
        CLOSE_REQUESTED.store(true, Ordering::Release);
        let hwnd = SPLASH_HWND.load(Ordering::Acquire) as *mut c_void;
        if !hwnd.is_null() {
            unsafe {
                let _ = PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        if let Ok(mut slot) = SPLASH_THREAD.lock()
            && let Some(handle) = slot.take()
        {
            let _ = handle.join();
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn show(_image_path: &Path) {}
    pub fn close() {}
}

pub fn show_splash(image_path: &Path) {
    imp::show(image_path);
}

pub fn close_splash() {
    imp::close();
}
