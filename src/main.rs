// AltShot: lightweight region screenshot / long screenshot / region recording / OCR / screen pin & quick save.
// Pure Win32 via the `windows` crate. Alt+1..5 capture suite + Alt+F pin + Alt+S quick save.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod pin_hotkeys;
mod pin_store;
mod pin_ui;
mod recorder;
mod splash;
mod translate_ui;
mod ui;

use std::ffi::OsStr;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::Mutex;

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_LONG_STATUS: u32 = WM_APP + 2;
const WM_LONG_DONE: u32 = WM_APP + 3;
const WM_LONG_BEGIN: u32 = WM_APP + 4;
const WM_TRANSLATE_RESULT: u32 = WM_APP + 5;
const HOTKEY_LONG_SPACE: i32 = 99;
static LONG_AUTO: AtomicBool = AtomicBool::new(false);
static LONG_FRAMES: AtomicUsize = AtomicUsize::new(0);
static LONG_TOTAL: AtomicI32 = AtomicI32::new(0);
static LONG_POS: AtomicI32 = AtomicI32::new(0);
const MENU_SHOT: usize = 101;
const MENU_LONG: usize = 102;
const MENU_RECORD: usize = 103;
const MENU_OCR: usize = 104;
const MENU_FOLDER: usize = 105;
const MENU_AUTOSTART: usize = 106;
const MENU_EXIT: usize = 107;
const MENU_TRANSLATE: usize = 108;
const MENU_AUDIO: usize = 109;
const MENU_PIN: usize = 110;
const MENU_SAVE_CLIP: usize = 111;
const MENU_CLOSE_PINS: usize = 112;
const MENU_SETTINGS: usize = 113;
const MENU_VIDEO: usize = 114;
const WM_QA_PIN_CLIP: u32 = WM_APP + 50;
const WM_QA_SAVE_CLIP: u32 = WM_APP + 51;
const WM_QA_SHOW_SETTINGS: u32 = WM_APP + 52;
const WM_QA_EXIT: u32 = WM_APP + 53;
const OVERLAY_TIMER_SHIFT: usize = 301;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Shot,
    Long,
    Record,
    Ocr,
    Translate,
}

#[derive(Clone)]
struct Frame {
    w: i32,
    h: i32,
    // BGRA, top-down, w*h*4 bytes.
    px: Vec<u8>,
}

impl Frame {
    fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Frame {
        let x = x.clamp(0, self.w - 1);
        let y = y.clamp(0, self.h - 1);
        let w = w.min(self.w - x).max(1);
        let h = h.min(self.h - y).max(1);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for row in 0..h {
            let src = (((y + row) * self.w + x) * 4) as usize;
            let dst = (row * w * 4) as usize;
            px[dst..dst + (w * 4) as usize].copy_from_slice(&self.px[src..src + (w * 4) as usize]);
        }
        Frame { w, h, px }
    }
}

struct App {
    main_hwnd: HWND,
    overlay: HWND,
    mode: Mode,
    frozen: Option<Frame>,
    dimmed: Option<Frame>,
    virt_x: i32,
    virt_y: i32,
    drag_start: Option<(i32, i32)>,
    drag_cur: Option<(i32, i32)>,
    batch_rects: Vec<(i32, i32, i32, i32)>,
    long_busy: bool,
    long_frame: [HWND; 4],
    long_tag: HWND,
    long_status: String,
    popup: HWND,
    popup_edit_orig: HWND,
    popup_edit_trans: HWND,
    popup_btn_trans: HWND,
    popup_btn_orig: HWND,
    popup_btn_close: HWND,
    popup_original: String,
    popup_translated: String,
    popup_prev_focus: HWND,
    popup_fonts: Vec<isize>,
    popup_loading: bool,
    popup_error: bool,
    popup_dpi: u32,
    popup_header_h: i32,
    popup_orig_label_y: i32,
    popup_trans_label_y: i32,
    popup_orig_box: RECT,
    popup_trans_box: RECT,
    popup_hover_close: bool,
    popup_hover_btn: usize,
    popup_dot_phase: usize,
    popup_brush_orig: isize,
    popup_brush_trans: isize,
}

static APP: Mutex<Option<App>> = Mutex::new(None);

/// Payload posted from the translate worker thread to the UI thread.
struct TranslatePayload {
    gen: usize,
    rect: (i32, i32, i32, i32),
    original: String,
    translated: String,
    error: Option<String>,
    loading: bool,
}
static TRANSLATE_GEN: AtomicUsize = AtomicUsize::new(0);
static TRANSLATE_RESULT: Mutex<Option<TranslatePayload>> = Mutex::new(None);
// HWND values are only used on the UI thread.
unsafe impl Send for App {}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn log(msg: &str) {
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("altshot.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 256 * 1024 {
            let _ = std::fs::write(&path, b"");
        }
    }
    let t = unsafe { GetLocalTime() };
    let line = format!(
        "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] {}\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, msg
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

fn log_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("AltShot")
}

fn shots_dir() -> PathBuf {
    let d = pin_ui::current_settings().resolved_shots_dir();
    let _ = std::fs::create_dir_all(&d);
    d
}

fn long_dir() -> PathBuf {
    let d = pin_ui::current_settings().resolved_long_dir();
    let _ = std::fs::create_dir_all(&d);
    d
}

fn videos_dir() -> PathBuf {
    let d = pin_ui::current_settings().resolved_recordings_dir();
    let _ = std::fs::create_dir_all(&d);
    d
}

fn open_folder_dir() -> PathBuf {
    let d = pin_ui::current_settings().resolved_open_folder_dir();
    let _ = std::fs::create_dir_all(&d);
    d
}

// ---------- config (record system audio toggle) ----------

fn config_path() -> PathBuf {
    log_dir().join("config.txt")
}

fn record_audio_enabled() -> bool {
    std::fs::read_to_string(config_path())
        .map(|t| t.lines().any(|l| l.trim() == "record_audio=1"))
        .unwrap_or(false)
}

fn set_record_audio(on: bool) {
    let _ = std::fs::create_dir_all(log_dir());
    let _ = std::fs::write(
        config_path(),
        if on {
            "record_audio=1
"
        } else {
            "record_audio=0
"
        },
    );
    log(&format!("record_audio={}", on));
}

fn timestamp_name(ext: &str) -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "AltShot_{:04}{:02}{:02}_{:02}{:02}{:02}.{}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, ext
    )
}

// ---------- capture ----------

fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let (vx, vy, vw, vh) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        // If metrics came back in logical pixels (125% scaling etc.), scale
        // to physical pixels using DESKTOPHORZRES vs SM_CXSCREEN.
        let mut dm = DEVMODEW::default();
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        let _ = EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm);
        let desktop_w = dm.dmPelsWidth as i32;
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        if desktop_w > screen_w && screen_w > 0 {
            let scale = desktop_w as f64 / screen_w as f64;
            let r = (
                (vx as f64 * scale).round() as i32,
                (vy as f64 * scale).round() as i32,
                (vw as f64 * scale).round() as i32,
                (vh as f64 * scale).round() as i32,
            );
            log(&format!(
                "virtual screen logical {}x{} scaled x{:.2} -> {}x{}",
                vw, vh, scale, r.2, r.3
            ));
            r
        } else {
            (vx, vy, vw, vh)
        }
    }
}

fn capture_region(x: i32, y: i32, w: i32, h: i32) -> Option<Frame> {
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
        let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
        let ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY).is_ok();
        let mut px = vec![0u8; (w * h * 4) as usize];
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let lines = GetDIBits(
            mem_dc,
            bmp,
            0,
            h as u32,
            Some(px.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        if ok && lines != 0 {
            // BitBlt leaves alpha at 0; DWM would treat the overlay as
            // transparent, so force opaque alpha.
            for a in px.iter_mut().skip(3).step_by(4) {
                *a = 255;
            }
            Some(Frame { w, h, px })
        } else {
            log("capture_region failed");
            None
        }
    }
}

// ---------- PNG / clipboard ----------

fn encode_png(frame: &Frame) -> Option<Vec<u8>> {
    let mut rgba = vec![0u8; frame.px.len()];
    for i in (0..frame.px.len()).step_by(4) {
        rgba[i] = frame.px[i + 2];
        rgba[i + 1] = frame.px[i + 1];
        rgba[i + 2] = frame.px[i];
        rgba[i + 3] = 255;
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, frame.w as u32, frame.h as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&rgba).ok()?;
    }
    Some(out)
}

fn save_png(frame: &Frame) -> Option<PathBuf> {
    save_png_to(frame, shots_dir())
}

fn save_png_to(frame: &Frame, dir: PathBuf) -> Option<PathBuf> {
    let bytes = encode_png(frame)?;
    let path = dir.join(timestamp_name("png"));
    std::fs::write(&path, bytes).ok()?;
    log(&format!("saved {}", path.display()));
    Some(path)
}

fn set_clipboard_dib(frame: &Frame) -> bool {
    unsafe {
        let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
        let total = header_size + frame.px.len();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, total) else {
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return false;
        }
        let hdr = BITMAPINFOHEADER {
            biSize: header_size as u32,
            biWidth: frame.w,
            biHeight: frame.h, // bottom-up for CF_DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: frame.px.len() as u32,
            ..Default::default()
        };
        std::ptr::copy_nonoverlapping(&hdr as *const _ as *const u8, ptr, header_size);
        let row = (frame.w * 4) as usize;
        for r in 0..frame.h as usize {
            let src = &frame.px[r * row..(r + 1) * row];
            let dst = ptr.add(header_size + (frame.h as usize - 1 - r) * row);
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst, row);
        }
        let _ = GlobalUnlock(hmem);
        let owner = APP.lock().unwrap().as_ref().map(|app| app.main_hwnd).unwrap_or_default();
        if OpenClipboard(owner).is_err() {
            let _ = GlobalFree(hmem);
            return false;
        }
        let _ = EmptyClipboard();
        let ok = SetClipboardData(8, HANDLE(hmem.0)).is_ok();
        let _ = CloseClipboard();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        ok
    }
}

fn set_clipboard_text(text: &str) -> bool {
    unsafe {
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = units.len() * 2;
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return false;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr, units.len());
        let _ = GlobalUnlock(hmem);
        let owner = APP.lock().unwrap().as_ref().map(|app| app.main_hwnd).unwrap_or_default();
        if OpenClipboard(owner).is_err() {
            let _ = GlobalFree(hmem);
            return false;
        }
        let ok = EmptyClipboard().is_ok() && SetClipboardData(13, HANDLE(hmem.0)).is_ok();
        let _ = CloseClipboard();
        if !ok {
            let _ = GlobalFree(hmem);
        }
        ok
    }
}

// ---------- tray ----------

fn tray_icon() -> HICON {
    // Embedded .ico (blue-white lens + gold star). Pick the 32px PNG
    // entry and create the icon from resource bytes; fall back to the
    // default application icon if parsing fails.
    static ICO: &[u8] = include_bytes!("../assets/altshot.ico");
    unsafe {
        if ICO.len() > 6 {
            let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
            for i in 0..count {
                let e = 6 + i * 16;
                if e + 16 > ICO.len() {
                    break;
                }
                let size = u32::from_le_bytes([ICO[e + 8], ICO[e + 9], ICO[e + 10], ICO[e + 11]]) as usize;
                let off = u32::from_le_bytes([ICO[e + 12], ICO[e + 13], ICO[e + 14], ICO[e + 15]]) as usize;
                let w = ICO[e] as i32;
                if (w == 32 || w == 0) && off + size <= ICO.len() {
                    let icon = CreateIconFromResourceEx(
                        &ICO[off..off + size],
                        true,
                        0x0003_0000,
                        32,
                        32,
                        LR_DEFAULTCOLOR,
                    );
                    if let Ok(icon) = icon {
                        if !icon.is_invalid() {
                            return icon;
                        }
                    }
                }
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

fn build_tray_tip() -> String {
    use pin_store::HotkeyAction as A;
    let mut parts = Vec::new();
    for (act, name) in [
        (A::Shot, "截图"),
        (A::Long, "长图"),
        (A::Record, "录屏"),
        (A::Ocr, "识字"),
        (A::Translate, "翻译"),
        (A::Pin, "贴图"),
        (A::QuickSave, "秒存"),
    ] {
        let k = pin_ui::hotkey_display(act);
        if k != "未设置" {
            parts.push(format!("{k}{name}"));
        }
    }
    if parts.is_empty() {
        "AltShot（托盘菜单操作）".to_string()
    } else {
        format!("AltShot：{}", parts.join(" "))
    }
}

pub(crate) fn refresh_tray_tip() {
    let hwnd = {
        let app = APP.lock().unwrap();
        app.as_ref().map(|a| a.main_hwnd).unwrap_or_default()
    };
    if hwnd.is_invalid() {
        return;
    }
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        let tip = wide(&build_tray_tip());
        nid.szTip[..tip.len().min(127)].copy_from_slice(&tip[..tip.len().min(127)]);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn tray_add(hwnd: HWND) {
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: tray_icon(),
            ..Default::default()
        };
        let tip = wide(&build_tray_tip());
        nid.szTip[..tip.len().min(127)].copy_from_slice(&tip[..tip.len().min(127)]);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn tray_remove(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

const WM_NOTICE: u32 = WM_APP + 6;
static NOTICES: Mutex<std::collections::VecDeque<String>> = Mutex::new(std::collections::VecDeque::new());

fn post_notice(hwnd: HWND, msg: String) {
    if hwnd.is_invalid() { return; }
    let mut pending = NOTICES.lock().unwrap();
    pending.push_back(msg);
    if unsafe { PostMessageW(hwnd, WM_NOTICE, WPARAM(0), LPARAM(0)) }.is_err() {
        pending.pop_back();
    }
}

fn balloon(title: &str, text: &str) {
    // Windows tray balloon notifications were too noisy; every notice now
    // goes through the in-app toast capsule in the bottom-right corner.
    let title = title.trim();
    let text = text.trim();
    let msg = if text.is_empty() {
        title.to_string()
    } else if title.is_empty() || title == "AltShot" {
        text.to_string()
    } else {
        format!("{title}：{text}")
    };
    // Toast is a single line; keep the head of long messages (paths, OCR
    // snippets) so the capsule stays readable instead of overflowing.
    let msg: String = if msg.chars().count() > 64 {
        let head: String = msg.chars().take(63).collect();
        format!("{head}…")
    } else {
        msg
    };
    let hwnd = APP.lock().unwrap().as_ref().map(|app| app.main_hwnd).unwrap_or_default();
    post_notice(hwnd, msg);
}

// ---------- autostart ----------

fn autostart_enabled() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
        .is_err()
        {
            return false;
        }
        let mut buf = [0u8; 1024];
        let mut len = buf.len() as u32;
        let r = RegQueryValueExW(
            key,
            w!("AltShot"),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        );
        let _ = RegCloseKey(key);
        r.is_ok()
    }
}

fn set_autostart(on: bool) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
        .is_err()
        {
            return;
        }
        if on {
            if let Ok(exe) = std::env::current_exe() {
                let val = wide(&format!("\"{}\"", exe.display()));
                let bytes = std::slice::from_raw_parts(val.as_ptr() as *const u8, val.len() * 2);
                let _ = RegSetValueExW(key, w!("AltShot"), 0, REG_SZ, Some(bytes));
                log("autostart enabled");
            }
        } else {
            let _ = RegDeleteValueW(key, w!("AltShot"));
            log("autostart disabled");
        }
        let _ = RegCloseKey(key);
    }
}

// ---------- OCR (Windows.Media.Ocr) ----------

fn ocr_png_bytes(png_bytes: &[u8]) -> Result<String, String> {
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};

    unsafe {
        let _ =
            windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    let stream = InMemoryRandomAccessStream::new().map_err(|e| e.to_string())?;
    let writer = DataWriter::CreateDataWriter(&stream).map_err(|e| e.to_string())?;
    writer.WriteBytes(png_bytes).map_err(|e| e.to_string())?;
    writer
        .StoreAsync()
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?;
    writer
        .FlushAsync()
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?;
    let _ = writer.DetachStream();
    stream.Seek(0).map_err(|e| e.to_string())?;
    let decoder = BitmapDecoder::CreateAsync(&stream)
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?;
    let bitmap = decoder
        .GetSoftwareBitmapAsync()
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?;

    let engine = OcrEngine::TryCreateFromUserProfileLanguages()
        .or_else(|_| {
            let lang = windows::Globalization::Language::CreateLanguage(&HSTRING::from("zh-Hans-CN"))
                .map_err(|e| e)?;
            OcrEngine::TryCreateFromLanguage(&lang)
        })
        .map_err(|e| format!("no OCR engine: {}", e))?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| e.to_string())?
        .get()
        .map_err(|e| e.to_string())?;
    Ok(result.Text().map_err(|e| e.to_string())?.to_string())
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        | 0x3040..=0x30FF | 0xAC00..=0xD7AF
        | 0x3000..=0x303F | 0xFF00..=0xFF65)
}

