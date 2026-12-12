use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicIsize, Ordering},
};

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{
                DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
                DWMWCP_DONOTROUND, DWMWCP_ROUND,
            },
            Gdi::*,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::GetDpiForSystem,
            Input::KeyboardAndMouse::{
                GetCapture, GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, SetFocus,
                TrackMouseEvent, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT,
                MOD_WIN, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_LCONTROL,
                VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
            },
            WindowsAndMessaging::*,
        },
    },
};

use crate::{
    autostart_enabled,
    pin_hotkeys::{self, Bindings, EMPTY},
    pin_store::{
        default_long_dir, default_recordings_dir, default_shots_dir, format_hotkey, load_settings,
        settings_path, timestamp_name, AppSettings, DirSettings, HotkeyAction, HotkeySettings, PinContent,
        DEFAULT_OLLAMA_MODEL,
    },
    record_audio_enabled, refresh_tray_tip, set_autostart, set_record_audio, tray_icon,
};

const PIN_CLASS: PCWSTR = w!("AltShot.PinItem");
const TOAST_CLASS: PCWSTR = w!("AltShot.ToastPill");
const SETTINGS_CLASS: PCWSTR = w!("AltShot.SettingsCard");

const ID_PIN_SAVE: usize = 1;
const ID_PIN_SAVE_AS: usize = 2;
const ID_PIN_COPY: usize = 3;
const ID_PIN_RESET_SIZE: usize = 4;
const ID_PIN_CLOSE: usize = 5;
const ID_PIN_CLOSE_ALL: usize = 6;

// NOTE(frontend): Settings card control IDs (hotkeys 300..319, dirs 320..339, model/misc 340..360).
const IDC_SET_HK_BASE: i32 = 300; // 300..=306: 7 click-to-capture hotkey buttons
const IDC_SET_HK_CLR_BASE: i32 = 310; // 310..=316: 7 clear/disable buttons
const IDC_SET_HK_RESET_ALL: i32 = 319;
const IDC_SET_DIR_LBL_BASE: i32 = 320; // 320..=323: 4 directory display labels
const IDC_SET_DIR_PICK_BASE: i32 = 324; // 324..=327: 4 directory pick buttons
const IDC_SET_DIR_RST_BASE: i32 = 328; // 328..=331: 4 directory reset buttons
const IDC_SET_MODEL_EDIT: i32 = 340;
const IDC_SET_MODEL_RESET: i32 = 341;
const IDC_SET_AUTOSTART: i32 = 342;
const IDC_SET_AUDIO: i32 = 343;
const IDC_SET_STATUS: i32 = 344;
const IDC_SET_APPLY: i32 = 345;
const IDC_SET_CLOSE: i32 = 346;
const IDC_SET_SPLASH: i32 = 347;

static HOTKEY_BTN_OLD_PROC: AtomicIsize = AtomicIsize::new(0);

// Transform state is scale + angle around `center` (screen coords).
// NOTE(frontend): `angle` / `center` / hover+gesture fields were added by the
// frontend pass for rotate/resize handles (foundation had no angle yet).
struct PinItem {
    content: Rc<PinContent>,
    bitmap: Vec<u8>,
    base: (i32, i32),
    scale: f64,
    angle: f64,
    alpha: u8,
    center: (f64, f64),
    gesture: Option<Gesture>,
    text_px: i32,
    active: bool,
    hover: bool,
    hot: PinHit,
    label: Option<String>,
    cache: Option<(i32, i32, Vec<u8>)>,
    canvas: (i32, i32, i32, i32),
}

pub mod video;
struct ToastState {
    video: bool,
    hwnd: HWND,
    font: HFONT,
}

struct SettingsState {
    pages: [Vec<HWND>; 3],
    page: usize,
    dpi: i32,
    preview: bool,
    initial_toggles: [bool; 3],
    slides: [Option<(f32, std::time::Instant)>; 3],
    marker: f32,
    motion: Option<(f32, std::time::Instant)>,
    offscreen: bool,
    hwnd: HWND,
    draft_hotkeys: [String; 7],
    capturing_slot: Option<usize>,
    draft_dirs: DirSettings,
    fonts: Vec<HFONT>,
    bg_brush: HBRUSH,
    card_brush: HBRUSH,
    status_text: String,
    status_is_err: bool,
    /// Toggle switch states: [autostart, record audio, splash].
    /// Owner-drawn buttons do not store BM_SETCHECK state, so we keep it here.
    toggles: [bool; 3],
}

struct PinRuntime {
    main_hwnd: HWND,
    settings: AppSettings,
    bindings: Bindings,
    classes_ready: bool,
    pins: HashMap<isize, PinItem>,
    toast: Option<ToastState>,
    settings_win: Option<SettingsState>,
}

thread_local! {
    static RT: RefCell<PinRuntime> = RefCell::new(PinRuntime {
        main_hwnd: HWND::default(),
        settings: AppSettings::default(),
        bindings: EMPTY,
        classes_ready: false,
        pins: HashMap::new(),
        toast: None,
        settings_win: None,
    });
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn dpi_scale(px: i32) -> i32 {
    let dpi = unsafe { GetDpiForSystem().max(96) } as i32;
    (px * dpi + 48) / 96
}

unsafe fn make_ui_font(px: i32, weight: i32) -> HFONT {
    CreateFontW(
        -px,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        0,
        w!("Microsoft YaHei UI"),
    )
}

unsafe fn apply_win11_round(hwnd: HWND, border: Option<COLORREF>) {
    let corner = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const _ as *const core::ffi::c_void,
        std::mem::size_of_val(&corner) as u32,
    );
    if let Some(c) = border {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &c as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&c) as u32,
        );
    }
}

