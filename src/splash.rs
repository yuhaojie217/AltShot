// Startup splash animation: 16-frame sprite sheet, uniform 88 ms per frame
// (about 1.41 s total), shown on every launch unless disabled in settings.
// Per-pixel-alpha layered window, click to skip, never steals focus, no sound.

use std::cell::RefCell;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const SPLASH_SHEET: &[u8] = include_bytes!("../assets/altshot_splash_full_280x132_16f.png");
pub const FRAME_W: u32 = 280; // logical width (2x window is 560 px)
pub const FRAME_H: u32 = 132; // logical height (2x window is 264 px)
pub const FRAME_COUNT: usize = 16;
pub const FRAME_MS: u32 = 88; // uniform pace, about 1.41 s total

const SPLASH_CLASS: PCWSTR = w!("AltShot.Splash");
const SPLASH_TIMER: usize = 1;

struct SplashState {
    frames: Vec<std::rc::Rc<[u8]>>, // premultiplied BGRA, top-down
    w: i32,
    h: i32,
    idx: usize,
    test_mode: bool,
}

thread_local! {
    static SPLASH: RefCell<Option<SplashState>> = const { RefCell::new(None) };
}

fn decode_frames(w: i32, h: i32) -> Option<Vec<std::rc::Rc<[u8]>>> {
    let sheet = image::load_from_memory(SPLASH_SHEET).ok()?.to_rgba8();
    if sheet.width() < FRAME_W * FRAME_COUNT as u32 || sheet.height() < FRAME_H {
        return None;
    }
    let mut frames = Vec::with_capacity(FRAME_COUNT);
    for i in 0..FRAME_COUNT {
        let frame =
            image::imageops::crop_imm(&sheet, FRAME_W * i as u32, 0, FRAME_W, FRAME_H).to_image();
        let scaled = image::imageops::resize(
            &frame,
            w as u32,
            h as u32,
            image::imageops::FilterType::Nearest,
        );
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for (dst, px) in bgra.chunks_exact_mut(4).zip(scaled.pixels()) {
            let a = px[3] as u32;
            dst[0] = (px[2] as u32 * a / 255) as u8;
            dst[1] = (px[1] as u32 * a / 255) as u8;
            dst[2] = (px[0] as u32 * a / 255) as u8;
            dst[3] = px[3];
        }
        frames.push(bgra.into());
    }
    Some(frames)
}

unsafe fn render_frame(hwnd: HWND) {
    let data = SPLASH.with(|s| {
        let s = s.borrow();
        let st = s.as_ref()?;
        Some((std::rc::Rc::clone(&st.frames[st.idx]), st.w, st.h))
    });
    let Some((pixels, w, h)) = data else { return };

    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = w;
    info.bmiHeader.biHeight = -h;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(
        HDC::default(),
        &info,
        DIB_RGB_COLORS,
        &mut bits,
        HANDLE::default(),
        0,
    ) else {
        return;
    };
    if bits.is_null() {
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        return;
    }
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
    let dc = CreateCompatibleDC(HDC::default());
    let old = SelectObject(dc, HGDIOBJ(bmp.0));

    let mut rc = RECT::default();
    let _ = GetWindowRect(hwnd, &mut rc);
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let screen = GetDC(HWND::default());
    let _ = UpdateLayeredWindow(
        hwnd,
        screen,
        Some(&POINT {
            x: rc.left,
            y: rc.top,
        }),
        Some(&SIZE { cx: w, cy: h }),
        dc,
        Some(&POINT::default()),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    let _ = ReleaseDC(HWND::default(), screen);
    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(dc);
}

unsafe extern "system" fn splash_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let done = SPLASH.with(|s| {
                let mut s = s.borrow_mut();
                match s.as_mut() {
                    Some(st) => {
                        st.idx += 1;
                        st.idx >= FRAME_COUNT
                    }
                    None => true,
                }
            });
            if done {
                let _ = DestroyWindow(hwnd);
            } else {
                render_frame(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, SPLASH_TIMER);
            let test_mode = SPLASH.with(|s| {
                s.borrow_mut()
                    .take()
                    .map(|st| st.test_mode)
                    .unwrap_or(false)
            });
            if test_mode {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Show the splash centered on the primary work area. Returns false when the
/// sprite sheet cannot be decoded (the app then just starts without it).
pub fn show_splash(test_mode: bool) -> bool {
    unsafe {
        let dpi = GetDpiForSystem().max(96) as i32;
        // Pixel art needs uniformly sized source pixels. Round half steps down.
        let factor = ((2 * dpi + 47) / 96).clamp(2, 6);
        let w = FRAME_W as i32 * factor;
        let h = FRAME_H as i32 * factor;
        let Some(frames) = decode_frames(w, h) else {
            return false;
        };

        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(splash_proc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: SPLASH_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc); // harmless if already registered

        let mut area = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut area as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_err()
        {
            area = RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            };
        }
        let x = area.left + (area.right - area.left - w) / 2;
        let y = area.top + (area.bottom - area.top - h) / 2;

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            SPLASH_CLASS,
            w!("AltShot"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            inst,
            None,
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            return false;
        }
        SPLASH.with(|s| {
            *s.borrow_mut() = Some(SplashState {
                frames,
                w,
                h,
                idx: 0,
                test_mode,
            });
        });
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        render_frame(hwnd);
        SetTimer(hwnd, SPLASH_TIMER, FRAME_MS, None);
        true
    }
}

#[cfg(test)]
#[test]
fn pixel_art_frames_keep_integral_edges() {
    let frames = decode_frames(560, 264).unwrap();
    assert_eq!(frames.len(), 16);
    for frame in frames {
        assert_eq!(frame.len(), 560 * 264 * 4);
        for pair in frame.chunks_exact(560 * 8) {
            assert_eq!(&pair[..560 * 4], &pair[560 * 4..]);
            assert!(pair.chunks_exact(8).all(|p| p[..4] == p[4..]));
        }
    }
}