/// Windows OCR inserts spaces between nearly every Hanzi. Remove spaces
/// adjacent to CJK characters/punctuation, keep spaces inside English
/// text and between English words and numbers.
fn clean_ocr_text(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' || c == '\t' {
            let prev = out.chars().last();
            let next = chars[i + 1..].iter().find(|&&n| n != ' ' && n != '\t').copied();
            let drop = match (prev, next) {
                (None, _) | (_, None) => true,
                (Some(p), Some(n)) => {
                    is_cjk(p)
                        || is_cjk(n)
                        || matches!(n, '.' | ',' | '!' | '?' | ';' | ':' | '%' | ')' | ']' | '}')
                        || matches!(p, '(' | '[' | '{' | '\n')
                        || (p.is_ascii_digit() && n.is_ascii_digit())
                        || n == '\n'
                }
            };
            if !drop && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

/// Bilinear upscale so small UI text OCRs better. Targets ~1000px
/// height, max 3x, width capped at 4000px.
fn upscale_for_ocr(frame: &Frame) -> Frame {
    let mut scale = 1i32;
    while frame.h * scale < 1000 && scale < 3 {
        scale += 1;
    }
    while scale > 1 && frame.w * scale > 4000 {
        scale -= 1;
    }
    if scale == 1 {
        return frame.clone();
    }
    let (w, h) = (frame.w, frame.h);
    let (nw, nh) = (w * scale, h * scale);
    let mut px = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        let sy = (y as f32 + 0.5) / scale as f32 - 0.5;
        let y0 = sy.floor().max(0.0) as i32;
        let y1 = (y0 + 1).min(h - 1);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);
        for x in 0..nw {
            let sx = (x as f32 + 0.5) / scale as f32 - 0.5;
            let x0 = sx.floor().max(0.0) as i32;
            let x1 = (x0 + 1).min(w - 1);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);
            let di = ((y * nw + x) * 4) as usize;
            for ch in 0..3 {
                let p00 = frame.px[((y0 * w + x0) * 4) as usize + ch] as f32;
                let p10 = frame.px[((y0 * w + x1) * 4) as usize + ch] as f32;
                let p01 = frame.px[((y1 * w + x0) * 4) as usize + ch] as f32;
                let p11 = frame.px[((y1 * w + x1) * 4) as usize + ch] as f32;
                let v = p00 * (1.0 - fx) * (1.0 - fy)
                    + p10 * fx * (1.0 - fy)
                    + p01 * (1.0 - fx) * fy
                    + p11 * fx * fy;
                px[di + ch] = v.round().clamp(0.0, 255.0) as u8;
            }
            px[di + 3] = 255;
        }
    }
    Frame { w: nw, h: nh, px }
}

fn ocr_frame(frame: &Frame) -> Result<String, String> {
    let up = upscale_for_ocr(frame);
    let bytes = encode_png(&up).ok_or_else(|| "PNG encode failed".to_string())?;
    Ok(clean_ocr_text(&ocr_png_bytes(&bytes)?))
}

fn ocr_notice(result: Result<String, String>, copy: impl FnOnce(&str) -> bool) -> &'static str {
    match result {
        Ok(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                "没有识别到文字"
            } else if copy(trimmed) {
                "已识别文字并复制到剪贴板"
            } else {
                "已识别文字，复制到剪贴板失败，请重试"
            }
        }
        Err(e) => {
            log(&format!("ocr failed: {}", e));
            "文字识别失败，请检查 Windows 识别语言"
        }
    }
}

fn do_ocr(frame: Frame) {
    std::thread::spawn(move || {
        let status = ocr_notice(ocr_frame(&frame), set_clipboard_text);
        balloon("", status);
    });
}

#[cfg(test)]
#[test]
fn ocr_copy_feedback() {
    assert_eq!(ocr_notice(Ok(" 文字 ".into()), |s| s == "文字"), "已识别文字并复制到剪贴板");
    assert!(ocr_notice(Ok("文字".into()), |_| false).contains("失败"));
    assert_eq!(ocr_notice(Ok(" ".into()), |_| panic!()), "没有识别到文字");
    assert!(ocr_notice(Err("test".into()), |_| panic!()).contains("识别失败"));
}

#[cfg(test)]
#[test]
fn notice_survives_worker_exit() {
    unsafe {
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WINDOW_STYLE(0),
            0, 0, 0, 0, HWND_MESSAGE, None, None, None).unwrap();
        let handle = hwnd.0 as isize;
        std::thread::spawn(move || post_notice(HWND(handle as _), "已复制".into())).join().unwrap();
        let mut msg = MSG::default();
        assert!(PeekMessageW(&mut msg, hwnd, WM_NOTICE, WM_NOTICE, PM_REMOVE).as_bool());
        assert_eq!(NOTICES.lock().unwrap().pop_front().as_deref(), Some("已复制"));
        DestroyWindow(hwnd).unwrap();
    }
}

// ---------- screenshot translation (local Ollama, model configurable) ----------

static GUIDE_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

fn show_guide_dialog_async(title: &str, body: &str) {
    if GUIDE_DIALOG_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let t = title.to_string();
    let b = body.to_string();
    std::thread::spawn(move || {
        unsafe {
            let wt = wide(&t);
            let wb = wide(&b);
            MessageBoxW(
                None,
                PCWSTR(wb.as_ptr()),
                PCWSTR(wt.as_ptr()),
                MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
            );
        }
        GUIDE_DIALOG_OPEN.store(false, Ordering::Release);
    });
}

fn ffmpeg_missing_guide() -> String {
    let exe_hint = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.display().to_string()))
        .unwrap_or_else(|| "AltShot 所在目录".into());
    format!(
        "未检测到 ffmpeg.exe，区域录屏功能暂不可用。\n\n\
         解决方法（任选其一）：\n\
         1. 将 ffmpeg.exe 放到程序同目录：\n   {exe_hint}\n\
         2. 打开终端安装到系统 PATH：\n   winget install Gyan.FFmpeg\n\n\
         查找顺序：程序同目录 → 系统 PATH → 常见安装位置。\n\
         安装完成后重新按录屏快捷键即可；截图、长截图、识字、贴图等其他功能可正常使用。"
    )
}

fn ollama_missing_guide(model: &str) -> String {
    format!(
        "未检测到本地 Ollama 服务或程序。\n\n\
         请按以下步骤配置本地翻译：\n\
         1. 安装 Ollama：访问 https://ollama.com 下载，或运行\n   winget install Ollama.Ollama\n\
         2. 拉取翻译模型：\n   ollama pull {model}\n\n\
         你也可以在托盘右键「快捷键与设置」里修改 Ollama 模型名。\n\
         （其他截图、长截图、识字、贴图功能不受影响）"
    )
}

fn ollama_timeout_guide(model: &str) -> String {
    format!(
        "已尝试启动本地 Ollama，但 20 秒内未能连上 127.0.0.1:11434。\n\n\
         请先手动启动 Ollama 应用（或在终端运行 ollama serve），\n\
         并确认模型已下载：ollama pull {model}\n\
         完成后重新触发截图翻译即可。"
    )
}

fn ollama_model_missing_guide(model: &str) -> String {
    format!(
        "本地 Ollama 已运行，但尚未找到模型：{model}\n\n\
         请在终端运行以下命令拉取模型：\n\
           ollama pull {model}\n\n\
         或者在托盘右键「快捷键与设置」中改成你已安装的本地模型名。"
    )
}

fn ollama_tags_has_model(tags_json: &str, requested: &str) -> bool {
    let want = requested.trim();
    if want.is_empty() {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(tags_json) else {
        return false;
    };
    let Some(models) = val.get("models").and_then(|m| m.as_array()) else {
        return false;
    };
    let want_with_latest = if want.contains(':') {
        want.to_string()
    } else {
        format!("{want}:latest")
    };
    for item in models {
        for field in ["name", "model"] {
            if let Some(name) = item.get(field).and_then(|v| v.as_str()) {
                if name.eq_ignore_ascii_case(want) || name.eq_ignore_ascii_case(&want_with_latest) {
                    return true;
                }
            }
        }
    }
    false
}

fn active_ollama_model() -> String {
    pin_ui::current_settings().resolved_ollama_model().to_string()
}

fn http_localhost(method: &str, path: &str, body: Option<&str>, timeout_secs: u64) -> Result<String, String> {
    use std::io::{Read, Write};
    let addr: std::net::SocketAddr = "127.0.0.1:11434".parse().unwrap();
    let mut stream = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(2))
        .map_err(|e| format!("connect: {}", e))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(timeout_secs)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(10)));
    let payload = body.unwrap_or("");
    let req = format!(
        "{} {} HTTP/1.1\r\nHost: 127.0.0.1:11434\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        method, path, payload.len(), payload
    );
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp).map_err(|e| e.to_string())?;
    let split = resp.find("\r\n\r\n").ok_or("bad HTTP response")?;
    let (head, body) = resp.split_at(split + 4);
    if !head.contains(" 200") {
        return Err(format!(
            "HTTP {}: {}",
            head.lines().next().unwrap_or(""),
            &body[..body.len().min(200)]
        ));
    }
    // Handle chunked transfer encoding if present.
    if head.to_lowercase().contains("transfer-encoding: chunked") {
        let mut out = String::new();
        let mut rest = body;
        loop {
            let Some(nl) = rest.find("\r\n") else { break };
            let size = usize::from_str_radix(rest[..nl].trim(), 16).unwrap_or(0);
            if size == 0 {
                break;
            }
            let start = nl + 2;
            let end = (start + size).min(rest.len());
            out.push_str(&rest[start..end]);
            rest = &rest[(end + 2).min(rest.len())..];
        }
        Ok(out)
    } else {
        Ok(body.to_string())
    }
}