unsafe fn work_area_for(pt: POINT) -> RECT {
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(mon, &mut mi).as_bool() {
        mi.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

unsafe fn primary_work_area() -> RECT {
    let mut rc = RECT::default();
    if SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut rc as *mut _ as *mut core::ffi::c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok()
    {
        rc
    } else {
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

unsafe fn ensure_classes() {
    let already = RT.with(|r| r.borrow().classes_ready);
    if already {
        return;
    }
    let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let wc_pin = WNDCLASSW {
        // No CS_DROPSHADOW: pins draw their own soft shadow (rotation-aware).
        style: CS_DBLCLKS,
        lpfnWndProc: Some(pin_proc),
        hInstance: inst,
        hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
        lpszClassName: PIN_CLASS,
        ..Default::default()
    };
    RegisterClassW(&wc_pin);

    let wc_toast = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
        lpfnWndProc: Some(toast_proc),
        hInstance: inst,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: TOAST_CLASS,
        ..Default::default()
    };
    RegisterClassW(&wc_toast);

    let wc_set = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(settings_proc),
        hInstance: inst,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        hIcon: tray_icon(),
        lpszClassName: SETTINGS_CLASS,
        ..Default::default()
    };
    RegisterClassW(&wc_set);

    RT.with(|r| r.borrow_mut().classes_ready = true);
}

pub fn init_pin_subsystem(main_hwnd: HWND) -> Option<String> {
    unsafe { ensure_classes() };
    let settings = load_settings(&settings_path());
    let (effective_settings, keys, parse_err) = match pin_hotkeys::parse_all(&settings.hotkeys) {
        Ok(k) => (settings, k, None),
        Err(e) => {
            // Fall back to default hotkey set if stored config is corrupt/conflicting.
            let mut fallback = settings;
            fallback.hotkeys = HotkeySettings::default();
            let fk = pin_hotkeys::parse_all(&fallback.hotkeys).unwrap_or([None; 7]);
            (fallback, fk, Some(format!("配置文件热键无效，已回退默认：{e}")))
        }
    };
    let bindings = pin_hotkeys::reserve(EMPTY, keys, |b| unsafe {
        RegisterHotKey(main_hwnd, b.id, HOT_KEY_MODIFIERS(b.key.0), b.key.1).is_ok()
    });
    let conflict_err = pin_hotkeys::conflicts(&effective_settings.hotkeys, keys, bindings);
    RT.with(|r| {
        let mut rt = r.borrow_mut();
        rt.main_hwnd = main_hwnd;
        rt.settings = effective_settings;
        rt.bindings = bindings;
    });
    match (parse_err, conflict_err) {
        (Some(a), Some(b)) => Some(format!("{a}；{b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub fn shutdown_pins(main_hwnd: HWND) {
    close_all_pins();
    let (bindings, toast_hwnd, set_hwnd) = RT.with(|r| {
        let mut rt = r.borrow_mut();
        let b = rt.bindings;
        rt.bindings = EMPTY;
        let t = rt.toast.take().map(|ts| {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(ts.font.0));
            }
            ts.hwnd
        });
        let s = rt.settings_win.as_ref().map(|sw| sw.hwnd);
        (b, t, s)
    });
    pin_hotkeys::release_unused(bindings, EMPTY, |id| unsafe {
        let _ = UnregisterHotKey(main_hwnd, id);
    });
    unsafe {
        if let Some(h) = toast_hwnd {
            if !h.is_invalid() {
                let _ = DestroyWindow(h);
            }
        }
        if let Some(h) = set_hwnd {
            if !h.is_invalid() {
                let _ = DestroyWindow(h);
            }
        }
    }
}

pub fn current_settings() -> AppSettings {
    RT.with(|r| r.borrow().settings.clone())
}

pub fn hotkey_display(action: HotkeyAction) -> String {
    RT.with(|r| {
        let s = r.borrow().settings.hotkeys.get(action).trim().to_string();
        if s.is_empty() {
            "未设置".into()
        } else {
            s
        }
    })
}

pub fn pin_count() -> usize {
    RT.with(|r| r.borrow().pins.len()) + video::count()
}

pub fn close_all_pins() {
    video::close_all();
    let handles: Vec<HWND> = RT.with(|r| {
        r.borrow()
            .pins
            .keys()
            .map(|&k| HWND(k as *mut core::ffi::c_void))
            .collect()
    });
    unsafe {
        for h in handles {
            let _ = DestroyWindow(h);
        }
    }
}

pub fn resolve_hotkey_action(id: i32) -> Option<HotkeyAction> {
    RT.with(|r| pin_hotkeys::action_for_id(r.borrow().bindings, id))
}

// Intercept an already-registered AltShot hotkey when the settings card is in
// click-to-capture mode so users can rebind or swap existing keys seamlessly.
pub fn try_capture_hotkey_id(id: i32) -> bool {
    let captured = RT.with(|r| {
        let rt = r.borrow();
        let sw = rt.settings_win.as_ref()?;
        let slot = sw.capturing_slot?;
        let key = pin_hotkeys::key_for_id(rt.bindings, id)?;
        let text = format_hotkey(key.0, key.1)?;
        Some((sw.hwnd, slot, text))
    });
    let Some((hwnd, slot, text)) = captured else {
        return false;
    };
    unsafe {
        commit_captured_hotkey(hwnd, slot, text);
    }
    true
}

pub fn pin_from_clipboard() {
    match PinContent::from_clipboard(true) {
        Ok(content) => {
            if let Err(e) = show_pin(content, None) {
                show_toast(&e);
            }
        }
        Err(e) => show_toast(&e),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PinPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

// Arrange >= 2 pinned screenshots in a right-docked masonry/grid layout inside
// `work_area` so the center of the screen stays unobstructed and all pins fit
// within the available height with uniform spacing.
pub fn layout_pins_right_dock(
    sizes: &[(i32, i32)],
    work_area: (i32, i32, i32, i32),
    gap: i32,
    margin: i32,
) -> Vec<PinPlacement> {
    if sizes.is_empty() {
        return Vec::new();
    }
    let (wa_l, wa_t, wa_r, wa_b) = work_area;
    let area_w = (wa_r - wa_l).max(200);
    let area_h = (wa_b - wa_t).max(200);
    let gap = gap.max(4);
    let margin = margin.max(4);
    let avail_h = (area_h - margin * 2).max(120);
    // Keep right dock within 42% of work-area width so center remains clear.
    let dock_max_w = ((area_w as f64) * 0.42).round().max(180.0) as i32;
    let max_cols = if sizes.len() > 9 { 4 } else { 3 }.min(sizes.len()).max(1);

    struct Plan {
        avg_scale: f64,
        placements: Vec<PinPlacement>,
    }

    let mut best: Option<Plan> = None;

    for cols in 1..=max_cols {
        let col_w = ((dock_max_w - gap * (cols as i32 - 1)) / cols as i32).max(64);
        let mut col_items: Vec<Vec<(usize, f64, f64, f64)>> = vec![Vec::new(); cols];
        let mut col_h: Vec<f64> = vec![0.0; cols];

        // Greedy masonry assignment to the currently shortest column.
        for (idx, &(rw, rh)) in sizes.iter().enumerate() {
            let bw = rw.max(1) as f64;
            let bh = rh.max(1) as f64;
            let s0 = (col_w as f64 / bw).min(1.0);
            let sw = bw * s0;
            let sh = bh * s0;
            let c = col_h
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.total_cmp(b.1))
                .map(|(i, _)| i)
                .unwrap_or(0);
            if !col_items[c].is_empty() {
                col_h[c] += gap as f64;
            }
            col_h[c] += sh;
            col_items[c].push((idx, s0, sw, sh));
        }

        // Uniformly shrink if the tallest column exceeds available work-area height.
        let mut k = 1.0f64;
        for items in &col_items {
            if items.is_empty() {
                continue;
            }
            let gaps_h = gap as f64 * (items.len().saturating_sub(1) as f64);
            let sum_h: f64 = items.iter().map(|it| it.3).sum();
            let budget_h = (avail_h as f64 - gaps_h).max(40.0);
            if sum_h > budget_h && sum_h > 0.0 {
                k = k.min(budget_h / sum_h);
            }
        }
        k = k.clamp(0.15, 1.0);

        // Compute actual width of each non-empty column after scaling by k.
        let mut col_actual_w = Vec::with_capacity(cols);
        for items in &col_items {
            let w = items
                .iter()
                .map(|it| (it.2 * k).round().max(32.0) as i32)
                .max()
                .unwrap_or(0);
            col_actual_w.push(w);
        }
        let non_empty_cols: usize = col_items.iter().filter(|v| !v.is_empty()).count();
        let total_w: i32 = col_actual_w.iter().sum::<i32>() + gap * (non_empty_cols.saturating_sub(1) as i32);
        let start_x = (wa_r - margin - total_w).max(wa_l + margin);

        let mut placements = vec![
            PinPlacement {
                x: wa_l,
                y: wa_t,
                width: 32,
                height: 32,
                scale: 1.0,
            };
            sizes.len()
        ];
        let mut scale_sum = 0.0f64;
        let mut cur_x = start_x;
        for (c, items) in col_items.iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            let cw = col_actual_w[c];
            let mut cur_y = wa_t + margin;
            for &(idx, s0, _, _) in items {
                let (rw, rh) = sizes[idx];
                let scale = (s0 * k).clamp(0.15, 1.0);
                let pw = (rw.max(1) as f64 * scale).round().max(24.0) as i32;
                let ph = (rh.max(1) as f64 * scale).round().max(24.0) as i32;
                let px = (cur_x + (cw - pw) / 2).clamp(wa_l, (wa_r - pw).max(wa_l));
                let py = cur_y.clamp(wa_t, (wa_b - ph).max(wa_t));
                placements[idx] = PinPlacement {
                    x: px,
                    y: py,
                    width: pw,
                    height: ph,
                    scale,
                };
                scale_sum += scale;
                cur_y += ph + gap;
            }
            cur_x += cw + gap;
        }

        let avg_scale = scale_sum / sizes.len() as f64;
        let better = best
            .as_ref()
            .map(|b| avg_scale > b.avg_scale + 1e-4)
            .unwrap_or(true);
        if better {
            best = Some(Plan {
                avg_scale,
                placements,
            });
        }
    }

    best.map(|p| p.placements).unwrap_or_default()
}

pub fn pin_bgra_frame(w: i32, h: i32, bgra: &[u8], anchor: (i32, i32)) {
    match PinContent::from_bgra(w, h, bgra) {
        Ok(content) => {
            let _ = content.copy();
            if let Err(e) = show_pin(content, Some(anchor)) {
                show_toast(&e);
            } else {
                show_toast("已贴到屏幕并复制（滚轮缩放 · Ctrl+滚轮透明 · 拖拽边缘缩放/旋转）");
            }
        }
        Err(e) => show_toast(&e),
    }
}

// Batch pin entry for Shift multi-region capture:
// - 1 item: keep single-pin behavior at original selection coordinates.
// - >=2 items: auto-layout on the right side of the active monitor's work area.
pub fn pin_batch_bgra(items: Vec<(i32, i32, Vec<u8>, (i32, i32))>) {
    if items.is_empty() {
        return;
    }
    if items.len() == 1 {
        let (w, h, bgra, anchor) = items.into_iter().next().unwrap();
        pin_bgra_frame(w, h, &bgra, anchor);
        return;
    }
    let first_anchor = items[0].3;
    let first_center = POINT {
        x: first_anchor.0 + items[0].0 / 2,
        y: first_anchor.1 + items[0].1 / 2,
    };
    let area = unsafe { work_area_for(first_center) };
    let sizes: Vec<(i32, i32)> = items.iter().map(|it| (it.0, it.1)).collect();
    let placements = layout_pins_right_dock(
        &sizes,
        (area.left, area.top, area.right, area.bottom),
        dpi_scale(14),
        dpi_scale(16),
    );
    let mut ok_count = 0usize;
    let mut last_content: Option<PinContent> = None;
    for ((w, h, bgra, _), pl) in items.into_iter().zip(placements.into_iter()) {
        match PinContent::from_bgra(w, h, &bgra) {
            Ok(content) => {
                if show_pin_with_scale(content.clone(), Some((pl.x, pl.y)), Some(pl.scale)).is_ok() {
                    ok_count += 1;
                    last_content = Some(content);
                }
            }
            Err(_) => {}
        }
    }
    if let Some(c) = last_content {
        let _ = c.copy();
    }
    if ok_count > 0 {
        show_toast(&format!("已连续贴图 {ok_count} 张（已自动排版至右侧）"));
    }
}

pub fn save_from_clipboard() {
    match PinContent::from_clipboard(false) {
        Ok(content) => {
            if let Err(e) = save_content_now(&content) {
                show_toast(&e);
            }
        }
        Err(e) => show_toast(&e),
    }
}

pub fn save_content_now(content: &PinContent) -> Result<PathBuf, String> {
    let cfg = current_settings();
    let folder = cfg.quick_save_directory()?;
    let saved = content
        .save_unique(&folder, &timestamp_name())
        .map_err(|e| format!("保存失败：{e}"))?;
    let fname = saved
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| saved.display().to_string());
    let where_txt = if cfg.is_default_quick_save() {
        format!("已存到桌面：{fname}")
    } else {
        format!("已保存：{fname}")
    };
    show_toast(&where_txt);
    Ok(saved)
}

// ---------- Modern Toast Capsule ----------

pub fn show_toast(text: &str) {
    toast(text, false)
}
fn toast(text: &str, video: bool) {
    unsafe {
        ensure_classes();
        let font = make_ui_font(dpi_scale(14), 500);
        let dc = GetDC(HWND::default());
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut wtxt = wide(text);
        let wlen = wtxt.len() - 1;
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: dpi_scale(520),
            bottom: 0,
        };
        DrawTextW(
            dc,
            &mut wtxt[..wlen],
            &mut rc,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        let _ = ReleaseDC(HWND::default(), dc);

        let pad_x = dpi_scale(18);
        let dot_w = dpi_scale(44);
        let w = (rc.right + pad_x * 2 + dot_w + if video { dpi_scale(114) } else { 0 })
            .clamp(dpi_scale(180), dpi_scale(630));
        let h = dpi_scale(52);
        let area = primary_work_area();
        let x = area.right - w - dpi_scale(18);
        let y = area.bottom - h - dpi_scale(18);

        let existing = RT.with(|r| r.borrow().toast.as_ref().map(|t| t.hwnd));
        let hwnd = match existing {
            Some(h_old) if !h_old.is_invalid() && IsWindow(h_old).as_bool() => h_old,
            _ => {
                let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                    TOAST_CLASS,
                    w!("AltShot 提示"),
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
                .unwrap_or_default()
            }
        };
        if hwnd.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(font.0));
            return;
        }

        RT.with(|r| {
            let mut rt = r.borrow_mut();
            if let Some(old_t) = rt.toast.take() {
                let _ = DeleteObject(HGDIOBJ(old_t.font.0));
            }
            rt.toast = Some(ToastState { video, hwnd, font });
        });

        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
        crate::ui::float(hwnd, w, h, dpi_scale(20), |dc| {
            paint_notice(dc, w, h, text, video)
        });
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = KillTimer(hwnd, 1);
        SetTimer(hwnd, 1, if video { 8500 } else { 2400 }, None);
    }
}

unsafe fn paint_notice(dc: HDC, w: i32, h: i32, text: &str, video: bool) {
    use crate::ui::*;
    let sc = dpi_scale;
    let icon =
        if text.contains("失败") || text.contains("无法") || text.contains("没有") || text.contains("异常")
        {
            RED
        } else {
            INK
        };
    surface(dc, rect(0, 0, w, h), PAPER, |p| {
        let x = sc(25);
        let y = h / 2;
        let d = sc(11);
        p.round(rect(x - d, y - d, 2 * d, 2 * d), d, icon);
        if icon == RED {
            p.text("!", rect(x - d, y - d, 2 * d, 2 * d), sc(14), 700, WHITE, true);
        } else if text.contains("正在") || text.contains("处理中") {
            for i in -1..=1 {
                p.round(rect(x + i * sc(5) - 2, y - 2, 4, 4), 2, WHITE);
            }
        } else if text.contains("保存")
            || text.contains("复制")
            || text.contains("成功")
            || text.contains("生效")
        {
            p.line((x - sc(5), y), (x - sc(1), y + sc(4)), 2., WHITE);
            p.line((x - sc(1), y + sc(4)), (x + sc(5), y - sc(4)), 2., WHITE);
        } else {
            p.text("i", rect(x - d, y - d, 2 * d, 2 * d), sc(14), 600, WHITE, true);
        }
        let end = w - sc(if video { 124 } else { 16 });
        p.text(text, rect(sc(46), 0, end - sc(46), h), sc(14), 500, INK, false);
        if video {
            p.button(
                "贴到桌面",
                rect(w - sc(112), sc(8), sc(104), h - 2 * sc(8)),
                sc(14),
                INK,
                WHITE,
            );
        }
    });
}
unsafe extern "system" fn toast_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST if !RT.with(|r| r.borrow().toast.as_ref().is_some_and(|t| t.video)) => {
            LRESULT(HTTRANSPARENT as isize)
        }
        WM_LBUTTONUP => {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if (lp.0 as i16 as i32) >= rc.right - dpi_scale(112)
                && RT.with(|r| r.borrow().toast.as_ref().is_some_and(|t| t.video))
            {
                let _ = KillTimer(hwnd, 1);
                let _ = ShowWindow(hwnd, SW_HIDE);
                video::pin_last();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = KillTimer(hwnd, 1);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------- Floating Pin Windows ----------
//
// Pins are per-pixel-alpha layered windows driven by UpdateLayeredWindow.
// Every frame is composed in software: the content is scaled + rotated around
// its center, clipped to an anti-aliased rounded rect with a thin accent
// border and a soft shadow, then hover handles / value labels are drawn on
// top. The window is larger than the image by `pad` on each side so the
// rotate knob and shadow always fit; fully transparent pixels click through.
//
// Mouse model:
//   drag body            move
//   drag corner / edge   proportional resize (opposite corner/edge stays put)
//   drag top knob        rotate (Shift = 15 deg steps, soft snap to 90 deg)
//   wheel                zoom around cursor     Ctrl+wheel  opacity
//   double-click body    close (unchanged habit)
//   double-click handle  reset: knob -> 0 deg, corner/edge -> 100 %
//   Ctrl+0 / menu        reset size + angle + opacity
//   Esc                  cancel the running drag, otherwise close

const PIN_WM_MOUSELEAVE: u32 = 0x02A3;
const PIN_TIMER_LABEL: usize = 7;
const ID_PIN_ROT_LEFT: usize = 7;
const ID_PIN_ROT_RIGHT: usize = 8;

#[derive(Clone, Copy, PartialEq)]
enum PinHit {
    None,
    Body,
    Rotate,
    Resize(i8, i8),
}

// (center, scale, angle) snapshot used to cancel a drag with Esc.
type PinUndo = ((f64, f64), f64, f64);

#[derive(Clone, Copy)]
enum Gesture {
    Move {
        start: POINT,
        win: (i32, i32),
        center: (f64, f64),
        undo: PinUndo,
    },
    Resize {
        sx: f64,
        sy: f64,
        anchor: (f64, f64),
        grab: (f64, f64),
        undo: PinUndo,
    },
    Rotate {
        start_mouse: f64,
        angle0: f64,
        undo: PinUndo,
    },
}

impl Gesture {
    fn undo(&self) -> PinUndo {
        match *self {
            Gesture::Move { undo, .. } | Gesture::Resize { undo, .. } | Gesture::Rotate { undo, .. } => undo,
        }
    }
}

struct PinMetrics {
    pad: i32,
    knob_d: f64,
    knob_r: f64,
    handle_r: f64,
    edge_r: f64,
    hit_r: f64,
    band: f64,
    radius: f64,
    border: f64,
    blur: f64,
    shadow_dy: f64,
    min_handles: f64,
}

fn pin_metrics() -> PinMetrics {
    PinMetrics {
        pad: dpi_scale(46),
        knob_d: dpi_scale(26) as f64,
        knob_r: dpi_scale(7) as f64,
        handle_r: dpi_scale(5) as f64 + 0.5,
        edge_r: dpi_scale(4) as f64,
        hit_r: dpi_scale(9) as f64,
        band: dpi_scale(5) as f64,
        radius: dpi_scale(12) as f64,
        border: (dpi_scale(10) as f64 / 10.0).max(1.0),
        blur: dpi_scale(12) as f64,
        shadow_dy: dpi_scale(3) as f64,
        min_handles: dpi_scale(28) as f64,
    }
}

struct PinLayout {
    w: i32,
    h: i32,
    cos: f64,
    sin: f64,
    cw: i32,
    ch: i32,
    left: i32,
    top: i32,
    ccx: f64,
    ccy: f64,
}

fn pin_limits(base: (i32, i32)) -> (f64, f64) {
    let (bw, bh) = (base.0.max(1) as f64, base.1.max(1) as f64);
    let largest = bw.max(bh);
    let lo = 24.0 / largest;
    // Cap the software canvas (rotated bbox) to a sane amount of memory.
    let hi = (6000.0 / largest).min((9.0e6 / (bw * bh)).sqrt()).max(lo);
    (lo, hi)
}

fn pin_dims(p: &PinItem) -> (i32, i32) {
    (
        (p.base.0 as f64 * p.scale).round().max(16.0) as i32,
        (p.base.1 as f64 * p.scale).round().max(16.0) as i32,
    )
}

fn pin_trig(angle: f64) -> (f64, f64) {
    let a = angle.rem_euclid(360.0);
    if a == 0.0 {
        (1.0, 0.0)
    } else if a == 90.0 {
        (0.0, 1.0)
    } else if a == 180.0 {
        (-1.0, 0.0)
    } else if a == 270.0 {
        (0.0, -1.0)
    } else {
        let r = a.to_radians();
        (r.cos(), r.sin())
    }
}

fn pin_layout(p: &PinItem, m: &PinMetrics) -> PinLayout {
    let (w, h) = pin_dims(p);
    let (cos, sin) = pin_trig(p.angle);
    let bw = (w as f64 * cos).abs() + (h as f64 * sin).abs();
    let bh = (w as f64 * sin).abs() + (h as f64 * cos).abs();
    let cw = (bw - 1e-6).ceil() as i32 + m.pad * 2;
    let ch = (bh - 1e-6).ceil() as i32 + m.pad * 2;
    let left = (p.center.0 - cw as f64 / 2.0).round() as i32;
    let top = (p.center.1 - ch as f64 / 2.0).round() as i32;
    PinLayout {
        w,
        h,
        cos,
        sin,
        cw,
        ch,
        left,
        top,
        ccx: p.center.0 - left as f64,
        ccy: p.center.1 - top as f64,
    }
}

// Keep the image on the pixel grid at 0/90/180/270 degrees so an unrotated
// 100 % pin is a bit-exact copy of the capture (no bilinear blur).
fn pin_snap_center(p: &mut PinItem) {
    let a = p.angle.rem_euclid(360.0);
    if a % 90.0 == 0.0 {
        let (w, h) = pin_dims(p);
        let (ex, ey) = if a == 90.0 || a == 270.0 { (h, w) } else { (w, h) };
        p.center.0 = (p.center.0 - ex as f64 / 2.0).round() + ex as f64 / 2.0;
        p.center.1 = (p.center.1 - ey as f64 / 2.0).round() + ey as f64 / 2.0;
    }
}

fn pin_angle_text(a: f64) -> String {
    format!("{}°", (a.round() as i32).rem_euclid(360))
}

#[inline]
fn sdf_rrect(u: f32, v: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = u.abs() - hw + r;
    let qy = v.abs() - hh + r;
    if qx <= 0.0 && qy <= 0.0 {
        return qx.max(qy) - r;
    }
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn sample_bilinear(src: &[u8], sw: i32, sh: i32, x: f32, y: f32) -> (f32, f32, f32) {
    let xf = x.floor();
    let yf = y.floor();
    let tx = x - xf;
    let ty = y - yf;
    let xi = xf as i32;
    let yi = yf as i32;
    let x0 = xi.clamp(0, sw - 1) as usize;
    let y0 = yi.clamp(0, sh - 1) as usize;
    let stride = sw as usize * 4;
    let i00 = y0 * stride + x0 * 4;
    if tx == 0.0 && ty == 0.0 {
        return (src[i00 + 2] as f32, src[i00 + 1] as f32, src[i00] as f32);
    }
    let x1 = (xi + 1).clamp(0, sw - 1) as usize;
    let y1 = (yi + 1).clamp(0, sh - 1) as usize;
    let i10 = y0 * stride + x1 * 4;
    let i01 = y1 * stride + x0 * 4;
    let i11 = y1 * stride + x1 * 4;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let ch = |o: usize| {
        src[i00 + o] as f32 * w00
            + src[i10 + o] as f32 * w10
            + src[i01 + o] as f32 * w01
            + src[i11 + o] as f32 * w11
    };
    (ch(2), ch(1), ch(0))
}

// |coef * x + off| <= lim  ->  x interval (None when empty).
fn solve_band(coef: f32, off: f32, lim: f32) -> Option<(f32, f32)> {
    if coef.abs() < 1e-6 {
        if off.abs() <= lim {
            Some((f32::NEG_INFINITY, f32::INFINITY))
        } else {
            None
        }
    } else {
        let a = (-lim - off) / coef;
        let b = (lim - off) / coef;
        Some(if a < b { (a, b) } else { (b, a) })
    }
}

type Rgb = (f32, f32, f32);
const PIN_INK: Rgb = (29.0, 29.0, 31.0);
const PIN_WHITE: Rgb = (255.0, 255.0, 255.0);

struct Canvas<'a> {
    buf: &'a mut [u8],
    w: usize,
    h: usize,
}

impl Canvas<'_> {
    #[inline]
    fn over(&mut self, x: i32, y: i32, c: Rgb, a: f32) {
        if a <= 0.0 || x < 0 || y < 0 || x as usize >= self.w || y as usize >= self.h {
            return;
        }
        let i = (y as usize * self.w + x as usize) * 4;
        let k = 1.0 - a;
        let b = &mut self.buf[i..i + 4];
        b[0] = (c.2 * a + b[0] as f32 * k + 0.5).min(255.0) as u8;
        b[1] = (c.1 * a + b[1] as f32 * k + 0.5).min(255.0) as u8;
        b[2] = (c.0 * a + b[2] as f32 * k + 0.5).min(255.0) as u8;
        b[3] = (255.0 * a + b[3] as f32 * k + 0.5).min(255.0) as u8;
    }

    fn shape(&mut self, bx: (f32, f32, f32, f32), c: Rgb, alpha: f32, sdf: impl Fn(f32, f32) -> f32) {
        let x0 = bx.0.floor().max(0.0) as i32;
        let y0 = bx.1.floor().max(0.0) as i32;
        let x1 = bx.2.ceil().min(self.w as f32) as i32;
        let y1 = bx.3.ceil().min(self.h as f32) as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                let d = sdf(x as f32 + 0.5, y as f32 + 0.5);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.over(x, y, c, cov * alpha);
                }
            }
        }
    }

    fn disc(&mut self, cx: f32, cy: f32, r: f32, c: Rgb, alpha: f32) {
        self.shape(
            (cx - r - 1.0, cy - r - 1.0, cx + r + 1.0, cy + r + 1.0),
            c,
            alpha,
            |x, y| ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt() - r,
        );
    }

    fn segment(&mut self, a: (f32, f32), b: (f32, f32), width: f32, c: Rgb, alpha: f32) {
        let hw = width / 2.0;
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let bx = (
            a.0.min(b.0) - hw - 1.0,
            a.1.min(b.1) - hw - 1.0,
            a.0.max(b.0) + hw + 1.0,
            a.1.max(b.1) + hw + 1.0,
        );
        self.shape(bx, c, alpha, |x, y| {
            let t = (((x - a.0) * dx + (y - a.1) * dy) / len2).clamp(0.0, 1.0);
            let (px, py) = (a.0 + dx * t - x, a.1 + dy * t - y);
            (px * px + py * py).sqrt() - hw
        });
    }

    // Make fully transparent pixels hit-testable (alpha 1, invisible) so the
    // pointer can travel from the image to a handle sitting outside it.
    fn hit_area(&mut self, bx: (f32, f32, f32, f32), inside: impl Fn(f32, f32) -> bool) {
        let x0 = bx.0.floor().max(0.0) as i32;
        let y0 = bx.1.floor().max(0.0) as i32;
        let x1 = bx.2.ceil().min(self.w as f32) as i32;
        let y1 = bx.3.ceil().min(self.h as f32) as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y as usize * self.w + x as usize) * 4 + 3;
                if self.buf[i] == 0 && inside(x as f32 + 0.5, y as f32 + 0.5) {
                    self.buf[i] = 1;
                }
            }
        }
    }
}