fn find_in_path(exe_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn ollama_exe_path() -> Option<PathBuf> {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let p = PathBuf::from(local)
            .join("Programs")
            .join("Ollama")
            .join("ollama.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(p) = find_in_path("ollama.exe") {
        return Some(p);
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let p = PathBuf::from(pf).join("Ollama").join("ollama.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn ensure_ollama(model: &str) -> Result<(bool, String), String> {
    // Returns (spawned_server, tags_json).
    if let Ok(tags) = http_localhost("GET", "/api/tags", None, 2) {
        return Ok((false, tags));
    }
    let Some(exe) = ollama_exe_path() else {
        return Err(ollama_missing_guide(model));
    };
    let mut cmd = Command::new(exe);
    cmd.arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn()
        .map_err(|e| format!("无法启动本地 Ollama 服务：{e}\n\n{}", ollama_missing_guide(model)))?;
    log("spawned ollama serve on demand");
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if let Ok(tags) = http_localhost("GET", "/api/tags", None, 2) {
            return Ok((true, tags));
        }
    }
    Err(ollama_timeout_guide(model))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_string_field(body: &str, field: &str) -> Option<String> {
    let key = format!("\"{}\":\"", field);
    let start = body.find(&key)? + key.len();
    let mut out = String::new();
    let mut chars = body[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let mut code = u32::from_str_radix(&hex, 16).ok()?;
                    if (0xD800..0xDC00).contains(&code) {
                        // Surrogate pair.
                        let save: String = chars.by_ref().take(6).collect();
                        if save.starts_with("\\u") {
                            if let Ok(lo) = u32::from_str_radix(&save[2..], 16) {
                                code = 0x10000 + ((code - 0xD800) << 10) + (lo - 0xDC00);
                            }
                        }
                    }
                    out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

fn to_english(text: &str) -> bool {
    let cjk = text
        .chars()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .count();
    // Kana/hangul mean Japanese/Korean source: translate into Chinese,
    // not English, even though kanji/hanja inflate the CJK count.
    let kana_hangul = text
        .chars()
        .filter(|c| ('\u{3040}'..='\u{30ff}').contains(c) || ('\u{ac00}'..='\u{d7a3}').contains(c))
        .count();
    let letters = text.chars().filter(|c| c.is_ascii_alphabetic()).count();
    cjk > letters && kana_hangul == 0
}
fn translate_text(text: &str, model: &str) -> Result<(String, u128, bool), String> {
    let (spawned, tags_json) = ensure_ollama(model)?;
    if !ollama_tags_has_model(&tags_json, model) {
        return Err(ollama_model_missing_guide(model));
    }
    let loaded = http_localhost("GET", "/api/ps", None, 5)
        .map(|b| ollama_tags_has_model(&b, model))
        .unwrap_or(false);
    // Prompt built from unicode escapes to keep this source pure ASCII.
    let prompt = if to_english(text) {
        format!(
            "Translate the following text into English. Do not add any explanation.\n{}",
            text
        )
    } else {
        format!(
            "\u{628a}\u{4e0b}\u{9762}\u{7684}\u{6587}\u{672c}\u{7ffb}\u{8bd1}\u{6210}\u{7b80}\u{4f53}\u{4e2d}\u{6587}\u{ff0c}\u{4e0d}\u{8981}\u{989d}\u{5916}\u{89e3}\u{91ca}\u{3002}\n{}",
            text
        )
    };
    let body = format!(
        "{{\"model\":\"{}\",\"prompt\":\"{}\",\"stream\":false,\"keep_alive\":\"30m\",\"options\":{{\"temperature\":0}}}}",
        json_escape(model),
        json_escape(&prompt)
    );
    let t0 = std::time::Instant::now();
    let resp = http_localhost("POST", "/api/generate", Some(&body), 180).map_err(|e| {
        if e.contains("404") || e.to_ascii_lowercase().contains("not found") {
            ollama_model_missing_guide(model)
        } else {
            format!("调用本地 Ollama 失败：{e}")
        }
    })?;
    let ms = t0.elapsed().as_millis();
    let out = json_string_field(&resp, "response").ok_or("Ollama 返回数据缺少翻译结果字段")?;
    log(&format!(
        "translate done: model={}, {}ms, model_loaded_before={}, spawned_serve={}",
        model, ms, loaded, spawned
    ));
    Ok((out.trim().to_string(), ms, loaded))
}

// Translation popup window moved to src/translate_ui.rs.

fn post_translate_result(payload: TranslatePayload) {
    let main_hwnd = APP
        .lock()
        .unwrap()
        .as_ref()
        .map(|a| a.main_hwnd)
        .unwrap_or_default();
    *TRANSLATE_RESULT.lock().unwrap() = Some(payload);
    if !main_hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(main_hwnd, WM_TRANSLATE_RESULT, WPARAM(0), LPARAM(0));
        }
    }
}

fn do_translate(frame: Frame, rect: (i32, i32, i32, i32)) {
    let gen = TRANSLATE_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let model = active_ollama_model();
    // Show the reading window immediately; cold model load can take
    // several seconds and the user should see progress, not a balloon.
    translate_ui::show_translate_popup(rect, "", "", true, None);
    std::thread::spawn(move || {
        let text = match ocr_frame(&frame) {
            Ok(t) => t.trim().to_string(),
            Err(e) => {
                log(&format!("translate ocr failed: {}", e));
                balloon("AltShot 截图翻译", &format!("文字识别失败：{}", e));
                post_translate_result(TranslatePayload {
                    gen,
                    rect,
                    original: String::new(),
                    translated: String::new(),
                    error: Some(format!("文字识别失败：{}", e)),
                    loading: false,
                });
                return;
            }
        };
        if text.is_empty() {
            balloon("AltShot 截图翻译", "没有识别到文字");
            post_translate_result(TranslatePayload {
                gen,
                rect,
                original: String::new(),
                translated: String::new(),
                error: Some("没有识别到文字，请重新框选".to_string()),
                loading: false,
            });
            return;
        }
        log(&format!("translate ocr {} chars", text.chars().count()));
        // Fill in the original text while the model works.
        post_translate_result(TranslatePayload {
            gen,
            rect,
            original: text.clone(),
            translated: String::new(),
            error: None,
            loading: true,
        });
        match translate_text(&text, &model) {
            Ok((out, _ms, _)) => {
                set_clipboard_text(&out);
                post_translate_result(TranslatePayload {
                    gen,
                    rect,
                    original: text,
                    translated: out,
                    error: None,
                    loading: false,
                });
            }
            Err(e) => {
                log(&format!("translate failed: {}", e));
                balloon("AltShot 翻译未就绪", "请查看翻译窗口中的安装或拉取模型指引");
                post_translate_result(TranslatePayload {
                    gen,
                    rect,
                    original: text,
                    translated: String::new(),
                    error: Some(e),
                    loading: false,
                });
            }
        }
    });
}

// ---------- long screenshot stitching ----------

fn frame_diff(a: &Frame, b: &Frame) -> f64 {
    // Mean abs diff over sampled pixels; frames must share size.
    let mut sum: u64 = 0;
    let mut n: u64 = 0;
    let step = 16usize;
    let mut i = 0usize;
    while i + 2 < a.px.len().min(b.px.len()) {
        sum += (a.px[i] as i32 - b.px[i] as i32).unsigned_abs() as u64;
        sum += (a.px[i + 1] as i32 - b.px[i + 1] as i32).unsigned_abs() as u64;
        sum += (a.px[i + 2] as i32 - b.px[i + 2] as i32).unsigned_abs() as u64;
        n += 3;
        i += step * 4;
    }
    if n == 0 {
        0.0
    } else {
        sum as f64 / n as f64
    }
}

/// Find how many pixels content scrolled up between prev and new.
/// Returns shift where prev[shift..] ~= new[..h-shift], ignoring sticky
/// header/footer margins and the right scrollbar strip. Matching uses
/// dark/colored sample points (text, icons) so mostly-white list views
/// do not match at every shift. Also returns frame diff and the best
/// (shift, score) for diagnostics; None shift means unchanged or no
/// convincing overlap (distinguishable via frame diff).
fn find_shift_diag(prev: &Frame, new: &Frame) -> (Option<usize>, f64, Option<(usize, f64)>) {
    let h = prev.h as usize;
    let w = prev.w as usize;
    let fd = frame_diff(prev, new);
    if h < 120 || new.h as usize != h || new.w as usize != w {
        return (None, fd, None);
    }
    if fd < 0.5 {
        return (None, fd, None); // unchanged
    }
    let top = if h > 400 {
        64
    } else if h > 300 {
        48
    } else {
        0
    };
    let bottom = if h > 300 { 32 } else { 0 };
    let max_shift = (h - top - bottom - 40).min(h * 72 / 100);
    let x_max = if w > 160 { w - 36 } else { w };
    // Sample points from prev: dark or saturated pixels carry the signal.
    let mut pts: Vec<(usize, usize)> = Vec::new();
    let mut all: Vec<(usize, usize)> = Vec::new();
    let mut y = top;
    while y < h - bottom {
        let mut x = 4usize;
        while x < x_max {
            all.push((x, y));
            let i = (y * w + x) * 4;
            let (b, g, r) = (prev.px[i] as i32, prev.px[i + 1] as i32, prev.px[i + 2] as i32);
            let lum = (b + g + r) / 3;
            let spread = b.max(g).max(r) - b.min(g).min(r);
            // Gradient vs the pixel below: catches text edges in both
            // light and dark themes (dark points alone fail on dark UI).
            let j = ((y + 2).min(h - 1) * w + x) * 4;
            let grad = (b - prev.px[j] as i32).abs()
                + (g - prev.px[j + 1] as i32).abs()
                + (r - prev.px[j + 2] as i32).abs();
            // Highly saturated pixels are usually decorative imagery,
            // not text; they poison matching on fixed backgrounds.
            if (lum < 215 || spread > 28 || grad > 90) && lum > 12 && spread < 90 {
                pts.push((x, y));
            }
            x += 8;
        }
        y += 3;
    }
    if pts.len() < 200 {
        pts = all;
    }
    // Fixed-background rejection: points identical in both frames at
    // the SAME coordinates belong to a static layer (fixed background
    // illustration, watermark) that does not scroll. They match only
    // at shift 0 and poison the median (score ~67 at every shift on a
    // fixed-background page). Keep only points that actually changed.
    let changed: Vec<(usize, usize)> = pts
        .iter()
        .copied()
        .filter(|&(x, y)| {
            let i = (y * w + x) * 4;
            let d0 = ((prev.px[i] as i32 - new.px[i] as i32).abs()
                + (prev.px[i + 1] as i32 - new.px[i + 1] as i32).abs()
                + (prev.px[i + 2] as i32 - new.px[i + 2] as i32).abs())
                / 3;
            // Keep neutral (text-like) points even if unchanged: solid
            // text bars can coincide at same coords after scrolling.
            // Drop only unchanged saturated points (fixed illustration).
            let spread = prev.px[i].max(prev.px[i + 1]).max(prev.px[i + 2])
                - prev.px[i].min(prev.px[i + 1]).min(prev.px[i + 2]);
            d0 > 28 || spread <= 28
        })
        .collect();
    if changed.len() >= 120 {
        pts = changed;
    }
    // Robust score: per-point diff capped at 60 so dynamic regions
    // (animations, new chat messages, blinking cursors) cannot drown
    // out the static majority. Track best and second-best (separated
    // by >24px) for a confidence check against repetitive content.
    let mut best: Option<(usize, f64)> = None;
    let mut best_inliers: f64 = 0.0;
    let mut second: f64 = f64::MAX;
    for shift in 24..=max_shift {
        // Histogram of capped per-point diffs -> median + inlier ratio
        // without sorting. Median is immune to a dynamic minority.
        let mut hist = [0u64; 61];
        let mut n: u64 = 0;
        let mut inliers: u64 = 0;
        for &(x, py) in &pts {
            if py < shift + top {
                continue;
            }
            let ny = py - shift;
            if ny < top || ny >= h - bottom {
                continue;
            }
            let pi = (py * w + x) * 4;
            let ni = (ny * w + x) * 4;
            let d = ((prev.px[pi] as i32 - new.px[ni] as i32).abs()
                + (prev.px[pi + 1] as i32 - new.px[ni + 1] as i32).abs()
                + (prev.px[pi + 2] as i32 - new.px[ni + 2] as i32).abs())
                / 3;
            hist[d.min(60) as usize] += 1;
            if d < 24 {
                inliers += 1;
            }
            n += 1;
        }
        // Require a substantial overlap sample; tiny-overlap shifts
        // produce spurious low scores.
        if n < 200 || (n as usize) < pts.len() * 35 / 100 {
            continue;
        }
        let mut acc: u64 = 0;
        let mut median = 60.0f64;
        for (bin, &count) in hist.iter().enumerate() {
            acc += count;
            if acc * 2 >= n {
                median = bin as f64;
                break;
            }
        }
        let inlier_ratio = inliers as f64 / n as f64;
        let mean_capped: f64 = hist
            .iter()
            .enumerate()
            .map(|(bin, &c)| bin as f64 * c as f64)
            .sum::<f64>()
            / n as f64;
        // Inlier ratio dominates: at the true shift nearly all changed
        // points match exactly; periodic/spurious shifts match only a
        // subset even when their median is also low.
        let adj = (1.0 - inlier_ratio) * 60.0 + median * 0.5 + mean_capped * 0.2;
        match best {
            None => best = Some((shift, adj)),
            Some((bs, bd)) if adj < bd => {
                if bs.abs_diff(shift) > 24 {
                    second = second.min(bd);
                }
                best = Some((shift, adj));
                best_inliers = inlier_ratio;
            }
            Some((bs, _)) => {
                if bs.abs_diff(shift) > 24 {
                    second = second.min(adj);
                }
            }
        }
    }
    // Exact refinement: coarse sampling (y step 3) can land 2px off
    // on solid text bars. Re-score +-4px densely on neutral dark
    // points by mean diff; the true shift is an exact pixel match.
    if let Some((bs, score)) = best {
        if score < 28.0 {
            let mut refined = bs;
            let mut refined_err = f64::MAX;
            for cand in bs.saturating_sub(4)..=(bs + 4).min(max_shift) {
                if cand < 24 {
                    continue;
                }
                let mut sum: u64 = 0;
                let mut n: u64 = 0;
                let mut y = top + cand;
                while y < h - bottom {
                    let mut x = 4usize;
                    while x < x_max {
                        let pi = (y * w + x) * 4;
                        let (b, g, r) = (prev.px[pi] as i32, prev.px[pi + 1] as i32, prev.px[pi + 2] as i32);
                        let lum = (b + g + r) / 3;
                        let spread = b.max(g).max(r) - b.min(g).min(r);
                        if lum < 200 && spread <= 40 {
                            let ni = ((y - cand) * w + x) * 4;
                            sum += ((b - new.px[ni] as i32).abs()
                                + (g - new.px[ni + 1] as i32).abs()
                                + (r - new.px[ni + 2] as i32).abs())
                                as u64;
                            n += 1;
                        }
                        x += 4;
                    }
                    y += 1;
                }
                if n >= 100 {
                    let err = sum as f64 / n as f64;
                    if err < refined_err {
                        refined_err = err;
                        refined = cand;
                    }
                }
            }
            best = Some((refined, score));
        }
    }
    match best {
        Some((shift, score)) if score < 5.0 => (Some(shift), fd, best),
        Some((shift, score)) if score < 10.0 && second > score * 1.4 + 2.0 => (Some(shift), fd, best),
        // Inlier-majority: most changed points match at this shift
        // even if a dynamic minority inflates the median.
        Some((shift, score)) if best_inliers > 0.55 && score < 28.0 => (Some(shift), fd, best),
        _ => (None, fd, best),
    }
}

#[cfg(test)]
fn find_shift(prev: &Frame, new: &Frame) -> Option<usize> {
    find_shift_diag(prev, new).0
}

/// Signed shift: positive = scrolled down (reading), negative =
/// user scrolled back up. Used by manual long-shot mode.
fn find_shift_signed(prev: &Frame, new: &Frame) -> Option<i32> {
    // Compare both directions: periodic content can spuriously match
    // the wrong direction; the true direction scores near zero.
    let down = find_shift_diag(prev, new);
    let up = find_shift_diag(new, prev);
    match (down.0, up.0) {
        (Some(d), Some(u)) => {
            let ds = down.2.map(|b| b.1).unwrap_or(f64::MAX);
            let us = up.2.map(|b| b.1).unwrap_or(f64::MAX);
            if ds <= us {
                Some(d as i32)
            } else {
                Some(-(u as i32))
            }
        }
        (Some(d), None) => Some(d as i32),
        (None, Some(u)) => Some(-(u as i32)),
        (None, None) => None,
    }
}

fn esc_down() -> bool {
    unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) & 0x8000u16 as i16 != 0 }
}

fn window_desc(hwnd: HWND) -> String {
    unsafe {
        let mut cls = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut cls);
        let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
        let mut title = [0u16; 256];
        let m = GetWindowTextW(hwnd, &mut title);
        let text = String::from_utf16_lossy(&title[..m.max(0) as usize]);
        format!(
            "class={} title={}",
            class,
            text.chars().take(60).collect::<String>()
        )
    }
}