struct GdiSurface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl GdiSurface {
    unsafe fn new(w: i32, h: i32) -> Option<GdiSurface> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(
            HDC::default(),
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            HANDLE::default(),
            0,
        )
        .ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            return None;
        }
        let dc = CreateCompatibleDC(HDC::default());
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        Some(GdiSurface {
            dc,
            bmp,
            old,
            bits: bits as *mut u8,
            w,
            h,
        })
    }

    unsafe fn pixels(&mut self) -> &mut [u8] {
        let _ = GdiFlush();
        std::slice::from_raw_parts_mut(self.bits, (self.w as usize) * (self.h as usize) * 4)
    }
}

impl Drop for GdiSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

unsafe fn prescale_image(src: &[u8], sw: i32, sh: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut s = GdiSurface::new(w, h)?;
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = sw;
    info.bmiHeader.biHeight = -sh;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB.0;
    SetStretchBltMode(s.dc, HALFTONE);
    let _ = SetBrushOrgEx(s.dc, 0, 0, None);
    StretchDIBits(
        s.dc,
        0,
        0,
        w,
        h,
        0,
        0,
        sw,
        sh,
        Some(src.as_ptr() as *const core::ffi::c_void),
        &info,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    Some(s.pixels().to_vec())
}

unsafe fn render_text_source(text: &str, text_px: i32, scale: f64, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut s = GdiSurface::new(w, h)?;
    let dc = s.dc;
    let r = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    let bg = CreateSolidBrush(crate::ui::color(crate::ui::PAPER));
    FillRect(dc, &r, bg);
    let _ = DeleteObject(HGDIOBJ(bg.0));

    let bar_h = 0;
    let margin = (dpi_scale(16) as f64 * scale).round().max(4.0) as i32;
    let mut t = RECT {
        left: margin,
        top: margin + bar_h,
        right: (w - margin).max(margin + 1),
        bottom: (h - margin).max(margin + bar_h + 1),
    };
    let f = make_ui_font((text_px as f64 * scale).round().max(8.0) as i32, 400);
    let old = SelectObject(dc, HGDIOBJ(f.0));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, rgb(0x27, 0x27, 0x2A));
    let mut wtxt = wide(text);
    let wlen = wtxt.len() - 1;
    DrawTextW(
        dc,
        &mut wtxt[..wlen],
        &mut t,
        DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
    );
    SelectObject(dc, old);
    let _ = DeleteObject(HGDIOBJ(f.0));
    Some(s.pixels().to_vec())
}

// Prepare the sampling source for the current size: images that are drawn
// smaller than native get a HALFTONE-prefiltered copy (sharp, no aliasing);
// text is re-rasterized at the target size so it stays crisp when zoomed.
unsafe fn ensure_pin_cache(p: &mut PinItem, w: i32, h: i32) {
    let content = p.content.clone();
    let need = match &*content {
        PinContent::Image { width, height, .. } => (w as u32) < *width || (h as u32) < *height,
        PinContent::Text(_) => true,
    };
    if !need {
        p.cache = None;
        return;
    }
    if matches!(&p.cache, Some((cw, chh, _)) if *cw == w && *chh == h) {
        return;
    }
    p.cache = None;
    let buf = match &*content {
        PinContent::Image { width, height, .. } => {
            prescale_image(&p.bitmap, *width as i32, *height as i32, w, h)
        }
        PinContent::Text(s) => render_text_source(s, p.text_px, p.scale, w, h),
    };
    if let Some(b) = buf {
        p.cache = Some((w, h, b));
    }
}

unsafe fn draw_pin_label(cv: &mut Canvas, text: &str, cx: f32, cy: f32) {
    let font = CreateFontW(
        -dpi_scale(13),
        0,
        0,
        0,
        600,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        0,
        w!("Microsoft YaHei UI"),
    );
    let mut wt: Vec<u16> = text.encode_utf16().collect();
    let mdc = CreateCompatibleDC(HDC::default());
    let oldf = SelectObject(mdc, HGDIOBJ(font.0));
    let mut rc = RECT::default();
    DrawTextW(mdc, &mut wt, &mut rc, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(mdc, oldf);
    let _ = DeleteDC(mdc);

    let lw = rc.right + dpi_scale(10) * 2;
    let lh = rc.bottom + dpi_scale(4) * 2;
    if let Some(mut s) = GdiSurface::new(lw, lh) {
        let of = SelectObject(s.dc, HGDIOBJ(font.0));
        SetBkMode(s.dc, TRANSPARENT);
        SetTextColor(s.dc, rgb(255, 255, 255));
        let mut r2 = RECT {
            left: 0,
            top: 0,
            right: lw,
            bottom: lh,
        };
        DrawTextW(
            s.dc,
            &mut wt,
            &mut r2,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(s.dc, of);
        let mask = s.pixels();
        let max_x = (cv.w as i32 - lw - 2).max(2);
        let max_y = (cv.h as i32 - lh - 2).max(2);
        let x0 = ((cx - lw as f32 / 2.0).round() as i32).clamp(2, max_x);
        let y0 = ((cy - lh as f32 / 2.0).round() as i32).clamp(2, max_y);
        let (hw, hh) = (lw as f32 / 2.0, lh as f32 / 2.0);
        let (mx, my) = (x0 as f32 + hw, y0 as f32 + hh);
        cv.shape(
            (
                x0 as f32 - 1.0,
                y0 as f32 - 1.0,
                (x0 + lw) as f32 + 1.0,
                (y0 + lh) as f32 + 1.0,
            ),
            (28., 28., 30.),
            0.86,
            |x, y| sdf_rrect(x - mx, y - my, hw, hh, hh),
        );
        for j in 0..lh {
            for i in 0..lw {
                let k = ((j * lw + i) * 4) as usize;
                let cov = (mask[k] as f32 + mask[k + 1] as f32 + mask[k + 2] as f32) / (3.0 * 255.0);
                if cov > 0.0 {
                    cv.over(x0 + i, y0 + j, PIN_WHITE, cov.min(1.0));
                }
            }
        }
    }
    let _ = DeleteObject(HGDIOBJ(font.0));
}

unsafe fn compose_pin(buf: &mut [u8], p: &PinItem, lay: &PinLayout, m: &PinMetrics) {
    let (src, sw, sh): (&[u8], i32, i32) = match (&p.cache, &*p.content) {
        (Some((cw, chh, b)), _) => (b.as_slice(), *cw, *chh),
        (None, PinContent::Image { width, height, .. }) => {
            (p.bitmap.as_slice(), *width as i32, *height as i32)
        }
        (None, PinContent::Text(_)) => return,
    };
    if sw <= 0 || sh <= 0 || src.len() < (sw as usize) * (sh as usize) * 4 {
        return;
    }
    let is_text = matches!(&*p.content, PinContent::Text(_));
    let busy = p.gesture.is_some();
    let lit = p.active || p.hover || busy;
    // Focused/hovered: crisp accent border. Unfocused: faded, out of the way.
    let (bcol, balpha): (Rgb, f32) = if is_text {
        if lit {
            ((224.0, 168.0, 46.0), 1.0)
        } else {
            ((226.0, 212.0, 167.0), 0.85)
        }
    } else if p.active || busy {
        (PIN_INK, 1.0)
    } else if p.hover {
        ((68., 68., 73.), 0.9)
    } else {
        ((170., 170., 176.), 0.55)
    };
    let shadow_a: f32 = if p.active { 0.30 } else { 0.18 };

    let (cw, ch) = (lay.cw as usize, lay.ch as usize);
    let hw = lay.w as f32 / 2.0;
    let hh = lay.h as f32 / 2.0;
    let rad = (m.radius as f32).min(hw.min(hh) * 0.5);
    let (cos, sin) = (lay.cos as f32, lay.sin as f32);
    let (ccx, ccy) = (lay.ccx as f32, lay.ccy as f32);
    let fx = sw as f32 / lay.w as f32;
    let fy = sh as f32 / lay.h as f32;
    let bw = m.border as f32;
    let blur = m.blur as f32;
    let sdy = m.shadow_dy as f32;
    let handles = (p.hover || busy) && (lay.w.min(lay.h) as f64) >= m.min_handles;
    let band = if handles { m.hit_r as f32 + 1.0 } else { -1.0 };
    let reach = (blur + sdy + 2.0).max(band + 1.0);
    let (ea, eb) = (hw + reach, hh + reach);

    for y in 0..ch {
        let py = y as f32 + 0.5 - ccy;
        let Some((a0, a1)) = solve_band(cos, sin * py, ea) else {
            continue;
        };
        let Some((b0, b1)) = solve_band(-sin, cos * py, eb) else {
            continue;
        };
        let lo = a0.max(b0);
        let hi = a1.min(b1);
        if lo > hi {
            continue;
        }
        let x0 = (lo + ccx - 1.0).floor().max(0.0) as usize;
        let x1 = ((hi + ccx + 1.0).ceil().max(0.0) as usize).min(cw);
        let row = y * cw * 4;
        let spy = py - sdy;
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - ccx;
            let u = cos * dx + sin * py;
            let v = -sin * dx + cos * py;
            let d = sdf_rrect(u, v, hw, hh, rad);
            let cov = (0.5 - d).clamp(0.0, 1.0);
            let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
            if cov > 0.0 {
                let (sr, sg, sb) = sample_bilinear(src, sw, sh, (u + hw) * fx - 0.5, (v + hh) * fy - 0.5);
                let t = (d + bw + 0.5).clamp(0.0, 1.0) * balpha;
                r = (sr + (bcol.0 - sr) * t) * cov;
                g = (sg + (bcol.1 - sg) * t) * cov;
                b = (sb + (bcol.2 - sb) * t) * cov;
                a = cov;
            }
            if cov < 1.0 {
                let su = cos * dx + sin * spy;
                let sv = -sin * dx + cos * spy;
                let ds = sdf_rrect(su, sv, hw, hh, rad);
                let f = (1.0 - (ds + 1.0) / blur).clamp(0.0, 1.0);
                let sa = shadow_a * f * f * (1.0 - a);
                r += 15.0 * sa;
                g += 23.0 * sa;
                b += 42.0 * sa;
                a += sa;
            }
            let mut ab = (a * 255.0 + 0.5).min(255.0) as u8;
            if ab == 0 && d <= band {
                ab = 1;
            }
            let o = row + x * 4;
            buf[o] = (b + 0.5).min(255.0) as u8;
            buf[o + 1] = (g + 0.5).min(255.0) as u8;
            buf[o + 2] = (r + 0.5).min(255.0) as u8;
            buf[o + 3] = ab;
        }
    }

    let mut cv = Canvas { buf, w: cw, h: ch };
    if handles {
        let to_c = |u: f32, v: f32| (ccx + u * cos - v * sin, ccy + u * sin + v * cos);
        let hit_r = m.hit_r as f32;
        let ring = (bw * 1.5).max(1.5);

        // Rotate knob on a short stem above the top edge.
        let top = to_c(0.0, -hh);
        let knob = to_c(0.0, -hh - m.knob_d as f32);
        let kr = m.knob_r as f32 + if p.hot == PinHit::Rotate { 1.5 } else { 0.0 };
        let reach_k = kr + dpi_scale(5) as f32;
        let (ddx, ddy) = (knob.0 - top.0, knob.1 - top.1);
        let len2 = (ddx * ddx + ddy * ddy).max(1e-6);
        cv.hit_area(
            (
                top.0.min(knob.0) - reach_k,
                top.1.min(knob.1) - reach_k,
                top.0.max(knob.0) + reach_k,
                top.1.max(knob.1) + reach_k,
            ),
            |x, y| {
                let t = (((x - top.0) * ddx + (y - top.1) * ddy) / len2).clamp(0.0, 1.0);
                let (qx, qy) = (top.0 + ddx * t - x, top.1 + ddy * t - y);
                let lim = if t >= 1.0 { reach_k } else { hit_r * 0.8 };
                qx * qx + qy * qy <= lim * lim
            },
        );
        cv.segment(top, knob, (bw * 1.5).max(1.5), PIN_INK, 0.9);
        cv.disc(knob.0, knob.1, kr, PIN_WHITE, 1.0);
        cv.disc(knob.0, knob.1, kr - ring, PIN_INK, 1.0);
        cv.disc(knob.0, knob.1, (kr * 0.28).max(1.5), PIN_WHITE, 1.0);

        // Corner + edge resize handles: white dot, blue ring; hot = filled.
        let mut spots: Vec<(i8, i8, f32)> = vec![
            (-1, -1, m.handle_r as f32),
            (1, -1, m.handle_r as f32),
            (-1, 1, m.handle_r as f32),
            (1, 1, m.handle_r as f32),
        ];
        if lay.w as f64 > m.hit_r * 4.0 {
            spots.push((0, -1, m.edge_r as f32));
            spots.push((0, 1, m.edge_r as f32));
        }
        if lay.h as f64 > m.hit_r * 4.0 {
            spots.push((-1, 0, m.edge_r as f32));
            spots.push((1, 0, m.edge_r as f32));
        }
        for (sx, sy, base_r) in spots {
            let (x, y) = to_c(sx as f32 * hw, sy as f32 * hh);
            let hot = p.hot == PinHit::Resize(sx, sy);
            let r = base_r + if hot { 1.5 } else { 0.0 };
            cv.hit_area((x - hit_r, y - hit_r, x + hit_r, y + hit_r), |qx, qy| {
                (qx - x) * (qx - x) + (qy - y) * (qy - y) <= hit_r * hit_r
            });
            cv.disc(x, y, r + 1.0, (15.0, 23.0, 42.0), 0.18);
            cv.disc(x, y, r, PIN_INK, 1.0);
            if !hot {
                cv.disc(x, y, r - ring, PIN_WHITE, 1.0);
            }
        }
    }
    if let Some(lbl) = &p.label {
        draw_pin_label(&mut cv, lbl, ccx, ccy);
    }
}

// Re-compose the pin and push it (content + position + size) in one call.
unsafe fn render_pin(hwnd: HWND) {
    let m = pin_metrics();
    let frame = RT.with(|r| {
        let mut rt = r.borrow_mut();
        let p = rt.pins.get_mut(&(hwnd.0 as isize))?;
        let lay = pin_layout(p, &m);
        ensure_pin_cache(p, lay.w, lay.h);
        let mut surf = GdiSurface::new(lay.cw, lay.ch)?;
        compose_pin(surf.pixels(), p, &lay, &m);
        p.canvas = (lay.left, lay.top, lay.cw, lay.ch);
        Some((surf, lay.left, lay.top, p.alpha))
    });
    // UpdateLayeredWindow may re-enter pin_proc, so it runs outside the borrow.
    let Some((surf, left, top, alpha)) = frame else {
        return;
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let screen = GetDC(HWND::default());
    let _ = UpdateLayeredWindow(
        hwnd,
        screen,
        Some(&POINT { x: left, y: top }),
        Some(&SIZE {
            cx: surf.w,
            cy: surf.h,
        }),
        surf.dc,
        Some(&POINT::default()),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    let _ = ReleaseDC(HWND::default(), screen);
    drop(surf);
}

fn pin_hit_at(p: &PinItem, sx: i32, sy: i32) -> PinHit {
    let m = pin_metrics();
    let (w, h) = pin_dims(p);
    let (cos, sin) = pin_trig(p.angle);
    let dx = sx as f64 + 0.5 - p.center.0;
    let dy = sy as f64 + 0.5 - p.center.1;
    let u = cos * dx + sin * dy;
    let v = -sin * dx + cos * dy;
    let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
    let handles = (w.min(h) as f64) >= m.min_handles;
    if handles {
        if p.hover || p.gesture.is_some() {
            let kd = (u * u + (v + hh + m.knob_d).powi(2)).sqrt();
            if kd <= m.knob_r + dpi_scale(5) as f64 {
                return PinHit::Rotate;
            }
        }
        for (cx, cy) in [(-1i8, -1i8), (1, -1), (-1, 1), (1, 1)] {
            let ex = u - cx as f64 * hw;
            let ey = v - cy as f64 * hh;
            if ex * ex + ey * ey <= m.hit_r * m.hit_r {
                return PinHit::Resize(cx, cy);
            }
        }
        let sgn = |x: f64| if x < 0.0 { -1i8 } else { 1i8 };
        if h as f64 > m.hit_r * 4.0 && (u.abs() - hw).abs() <= m.band && v.abs() <= hh {
            return PinHit::Resize(sgn(u), 0);
        }
        if w as f64 > m.hit_r * 4.0 && (v.abs() - hh).abs() <= m.band && u.abs() <= hw {
            return PinHit::Resize(0, sgn(v));
        }
    }
    if u.abs() <= hw && v.abs() <= hh {
        PinHit::Body
    } else {
        PinHit::None
    }
}

unsafe fn pin_cursor(p: &PinItem, hit: PinHit) -> HCURSOR {
    let id = match hit {
        PinHit::Rotate => IDC_HAND,
        PinHit::Resize(sx, sy) => {
            let deg = ((sy as f64).atan2(sx as f64).to_degrees() + p.angle).rem_euclid(180.0);
            match ((deg / 45.0).round() as i32) % 4 {
                0 => IDC_SIZEWE,
                1 => IDC_SIZENWSE,
                2 => IDC_SIZENS,
                _ => IDC_SIZENESW,
            }
        }
        PinHit::Body => IDC_SIZEALL,
        PinHit::None => IDC_ARROW,
    };
    LoadCursorW(None, id).unwrap_or_default()
}

fn apply_gesture(p: &mut PinItem, g: Gesture, now: POINT, shift: bool) {
    match g {
        Gesture::Move { .. } => {}
        Gesture::Resize {
            sx, sy, anchor, grab, ..
        } => {
            let (cos, sin) = pin_trig(p.angle);
            let mx = now.x as f64 - grab.0 - anchor.0;
            let my = now.y as f64 - grab.1 - anchor.1;
            let lu = cos * mx + sin * my;
            let lv = -sin * mx + cos * my;
            let (bw, bh) = (p.base.0.max(1) as f64, p.base.1.max(1) as f64);
            let mut s = if sx != 0.0 && sy != 0.0 {
                (lu * sx * bw + lv * sy * bh) / (bw * bw + bh * bh)
            } else if sx != 0.0 {
                lu * sx / bw
            } else {
                lv * sy / bh
            };
            let (lo, hi) = pin_limits(p.base);
            s = s.clamp(lo, hi);
            if (s - 1.0).abs() < 0.025 {
                s = 1.0;
            }
            p.scale = s;
            let (ou, ov) = (sx * bw * s / 2.0, sy * bh * s / 2.0);
            p.center = (anchor.0 + ou * cos - ov * sin, anchor.1 + ou * sin + ov * cos);
            pin_snap_center(p);
            p.label = Some(format!("{}%", (s * 100.0).round() as i32));
        }
        Gesture::Rotate {
            start_mouse, angle0, ..
        } => {
            let cur = (now.y as f64 + 0.5 - p.center.1)
                .atan2(now.x as f64 + 0.5 - p.center.0)
                .to_degrees();
            let mut a = angle0 + (cur - start_mouse);
            if shift {
                a = (a / 15.0).round() * 15.0;
            } else {
                let n = (a / 90.0).round() * 90.0;
                if (a - n).abs() < 3.0 {
                    a = n;
                }
            }
            a = a.rem_euclid(360.0);
            if a >= 359.95 {
                a = 0.0;
            }
            p.angle = a;
            pin_snap_center(p);
            p.label = Some(pin_angle_text(a));
        }
    }
}

unsafe fn pin_track_leave(hwnd: HWND) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    let _ = TrackMouseEvent(&mut tme);
}

// Mutate a pin, show a transient value label, re-render.
unsafe fn pin_update(hwnd: HWND, label_ms: u32, f: impl FnOnce(&mut PinItem)) {
    let found = RT.with(|r| {
        let mut rt = r.borrow_mut();
        match rt.pins.get_mut(&(hwnd.0 as isize)) {
            Some(p) => {
                f(p);
                true
            }
            None => false,
        }
    });
    if found {
        if label_ms > 0 {
            SetTimer(hwnd, PIN_TIMER_LABEL, label_ms, None);
        }
        render_pin(hwnd);
    }
}

pub fn show_pin(content: PinContent, anchor: Option<(i32, i32)>) -> Result<(), String> {
    show_pin_with_scale(content, anchor, None)
}

fn show_pin_with_scale(
    content: PinContent,
    anchor: Option<(i32, i32)>,
    forced_scale: Option<f64>,
) -> Result<(), String> {
    unsafe {
        ensure_classes();
        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let ref_pt = anchor.map(|(x, y)| POINT { x, y }).unwrap_or(cur);
        let area = work_area_for(ref_pt);
        let max_w = (area.right - area.left).max(80);
        let max_h = (area.bottom - area.top).max(80);
        let text_px = dpi_scale(17);

        let (base, bitmap) = match &content {
            PinContent::Image { width, height, rgba } => {
                if *width == 0
                    || *height == 0
                    || (*width as usize)
                        .checked_mul(*height as usize)
                        .and_then(|n| n.checked_mul(4))
                        != Some(rgba.len())
                {
                    return Err("无效的图片尺寸".into());
                }
                let mut bgra = Vec::with_capacity(rgba.len());
                let w_usize = *width as usize;
                for (i, px) in rgba.chunks_exact(4).enumerate() {
                    let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
                    if a == 255 {
                        bgra.extend_from_slice(&[b, g, r, 255]);
                    } else {
                        let bg = if ((i / w_usize / 12) + (i % w_usize / 12)) % 2 == 0 {
                            244u32
                        } else {
                            224u32
                        };
                        let blend = |n: u8| ((n as u32 * a as u32 + bg * (255 - a as u32) + 127) / 255) as u8;
                        bgra.extend_from_slice(&[blend(b), blend(g), blend(r), 255]);
                    }
                }
                ((*width as i32, *height as i32), bgra)
            }
            PinContent::Text(text) => {
                let dc = GetDC(HWND::default());
                let f = make_ui_font(text_px, 400);
                let old = SelectObject(dc, HGDIOBJ(f.0));
                let mut r = RECT {
                    left: 0,
                    top: 0,
                    right: (text_px * 28).min(max_w * 7 / 10).max(dpi_scale(160)),
                    bottom: 0,
                };
                let mut t = wide(text);
                let tlen = t.len() - 1;
                DrawTextW(
                    dc,
                    &mut t[..tlen],
                    &mut r,
                    DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
                );
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(f.0));
                let _ = ReleaseDC(HWND::default(), dc);
                let pad = dpi_scale(18);
                let top_bar = dpi_scale(6);
                (
                    (
                        r.right.max(dpi_scale(140)) + pad * 2,
                        r.bottom.max(text_px + 6) + pad * 2 + top_bar,
                    ),
                    Vec::new(),
                )
            }
        };

        let (lo, hi) = pin_limits(base);
        let scale = if let Some(fs) = forced_scale {
            fs.clamp(lo, hi)
        } else if anchor.is_some() {
            1.0f64.min(hi)
        } else {
            (max_w as f64 * 0.78 / base.0 as f64)
                .min(max_h as f64 * 0.78 / base.1 as f64)
                .min(1.0)
                .min(hi)
        };
        let w = (base.0 as f64 * scale).round().max(16.0) as i32;
        let h = (base.1 as f64 * scale).round().max(16.0) as i32;

        let (x, y) = if let Some((ax, ay)) = anchor {
            (
                ax.clamp(area.left, (area.right - w).max(area.left)),
                ay.clamp(area.top, (area.bottom - h).max(area.top)),
            )
        } else {
            let offset = RT.with(|r| (r.borrow().pins.len() as i32 % 6) * dpi_scale(22));
            (
                (cur.x - w / 3 + offset).clamp(area.left, (area.right - w).max(area.left)),
                (cur.y - h / 4 + offset).clamp(area.top, (area.bottom - h).max(area.top)),
            )
        };

        let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let title = if matches!(&content, PinContent::Text(_)) {
            w!("AltShot 便签")
        } else {
            w!("AltShot 贴图")
        };
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
            PIN_CLASS,
            title,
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
        .map_err(|e| format!("创建贴图窗口失败：{e}"))?;

        // Corners, border and shadow are drawn per pixel now; keep DWM from
        // adding its own rectangular frame around the transparent canvas.
        let corner = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        );
        let no_border = COLORREF(DWMWA_COLOR_NONE);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &no_border as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&no_border) as u32,
        );

        RT.with(|r| {
            let mut item = PinItem {
                content: Rc::new(content),
                bitmap,
                base,
                scale,
                angle: 0.0,
                alpha: 255,
                center: (x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0),
                gesture: None,
                text_px,
                active: true,
                hover: false,
                hot: PinHit::None,
                label: None,
                cache: None,
                canvas: (x, y, w, h),
            };
            pin_snap_center(&mut item);
            r.borrow_mut().pins.insert(hwnd.0 as isize, item);
        });

        render_pin(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        Ok(())
    }
}