/// Focus the window under (cx, cy) so wheel/keyboard scrolling reaches it.
/// Returns (child, root, previous_foreground).
fn focus_target(cx: i32, cy: i32) -> (HWND, HWND, HWND) {
    unsafe {
        let child = WindowFromPoint(POINT { x: cx, y: cy });
        let root = if child.0.is_null() {
            child
        } else {
            GetAncestor(child, GA_ROOT)
        };
        let prev_fg = GetForegroundWindow();
        if !root.0.is_null() && root != prev_fg {
            let cur_tid = GetCurrentThreadId();
            let fg_tid = GetWindowThreadProcessId(prev_fg, None);
            let tgt_tid = GetWindowThreadProcessId(root, None);
            let _ = AttachThreadInput(cur_tid, fg_tid, true);
            let _ = AttachThreadInput(cur_tid, tgt_tid, true);
            let _ = BringWindowToTop(root);
            let _ = SetForegroundWindow(root);
            // No SetFocus(child): forcing focus into a DirectUI child
            // breaks Explorer wheel scrolling; foreground + hover is
            // enough for wheel delivery.
            let _ = AttachThreadInput(cur_tid, tgt_tid, false);
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        (child, root, prev_fg)
    }
}

fn send_wheel(delta: i32) {
    unsafe {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: delta as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_key(vk: VIRTUAL_KEY) {
    unsafe {
        let mk = |flags: KEYBD_EVENT_FLAGS| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let _ = SendInput(
            &[mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)],
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

fn post_wheel(child: HWND, cx: i32, cy: i32, delta: i32) {
    unsafe {
        if child.0.is_null() {
            return;
        }
        let wparam = WPARAM((((delta as i16) as u16 as usize) << 16) as usize);
        let lparam = LPARAM((((cy as isize) << 16) | ((cx as isize) & 0xffff)) as isize);
        let _ = PostMessageW(child, WM_MOUSEWHEEL, wparam, lparam);
    }
}

const SCROLL_METHODS: [&str; 5] = ["wheel", "postwheel", "vscroll", "pagedown", "downkeys"];

fn scroll_once(method: usize, child: HWND, cx: i32, cy: i32, delta: i32) {
    // delta is a positive magnitude; negative wheel = scroll down.
    match method {
        0 => send_wheel(-delta),
        1 => post_wheel(child, cx, cy, -delta),
        2 => unsafe {
            // WM_VSCROLL SB_PAGEDOWN: some Win32 list controls
            // (Explorer DirectUI) ignore synthetic wheel messages.
            if !child.0.is_null() {
                let _ = PostMessageW(child, WM_VSCROLL, WPARAM(3), LPARAM(0));
            }
        },
        3 => send_key(VK_NEXT),
        _ => {
            for _ in 0..10 {
                send_key(VK_DOWN);
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
    }
}

fn scroll_back(method: usize, child: HWND, cx: i32, cy: i32, delta: i32) {
    match method {
        0 => send_wheel(delta),
        1 => post_wheel(child, cx, cy, delta),
        2 => unsafe {
            if !child.0.is_null() {
                let _ = PostMessageW(child, WM_VSCROLL, WPARAM(2), LPARAM(0));
            }
        },
        3 => send_key(VK_PRIOR),
        _ => {
            for _ in 0..10 {
                send_key(VK_UP);
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        }
    }
}

/// Capture after a scroll, waiting for smooth-scroll animation to
/// settle: poll until two consecutive frames are nearly identical
/// (or timeout). Returns None on capture failure or Esc.
fn settle_capture(x: i32, y: i32, w: i32, h: i32) -> Option<Frame> {
    let start = std::time::Instant::now();
    let mut last: Option<Frame> = None;
    loop {
        if esc_down() {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(130));
        let f = capture_region(x, y, w, h)?;
        let elapsed = start.elapsed().as_millis();
        if let Some(prev_poll) = &last {
            if elapsed >= 480 && frame_diff(prev_poll, &f) < 0.25 {
                return Some(f);
            }
        }
        last = Some(f);
        if elapsed >= 1700 {
            return last;
        }
    }
}

/// Bidirectional long-shot canvas. Coordinates are document rows:
/// the first frame's viewport top is position 0. The canvas stores
/// the content window of frames (rows [band_top, keep_h)) so a
/// sticky header/footer is kept once (from the topmost/bottommost
/// frame seen) instead of being duplicated at every stitch.
/// Scrolling down past the canvas bottom appends rows; scrolling
/// up above the canvas top prepends rows; revisiting an already
/// captured range only moves the viewport position.
struct LongCanvas {
    w: usize,
    band_top: usize,
    keep_h: usize,
    bottom: usize,
    max_h: i32,
    px: Vec<u8>,
    top: i32,      // document position of px row 0
    view_pos: i32, // document position of current viewport top
    min_pos: i32,
    max_pos: i32,
    header_px: Vec<u8>,
    footer_px: Vec<u8>,
}

impl LongCanvas {
    fn new(first: &Frame, max_h: i32) -> LongCanvas {
        let h = first.h as usize;
        let w = first.w as usize;
        let band_top = if h > 400 {
            64
        } else if h > 300 {
            48
        } else {
            0
        };
        let bottom = if h > 300 { 32 } else { 0 };
        let keep_h = h - bottom;
        LongCanvas {
            w,
            band_top,
            keep_h,
            bottom,
            max_h,
            px: first.px[band_top * w * 4..keep_h * w * 4].to_vec(),
            top: band_top as i32,
            view_pos: 0,
            min_pos: 0,
            max_pos: 0,
            header_px: first.px[..band_top * w * 4].to_vec(),
            footer_px: first.px[keep_h * w * 4..].to_vec(),
        }
    }

    fn canvas_h(&self) -> i32 {
        (self.px.len() / (self.w * 4)) as i32
    }

    fn total_h(&self) -> i32 {
        self.band_top as i32 + self.canvas_h() + self.bottom as i32
    }

    /// Place `frame` at document position `pos`; stitch only newly
    /// exposed strips. Returns rows added (0 on revisit).
    fn apply(&mut self, frame: &Frame, pos: i32) -> usize {
        let row_bytes = self.w * 4;
        if pos < self.min_pos {
            self.min_pos = pos;
            self.header_px = frame.px[..self.band_top * row_bytes].to_vec();
        }
        if pos > self.max_pos {
            self.max_pos = pos;
            self.footer_px = frame.px[self.keep_h * row_bytes..].to_vec();
        }
        self.view_pos = pos;
        let content_top = pos + self.band_top as i32;
        let content_bottom = pos + self.keep_h as i32;
        let mut added = 0usize;
        // Prepend strip exposed above the canvas top.
        if content_top < self.top {
            let mut rows = (self.top - content_top) as usize;
            let room = (self.max_h - self.total_h()).max(0) as usize;
            if rows > room {
                // Keep the rows nearest the existing canvas.
                rows = room;
            }
            if rows > 0 {
                let src_start = (self.band_top + (self.top - content_top) as usize - rows) * row_bytes;
                let mut new_px = Vec::with_capacity((rows + self.canvas_h() as usize) * row_bytes);
                new_px.extend_from_slice(&frame.px[src_start..src_start + rows * row_bytes]);
                new_px.extend_from_slice(&self.px);
                self.px = new_px;
                self.top -= rows as i32;
                added += rows;
            }
        }
        // Append strip exposed below the canvas bottom.
        let canvas_bottom = self.top + self.canvas_h();
        if content_bottom > canvas_bottom {
            let mut rows = (content_bottom - canvas_bottom) as usize;
            let room = (self.max_h - self.total_h()).max(0) as usize;
            if rows > room {
                rows = room;
            }
            if rows > 0 {
                let src_start = (self.keep_h - rows) * row_bytes;
                self.px
                    .extend_from_slice(&frame.px[src_start..src_start + rows * row_bytes]);
                added += rows;
            }
        }
        let _ = canvas_bottom;
        added
    }

    fn finish(self) -> Frame {
        let row_bytes = self.w * 4;
        let total_h = self.total_h();
        let mut px = Vec::with_capacity(total_h as usize * row_bytes);
        px.extend_from_slice(&self.header_px);
        px.extend_from_slice(&self.px);
        px.extend_from_slice(&self.footer_px);
        Frame {
            w: self.w as i32,
            h: total_h,
            px,
        }
    }
}

fn post_long_status(frames: usize, total_h: i32, auto: bool) {
    LONG_FRAMES.store(frames, Ordering::Relaxed);
    LONG_TOTAL.store(total_h, Ordering::Relaxed);
    let main_hwnd = {
        let guard = APP.lock().unwrap();
        guard.as_ref().map(|a| a.main_hwnd).unwrap_or_default()
    };
    if !main_hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(
                main_hwnd,
                WM_LONG_STATUS,
                WPARAM(frames | if auto { 1 << 16 } else { 0 }),
                LPARAM(total_h as isize),
            );
        }
    }
}

fn do_long(x: i32, y: i32, w: i32, h: i32) {
    std::thread::spawn(move || {
        // Manual wheel scrolling is the default (PixPin style): frame
        // stays, user scrolls, we poll and stitch. Space toggles
        // auto-scroll. Esc/Enter finishes and saves.
        std::thread::sleep(std::time::Duration::from_millis(350));
        let cx = x + w / 2;
        let cy = y + h / 2;
        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        let (child, root, prev_fg) = focus_target(cx, cy);
        log(&format!(
            "long start region {}x{} at {},{} target {} root {} fg {} mode manual",
            w,
            h,
            x,
            y,
            window_desc(child),
            window_desc(root),
            window_desc(unsafe { GetForegroundWindow() })
        ));
        unsafe {
            for vk in [VK_MENU, VK_CONTROL, VK_SHIFT] {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: vk,
                            wScan: 0,
                            dwFlags: KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            }
        }
        // Steal Space only while long-shot runs so it toggles auto
        // instead of scrolling the page. Unregistered at the end.
        let main_hwnd = {
            let guard = APP.lock().unwrap();
            guard.as_ref().map(|a| a.main_hwnd).unwrap_or_default()
        };
        LONG_AUTO.store(false, Ordering::Relaxed);
        // Register Space on the UI thread (RegisterHotKey from this
        // worker thread fails); WM_LONG_DONE unregisters it.
        let space_hotkey = !main_hwnd.is_invalid();
        if space_hotkey {
            unsafe {
                let _ = PostMessageW(main_hwnd, WM_LONG_BEGIN, WPARAM(0), LPARAM(0));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        let Some(first) = capture_region(x, y, w, h) else {
            balloon("AltShot", "长截图截取失败");
            finish_long();
            return;
        };
        let max_h = 24000;
        let mut canvas = LongCanvas::new(&first, max_h);
        let mut total_h = canvas.total_h();
        let mut prev = first;
        let mut prev_pos: i32 = 0;
        let target_shift = ((h as f64) * 0.40).clamp(80.0, 600.0);
        let stitch_threshold = ((h as f64) * 0.15).clamp(48.0, 160.0) as i32;
        let mut delta: i32 = 180;
        let mut method = 0usize;
        let mut frames_done = 0usize;
        let mut end_reason = "done";
        let mut last_activity = std::time::Instant::now();
        let mut space_was_down = false;
        let mut cursor_moved = false;
        post_long_status(0, total_h, false);
        balloon("AltShot 长截图", "用鼠标滚轮上下滚动，空格切换自动滚动，Esc 完成");
        'outer: loop {
            if total_h >= max_h {
                end_reason = "cap";
                break;
            }
            if esc_down() || unsafe { GetAsyncKeyState(VK_RETURN.0 as i32) & 0x8000u16 as i16 != 0 } {
                end_reason = "done";
                break;
            }
            if !space_hotkey {
                let down = unsafe { GetAsyncKeyState(VK_SPACE.0 as i32) & 0x8000u16 as i16 != 0 };
                if down && !space_was_down {
                    let auto = !LONG_AUTO.load(Ordering::Relaxed);
                    LONG_AUTO.store(auto, Ordering::Relaxed);
                    log(&format!("long auto toggled (poll) auto={}", auto));
                    post_long_status(frames_done, total_h, auto);
                }
                space_was_down = down;
            }
            if LONG_AUTO.load(Ordering::Relaxed) {
                if !cursor_moved {
                    unsafe {
                        let _ = SetCursorPos(cx, cy);
                    }
                    cursor_moved = true;
                }
                let mut accepted: Option<(Frame, usize)> = None;
                let mut scrolls = 0usize;
                let mut scrolled_total: i32 = 0;
                let mut retries = 0usize;
                while method < SCROLL_METHODS.len() {
                    if esc_down() || !LONG_AUTO.load(Ordering::Relaxed) {
                        break;
                    }
                    scroll_once(method, child, cx, cy, delta);
                    scrolls += 1;
                    scrolled_total += delta;
                    let Some(f) = settle_capture(x, y, w, h) else {
                        end_reason = "done";
                        break 'outer;
                    };
                    let (shift, fd, best) = find_shift_diag(&prev, &f);
                    log(&format!(
                        "long auto try frame {} method {} delta {} framediff {:.2} shift {:?} best {:?}",
                        frames_done + 1,
                        SCROLL_METHODS[method],
                        delta,
                        fd,
                        shift,
                        best
                    ));
                    match shift {
                        Some(s) if s >= 40 => {
                            accepted = Some((f, s));
                            break;
                        }
                        Some(_) if scrolls < 3 => continue,
                        Some(_) => {
                            method += 1;
                            scrolls = 0;
                            scrolled_total = 0;
                            continue;
                        }
                        None if fd < 8.0 => {
                            let _ = focus_target(cx, cy);
                            method += 1;
                            if method == 1 {
                                delta = delta.max(360);
                            }
                            scrolls = 0;
                            scrolled_total = 0;
                            continue;
                        }
                        None => {
                            if method <= 2 && retries < 3 && delta > 60 {
                                retries += 1;
                                log(&format!(
                                    "long auto no-match: scroll back {} retry smaller ({})",
                                    scrolled_total, retries
                                ));
                                scroll_back(method, child, cx, cy, scrolled_total);
                                if let Some(back) = settle_capture(x, y, w, h) {
                                    log(&format!(
                                        "long scroll-back verify framediff vs anchor {:.2}",
                                        frame_diff(&prev, &back)
                                    ));
                                }
                                delta = (delta / 2).max(60);
                                scrolls = 0;
                                scrolled_total = 0;
                                continue;
                            }
                            log("long auto no-match: falling back to manual");
                            LONG_AUTO.store(false, Ordering::Relaxed);
                            post_long_status(frames_done, total_h, false);
                            balloon("AltShot 长截图", "自动滚动已停，请手动滚动，Esc 完成");
                            break;
                        }
                    }
                }
                if method >= SCROLL_METHODS.len() {
                    log("long auto: no scroll method worked, back to manual");
                    LONG_AUTO.store(false, Ordering::Relaxed);
                    method = 0;
                    post_long_status(frames_done, total_h, false);
                    continue;
                }
                let Some((frame, shift)) = accepted else {
                    continue;
                };
                let new_pos = prev_pos + shift as i32;
                let rows = canvas.apply(&frame, new_pos);
                total_h = canvas.total_h();
                if total_h >= max_h && rows == 0 {
                    break;
                }
                frames_done += 1;
                last_activity = std::time::Instant::now();
                log(&format!(
                    "long frame {} shift {} pos {} total_h {} (auto)",
                    frames_done, shift, new_pos, total_h
                ));
                prev = frame;
                prev_pos = new_pos;
                LONG_POS.store(prev_pos, Ordering::Relaxed);
                post_long_status(frames_done, total_h, true);
                if method <= 2 && shift > 0 {
                    let scaled = (delta as f64) * target_shift / (shift as f64);
                    let capped = scaled.min((delta as f64) * 1.5);
                    delta = ((capped / 10.0).round() as i32 * 10).clamp(60, 360);
                }
                continue;
            }
            // Manual bidirectional: poll, signed shift vs anchor
            // updates viewport position; canvas stitches only newly
            // exposed strips at top/bottom, revisits add nothing.
            std::thread::sleep(std::time::Duration::from_millis(150));
            if last_activity.elapsed().as_secs() >= 120 {
                log("long manual idle timeout, finishing");
                end_reason = "idle";
                break;
            }
            let Some(f) = capture_region(x, y, w, h) else {
                continue;
            };
            let fd = frame_diff(&prev, &f);
            if fd < 0.5 {
                continue;
            }
            last_activity = std::time::Instant::now();
            match find_shift_signed(&prev, &f) {
                Some(s) if s.abs() >= stitch_threshold => {
                    let new_pos = prev_pos + s;
                    let added = canvas.apply(&f, new_pos);
                    total_h = canvas.total_h();
                    frames_done += 1;
                    log(&format!(
                        "long frame {} shift {} pos {} added {} total_h {} (manual)",
                        frames_done, s, new_pos, added, total_h
                    ));
                    prev = f;
                    prev_pos = new_pos;
                    LONG_POS.store(prev_pos, Ordering::Relaxed);
                    post_long_status(frames_done, total_h, false);
                }
                Some(_) => {}
                None => {
                    // Fast flick / dynamic content: position unknown.
                    // Re-anchor without stitching so canvas is never
                    // corrupted; user can scroll back slowly to resume.
                    log(&format!(
                        "long manual no-match framediff {:.2} at pos {}: re-anchor, possible gap, scroll slowly",
                        fd, prev_pos
                    ));
                    prev = f;
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
        }
        LONG_AUTO.store(false, Ordering::Relaxed);
        unsafe {
            if cursor_moved {
                let _ = SetCursorPos(cursor.x, cursor.y);
            }
            if !prev_fg.0.is_null() && IsWindow(prev_fg).as_bool() && prev_fg != root {
                let _ = SetForegroundWindow(prev_fg);
            }
        }
        let out = canvas.finish();
        let total_h = out.h;
        let saved = save_png_to(&out, long_dir());
        set_clipboard_dib(&out);
        match saved {
            Some(p) => balloon(
                "AltShot 长截图",
                &format!("{} ({}x{}, {} frames)", p.display(), w, total_h, frames_done),
            ),
            None => balloon("AltShot", "长截图保存失败"),
        }
        log(&format!(
            "long done frames {} total_h {} reason {}",
            frames_done, total_h, end_reason
        ));
        finish_long();
    });
}

fn finish_long() {
    let main_hwnd = {
        let mut guard = APP.lock().unwrap();
        match guard.as_mut() {
            Some(app) => {
                app.long_busy = false;
                app.main_hwnd
            }
            None => HWND::default(),
        }
    };
    if !main_hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(main_hwnd, WM_LONG_DONE, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------- system audio loopback (WASAPI) ----------

/// Capture default render endpoint via WASAPI loopback into a WAV
/// file (PCM16) until stop flag set. Silence is padded by wall clock
/// so duration stays aligned with the video. Returns wav path.
#[cfg(not(test))]
fn audio_capture_thread(stop: std::sync::Arc<AtomicBool>, wav_path: PathBuf) -> Option<PathBuf> {
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return None;
        }
        let result = (|| -> Option<PathBuf> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
            let pwfx = client.GetMixFormat().ok()?;
            let fmt = &*pwfx;
            let channels = fmt.nChannels as usize;
            let rate = fmt.nSamplesPerSec;
            let bits = fmt.wBitsPerSample;
            let tag = fmt.wFormatTag;
            log(&format!(
                "audio loopback format tag={} ch={} rate={} bits={}",
                tag, channels, rate, bits
            ));
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    10_000_000,
                    0,
                    pwfx,
                    None,
                )
                .ok()?;
            let capture: IAudioCaptureClient = client.GetService().ok()?;

            let mut file = std::fs::File::create(&wav_path).ok()?;
            // Placeholder WAV header, patched at the end.
            file.write_all(&[0u8; 44]).ok()?;
            client.Start().ok()?;

            let started = std::time::Instant::now();
            let mut frames_written: u64 = 0;
            let mut pcm: Vec<u8> = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                let mut packet = capture.GetNextPacketSize().unwrap_or(0);
                let mut got = false;
                while packet > 0 {
                    let mut data: *mut u8 = std::ptr::null_mut();
                    let mut frames: u32 = 0;
                    let mut flags: u32 = 0;
                    if capture
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                        .is_err()
                    {
                        break;
                    }
                    got = true;
                    let silent = flags & 2 != 0; // AUDCLNT_BUFFERFLAGS_SILENT
                    for f in 0..frames as usize {
                        for c in 0..channels {
                            let sample: i16 = if silent || data.is_null() {
                                0
                            } else if bits == 32 {
                                // float32 mix format (usual) or int32;
                                // float values are in [-1, 1].
                                let v = *(data.add((f * channels + c) * 4) as *const f32);
                                if v.abs() <= 1.5 {
                                    (v.clamp(-1.0, 1.0) * 32767.0) as i16
                                } else {
                                    (v as i32 >> 16) as i16
                                }
                            } else if bits == 16 {
                                *(data.add((f * channels + c) * 2) as *const i16)
                            } else {
                                0
                            };
                            pcm.extend_from_slice(&sample.to_le_bytes());
                        }
                    }
                    frames_written += frames as u64;
                    let _ = capture.ReleaseBuffer(frames);
                    packet = capture.GetNextPacketSize().unwrap_or(0);
                }
                if !got {
                    // No packet (silence): pad to wall-clock duration.
                    let expected = (started.elapsed().as_secs_f64() * rate as f64) as u64;
                    if expected > frames_written + rate as u64 / 20 {
                        let pad = expected - frames_written;
                        pcm.resize(pcm.len() + (pad as usize) * channels * 2, 0);
                        frames_written = expected;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                if pcm.len() > 256 * 1024 {
                    file.write_all(&pcm).ok()?;
                    pcm.clear();
                }
            }
            let _ = client.Stop();
            file.write_all(&pcm).ok()?;
            let data_len = (frames_written as usize * channels * 2) as u32;
            use std::io::{Seek, SeekFrom};
            file.seek(SeekFrom::Start(0)).ok()?;
            let byte_rate = rate * channels as u32 * 2;
            let mut hdr = Vec::with_capacity(44);
            hdr.extend_from_slice(b"RIFF");
            hdr.extend_from_slice(&(36 + data_len).to_le_bytes());
            hdr.extend_from_slice(b"WAVEfmt ");
            hdr.extend_from_slice(&16u32.to_le_bytes());
            hdr.extend_from_slice(&1u16.to_le_bytes());
            hdr.extend_from_slice(&(channels as u16).to_le_bytes());
            hdr.extend_from_slice(&rate.to_le_bytes());
            hdr.extend_from_slice(&byte_rate.to_le_bytes());
            hdr.extend_from_slice(&((channels * 2) as u16).to_le_bytes());
            hdr.extend_from_slice(&16u16.to_le_bytes());
            hdr.extend_from_slice(b"data");
            hdr.extend_from_slice(&data_len.to_le_bytes());
            file.write_all(&hdr).ok()?;
            log(&format!(
                "audio loopback done frames={} wav={}",
                frames_written,
                wav_path.display()
            ));
            Some(wav_path)
        })();
        CoUninitialize();
        result
    }
}

// ---------- recording ----------

fn resolve_ffmpeg_in(
    exe_dir: Option<&std::path::Path>,
    path_dirs: &[PathBuf],
    common_candidates: &[PathBuf],
) -> Option<PathBuf> {
    if let Some(dir) = exe_dir {
        for rel in ["ffmpeg.exe", "bin\\ffmpeg.exe"] {
            let p = dir.join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    for dir in path_dirs {
        let p = dir.join("ffmpeg.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    common_candidates.iter().find(|p| p.is_file()).cloned()
}

// Lookup order: exe directory -> PATH -> common Windows install locations.
fn ffmpeg_path() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let mut common = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let l = PathBuf::from(local);
        common.push(l.join("agy").join("bin").join("ffmpeg.exe"));
        common.push(
            l.join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join("ffmpeg.exe"),
        );
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        common.push(PathBuf::from(home).join("scoop").join("shims").join("ffmpeg.exe"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        common.push(PathBuf::from(pf).join("ffmpeg").join("bin").join("ffmpeg.exe"));
    }
    common.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin\ffmpeg.exe"));
    common.push(PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe"));
    resolve_ffmpeg_in(exe_dir.as_deref(), &path_dirs, &common)
}

fn create_border(x: i32, y: i32, w: i32, h: i32) -> HWND {
    create_border_styled(x, y, w, h, 2, ui::color(0xf3413d).0)
}

/// Click-through topmost frame drawn OUTSIDE the captured rect, also
/// excluded from capture via display affinity (belt and braces: even
/// if affinity is ignored, the border pixels are not in the region).
fn create_border_styled(x: i32, y: i32, w: i32, h: i32, t: i32, color: u32) -> HWND {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("AltShotBorder");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(border_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            x - t,
            y - t,
            w + t * 2,
            h + t * 2,
            None,
            None,
            instance,
            None,
        )
        .unwrap_or_default();
        if !hwnd.is_invalid() {
            // Frame-shaped region: outer rect minus inner rect.
            let outer = CreateRectRgn(0, 0, w + t * 2, h + t * 2);
            let inner = CreateRectRgn(t, t, w + t, h + t);
            CombineRgn(outer, outer, inner, RGN_DIFF);
            SetWindowRgn(hwnd, outer, true);
            let _ = DeleteObject(HGDIOBJ(inner.0));
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA).ok();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, color as isize);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        hwnd
    }
}

/// Long-shot frame as four thin strips OUTSIDE the region. A single
/// full-rect hollow layered window can intercept wheel routing in
/// some apps (Explorer) even though hit-testing passes through;
/// strips never cover the region at all.
fn create_long_frame(x: i32, y: i32, w: i32, h: i32) -> [HWND; 4] {
    let t = 2;
    let color = ui::color(ui::INK).0;
    [
        create_strip(x - t, y - t, w + t * 2, t, color),
        create_strip(x - t, y + h, w + t * 2, t, color),
        create_strip(x - t, y, t, h, color),
        create_strip(x + w, y, t, h, color),
    ]
}

fn create_strip(x: i32, y: i32, w: i32, h: i32, color: u32) -> HWND {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("AltShotBorder");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(border_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            w,
            h,
            None,
            None,
            instance,
            None,
        )
        .unwrap_or_default();
        if !hwnd.is_invalid() {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA).ok();
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, color as isize);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        hwnd
    }
}

/// Status tag attached above the long-shot frame (below it when the
/// region touches the top of the screen). Click-through, topmost,
/// excluded from capture; text comes from App.long_status.
fn create_long_tag(x: i32, y: i32, w: i32, h: i32) -> HWND {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("AltShotTag");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tag_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let scale = |v: i32| (v * GetDpiForSystem() as i32 + 48) / 96;
        let tag_w = scale(514).min(GetSystemMetrics(SM_CXSCREEN) - 16);
        let tag_h = scale(42);
        let x = (x + (w - tag_w) / 2).clamp(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) - tag_w,
        );
        let tag_y = if y >= tag_h + 10 {
            y - tag_h - 8
        } else {
            (y + h + 8).min(GetSystemMetrics(SM_CYSCREEN) - tag_h - 10)
        };
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP | WS_VISIBLE,
            x,
            tag_y,
            tag_w,
            tag_h,
            None,
            None,
            instance,
            None,
        )
        .unwrap_or_default();
        if !hwnd.is_invalid() {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        hwnd
    }
}

unsafe fn render_tag(hwnd: HWND) {
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    let text = APP
        .lock()
        .unwrap()
        .as_ref()
        .map(|a| a.long_status.clone())
        .unwrap_or_default();
    ui::float(hwnd, r.right, r.bottom, r.bottom / 2, |dc| {
        ui::surface(dc, r, ui::PAPER, |c| {
            c.text(
                &text,
                r,
                (13 * GetDpiForSystem() as i32 + 48) / 96,
                500,
                ui::INK,
                true,
            )
        });
    });
}
extern "system" fn tag_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

extern "system" fn border_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let color = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32;
            let brush = CreateSolidBrush(COLORREF(if color == 0 { 0x0000_00FF } else { color }));
            FillRect(dc, &ps.rcPaint, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

// ---------- overlay selection ----------

fn start_capture(mode: Mode) {
    if mode == Mode::Record && recorder::active() {
        recorder::stop(false);
        return;
    }
    let need_close_prev = {
        let mut guard = APP.lock().unwrap();
        let Some(app) = guard.as_mut() else { return };

        if app.long_busy {
            return;
        }
        if !app.overlay.is_invalid() {
            if app.mode != mode || !app.batch_rects.is_empty() {
                true
            } else {
                return;
            }
        } else {
            false
        }
    };
    if need_close_prev {
        // Cleanly abort any active overlay/batch before switching mode.
        close_overlay();
    }
    if mode == Mode::Record && ffmpeg_path().is_none() {
        log("ffmpeg not found before capture overlay");
        pin_ui::show_toast("未找到 ffmpeg，无法录屏");
        show_guide_dialog_async("AltShot 区域录屏需要 ffmpeg", &ffmpeg_missing_guide());
        return;
    }
    {
        let mut guard = APP.lock().unwrap();
        let Some(app) = guard.as_mut() else { return };
        app.mode = mode;
    }
    let (vx, vy, vw, vh) = virtual_screen();
    let Some(frozen) = capture_region(vx, vy, vw, vh) else {
        balloon("AltShot", "截屏失败");
        return;
    };
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("AltShotOverlay");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            w!("AltShot"),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            vw,
            vh,
            None,
            None,
            instance,
            None,
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            log("overlay create failed");
            return;
        }
        {
            let mut guard = APP.lock().unwrap();
            if let Some(app) = guard.as_mut() {
                app.overlay = hwnd;
                let mut dim = frozen.clone();
                let mut lut = [0u8; 256];
                for (i, v) in lut.iter_mut().enumerate() {
                    *v = (i as u16 * 140 / 255) as u8;
                }
                for px in dim.px.chunks_exact_mut(4) {
                    px[0] = lut[px[0] as usize];
                    px[1] = lut[px[1] as usize];
                    px[2] = lut[px[2] as usize];
                }
                app.dimmed = Some(dim);
                app.frozen = Some(frozen);
                app.virt_x = vx;
                app.virt_y = vy;
                app.drag_start = None;
                app.drag_cur = None;
                app.batch_rects.clear();
            }
        }
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        SetCapture(hwnd);
        let _ = SetCursor(LoadCursorW(None, IDC_CROSS).unwrap_or_default());
        let _ = InvalidateRect(hwnd, None, false);
        let _ = UpdateWindow(hwnd);
    }
}

fn selection_rect() -> Option<(i32, i32, i32, i32)> {
    let guard = APP.lock().unwrap();
    let app = guard.as_ref()?;
    let (sx, sy) = app.drag_start?;
    let (cx, cy) = app.drag_cur?;
    let x = sx.min(cx);
    let y = sy.min(cy);
    let w = (sx - cx).abs();
    let h = (sy - cy).abs();
    if w < 4 || h < 4 {
        None
    } else {
        Some((x, y, w, h))
    }
}

fn close_overlay() {
    let hwnd = {
        let mut guard = APP.lock().unwrap();
        match guard.as_mut() {
            Some(app) => {
                let h = app.overlay;
                app.overlay = HWND::default();
                app.frozen = None;
                app.dimmed = None;
                app.drag_start = None;
                app.drag_cur = None;
                app.batch_rects.clear();
                h
            }
            None => HWND::default(),
        }
    };
    unsafe {
        let _ = ReleaseCapture();
        if !hwnd.is_invalid() {
            let _ = KillTimer(hwnd, OVERLAY_TIMER_SHIFT);
            let _ = DestroyWindow(hwnd);
        }
        // Return the frozen-frame heap pages to the OS to stay lean at idle.
        let _ = windows::Win32::System::ProcessStatus::K32EmptyWorkingSet(
            windows::Win32::System::Threading::GetCurrentProcess(),
        );
    }
}

fn finish_batch_pins() {
    let (rects, frozen, vx, vy) = {
        let mut guard = APP.lock().unwrap();
        let Some(app) = guard.as_mut() else {
            return;
        };
        let rects = std::mem::take(&mut app.batch_rects);
        (rects, app.frozen.clone(), app.virt_x, app.virt_y)
    };
    close_overlay();
    let Some(f) = frozen else { return };
    if rects.is_empty() {
        return;
    }
    let mut items = Vec::with_capacity(rects.len());
    for (x, y, w, h) in rects {
        let crop = f.crop(x, y, w, h);
        items.push((crop.w, crop.h, crop.px, (x + vx, y + vy)));
    }
    pin_ui::pin_batch_bgra(items);
}

fn confirm_selection(pin_directly: bool) {
    let Some((x, y, w, h)) = selection_rect() else {
        close_overlay();
        return;
    };
    let (mode, frozen, vx, vy) = {
        let guard = APP.lock().unwrap();
        let app = guard.as_ref().unwrap();
        (app.mode, app.frozen.clone(), app.virt_x, app.virt_y)
    };
    close_overlay();
    let sx = x + vx;
    let sy = y + vy;
    match mode {
        Mode::Shot => {
            if let Some(f) = frozen {
                let crop = f.crop(x, y, w, h);
                if pin_directly {
                    pin_ui::pin_bgra_frame(crop.w, crop.h, &crop.px, (sx, sy));
                } else {
                    let saved = save_png(&crop);
                    set_clipboard_dib(&crop);
                    match saved {
                        Some(p) => {
                            let fname = p
                                .file_name()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_else(|| p.display().to_string());
                            let pin_key = pin_ui::hotkey_display(pin_store::HotkeyAction::Pin);
                            if pin_key == "未设置" {
                                pin_ui::show_toast(&format!("已截图并复制：{fname}"));
                            } else {
                                pin_ui::show_toast(&format!("已截图并复制：{fname}（按 {pin_key} 可贴屏）"));
                            }
                        }
                        None => pin_ui::show_toast("截图保存失败"),
                    }
                }
            }
        }
        Mode::Ocr => {
            if let Some(f) = frozen {
                do_ocr(f.crop(x, y, w, h));
            }
        }
        Mode::Long => {
            // Persistent PixPin-style frame + status tag stay on screen
            // while content scrolls inside; both are click-through and
            // excluded from capture.
            let frame = create_long_frame(sx, sy, w, h);
            let tag = create_long_tag(sx, sy, w, h);
            if let Some(app) = APP.lock().unwrap().as_mut() {
                app.long_busy = true;
                app.long_frame = frame;
                app.long_tag = tag;
                app.long_status = format!("长截图：上下滚动 · 0 帧 · {}px · 空格自动 · Esc完成", h);
            }
            unsafe {
                if !tag.is_invalid() {
                    render_tag(tag);
                }
            }
            do_long(sx, sy, w, h);
        }
        Mode::Record => recorder::start(sx, sy, w, h),
        Mode::Translate => {
            if let Some(f) = frozen {
                do_translate(f.crop(x, y, w, h), (sx, sy, w, h));
            }
        }
    }
}

fn hint_rect(app: &App, (x, y, _, h): (i32, i32, i32, i32), dpi: i32) -> RECT {
    let base = match app.mode {
        Mode::Shot if app.batch_rects.is_empty() => 422,
        Mode::Shot => 252,
        _ => 116,
    };
    let Some(f) = app.frozen.as_ref() else {
        return RECT::default();
    };
    let width = ((base * dpi + 48) / 96).min((f.w - 12).max(1));
    let height = (32 * dpi + 48) / 96;
    let bx = x.clamp(6, (f.w - width - 6).max(6));
    let by = if y >= height + 10 {
        y - height - 6
    } else if y + h + height + 10 <= f.h {
        y + h + 6
    } else {
        y + 6
    };
    ui::rect(bx, by, width, height)
}
fn paint_overlay(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let rc = ps.rcPaint;
        // Compose ONLY the dirty rect. Full-frame composition on every
        // mousemove saturated the UI thread and Windows showed the busy
        // spinner instead of the crosshair during selection.
        let guard = APP.lock().unwrap();
        if let Some(app) = guard.as_ref() {
            let base = app.dimmed.as_ref().or(app.frozen.as_ref());
            if let Some(f) = base {
                let sel = selection_rect_locked(app);
                let patch = f.crop(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top);
                let mem_dc = CreateCompatibleDC(dc);
                let bmp = CreateCompatibleBitmap(dc, patch.w, patch.h);
                let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = patch.w;
                bmi.bmiHeader.biHeight = -patch.h;
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB.0;
                SetDIBitsToDevice(
                    mem_dc,
                    0,
                    0,
                    patch.w as u32,
                    patch.h as u32,
                    0,
                    0,
                    0,
                    patch.h as u32,
                    patch.px.as_ptr() as *const _,
                    &bmi,
                    DIB_RGB_COLORS,
                );
                let oscale = |v: i32| (v * GetDpiForSystem() as i32 + 48) / 96;
                // Draw committed Shift-batch regions with numbered badges.
                if !app.batch_rects.is_empty() {
                    for (idx, &(bx, by, bw, bh)) in app.batch_rects.iter().enumerate() {
                        if bx + bw < rc.left || bx > rc.right || by + bh < rc.top || by > rc.bottom {
                            continue;
                        }
                        if let Some(fr) = app.frozen.as_ref() {
                            let crop = fr.crop(bx, by, bw, bh);
                            let mut bmi2 = bmi;
                            bmi2.bmiHeader.biWidth = bw;
                            bmi2.bmiHeader.biHeight = -bh;
                            SetDIBitsToDevice(
                                mem_dc,
                                bx - rc.left,
                                by - rc.top,
                                bw as u32,
                                bh as u32,
                                0,
                                0,
                                0,
                                bh as u32,
                                crop.px.as_ptr() as *const _,
                                &bmi2,
                                DIB_RGB_COLORS,
                            );
                        }
                        ui::selection(mem_dc, ui::rect(bx - rc.left, by - rc.top, bw, bh));
                        // Numbered badge at top-left corner of each committed region.
                        let num_txt = format!("{}", idx + 1);
                        let tag_w = oscale(if idx + 1 >= 10 { 28 } else { 22 });
                        let tag_h = oscale(22);
                        let tag_rc = RECT {
                            left: bx - rc.left + 4,
                            top: by - rc.top + 4,
                            right: bx - rc.left + 4 + tag_w,
                            bottom: by - rc.top + 4 + tag_h,
                        };
                        ui::badge(mem_dc, tag_rc, &num_txt, oscale(13));
                    }
                }

                if let Some((x, y, w, h)) = sel {
                    if let Some(fr) = app.frozen.as_ref() {
                        let crop = fr.crop(x, y, w, h);
                        let mut bmi2 = bmi;
                        bmi2.bmiHeader.biWidth = w;
                        bmi2.bmiHeader.biHeight = -h;
                        SetDIBitsToDevice(
                            mem_dc,
                            x - rc.left,
                            y - rc.top,
                            w as u32,
                            h as u32,
                            0,
                            0,
                            0,
                            h as u32,
                            crop.px.as_ptr() as *const _,
                            &bmi2,
                            DIB_RGB_COLORS,
                        );
                    }
                    ui::selection(mem_dc, ui::rect(x - rc.left, y - rc.top, w, h));
                    // Sleek size & hint badge above or below selection.
                    let badge_txt = if app.mode == Mode::Shot && app.batch_rects.is_empty() {
                        format!("{w} × {h}  |  松手保存复制 · 按住 Shift 连选贴屏 · 按 F 贴屏")
                    } else if app.mode == Mode::Shot {
                        format!(
                            "{w} × {h}  |  松手加入批次（第 {} 块）",
                            app.batch_rects.len() + 1
                        )
                    } else {
                        format!("{w} × {h}")
                    };
                    let mut b_rc = hint_rect(app, (x, y, w, h), GetDpiForSystem() as i32);
                    let _ = OffsetRect(&mut b_rc, -rc.left, -rc.top);
                    ui::badge(mem_dc, b_rc, &badge_txt, oscale(13));
                }

                // Top banner when Shift multi-select batch is active.
                if !app.batch_rects.is_empty() {
                    let banner_txt = format!(
                        "已选 {} 块 · 松开 Shift 完成 · Esc 取消 · Backspace 撤销上一块",
                        app.batch_rects.len()
                    );
                    let banner_w = oscale(500);
                    let banner_h = oscale(36);
                    let primary_w = GetSystemMetrics(SM_CXSCREEN).max(banner_w + 32);
                    let center_x = (-app.virt_x) + primary_w / 2;
                    let bx = (center_x - banner_w / 2).clamp(12, (f.w - banner_w - 12).max(12));
                    let by = (-app.virt_y + 18).clamp(12, (f.h - banner_h - 12).max(12));
                    if bx + banner_w >= rc.left
                        && bx <= rc.right
                        && by + banner_h >= rc.top
                        && by <= rc.bottom
                    {
                        let b_rc = RECT {
                            left: bx - rc.left,
                            top: by - rc.top,
                            right: bx + banner_w - rc.left,
                            bottom: by + banner_h - rc.top,
                        };
                        ui::badge(mem_dc, b_rc, &banner_txt, oscale(14));
                    }
                }
                let _ = BitBlt(dc, rc.left, rc.top, patch.w, patch.h, mem_dc, 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem_dc);
            }
        }
        drop(guard);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn selection_rect_locked(app: &App) -> Option<(i32, i32, i32, i32)> {
    let (sx, sy) = app.drag_start?;
    let (cx, cy) = app.drag_cur?;
    let x = sx.min(cx);
    let y = sy.min(cy);
    let w = (sx - cx).abs();
    let h = (sy - cy).abs();
    if w < 4 || h < 4 {
        None
    } else {
        Some((x, y, w, h))
    }
}

extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                paint_overlay(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SETCURSOR => {
                // Explicit crosshair: without this Windows can keep the
                // busy/app-starting spinner inherited at overlay creation,
                // making precise selection impossible.
                let _ = SetCursor(LoadCursorW(None, IDC_CROSS).unwrap_or_default());
                LRESULT(1)
            }
            WM_LBUTTONDOWN => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(app) = APP.lock().unwrap().as_mut() {
                    app.drag_start = Some((x, y));
                    app.drag_cur = Some((x, y));
                }
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut dirty: Option<RECT> = None;
                if let Some(app) = APP.lock().unwrap().as_mut() {
                    if app.drag_start.is_some() {
                        let old = selection_rect_locked(app);
                        app.drag_cur = Some((x, y));
                        let new = selection_rect_locked(app);
                        let rects = [old, new];
                        let mut u: Option<RECT> = None;
                        for r in rects.into_iter().flatten() {
                            let hint = hint_rect(app, r, GetDpiForSystem() as i32);
                            let rr = RECT {
                                left: (r.0 - 3).min(hint.left),
                                top: (r.1 - 3).min(hint.top),
                                right: (r.0 + r.2 + 3).max(hint.right),
                                bottom: (r.1 + r.3 + 3).max(hint.bottom),
                            };
                            u = Some(match u {
                                None => rr,
                                Some(a) => RECT {
                                    left: a.left.min(rr.left),
                                    top: a.top.min(rr.top),
                                    right: a.right.max(rr.right),
                                    bottom: a.bottom.max(rr.bottom),
                                },
                            });
                        }
                        dirty = u;
                    }
                }
                if let Some(rc) = dirty {
                    let _ = InvalidateRect(hwnd, Some(&rc), false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let (mode, has_batch) = {
                    let mut guard = APP.lock().unwrap();
                    if let Some(app) = guard.as_mut() {
                        if app.drag_start.is_some() {
                            app.drag_cur = Some((x, y));
                        }
                        (app.mode, !app.batch_rects.is_empty())
                    } else {
                        (Mode::Shot, false)
                    }
                };
                let shift_held = GetKeyState(VK_SHIFT.0 as i32) < 0;
                if let Some(rect) = selection_rect() {
                    if mode == Mode::Shot && shift_held {
                        // Commit into Shift batch and keep overlay open for next region.
                        if let Some(app) = APP.lock().unwrap().as_mut() {
                            app.batch_rects.push(rect);
                            app.drag_start = None;
                            app.drag_cur = None;
                        }
                        let _ = SetTimer(hwnd, OVERLAY_TIMER_SHIFT, 60, None);
                        let _ = InvalidateRect(hwnd, None, false);
                    } else if mode == Mode::Shot && has_batch {
                        // User released Shift while finishing the last drag: include it and finish.
                        if let Some(app) = APP.lock().unwrap().as_mut() {
                            app.batch_rects.push(rect);
                            app.drag_start = None;
                            app.drag_cur = None;
                        }
                        finish_batch_pins();
                    } else {
                        confirm_selection(false);
                    }
                } else {
                    if let Some(app) = APP.lock().unwrap().as_mut() {
                        app.drag_start = None;
                        app.drag_cur = None;
                    }
                    if mode == Mode::Shot && has_batch && !shift_held {
                        finish_batch_pins();
                    } else {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                LRESULT(0)
            }
            WM_KEYUP | WM_SYSKEYUP => {
                if wp.0 as u32 == VK_SHIFT.0 as u32 && GetKeyState(VK_SHIFT.0 as i32) >= 0 {
                    let ready_to_finish = APP
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|a| a.mode == Mode::Shot && !a.batch_rects.is_empty() && a.drag_start.is_none())
                        .unwrap_or(false);
                    if ready_to_finish {
                        finish_batch_pins();
                    }
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wp.0 == OVERLAY_TIMER_SHIFT && GetAsyncKeyState(VK_SHIFT.0 as i32) >= 0 {
                    let ready_to_finish = APP
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|a| a.mode == Mode::Shot && !a.batch_rects.is_empty() && a.drag_start.is_none())
                        .unwrap_or(false);
                    if ready_to_finish {
                        finish_batch_pins();
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u32;
                if vk == VK_ESCAPE.0 as u32 {
                    close_overlay();
                } else if vk == VK_BACK.0 as u32 {
                    let popped = {
                        let mut guard = APP.lock().unwrap();
                        if let Some(app) = guard.as_mut() {
                            if app.mode == Mode::Shot && !app.batch_rects.is_empty() {
                                app.batch_rects.pop();
                                Some(app.batch_rects.is_empty())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(now_empty) = popped {
                        if now_empty {
                            let _ = KillTimer(hwnd, OVERLAY_TIMER_SHIFT);
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if vk == VK_RETURN.0 as u32 {
                    let has_batch = APP
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|a| a.mode == Mode::Shot && !a.batch_rects.is_empty())
                        .unwrap_or(false);
                    if has_batch {
                        if let Some(r) = selection_rect() {
                            if let Some(app) = APP.lock().unwrap().as_mut() {
                                app.batch_rects.push(r);
                            }
                        }
                        finish_batch_pins();
                    } else if selection_rect().is_some() {
                        confirm_selection(false);
                    }
                } else if vk == b'F' as u32 {
                    let has_batch = APP
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|a| a.mode == Mode::Shot && !a.batch_rects.is_empty())
                        .unwrap_or(false);
                    if has_batch {
                        if let Some(r) = selection_rect() {
                            if let Some(app) = APP.lock().unwrap().as_mut() {
                                app.batch_rects.push(r);
                            }
                        }
                        finish_batch_pins();
                    } else if selection_rect().is_some() {
                        confirm_selection(true);
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                close_overlay();
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

// ---------- main window / tray menu ----------

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let recording = recorder::recording();
        use pin_store::HotkeyAction as A;
        let menu_txt = |label: &str, act: A| -> Vec<u16> {
            let k = pin_ui::hotkey_display(act);
            if k == "未设置" {
                wide(label)
            } else {
                wide(&format!("{label}  {k}"))
            }
        };
        let shot_lbl = menu_txt("截图", A::Shot);
        let long_lbl = menu_txt("长截图（上下滚动）", A::Long);
        let rec_lbl = menu_txt(if recording { "停止录制" } else { "区域录制" }, A::Record);
        let ocr_lbl = menu_txt("文字识别", A::Ocr);
        let trans_lbl = menu_txt("截图翻译", A::Translate);
        let pin_lbl = menu_txt("贴图到屏幕", A::Pin);
        let save_lbl = menu_txt("剪贴板秒存", A::QuickSave);
        let _ = AppendMenuW(menu, MF_STRING, MENU_SHOT, PCWSTR(shot_lbl.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_LONG, PCWSTR(long_lbl.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_RECORD, PCWSTR(rec_lbl.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_OCR, PCWSTR(ocr_lbl.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_TRANSLATE, PCWSTR(trans_lbl.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_PIN, PCWSTR(pin_lbl.as_ptr()));
        let _ = AppendMenuW(menu, MF_STRING, MENU_SAVE_CLIP, PCWSTR(save_lbl.as_ptr()));
        if pin_ui::video::available() {
            let _ = AppendMenuW(menu, MF_STRING, MENU_VIDEO, w!("贴上最近一次录屏"));
        }
        let pcnt = pin_ui::pin_count();
        if pcnt > 0 {
            let close_lbl = wide(&format!("关闭全部贴图 ({pcnt})"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_CLOSE_PINS, PCWSTR(close_lbl.as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("快捷键与设置…"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_FOLDER, w!("打开保存文件夹"));
        let flags = if autostart_enabled() {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, flags, MENU_AUTOSTART, w!("开机自启"));
        let audio_flags = if record_audio_enabled() {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        };
        let _ = AppendMenuW(menu, audio_flags, MENU_AUDIO, w!("录制系统声音"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT, w!("退出"));
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _style = ui::menu_style(menu);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, None);
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MEASUREITEM | WM_DRAWITEM if ui::menu_event(msg, lp) => LRESULT(1),
            WM_HOTKEY => {
                let id = wp.0 as i32;
                if id == recorder::ESC_ID {
                    recorder::stop(false);
                } else if id == HOTKEY_LONG_SPACE {
                    let auto = !LONG_AUTO.load(Ordering::Relaxed);
                    LONG_AUTO.store(auto, Ordering::Relaxed);
                    log(&format!("long auto toggled auto={}", auto));
                    post_long_status(
                        LONG_FRAMES.load(Ordering::Relaxed),
                        LONG_TOTAL.load(Ordering::Relaxed),
                        auto,
                    );
                } else if pin_ui::try_capture_hotkey_id(id) {
                    // Captured into the settings hotkey recorder; do not trigger action.
                } else if let Some(action) = pin_ui::resolve_hotkey_action(id) {
                    use pin_store::HotkeyAction as A;
                    match action {
                        A::Shot => start_capture(Mode::Shot),
                        A::Long => start_capture(Mode::Long),
                        A::Record => start_capture(Mode::Record),
                        A::Ocr => start_capture(Mode::Ocr),
                        A::Translate => start_capture(Mode::Translate),
                        A::Pin => pin_ui::pin_from_clipboard(),
                        A::QuickSave => pin_ui::save_from_clipboard(),
                    }
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == recorder::TIMER => {
                recorder::poll();
                LRESULT(0)
            }
            WM_QA_PIN_CLIP => {
                pin_ui::pin_from_clipboard();
                LRESULT(0)
            }
            WM_QA_SAVE_CLIP => {
                pin_ui::save_from_clipboard();
                LRESULT(0)
            }
            WM_QA_SHOW_SETTINGS => {
                pin_ui::show_settings(hwnd);
                LRESULT(0)
            }
            WM_QA_EXIT => {
                recorder::shutdown();
                close_overlay();
                pin_ui::shutdown_pins(hwnd);
                tray_remove(hwnd);
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_NOTICE => {
                let next = NOTICES.lock().unwrap().pop_front();
                if let Some(text) = next {
                    pin_ui::show_toast(&text);
                }
                LRESULT(0)
            }
            WM_TRANSLATE_RESULT => {
                let payload = TRANSLATE_RESULT.lock().unwrap().take();
                if let Some(pl) = payload {
                    if pl.gen == TRANSLATE_GEN.load(Ordering::Relaxed) {
                        translate_ui::show_translate_popup(
                            pl.rect,
                            &pl.original,
                            &pl.translated,
                            pl.loading,
                            pl.error.as_deref(),
                        );
                    }
                }
                LRESULT(0)
            }
            WM_LONG_STATUS => {
                let frames = wp.0 & 0xFFFF;
                let auto = wp.0 & (1 << 16) != 0;
                let total_h = lp.0;
                let tag = {
                    let mut guard = APP.lock().unwrap();
                    match guard.as_mut() {
                        Some(app) => {
                            let pos = LONG_POS.load(Ordering::Relaxed);
                            app.long_status = if auto {
                                format!(
                                    "长截图：自动滚动 · {} 帧 · 共{}px · 位置{} · 空格手动 · Esc完成",
                                    frames, total_h, pos
                                )
                            } else {
                                format!(
                                    "长截图：上下滚动 · {} 帧 · 共{}px · 位置{} · 空格自动 · Esc完成",
                                    frames, total_h, pos
                                )
                            };
                            app.long_tag
                        }
                        None => HWND::default(),
                    }
                };
                if !tag.is_invalid() {
                    render_tag(tag);
                }
                LRESULT(0)
            }
            WM_LONG_BEGIN => {
                let r = RegisterHotKey(hwnd, HOTKEY_LONG_SPACE, MOD_NOREPEAT, VK_SPACE.0 as u32);
                log(&format!("long space hotkey registered={}", r.is_ok()));
                LRESULT(0)
            }
            WM_LONG_DONE => {
                let _ = UnregisterHotKey(hwnd, HOTKEY_LONG_SPACE);
                let (frame, tag) = {
                    let mut guard = APP.lock().unwrap();
                    match guard.as_mut() {
                        Some(app) => {
                            let f = app.long_frame;
                            let t = app.long_tag;
                            app.long_frame = [HWND::default(); 4];
                            app.long_tag = HWND::default();
                            (f, t)
                        }
                        None => ([HWND::default(); 4], HWND::default()),
                    }
                };
                for strip in frame {
                    if !strip.is_invalid() {
                        let _ = DestroyWindow(strip);
                    }
                }
                if !tag.is_invalid() {
                    let _ = DestroyWindow(tag);
                }
                LRESULT(0)
            }
            WM_TRAY => {
                let event = (lp.0 & 0xFFFF) as u32;
                if event == WM_LBUTTONDBLCLK {
                    pin_ui::show_settings(hwnd);
                } else if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                    show_menu(hwnd);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                match wp.0 & 0xFFFF {
                    MENU_SHOT => start_capture(Mode::Shot),
                    MENU_LONG => start_capture(Mode::Long),
                    MENU_RECORD => start_capture(Mode::Record),
                    MENU_OCR => start_capture(Mode::Ocr),
                    MENU_TRANSLATE => start_capture(Mode::Translate),
                    MENU_PIN => pin_ui::pin_from_clipboard(),
                    MENU_VIDEO => pin_ui::video::pin_last(),
                    MENU_SAVE_CLIP => pin_ui::save_from_clipboard(),
                    MENU_CLOSE_PINS => pin_ui::close_all_pins(),
                    MENU_SETTINGS => pin_ui::show_settings(hwnd),
                    MENU_FOLDER => {
                        let dir = open_folder_dir();
                        let _ = Command::new("explorer.exe").arg(dir).spawn();
                    }
                    MENU_AUTOSTART => set_autostart(!autostart_enabled()),
                    MENU_AUDIO => {
                        let on = !record_audio_enabled();
                        set_record_audio(on);
                        pin_ui::show_toast(if on {
                            "已开启：录制时包含系统声音"
                        } else {
                            "已关闭：录制不含声音"
                        });
                    }
                    MENU_EXIT => {
                        recorder::shutdown();
                        close_overlay();
                        pin_ui::shutdown_pins(hwnd);
                        tray_remove(hwnd);
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// QA helper: render a window (client area) into a PNG via PrintWindow.
unsafe fn capture_window_png(hwnd: HWND, path: &str) {
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_err() {
        return;
    }
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    if w <= 0 || h <= 0 {
        return;
    }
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
    let dc = CreateCompatibleDC(HDC::default());
    let old = SelectObject(dc, HGDIOBJ(bmp.0));
    pin_ui::settings::print_settings(hwnd, dc);
    let raw = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
    let mut rgba = vec![0u8; raw.len()];
    for (dst, src) in rgba.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    if let Some(img) = image::RgbaImage::from_raw(w as u32, h as u32, rgba) {
        let _ = img.save(path);
    }
    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(dc);
}

fn init_state(hwnd: HWND) {
    *APP.lock().unwrap() = Some(App {
        main_hwnd: hwnd,
        overlay: HWND::default(),
        mode: Mode::Shot,
        frozen: None,
        dimmed: None,
        virt_x: 0,
        virt_y: 0,
        drag_start: None,
        drag_cur: None,
        batch_rects: Vec::new(),
        long_busy: false,
        long_frame: [HWND::default(); 4],
        long_tag: HWND::default(),
        long_status: String::new(),
        popup: HWND::default(),
        popup_edit_orig: HWND::default(),
        popup_edit_trans: HWND::default(),
        popup_btn_trans: HWND::default(),
        popup_btn_orig: HWND::default(),
        popup_btn_close: HWND::default(),
        popup_original: String::new(),
        popup_translated: String::new(),
        popup_prev_focus: HWND::default(),
        popup_fonts: Vec::new(),
        popup_loading: false,
        popup_error: false,
        popup_dpi: 96,
        popup_header_h: 46,
        popup_orig_label_y: 0,
        popup_trans_label_y: 0,
        popup_orig_box: RECT::default(),
        popup_trans_box: RECT::default(),
        popup_hover_close: false,
        popup_hover_btn: 0,
        popup_dot_phase: 0,
        popup_brush_orig: 0,
        popup_brush_trans: 0,
    });
}
fn main() {
    // Release Direct2D and DirectWrite before Windows tears down thread-local DLL state.
    let _graphics = ui::GraphicsLifetime;
    let args: Vec<String> = std::env::args().collect();
    // Hidden test mode: altshot.exe --splash-test (plays splash, then exits)
    if args.len() >= 2 && args[1] == "--splash-test" {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if splash::show_splash(true) {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        return;
    }
    // Hidden test mode: altshot.exe --toast-test (shows toast, then exits)
    if args.len() >= 2 && args[1] == "--toast-test" {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            pin_ui::show_toast("已截图并复制：AltShot_20261211_183000.png");
            let start = std::time::Instant::now();
            let mut msg = MSG::default();
            while start.elapsed() < std::time::Duration::from_millis(3200) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        return;
    }
    // Hidden test mode: altshot.exe --settings-test [out.png]
    // Preview never persists changes. An output path and page index render offscreen.
    if args.len() >= 2 && args[1] == "--settings-test" {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if let Some(path) = args.get(2) {
                pin_ui::preview_settings(path, args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0));
                return;
            }
            let win = pin_ui::settings::interactive_preview();
            let mut msg = MSG::default();
            while IsWindow(win).as_bool() && GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if pin_ui::settings_key(&msg) {
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        return;
    }
    // Hidden test mode: altshot.exe --translate-test <in.txt> <out.txt>
    if args.len() >= 4 && args[1] == "--translate-test" {
        let input = std::fs::read_to_string(&args[2]).unwrap_or_default();
        let cfg = pin_store::load_settings(&pin_store::settings_path());
        let text = match translate_text(input.trim(), cfg.resolved_ollama_model()) {
            Ok((out, ms, loaded)) => format!("{}|{}ms|loaded={}", out, ms, loaded),
            Err(e) => format!("TRANSLATE_ERROR: {}", e),
        };
        let _ = std::fs::write(&args[3], &text);
        log(&format!("translate-test -> {}", text));
        return;
    }
    // Hidden test mode: altshot.exe --ocr-test <image> <out.txt>
    if args.len() >= 4 && args[1] == "--ocr-test" {
        let result = std::fs::read(&args[2])
            .map_err(|e| e.to_string())
            .and_then(|bytes| ocr_png_bytes(&bytes).map(|t| clean_ocr_text(&t)));
        let text = match &result {
            Ok(t) => t.clone(),
            Err(e) => format!("OCR_ERROR: {}", e),
        };
        let _ = std::fs::write(&args[3], &text);
        log(&format!("ocr-test {} -> {} chars", args[2], text.chars().count()));
        return;
    }

    unsafe {
        let dpi_r = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        log(&format!(
            "dpi context set ok={} err={:?} awareness={:?} dpi_system={}",
            dpi_r.is_ok(),
            dpi_r.err(),
            GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()),
            GetDpiForSystem()
        ));
        // Single instance (respects ALTSHOT_MUTEX for isolated QA runs).
        let mutex_name = std::env::var("ALTSHOT_MUTEX")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "AltShotSingleInstance".to_string());
        let mutex_w = wide(&mutex_name);
        let _mutex = CreateMutexW(None, false, PCWSTR(mutex_w.as_ptr()));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            log("another instance is running, exiting");
            return;
        }
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("AltShotMain");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(main_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("AltShot"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            instance,
            None,
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            log("main window create failed");
            return;
        }
        init_state(hwnd);
        let hotkey_err = pin_ui::init_pin_subsystem(hwnd);
        tray_add(hwnd);
        log("AltShot started");
        // Startup splash: plays on every launch (autostart included) unless
        // the user turned it off in settings.
        if pin_ui::current_settings().show_splash {
            splash::show_splash(false);
        }
        if let Some(err) = hotkey_err {
            log(&format!("hotkey startup error: {err}"));
            balloon("AltShot 快捷键冲突", &format!("{err}（可在右键设置中修改）"));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if pin_ui::settings_key(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        log("AltShot exited");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_frame(w: i32, h: i32, offset: i32) -> Frame {
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            let v = ((y + offset) * 37 % 251) as u8;
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                px[i] = v;
                px[i + 1] = ((x * 13 + y + offset) % 241) as u8;
                px[i + 2] = ((y + offset) * 91 % 239) as u8;
                px[i + 3] = 255;
            }
        }
        Frame { w, h, px }
    }

    #[test]
    fn shift_detection() {
        let prev = synthetic_frame(400, 600, 0);
        let new = synthetic_frame(400, 600, 180);
        assert_eq!(find_shift(&prev, &new), Some(180));
    }

    #[test]
    fn white_list_shift_detection() {
        // White background, dark text-like bars every 28px, bar width
        // varies by row index; content scrolled up by 336px.
        let mk = |offset: i32| {
            let (w, h) = (800, 700);
            let mut px = vec![255u8; (w * h * 4) as usize];
            for y in 0..h {
                let row = (y + offset).div_euclid(28);
                let in_bar = (y + offset).rem_euclid(28) >= 8 && (y + offset).rem_euclid(28) < 20;
                if in_bar {
                    let bar_w = 120 + ((row * 73) % 420);
                    for x in 60..60 + bar_w {
                        let i = ((y * w + x) * 4) as usize;
                        px[i] = 30;
                        px[i + 1] = 30;
                        px[i + 2] = 30;
                    }
                }
            }
            Frame { w, h, px }
        };
        assert_eq!(find_shift(&mk(0), &mk(336)), Some(336));
    }

    #[test]
    fn ocr_space_cleanup() {
        assert_eq!(
            clean_ocr_text("你 好 世 界 ， 这 是 测 试 。"),
            "你好世界，这是测试。"
        );
        assert_eq!(clean_ocr_text("Windows 11 系 统 版 本"), "Windows 11系统版本");
        assert_eq!(clean_ocr_text("第 3 章 共 25 页"), "第3章共25页");
        assert_eq!(
            clean_ocr_text("hello world , this is fine ."),
            "hello world, this is fine."
        );
        assert_eq!(clean_ocr_text("使 用 Rust 语 言 开 发"), "使用Rust语言开发");
        assert_eq!(clean_ocr_text("价 格 是 100 元 ， 打 8 折"), "价格是100元，打8折");
        assert_eq!(clean_ocr_text("Windows 1 1 系 统"), "Windows 11系统");
    }

    #[test]
    fn shift_detection_with_dynamic_patch() {
        // Chat-like page: static text bars plus a dynamic patch (new
        // message / animation) that changes completely between frames.
        let mk = |offset: i32, seed: i32| {
            let (w, h) = (700, 700);
            let mut px = vec![255u8; (w * h * 4) as usize];
            for y in 0..h {
                let row = (y + offset).div_euclid(34);
                let jitter = (row * 53).rem_euclid(13);
                let in_bar =
                    (y + offset).rem_euclid(34) >= 6 + jitter && (y + offset).rem_euclid(34) < 18 + jitter;
                if in_bar {
                    let bar_w = 140 + ((row * 97) % 380);
                    for x in 50..50 + bar_w {
                        let i = ((y * w + x) * 4) as usize;
                        px[i] = 40;
                        px[i + 1] = 40;
                        px[i + 2] = 40;
                    }
                }
            }
            // Dynamic patch bottom-left, different in each frame.
            for y in 500..590 {
                for x in 40..320 {
                    let i = ((y * w + x) * 4) as usize;
                    px[i] = ((x * 3 + y + seed * 57) % 256) as u8;
                    px[i + 1] = ((x + y * 5 + seed * 31) % 256) as u8;
                    px[i + 2] = ((x * 7 + seed * 91) % 256) as u8;
                }
            }
            Frame { w, h, px }
        };
        assert_eq!(find_shift(&mk(0, 1), &mk(240, 2)), Some(240));
    }

    #[test]
    fn fixed_background_shift_detection() {
        // Fixed colorful illustration right half (does not scroll) +
        // sparse dark text bars scrolling on the left. Regression:
        // background samples dominated the median, score ~67 always.
        let mk = |offset: i32| {
            let (w, h) = (1100, 655);
            let mut px = vec![245u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 550..w {
                    let i = ((y * w + x) * 4) as usize;
                    px[i] = ((x * 3 + y * 7) % 200 + 30) as u8;
                    px[i + 1] = ((x + y * 5) % 180 + 40) as u8;
                    px[i + 2] = ((x * 7 + y * 3) % 220 + 20) as u8;
                }
                let row = (y + offset).div_euclid(30);
                let in_bar = (y + offset).rem_euclid(30) >= 7 && (y + offset).rem_euclid(30) < 19;
                if in_bar {
                    // Word-like segments with row-dependent gaps so the
                    // exact shift is unique (solid bars alias).
                    let mut x = 50;
                    let mut seg = 0;
                    while x < 500 {
                        let seg_w = 24 + ((row * 37 + seg * 61) % 70);
                        if (row + seg) % 5 != 4 {
                            for xx in x..(x + seg_w).min(520) {
                                let i = ((y * w + xx) * 4) as usize;
                                px[i] = 35;
                                px[i + 1] = 35;
                                px[i + 2] = 35;
                            }
                        }
                        x += seg_w + 14;
                        seg += 1;
                    }
                }
            }
            Frame { w, h, px }
        };
        assert_eq!(find_shift(&mk(0), &mk(187)), Some(187));
        assert_eq!(find_shift_signed(&mk(187), &mk(0)), Some(-187));
    }

    #[test]
    fn canvas_bidirectional_stitch() {
        // Frame rows encode document row in green channel (mod 251).
        let mk = |pos: i32| {
            let (w, h) = (40, 600);
            let mut px = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                let v = (pos + y).rem_euclid(251) as u8;
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    px[i + 1] = v;
                    px[i + 3] = 255;
                }
            }
            Frame { w, h, px }
        };
        let row_val = |f: &Frame, y: usize| f.px[(y * f.w as usize) * 4 + 1];
        let mut c = LongCanvas::new(&mk(0), 24000);
        assert_eq!(c.total_h(), 600);
        // Down 300: append 300.
        assert_eq!(c.apply(&mk(300), 300), 300);
        assert_eq!(c.total_h(), 900);
        // Revisit inside captured range: no duplicate rows.
        assert_eq!(c.apply(&mk(150), 150), 0);
        assert_eq!(c.total_h(), 900);
        // Up beyond start: prepend 200.
        assert_eq!(c.apply(&mk(-200), -200), 200);
        assert_eq!(c.total_h(), 1100);
        // Down again over captured range: nothing added.
        assert_eq!(c.apply(&mk(300), 300), 0);
        // Further down: append another 200.
        assert_eq!(c.apply(&mk(500), 500), 200);
        assert_eq!(c.total_h(), 1300);
        let out = c.finish();
        assert_eq!(out.h, 1300);
        // Continuity: document rows -200..1100 encoded mod 251.
        for y in 0..out.h as usize {
            assert_eq!(
                row_val(&out, y),
                (-200 + y as i32).rem_euclid(251) as u8,
                "row {}",
                y
            );
        }
    }

    #[test]
    fn unchanged_frame() {
        let a = synthetic_frame(400, 600, 0);
        let b = synthetic_frame(400, 600, 0);
        assert_eq!(find_shift(&a, &b), None);
    }

    #[test]
    fn ffmpeg_lookup_prefers_exe_dir_then_path_then_common() {
        let base = std::env::temp_dir().join(format!("altshot_ff_t_{}", std::process::id()));
        let exe_dir = base.join("exe");
        let path_dir = base.join("path");
        let common_dir = base.join("common");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&common_dir).unwrap();

        let exe_ff = exe_dir.join("ffmpeg.exe");
        let path_ff = path_dir.join("ffmpeg.exe");
        let common_ff = common_dir.join("ffmpeg.exe");

        assert_eq!(
            resolve_ffmpeg_in(Some(&exe_dir), &[path_dir.clone()], &[common_ff.clone()]),
            None
        );

        std::fs::write(&common_ff, b"").unwrap();
        assert_eq!(
            resolve_ffmpeg_in(Some(&exe_dir), &[path_dir.clone()], &[common_ff.clone()]),
            Some(common_ff.clone())
        );

        std::fs::write(&path_ff, b"").unwrap();
        assert_eq!(
            resolve_ffmpeg_in(Some(&exe_dir), &[path_dir.clone()], &[common_ff.clone()]),
            Some(path_ff.clone())
        );

        std::fs::write(&exe_ff, b"").unwrap();
        assert_eq!(
            resolve_ffmpeg_in(Some(&exe_dir), &[path_dir], &[common_ff]),
            Some(exe_ff)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ollama_tags_matching_and_guides() {
        let tags = r#"{"models":[{"name":"s2021008840/hy-mt2:1.8b-q4_k_m"},{"name":"qwen2.5:latest"}]}"#;
        assert!(ollama_tags_has_model(tags, "s2021008840/hy-mt2:1.8b-q4_k_m"));
        assert!(ollama_tags_has_model(tags, "qwen2.5"));
        assert!(ollama_tags_has_model(tags, "qwen2.5:latest"));
        assert!(!ollama_tags_has_model(tags, "llama3:8b"));
        assert!(ollama_model_missing_guide("llama3:8b").contains("ollama pull llama3:8b"));
        assert!(ffmpeg_missing_guide().contains("ffmpeg.exe"));
    }
}