unsafe fn paint_pin(hwnd: HWND) {
    // Content is pushed with UpdateLayeredWindow; just validate.
    let mut ps = PAINTSTRUCT::default();
    let _ = BeginPaint(hwnd, &mut ps);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn run_pin_action(hwnd: HWND, id: usize) {
    match id {
        ID_PIN_CLOSE => {
            let _ = DestroyWindow(hwnd);
            return;
        }
        ID_PIN_CLOSE_ALL => {
            close_all_pins();
            return;
        }
        ID_PIN_RESET_SIZE => {
            pin_update(hwnd, 900, |p| {
                p.scale = 1.0f64.min(pin_limits(p.base).1);
                p.angle = 0.0;
                p.alpha = 255;
                pin_snap_center(p);
                p.label = Some(format!("{}% · 0°", (p.scale * 100.0).round() as i32));
            });
            return;
        }
        ID_PIN_ROT_LEFT | ID_PIN_ROT_RIGHT => {
            let step = if id == ID_PIN_ROT_LEFT { -90.0 } else { 90.0 };
            pin_update(hwnd, 900, |p| {
                p.angle = ((p.angle / 90.0).round() * 90.0 + step).rem_euclid(360.0);
                pin_snap_center(p);
                p.label = Some(pin_angle_text(p.angle));
            });
            return;
        }
        _ => {}
    }

    let content = RT.with(|r| r.borrow().pins.get(&(hwnd.0 as isize)).map(|p| p.content.clone()));
    let Some(c) = content else { return };
    let res = match id {
        ID_PIN_SAVE => save_content_now(&c).map(|_| ()),
        ID_PIN_SAVE_AS => {
            let ext = c.extension();
            let mut dlg = rfd::FileDialog::new()
                .set_title("AltShot 贴图 · 另存为")
                .set_file_name(format!("{}.{}", timestamp_name(), ext))
                .add_filter(
                    if ext == "png" {
                        "PNG 图片"
                    } else {
                        "文本文档"
                    },
                    &[ext],
                );
            if let Ok(folder) = current_settings().directory() {
                dlg = dlg.set_directory(folder);
            }
            match dlg.save_file() {
                Some(path) => c.save_as(&path).map(|_| {
                    let fname = path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.display().to_string());
                    show_toast(&format!("已另存为：{fname}"));
                }),
                None => Ok(()),
            }
        }
        ID_PIN_COPY => c.copy().map(|_| show_toast("已重新复制到剪贴板")),
        _ => Ok(()),
    };
    if let Err(e) = res {
        show_toast(&e);
    }
}

unsafe fn pin_wheel(hwnd: HWND, wp: WPARAM, lp: LPARAM) {
    let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
    if delta == 0 {
        return;
    }
    let steps = delta as f64 / 120.0;
    // MK_CONTROL == 0x0008
    if (wp.0 & 0x0008) != 0 {
        pin_update(hwnd, 900, |p| {
            p.alpha = (p.alpha as f64 + steps * 20.0).round().clamp(35.0, 255.0) as u8;
            p.label = Some(format!("不透明度 {}%", (p.alpha as f64 / 2.55).round() as i32));
        });
        return;
    }
    let cx = (lp.0 & 0xFFFF) as i16 as f64;
    let cy = ((lp.0 >> 16) & 0xFFFF) as i16 as f64;
    pin_update(hwnd, 900, |p| {
        let (lo, hi) = pin_limits(p.base);
        let old = p.scale;
        let mut ns = (old * 1.15f64.powf(steps)).clamp(lo, hi);
        // Stop once at 100 % when zooming across it.
        if (old < 1.0 && ns > 1.0) || (old > 1.0 && ns < 1.0) {
            ns = 1.0;
        }
        let k = ns / old;
        p.scale = ns;
        p.center = (cx + (p.center.0 - cx) * k, cy + (p.center.1 - cy) * k);
        pin_snap_center(p);
        p.label = Some(format!("{}%", (ns * 100.0).round() as i32));
    });
}

unsafe extern "system" fn pin_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    match msg {
        WM_MEASUREITEM | WM_DRAWITEM if crate::ui::menu_event(msg, lp) => LRESULT(1),
        WM_PAINT => {
            paint_pin(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            let active = (wp.0 & 0xFFFF) != 0;
            RT.with(|r| {
                if let Some(p) = r.borrow_mut().pins.get_mut(&key) {
                    p.active = active;
                }
            });
            render_pin(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                let mut now = POINT::default();
                let _ = GetCursorPos(&mut now);
                let cur = RT.with(|r| {
                    r.borrow().pins.get(&key).map(|p| {
                        let hit = match p.gesture {
                            Some(Gesture::Rotate { .. }) => PinHit::Rotate,
                            Some(Gesture::Resize { sx, sy, .. }) => PinHit::Resize(sx as i8, sy as i8),
                            Some(Gesture::Move { .. }) => PinHit::Body,
                            None => pin_hit_at(p, now.x, now.y),
                        };
                        pin_cursor(p, hit)
                    })
                });
                if let Some(c) = cur {
                    SetCursor(c);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_MOUSEWHEEL => {
            pin_wheel(hwnd, wp, lp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut now = POINT::default();
            let _ = GetCursorPos(&mut now);
            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            let shaped = RT.with(|r| {
                let mut rt = r.borrow_mut();
                let Some(p) = rt.pins.get_mut(&key) else {
                    return false;
                };
                let hit = pin_hit_at(p, now.x, now.y);
                let undo = (p.center, p.scale, p.angle);
                let (w, h) = pin_dims(p);
                let (cos, sin) = pin_trig(p.angle);
                p.gesture = Some(match hit {
                    PinHit::Rotate => {
                        p.label = Some(pin_angle_text(p.angle));
                        Gesture::Rotate {
                            start_mouse: (now.y as f64 + 0.5 - p.center.1)
                                .atan2(now.x as f64 + 0.5 - p.center.0)
                                .to_degrees(),
                            angle0: p.angle,
                            undo,
                        }
                    }
                    PinHit::Resize(sx, sy) => {
                        let (ou, ov) = (sx as f64 * w as f64 / 2.0, sy as f64 * h as f64 / 2.0);
                        let (ox, oy) = (ou * cos - ov * sin, ou * sin + ov * cos);
                        let handle = (p.center.0 + ox, p.center.1 + oy);
                        Gesture::Resize {
                            sx: sx as f64,
                            sy: sy as f64,
                            anchor: (p.center.0 - ox, p.center.1 - oy),
                            grab: (now.x as f64 - handle.0, now.y as f64 - handle.1),
                            undo,
                        }
                    }
                    _ => Gesture::Move {
                        start: now,
                        win: (wr.left, wr.top),
                        center: p.center,
                        undo,
                    },
                });
                matches!(hit, PinHit::Rotate | PinHit::Resize(..))
            });
            SetCapture(hwnd);
            if shaped {
                render_pin(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut now = POINT::default();
            let _ = GetCursorPos(&mut now);
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let (track, redraw, move_to) = RT.with(|r| {
                let mut rt = r.borrow_mut();
                let Some(p) = rt.pins.get_mut(&key) else {
                    return (false, false, None);
                };
                let track = !p.hover;
                p.hover = true;
                match p.gesture {
                    Some(Gesture::Move {
                        start, win, center, ..
                    }) => {
                        let (dx, dy) = (now.x - start.x, now.y - start.y);
                        p.center = (center.0 + dx as f64, center.1 + dy as f64);
                        p.canvas.0 = win.0 + dx;
                        p.canvas.1 = win.1 + dy;
                        (track, track, Some((win.0 + dx, win.1 + dy)))
                    }
                    Some(g) => {
                        apply_gesture(p, g, now, shift);
                        (track, true, None)
                    }
                    None => {
                        let hot = pin_hit_at(p, now.x, now.y);
                        let hot = if matches!(hot, PinHit::Body | PinHit::None) {
                            PinHit::None
                        } else {
                            hot
                        };
                        let changed = hot != p.hot;
                        p.hot = hot;
                        (track, track || changed, None)
                    }
                }
            });
            if track {
                pin_track_leave(hwnd);
            }
            if let Some((x, y)) = move_to {
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    x,
                    y,
                    0,
                    0,
                    SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            if redraw {
                render_pin(hwnd);
            }
            LRESULT(0)
        }
        PIN_WM_MOUSELEAVE => {
            let changed = RT.with(|r| {
                let mut rt = r.borrow_mut();
                match rt.pins.get_mut(&key) {
                    Some(p) if p.gesture.is_none() && p.hover => {
                        p.hover = false;
                        p.hot = PinHit::None;
                        true
                    }
                    _ => false,
                }
            });
            if changed {
                render_pin(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            let ended = RT.with(|r| {
                let mut rt = r.borrow_mut();
                match rt.pins.get_mut(&key) {
                    Some(p) if p.gesture.is_some() => {
                        let shaped = !matches!(p.gesture, Some(Gesture::Move { .. }));
                        p.gesture = None;
                        p.hover = true;
                        Some(shaped)
                    }
                    _ => None,
                }
            });
            if let Some(shaped) = ended {
                if shaped {
                    SetTimer(hwnd, PIN_TIMER_LABEL, 650, None);
                }
                // Re-arm leave tracking; fires at once if the pointer is gone.
                pin_track_leave(hwnd);
                render_pin(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            // Double-click a handle resets that transform; elsewhere it keeps
            // the old "double-click closes the pin" habit.
            let mut now = POINT::default();
            let _ = GetCursorPos(&mut now);
            let hit = RT.with(|r| {
                r.borrow()
                    .pins
                    .get(&key)
                    .map(|p| pin_hit_at(p, now.x, now.y))
                    .unwrap_or(PinHit::None)
            });
            match hit {
                PinHit::Rotate => pin_update(hwnd, 900, |p| {
                    p.angle = 0.0;
                    pin_snap_center(p);
                    p.label = Some(pin_angle_text(0.0));
                }),
                PinHit::Resize(..) => pin_update(hwnd, 900, |p| {
                    p.scale = 1.0f64.min(pin_limits(p.base).1);
                    pin_snap_center(p);
                    p.label = Some(format!("{}%", (p.scale * 100.0).round() as i32));
                }),
                _ => {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == PIN_TIMER_LABEL => {
            let _ = KillTimer(hwnd, PIN_TIMER_LABEL);
            let cleared = RT.with(|r| {
                let mut rt = r.borrow_mut();
                match rt.pins.get_mut(&key) {
                    Some(p) if p.gesture.is_none() && p.label.is_some() => {
                        p.label = None;
                        true
                    }
                    _ => false,
                }
            });
            if cleared {
                render_pin(hwnd);
            }
            LRESULT(0)
        }
        WM_CONTEXTMENU => {
            let Ok(menu) = CreatePopupMenu() else {
                return LRESULT(0);
            };
            let is_desktop = current_settings().is_default_desktop();
            let save_lbl = if is_desktop {
                w!("存到桌面   Ctrl+S")
            } else {
                w!("存到设定目录   Ctrl+S")
            };
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_SAVE, save_lbl);
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_SAVE_AS, w!("另存为…"));
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_COPY, w!("重新复制   Ctrl+C"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_ROT_RIGHT, w!("向右旋转 90°"));
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_ROT_LEFT, w!("向左旋转 90°"));
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                ID_PIN_RESET_SIZE,
                w!("复原大小、角度与透明度   Ctrl+0"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_CLOSE, w!("关闭   Esc"));
            let cnt = pin_count();
            if cnt > 1 {
                let all_lbl = wide(&format!("关闭全部贴图 ({cnt})"));
                let _ = AppendMenuW(menu, MF_STRING, ID_PIN_CLOSE_ALL, PCWSTR(all_lbl.as_ptr()));
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _style = crate::ui::menu_style(menu);
            let cmd = TrackPopupMenu(menu, TPM_RIGHTBUTTON | TPM_RETURNCMD, pt.x, pt.y, 0, hwnd, None);
            let _ = DestroyMenu(menu);
            if cmd.0 != 0 {
                run_pin_action(hwnd, cmd.0 as usize);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_ESCAPE.0 {
                // Esc during a drag cancels it; otherwise closes the pin.
                let undo = RT.with(|r| {
                    let mut rt = r.borrow_mut();
                    let p = rt.pins.get_mut(&key)?;
                    let g = p.gesture.take()?;
                    let (c, s, a) = g.undo();
                    p.center = c;
                    p.scale = s;
                    p.angle = a;
                    p.label = None;
                    Some(())
                });
                if undo.is_some() {
                    if GetCapture() == hwnd {
                        let _ = ReleaseCapture();
                    }
                    render_pin(hwnd);
                } else {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            if ctrl && vk == b'S' as u16 {
                run_pin_action(hwnd, ID_PIN_SAVE);
                return LRESULT(0);
            }
            if ctrl && vk == b'C' as u16 {
                run_pin_action(hwnd, ID_PIN_COPY);
                return LRESULT(0);
            }
            if ctrl && (vk == b'0' as u16 || vk == 0x60) {
                run_pin_action(hwnd, ID_PIN_RESET_SIZE);
                return LRESULT(0);
            }
            if vk == VK_SHIFT.0 {
                let mut now = POINT::default();
                let _ = GetCursorPos(&mut now);
                let updated = RT.with(|r| {
                    let mut rt = r.borrow_mut();
                    let Some(p) = rt.pins.get_mut(&key) else {
                        return false;
                    };
                    if let Some(g @ Gesture::Rotate { .. }) = p.gesture {
                        apply_gesture(p, g, now, true);
                        return true;
                    }
                    false
                });
                if updated {
                    render_pin(hwnd);
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_KEYUP if wp.0 as u16 == VK_SHIFT.0 => {
            let mut now = POINT::default();
            let _ = GetCursorPos(&mut now);
            let updated = RT.with(|r| {
                let mut rt = r.borrow_mut();
                let Some(p) = rt.pins.get_mut(&key) else {
                    return false;
                };
                if let Some(g @ Gesture::Rotate { .. }) = p.gesture {
                    apply_gesture(p, g, now, false);
                    return true;
                }
                false
            });
            if updated {
                render_pin(hwnd);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            RT.with(|r| {
                r.borrow_mut().pins.remove(&key);
            });
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub mod settings;
use settings::{commit_captured_hotkey, settings_proc};
pub use settings::{preview_settings, settings_key, show_settings};

#[cfg(test)]
mod tests {
    use super::*;

    fn overlaps(a: PinPlacement, b: PinPlacement) -> bool {
        a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
    }

    #[test]
    fn right_dock_layout_fits_work_area_without_overlap_or_blocking_center() {
        let wa = (0, 0, 1920, 1040);
        for sizes in [
            vec![(300, 200), (280, 220)],
            vec![(500, 400), (480, 320), (350, 500), (420, 300), (360, 260)],
            vec![(900, 700); 8],
        ] {
            let placed = layout_pins_right_dock(&sizes, wa, 14, 16);
            assert_eq!(placed.len(), sizes.len());
            for (i, p) in placed.iter().enumerate() {
                assert!(p.x >= wa.0, "item {i} left out of bounds: {p:?}");
                assert!(p.y >= wa.1, "item {i} top out of bounds: {p:?}");
                assert!(p.x + p.width <= wa.2, "item {i} right out of bounds: {p:?}");
                assert!(p.y + p.height <= wa.3, "item {i} bottom out of bounds: {p:?}");
                // Must stay on the right side (never cross screen center x=960).
                assert!(p.x >= 960, "item {i} intrudes screen center: {p:?}");
                for j in (i + 1)..placed.len() {
                    assert!(
                        !overlaps(*p, placed[j]),
                        "items {i} and {j} overlap: {p:?} vs {:?}",
                        placed[j]
                    );
                }
            }
        }
    }
}

#[cfg(test)]
pub fn simulate_record_binding() -> i32 {
    let keys = pin_hotkeys::parse_all(&HotkeySettings::default()).unwrap();
    let bindings = pin_hotkeys::reserve(EMPTY, keys, |_| true);
    RT.with(|r| r.borrow_mut().bindings = bindings);
    bindings[HotkeyAction::Record.index()].unwrap().id
}

#[cfg(test)]
#[test]
#[ignore = "optional preview export"]
fn notice_preview() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        for (name, text, video, width) in [
            ("notice.png", "已复制到剪贴板", false, 190),
            ("saved.png", "录屏已保存 · AltShot_20261212_104215.mp4", true, 516),
        ] {
            let (w, h) = (dpi_scale(width), dpi_scale(52));
            crate::ui::export(name, w, h, dpi_scale(20), |dc| {
                paint_notice(dc, w, h, text, video)
            });
        }
    }
}
