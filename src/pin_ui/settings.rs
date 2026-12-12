use super::*;
use crate::ui::{self, INK, PAPER, RULE, SECONDARY, SOFT, WHITE};

const NAV: i32 = 400;
const PAGE_NAMES: [&str; 3] = ["快捷键", "保存位置", "常规"];
const WIDTH: i32 = 688;
const HEIGHT: i32 = 466;
const HINT: &str = "按住 Shift 可连续框选，松开后自动排版贴图。";
fn ink() -> COLORREF {
    ui::color(INK)
}
fn paper() -> COLORREF {
    ui::color(PAPER)
}
fn red() -> COLORREF {
    ui::color(ui::RED)
}
fn white() -> COLORREF {
    rgb(255, 255, 255)
}
fn muted() -> COLORREF {
    ui::color(SECONDARY)
}

fn scale(n: i32) -> i32 {
    let dpi = RT
        .with(|r| r.borrow().settings_win.as_ref().map(|s| s.dpi))
        .unwrap_or_else(|| unsafe { GetDpiForSystem() as i32 });
    (n * dpi + 48) / 96
}

pub fn show_settings(_: HWND) {
    unsafe {
        open(false);
    }
}
pub unsafe fn interactive_preview() -> HWND {
    let h = open(true);
    RT.with(|r| {
        if let Some(s) = r.borrow_mut().settings_win.as_mut() {
            s.offscreen = false;
        }
    });
    set_settings_status(h, "预览模式，不会写入设置。", false);
    let _ = ShowWindow(h, SW_SHOW);
    let _ = SetForegroundWindow(h);
    h
}
unsafe fn open(preview: bool) -> HWND {
    ensure_classes();
    if let Some(h) = RT.with(|r| r.borrow().settings_win.as_ref().map(|s| s.hwnd)) {
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        return h;
    }
    let area = primary_work_area();
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let mut frame = RECT::default();
    let _ = AdjustWindowRectEx(&mut frame, style, false, WINDOW_EX_STYLE(0));
    let fw = frame.right - frame.left;
    let fh = frame.bottom - frame.top;
    let aw = area.right - area.left;
    let ah = area.bottom - area.top;
    let dpi = (GetDpiForSystem() as i32)
        .min((aw - fw - 10) * 96 / WIDTH)
        .min((ah - fh - 10) * 96 / HEIGHT)
        .max(72);
    let sc = |v: i32| (v * dpi + 48) / 96;
    let (w, h) = (sc(WIDTH) + fw, sc(HEIGHT) + fh);
    let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        SETTINGS_CLASS,
        w!("AltShot 设置"),
        style,
        area.left + (aw - w) / 2,
        area.top + (ah - h) / 2,
        w,
        h,
        None,
        None,
        inst,
        None,
    )
    .unwrap_or_default();
    if hwnd.is_invalid() {
        return hwnd;
    }
    apply_win11_round(hwnd, Some(ui::color(RULE)));

    let sub = make_ui_font(sc(14), 600);
    let body = make_ui_font(sc(14), 400);
    let small = make_ui_font(sc(12), 400);

    let cur = current_settings();
    let keys = cur.hotkeys.as_array();
    let dirs = cur.dirs.clone();
    let toggles = if preview {
        [false, false, cur.show_splash]
    } else {
        [autostart_enabled(), record_audio_enabled(), cur.show_splash]
    };
    let mut pages: [Vec<HWND>; 3] = Default::default();
    let add =
        |cls: PCWSTR, txt: &str, style: WINDOW_STYLE, x, y, w, h, id: i32, font: HFONT, visible: bool| {
            let wt = wide(txt);
            let win = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                cls,
                PCWSTR(wt.as_ptr()),
                WS_CHILD | style | if visible { WS_VISIBLE } else { WINDOW_STYLE(0) },
                sc(x),
                sc(y),
                sc(x + w) - sc(x),
                sc(y + h) - sc(y),
                hwnd,
                HMENU(id as isize as *mut _),
                inst,
                None,
            )
            .unwrap_or_default();
            SendMessageW(win, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(0));
            win
        };
    let btn = |t: &str, x, y, w, h, id, font, visible| {
        add(
            w!("BUTTON"),
            t,
            WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP,
            x,
            y,
            w,
            h,
            id,
            font,
            visible,
        )
    };
    for (i, name) in PAGE_NAMES.iter().enumerate() {
        btn(name, 18, 99 + 48 * i as i32, 118, 40, NAV + i as i32, sub, true);
    }
    pages[0].push(btn(
        "恢复默认键位",
        549,
        27,
        110,
        32,
        IDC_SET_HK_RESET_ALL,
        small,
        true,
    ));
    for (i, k) in keys.iter().enumerate() {
        let y = 98 + 42 * i as i32;
        let key = btn(
            &hotkey_button_label(k, false),
            401,
            y,
            207,
            32,
            IDC_SET_HK_BASE + i as i32,
            sub,
            true,
        );
        let old = SetWindowLongPtrW(key, GWLP_WNDPROC, hotkey_btn_proc as *const () as usize as isize);
        let _ = HOTKEY_BTN_OLD_PROC.compare_exchange(0, old, Ordering::Relaxed, Ordering::Relaxed);
        pages[0].push(key);
        pages[0].push(btn(
            "×",
            620,
            y,
            38,
            32,
            IDC_SET_HK_CLR_BASE + i as i32,
            sub,
            true,
        ));
    }
    for i in 0..4 {
        let y = 99 + 74 * i;
        pages[1].push(add(
            w!("STATIC"),
            &dir_slot_label(i as usize, &dirs),
            WINDOW_STYLE(0x8000 | 0x80),
            182,
            y + 29,
            470,
            22,
            IDC_SET_DIR_LBL_BASE + i,
            small,
            false,
        ));
        pages[1].push(btn(
            "选择…",
            520,
            y - 3,
            74,
            29,
            IDC_SET_DIR_PICK_BASE + i,
            small,
            false,
        ));
        pages[1].push(btn(
            "默认",
            601,
            y - 3,
            58,
            29,
            IDC_SET_DIR_RST_BASE + i,
            small,
            false,
        ));
    }
    for (i, (id, name)) in [
        (IDC_SET_AUTOSTART, "开机自动启动"),
        (IDC_SET_AUDIO, "录制系统声音"),
        (IDC_SET_SPLASH, "播放启动动画"),
    ]
    .iter()
    .enumerate()
    {
        pages[2].push(btn(name, 182, 94 + i as i32 * 60, 476, 48, *id, body, false));
    }
    pages[2].push(add(
        w!("EDIT"),
        cur.resolved_ollama_model(),
        WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP,
        194,
        319,
        350,
        22,
        IDC_SET_MODEL_EDIT,
        body,
        false,
    ));
    pages[2].push(btn(
        "恢复默认",
        568,
        311,
        91,
        36,
        IDC_SET_MODEL_RESET,
        small,
        false,
    ));
    add(
        w!("STATIC"),
        HINT,
        WINDOW_STYLE(0x80),
        182,
        416,
        287,
        44,
        IDC_SET_STATUS,
        small,
        true,
    );
    btn("关闭", 479, 412, 67, 36, IDC_SET_CLOSE, body, true);
    btn("保存并生效", 554, 412, 107, 36, IDC_SET_APPLY, sub, true);
    RT.with(|r| {
        r.borrow_mut().settings_win = Some(SettingsState {
            hwnd,
            draft_hotkeys: keys,
            capturing_slot: None,
            draft_dirs: dirs,
            fonts: vec![sub, body, small],
            bg_brush: CreateSolidBrush(paper()),
            card_brush: CreateSolidBrush(white()),
            status_text: HINT.into(),
            status_is_err: false,
            toggles,
            pages,
            page: 0,
            dpi,
            preview,
            initial_toggles: toggles,
            slides: [None; 3],
            marker: 99.,
            motion: None,
            offscreen: preview,
        })
    });
    if !preview {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);
    }
    hwnd
}

unsafe fn switch_page(hwnd: HWND, page: usize) {
    cancel_hotkey_capture(hwnd);
    let Some((groups, offscreen)) = RT.with(|r| {
        let mut rt = r.borrow_mut();
        let s = rt.settings_win.as_mut()?;
        if s.page == page {
            return None;
        }
        s.page = page;
        if s.offscreen {
            s.marker = (99 + 48 * page) as f32;
        } else {
            s.motion = Some((s.marker, std::time::Instant::now()));
        }
        Some((s.pages.clone(), s.offscreen))
    }) else {
        return;
    };
    refresh_hint(hwnd);
    if !offscreen {
        SendMessageW(hwnd, WM_SETREDRAW, WPARAM(0), LPARAM(0));
    }
    for (i, group) in groups.iter().enumerate() {
        for &ctrl in group {
            let _ = ShowWindow(ctrl, if i == page { SW_SHOWNA } else { SW_HIDE });
        }
    }
    if !offscreen {
        SendMessageW(hwnd, WM_SETREDRAW, WPARAM(1), LPARAM(0));
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_ERASE);
        SetTimer(hwnd, 91, 15, None);
    }
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: scale(x),
        top: scale(y),
        right: scale(x + w),
        bottom: scale(y + h),
    }
}
unsafe fn label(dc: HDC, font: HFONT, txt: &str, mut rc: RECT, color: COLORREF) {
    let old = SelectObject(dc, HGDIOBJ(font.0));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, color);
    let mut t: Vec<u16> = txt.encode_utf16().collect();
    DrawTextW(
        dc,
        &mut t,
        &mut rc,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
    );
    SelectObject(dc, old);
}
unsafe fn paint(dc: HDC) {
    let Some((p, marker)) = RT.with(|r| r.borrow().settings_win.as_ref().map(|s| (s.page, s.marker))) else {
        return;
    };
    let sc = scale;
    ui::surface(dc, rect(0, 0, WIDTH, HEIGHT), WHITE, |c| {
        c.round(rect(0, 0, 155, HEIGHT), 0, PAPER);
        c.round(ui::rect(sc(155) - 1, 0, 1, sc(HEIGHT)), 0, RULE);
        let line = |y| c.round(ui::rect(sc(182), sc(y), sc(658) - sc(182), 1), 0, RULE);
        c.text("AltShot", rect(25, 24, 120, 33), sc(22), 700, INK, false);
        c.text("偏好设置", rect(26, 56, 110, 20), sc(12), 400, SECONDARY, false);
        c.text(
            concat!("版本 ", env!("CARGO_PKG_VERSION")),
            rect(25, 414, 116, 30),
            sc(12),
            400,
            SECONDARY,
            false,
        );
        c.round(rect(10, marker.round() as i32 + 14, 3, 12), sc(2), 0x929297);
        c.text(
            ["全局快捷键", "保存位置", "常规设置"][p],
            rect(181, 18, 340, 42),
            sc(22),
            700,
            INK,
            false,
        );
        c.text(
            [
                "选择一个键位后按下新组合键，点 × 停用。",
                "为不同类型的文件选择保存文件夹。",
                "管理启动方式、录屏声音和本地翻译。",
            ][p],
            rect(182, 58, 470, 23),
            sc(13),
            400,
            SECONDARY,
            false,
        );
        line(90);
        match p {
            0 => {
                for (i, act) in HotkeyAction::ALL.iter().enumerate() {
                    let y = 98 + i as i32 * 42;
                    c.text(act.label(), rect(183, y, 208, 32), sc(14), 400, INK, false);
                    if i < 6 {
                        line(y + 36);
                    }
                }
            }
            1 => {
                for (i, t) in ["普通截图", "长截图", "区域录屏", "剪贴板秒存"]
                    .iter()
                    .enumerate()
                {
                    let y = 99 + 74 * i as i32;
                    c.text(t, rect(182, y, 300, 23), sc(14), 600, INK, false);
                    if i < 3 {
                        line(y + 61);
                    }
                }
            }
            _ => {
                for i in 0..3 {
                    line(147 + 60 * i);
                }
                c.text(
                    "Ollama 翻译模型",
                    rect(182, 277, 400, 26),
                    sc(14),
                    600,
                    INK,
                    false,
                );
                let mut edge = rect(182, 310, 374, 38);
                c.round(edge, sc(10), 0xcdcdd3);
                let _ = InflateRect(&mut edge, -1, -1);
                c.round(edge, sc(10) - 1, WHITE);
                c.text(
                    "填写本机已安装的模型名称，留空使用默认模型。",
                    rect(182, 354, 470, 25),
                    sc(12),
                    400,
                    SECONDARY,
                    false,
                );
            }
        }
        c.round(rect(155, 394, WIDTH - 155, 72), 0, PAPER);
        c.round(ui::rect(sc(155), sc(394), sc(WIDTH) - sc(155), 1), 0, RULE);
    });
}

unsafe fn get_ctrl_text(parent: HWND, id: i32) -> String {
    let Ok(ctrl) = GetDlgItem(parent, id) else {
        return String::new();
    };
    let len = GetWindowTextLengthW(ctrl);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    let n = GetWindowTextW(ctrl, &mut buf);
    String::from_utf16_lossy(&buf[..n as usize])
}

unsafe fn set_ctrl_text(parent: HWND, id: i32, text: &str) {
    if let Ok(ctrl) = GetDlgItem(parent, id) {
        let wtxt = wide(text);
        let _ = SetWindowTextW(ctrl, PCWSTR(wtxt.as_ptr()));
    }
}

fn hotkey_button_label(val: &str, capturing: bool) -> String {
    if capturing {
        "按下组合键…".into()
    } else if val.trim().is_empty() {
        "已停用".into()
    } else {
        val.trim().to_string()
    }
}

fn dir_slot_label(slot: usize, dirs: &DirSettings) -> String {
    let (custom, default_desc) = match slot {
        0 => (&dirs.shots, format!("默认：{}", default_shots_dir().display())),
        1 => (&dirs.long, format!("默认：{}", default_long_dir().display())),
        2 => (
            &dirs.recordings,
            format!("默认：{}", default_recordings_dir().display()),
        ),
        _ => (&dirs.quick_save, "默认：系统桌面".to_string()),
    };
    if custom.as_os_str().is_empty() {
        default_desc
    } else {
        custom.display().to_string()
    }
}

fn dir_slot_mut(dirs: &mut DirSettings, slot: usize) -> &mut PathBuf {
    match slot {
        0 => &mut dirs.shots,
        1 => &mut dirs.long,
        2 => &mut dirs.recordings,
        _ => &mut dirs.quick_save,
    }
}

fn dir_slot_title(slot: usize) -> &'static str {
    match slot {
        0 => "选择截图保存目录",
        1 => "选择长截图保存目录",
        2 => "选择录屏保存目录",
        _ => "选择剪贴板秒存目录",
    }
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        v if v == VK_SHIFT.0 as u32
            || v == VK_CONTROL.0 as u32
            || v == VK_MENU.0 as u32
            || v == VK_LWIN.0 as u32
            || v == VK_RWIN.0 as u32
            || v == VK_LSHIFT.0 as u32
            || v == VK_RSHIFT.0 as u32
            || v == VK_LCONTROL.0 as u32
            || v == VK_RCONTROL.0 as u32
            || v == VK_LMENU.0 as u32
            || v == VK_RMENU.0 as u32
    )
}

unsafe fn current_modifier_mask() -> u32 {
    let mut mods = 0u32;
    if GetKeyState(VK_CONTROL.0 as i32) < 0 {
        mods |= MOD_CONTROL.0;
    }
    if GetKeyState(VK_MENU.0 as i32) < 0 {
        mods |= MOD_ALT.0;
    }
    if GetKeyState(VK_SHIFT.0 as i32) < 0 {
        mods |= MOD_SHIFT.0;
    }
    if GetKeyState(VK_LWIN.0 as i32) < 0 || GetKeyState(VK_RWIN.0 as i32) < 0 {
        mods |= MOD_WIN.0;
    }
    mods
}

unsafe fn cancel_hotkey_capture(hwnd: HWND) {
    let prev = RT.with(|r| {
        let mut rt = r.borrow_mut();
        let sw = rt.settings_win.as_mut()?;
        let slot = sw.capturing_slot.take()?;
        Some((slot, sw.draft_hotkeys[slot].clone()))
    });
    if let Some((slot, val)) = prev {
        set_ctrl_text(
            hwnd,
            IDC_SET_HK_BASE + slot as i32,
            &hotkey_button_label(&val, false),
        );
        set_settings_status(hwnd, "已取消录入", false);
    }
}

unsafe fn begin_hotkey_capture(hwnd: HWND, slot: usize) {
    cancel_hotkey_capture(hwnd);
    RT.with(|r| {
        if let Some(sw) = r.borrow_mut().settings_win.as_mut() {
            sw.capturing_slot = Some(slot);
        }
    });
    set_ctrl_text(
        hwnd,
        IDC_SET_HK_BASE + slot as i32,
        &hotkey_button_label("", true),
    );
    if let Ok(btn) = GetDlgItem(hwnd, IDC_SET_HK_BASE + slot as i32) {
        let _ = SetFocus(btn);
    }
    let label = HotkeyAction::ALL[slot].label();
    set_settings_status(
        hwnd,
        &format!("正在录入「{label}」\nEsc 取消，Delete 停用。"),
        false,
    );
}

pub(super) unsafe fn commit_captured_hotkey(hwnd: HWND, slot: usize, value: String) {
    let (conflict_msg, display) = RT.with(|r| {
        let mut rt = r.borrow_mut();
        let Some(sw) = rt.settings_win.as_mut() else {
            return (None, String::new());
        };
        sw.capturing_slot = None;
        sw.draft_hotkeys[slot] = value.clone();
        let disp = hotkey_button_label(&value, false);
        let hk = HotkeySettings::from_array(sw.draft_hotkeys.clone());
        let conflict = pin_hotkeys::parse_all(&hk).err();
        (conflict, disp)
    });
    set_ctrl_text(hwnd, IDC_SET_HK_BASE + slot as i32, &display);
    if let Some(err) = conflict_msg {
        set_settings_status(hwnd, &err, true);
    } else if value.is_empty() {
        set_settings_status(
            hwnd,
            &format!(
                "已禁用「{}」，点击“保存并生效”应用",
                HotkeyAction::ALL[slot].label()
            ),
            false,
        );
    } else {
        set_settings_status(
            hwnd,
            &format!(
                "已录入「{}」为 {value}，点击“保存并生效”应用",
                HotkeyAction::ALL[slot].label()
            ),
            false,
        );
    }
}

unsafe extern "system" fn hotkey_btn_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let parent = GetParent(hwnd).unwrap_or_default();
    let ctrl_id = GetDlgCtrlID(hwnd);
    let slot = (ctrl_id - IDC_SET_HK_BASE) as usize;
    let is_capturing =
        RT.with(|r| r.borrow().settings_win.as_ref().and_then(|s| s.capturing_slot) == Some(slot));
    match msg {
        WM_GETDLGCODE if is_capturing => return LRESULT(DLGC_WANTALLKEYS as isize),
        WM_KEYDOWN | WM_SYSKEYDOWN if is_capturing => {
            let vk = wp.0 as u32;
            if is_modifier_vk(vk) {
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 as u32 {
                cancel_hotkey_capture(parent);
                set_settings_status(parent, "已取消录入", false);
                return LRESULT(0);
            }
            let mods = current_modifier_mask();
            if mods == 0 && (vk == VK_BACK.0 as u32 || vk == VK_DELETE.0 as u32) {
                commit_captured_hotkey(parent, slot, String::new());
                return LRESULT(0);
            }
            if let Some(text) = format_hotkey(mods, vk) {
                commit_captured_hotkey(parent, slot, text);
            } else {
                set_settings_status(
                    parent,
                    "普通按键请搭配 Alt / Ctrl / Shift / Win，或按 F1–F24 / Esc 取消",
                    true,
                );
            }
            return LRESULT(0);
        }
        WM_CHAR | WM_SYSCHAR if is_capturing => return LRESULT(0),
        WM_KILLFOCUS if is_capturing => {
            cancel_hotkey_capture(parent);
        }
        _ => {}
    }
    let old = HOTKEY_BTN_OLD_PROC.load(Ordering::Relaxed);
    if old != 0 {
        let f: WNDPROC = Some(std::mem::transmute(old));
        CallWindowProcW(f, hwnd, msg, wp, lp)
    } else {
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

unsafe fn set_settings_status(hwnd: HWND, text: &str, is_err: bool) {
    RT.with(|r| {
        if let Some(sw) = r.borrow_mut().settings_win.as_mut() {
            sw.status_text = text.to_string();
            sw.status_is_err = is_err;
        }
    });
    set_ctrl_text(hwnd, IDC_SET_STATUS, text);
    if let Ok(ctrl) = GetDlgItem(hwnd, IDC_SET_STATUS) {
        let _ = InvalidateRect(ctrl, None, true);
    }
}

unsafe fn report_error(hwnd: HWND, text: &str) {
    if text.encode_utf16().count() > 38 {
        set_settings_status(hwnd, "设置未完全生效，请检查错误详情。", true);
        let wt = wide(text);
        MessageBoxW(
            hwnd,
            PCWSTR(wt.as_ptr()),
            w!("AltShot 设置"),
            MB_OK | MB_ICONWARNING,
        );
    } else {
        set_settings_status(hwnd, text, true);
    }
}
unsafe fn apply_settings_from_dialog(hwnd: HWND) {
    cancel_hotkey_capture(hwnd);
    if RT.with(|r| r.borrow().settings_win.as_ref().is_some_and(|s| s.preview)) {
        set_settings_status(hwnd, "预览模式，不会写入设置。", false);
        return;
    }
    let model = get_ctrl_text(hwnd, IDC_SET_MODEL_EDIT).trim().to_string();
    let toggles = RT.with(|r| {
        r.borrow()
            .settings_win
            .as_ref()
            .map(|s| s.toggles)
            .unwrap_or([false, false, true])
    });
    let (autostart, audio, show_splash) = (toggles[0], toggles[1], toggles[2]);
    let (main_hwnd, draft_hotkeys, draft_dirs, current_bindings) = RT.with(|r| {
        let rt = r.borrow();
        let (hk, dirs) = rt
            .settings_win
            .as_ref()
            .map(|s| (s.draft_hotkeys.clone(), s.draft_dirs.clone()))
            .unwrap_or_else(|| (rt.settings.hotkeys.as_array(), rt.settings.dirs.clone()));
        (rt.main_hwnd, hk, dirs, rt.bindings)
    });

    let candidate = AppSettings {
        version: crate::pin_store::SETTINGS_VERSION,
        hotkeys: HotkeySettings::from_array(draft_hotkeys),
        dirs: draft_dirs,
        ollama_model: if model.is_empty() {
            DEFAULT_OLLAMA_MODEL.into()
        } else {
            model
        },
        show_splash,
    };
    let keys = match pin_hotkeys::parse_all(&candidate.hotkeys) {
        Ok(k) => k,
        Err(e) => {
            switch_page(hwnd, 0);
            set_settings_status(hwnd, &format!("未生效（已保留原设置）：{e}"), true);
            return;
        }
    };
    let next_bindings = pin_hotkeys::reserve(current_bindings, keys, |b| {
        RegisterHotKey(main_hwnd, b.id, HOT_KEY_MODIFIERS(b.key.0), b.key.1).is_ok()
    });
    if let Some(err) = pin_hotkeys::conflicts(&candidate.hotkeys, keys, next_bindings) {
        // Roll back any newly registered hotkeys and keep previous bindings intact.
        pin_hotkeys::release_unused(next_bindings, current_bindings, |id| {
            let _ = UnregisterHotKey(main_hwnd, id);
        });
        switch_page(hwnd, 0);
        report_error(hwnd, &format!("原快捷键已保留。{err}"));
        return;
    }
    if let Err(err) = candidate.store(&settings_path()) {
        pin_hotkeys::release_unused(next_bindings, current_bindings, |id| {
            let _ = UnregisterHotKey(main_hwnd, id);
        });
        report_error(hwnd, &format!("保存配置失败（已回滚）：{err}"));
        return;
    }
    pin_hotkeys::release_unused(current_bindings, next_bindings, |id| {
        let _ = UnregisterHotKey(main_hwnd, id);
    });
    RT.with(|r| {
        let mut rt = r.borrow_mut();
        rt.settings = candidate.clone();
        rt.bindings = next_bindings;
    });
    set_ctrl_text(hwnd, IDC_SET_MODEL_EDIT, candidate.resolved_ollama_model());
    let old = RT.with(|r| r.borrow().settings_win.as_ref().unwrap().initial_toggles);
    if old[0] != autostart {
        set_autostart(autostart);
    }
    if old[1] != audio {
        set_record_audio(audio);
    }
    let actual = [autostart_enabled(), record_audio_enabled(), show_splash];
    RT.with(|r| {
        if let Some(s) = r.borrow_mut().settings_win.as_mut() {
            s.initial_toggles = actual;
        }
    });
    refresh_tray_tip();
    if actual != toggles {
        set_settings_status(hwnd, "部分设置未生效，请检查开机启动或录屏声音。", true);
        return;
    }
    set_settings_status(hwnd, "设置已保存并立即生效", false);
    show_toast("AltShot 设置已生效");
}

fn knob_position(s: &SettingsState, idx: usize) -> f32 {
    let end = if s.toggles[idx] { 1. } else { 0. };
    let Some((from, start)) = s.slides[idx] else {
        return end;
    };
    let t = (start.elapsed().as_secs_f32() / 0.145).min(1.);
    end + (from - end) * (1. - t).powi(3)
}
unsafe fn draw_settings_button(dis: &DRAWITEMSTRUCT) {
    let id = dis.CtlID as i32;
    let sc = scale;
    let r = dis.rcItem;
    let w = r.right;
    let h = r.bottom;
    let pressed = dis.itemState.0 & ODS_SELECTED.0 != 0;
    let mut buf = [0u16; 128];
    let n = GetWindowTextW(dis.hwndItem, &mut buf);
    let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    let nav = (NAV..NAV + 3).contains(&id);
    let bg = if nav || matches!(id, IDC_SET_APPLY | IDC_SET_CLOSE) {
        PAPER
    } else {
        WHITE
    };
    ui::surface(dis.hDC, r, bg, |c| {
        if nav {
            let index = (id - NAV) as usize;
            let active = RT.with(|r| r.borrow().settings_win.as_ref().is_some_and(|s| s.page == index));
            if active || pressed {
                c.round(r, sc(12), if pressed { 0xdcdce1 } else { WHITE });
            }
            let color = if active { INK } else { SECONDARY };
            let stroke = |x, y, a, b| c.line((sc(x), sc(y)), (sc(a), sc(b)), 1.5, color);
            match index {
                0 => {
                    c.round(rect(12, 14, 19, 13), sc(3), color);
                    c.round(rect(13, 15, 17, 11), sc(2), if active { WHITE } else { PAPER });
                    for x in [15, 19, 23, 27] {
                        for y in [17, 20] {
                            c.round(rect(x, y, 2, 1), 0, color);
                        }
                    }
                    stroke(18, 23, 25, 23);
                }
                1 => {
                    c.round(rect(12, 13, 9, 6), sc(2), color);
                    c.round(rect(12, 15, 19, 12), sc(2), color);
                    c.round(rect(13, 17, 17, 9), sc(1), if active { WHITE } else { PAPER });
                }
                _ => {
                    for (y, x) in [(14, 17), (20, 25), (26, 19)] {
                        stroke(13, y, 30, y);
                        c.round(rect(x - 2, y - 2, 5, 5), sc(3), color);
                    }
                }
            }
            c.text(
                &text,
                rect(41, 0, 76, 40),
                sc(14),
                if active { 600 } else { 400 },
                color,
                false,
            );
            return;
        }
        if let Some(idx) = [IDC_SET_AUTOSTART, IDC_SET_AUDIO, IDC_SET_SPLASH]
            .iter()
            .position(|v| *v == id)
        {
            let (on, pos) = RT.with(|r| {
                r.borrow()
                    .settings_win
                    .as_ref()
                    .map(|s| (s.toggles[idx], knob_position(s, idx)))
                    .unwrap_or_default()
            });
            c.text(&text, rect(0, 0, 390, 48), sc(14), 400, INK, false);
            let tw = sc(42);
            let th = sc(25);
            let x = w - tw - sc(2);
            let y = (h - th) / 2;
            c.round(ui::rect(x, y, tw, th), th, if on { INK } else { 0xd4d4da });
            let inset = sc(2);
            let d = th - inset * 2;
            let shift = ((tw - th) as f32 * pos).round() as i32;
            c.round(
                ui::rect(x + inset + shift, y + inset, d, d),
                d,
                if pressed { SOFT } else { WHITE },
            );
            return;
        }
        let key = (IDC_SET_HK_BASE..IDC_SET_HK_BASE + 7).contains(&id);
        let capture = key
            && RT.with(|r| {
                r.borrow().settings_win.as_ref().and_then(|s| s.capturing_slot)
                    == Some((id - IDC_SET_HK_BASE) as usize)
            });
        if (IDC_SET_HK_CLR_BASE..IDC_SET_HK_CLR_BASE + 7).contains(&id) {
            let x = w / 2;
            let y = h / 2;
            let d = sc(10);
            c.round(
                ui::rect(x - d, y - d, d * 2, d * 2),
                d,
                if pressed { RULE } else { PAPER },
            );
            let k = sc(3);
            for sign in [-1, 1] {
                c.line((x - k, y - sign * k), (x + k, y + sign * k), 1.45, SECONDARY);
            }
            return;
        }
        let main = id == IDC_SET_APPLY || capture;
        let b = if main {
            if pressed {
                0x39393c
            } else {
                INK
            }
        } else if pressed {
            0xd9d9de
        } else if key {
            PAPER
        } else {
            SOFT
        };
        let fg = if main {
            WHITE
        } else if text.contains("停用") {
            SECONDARY
        } else {
            INK
        };
        c.button(
            &text,
            r,
            if key || matches!(id, IDC_SET_APPLY | IDC_SET_CLOSE) {
                sc(14)
            } else {
                sc(12)
            },
            b,
            fg,
        );
    });
}

pub(super) unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            paint(dc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER if (92..95).contains(&wp.0) => {
            let idx = wp.0 - 92;
            let done = RT
                .with(|r| {
                    let mut rt = r.borrow_mut();
                    let s = rt.settings_win.as_mut()?;
                    let (_, start) = s.slides[idx]?;
                    if start.elapsed().as_millis() >= 145 {
                        s.slides[idx] = None;
                    }
                    Some(s.slides[idx].is_none())
                })
                .unwrap_or(true);
            if done {
                let _ = KillTimer(hwnd, wp.0);
            }
            let id = [IDC_SET_AUTOSTART, IDC_SET_AUDIO, IDC_SET_SPLASH][idx];
            if let Ok(ctrl) = GetDlgItem(hwnd, id) {
                let _ = InvalidateRect(ctrl, None, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == 91 => {
            let done = RT
                .with(|r| {
                    let mut rt = r.borrow_mut();
                    let s = rt.settings_win.as_mut()?;
                    let (from, start) = s.motion?;
                    let t = (start.elapsed().as_secs_f32() / 0.17).min(1.);
                    s.marker = from + ((99 + 48 * s.page) as f32 - from) * (1. - (1. - t).powi(3));
                    if t >= 1. {
                        s.motion = None;
                    }
                    Some(t >= 1.)
                })
                .unwrap_or(true);
            if done {
                let _ = KillTimer(hwnd, 91);
            }
            let _ = InvalidateRect(hwnd, Some(&rect(0, 95, 16, 150)), false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            cancel_hotkey_capture(hwnd);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wp.0 as *mut core::ffi::c_void);
            let ctrl = HWND(lp.0 as *mut core::ffi::c_void);
            let id = GetDlgCtrlID(ctrl);
            SetBkMode(hdc, TRANSPARENT);
            let (is_err, bg_br, card_br) = RT.with(|r| {
                r.borrow()
                    .settings_win
                    .as_ref()
                    .map(|s| (s.status_is_err, s.bg_brush, s.card_brush))
                    .unwrap_or((false, HBRUSH::default(), HBRUSH::default()))
            });
            if (IDC_SET_DIR_LBL_BASE..IDC_SET_DIR_LBL_BASE + 4).contains(&id) {
                SetTextColor(hdc, muted());
                return LRESULT(card_br.0 as isize);
            }
            if id == IDC_SET_STATUS {
                SetTextColor(hdc, if is_err { red() } else { muted() });
                return LRESULT(bg_br.0 as isize);
            }
            SetTextColor(hdc, rgb(0x18, 0x18, 0x1B));
            LRESULT(card_br.0 as isize)
        }
        WM_DRAWITEM => {
            let dis = &*(lp.0 as *const DRAWITEMSTRUCT);
            draw_settings_button(dis);
            if dis.itemState.0 & ODS_FOCUS.0 != 0 && dis.itemState.0 & ODS_NOFOCUSRECT.0 == 0 {
                let mut rc = dis.rcItem;
                let _ = InflateRect(&mut rc, -3, -3);
                let _ = DrawFocusRect(dis.hDC, &rc);
            }
            LRESULT(1)
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wp.0 as *mut core::ffi::c_void);
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, ink());
            let card_br = RT.with(|r| {
                r.borrow()
                    .settings_win
                    .as_ref()
                    .map(|s| s.card_brush)
                    .unwrap_or_default()
            });
            LRESULT(card_br.0 as isize)
        }
        WM_CTLCOLORBTN => {
            let card_br = RT.with(|r| {
                r.borrow()
                    .settings_win
                    .as_ref()
                    .map(|s| s.card_brush)
                    .unwrap_or_default()
            });
            LRESULT(card_br.0 as isize)
        }
        WM_COMMAND => {
            let id = (wp.0 & 0xFFFF) as i32;
            if (NAV..NAV + 3).contains(&id) {
                switch_page(hwnd, (id - NAV) as usize);
                return LRESULT(0);
            }
            if id == IDC_SET_MODEL_EDIT && (wp.0 >> 16) as u32 == EN_CHANGE {
                refresh_hint(hwnd);
            }

            if (IDC_SET_HK_BASE..IDC_SET_HK_BASE + 7).contains(&id) {
                let slot = (id - IDC_SET_HK_BASE) as usize;
                begin_hotkey_capture(hwnd, slot);
                return LRESULT(0);
            }
            if (IDC_SET_HK_CLR_BASE..IDC_SET_HK_CLR_BASE + 7).contains(&id) {
                let slot = (id - IDC_SET_HK_CLR_BASE) as usize;
                cancel_hotkey_capture(hwnd);
                commit_captured_hotkey(hwnd, slot, String::new());
                return LRESULT(0);
            }
            if (IDC_SET_DIR_PICK_BASE..IDC_SET_DIR_PICK_BASE + 4).contains(&id) {
                let slot = (id - IDC_SET_DIR_PICK_BASE) as usize;
                cancel_hotkey_capture(hwnd);
                let picked = rfd::FileDialog::new()
                    .set_title(dir_slot_title(slot))
                    .pick_folder();
                if let Some(dir) = picked {
                    let lbl = RT.with(|r| {
                        let mut rt = r.borrow_mut();
                        let sw = rt.settings_win.as_mut()?;
                        *dir_slot_mut(&mut sw.draft_dirs, slot) = dir;
                        Some(dir_slot_label(slot, &sw.draft_dirs))
                    });
                    if let Some(lbl) = lbl {
                        refresh_hint(hwnd);
                        set_ctrl_text(hwnd, IDC_SET_DIR_LBL_BASE + slot as i32, &lbl);
                    }
                }
                return LRESULT(0);
            }
            if (IDC_SET_DIR_RST_BASE..IDC_SET_DIR_RST_BASE + 4).contains(&id) {
                let slot = (id - IDC_SET_DIR_RST_BASE) as usize;
                cancel_hotkey_capture(hwnd);
                let lbl = RT.with(|r| {
                    let mut rt = r.borrow_mut();
                    let sw = rt.settings_win.as_mut()?;
                    *dir_slot_mut(&mut sw.draft_dirs, slot) = PathBuf::new();
                    Some(dir_slot_label(slot, &sw.draft_dirs))
                });
                if let Some(lbl) = lbl {
                    refresh_hint(hwnd);
                    set_ctrl_text(hwnd, IDC_SET_DIR_LBL_BASE + slot as i32, &lbl);
                }
                return LRESULT(0);
            }
            match id {
                IDC_SET_AUTOSTART | IDC_SET_AUDIO | IDC_SET_SPLASH => {
                    // Owner-drawn buttons ignore BM_SETCHECK; flip our state.
                    let idx = match id {
                        IDC_SET_AUTOSTART => 0,
                        IDC_SET_AUDIO => 1,
                        _ => 2,
                    };
                    RT.with(|r| {
                        if let Some(sw) = r.borrow_mut().settings_win.as_mut() {
                            if !sw.offscreen && SetTimer(hwnd, 92 + idx, 15, None) != 0 {
                                sw.slides[idx] = Some((knob_position(sw, idx), std::time::Instant::now()));
                            }
                            sw.toggles[idx] = !sw.toggles[idx];
                        }
                    });
                    refresh_hint(hwnd);
                    if let Ok(ctrl) = GetDlgItem(hwnd, id) {
                        let _ = InvalidateRect(ctrl, None, true);
                        let _ = UpdateWindow(ctrl);
                    }
                }
                IDC_SET_HK_RESET_ALL => {
                    cancel_hotkey_capture(hwnd);
                    let defaults = HotkeySettings::default().as_array();
                    RT.with(|r| {
                        if let Some(sw) = r.borrow_mut().settings_win.as_mut() {
                            sw.draft_hotkeys = defaults.clone();
                        }
                    });
                    for (i, k) in defaults.iter().enumerate() {
                        set_ctrl_text(hwnd, IDC_SET_HK_BASE + i as i32, &hotkey_button_label(k, false));
                    }
                    set_settings_status(hwnd, "已填入默认 7 个快捷键，点击“保存并生效”应用", false);
                }
                IDC_SET_MODEL_RESET => {
                    cancel_hotkey_capture(hwnd);
                    set_ctrl_text(hwnd, IDC_SET_MODEL_EDIT, DEFAULT_OLLAMA_MODEL);
                    set_settings_status(hwnd, "已恢复默认翻译模型，点击“保存并生效”应用", false);
                }
                IDC_SET_APPLY => apply_settings_from_dialog(hwnd),
                IDC_SET_CLOSE => {
                    let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if dirty(hwnd)
                && RT.with(|r| r.borrow().settings_win.as_ref().is_some_and(|s| !s.preview))
                && MessageBoxW(
                    hwnd,
                    w!("放弃尚未保存的修改？"),
                    w!("AltShot 设置"),
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                ) != IDYES
            {
                return LRESULT(0);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            RT.with(|r| {
                if let Some(sw) = r.borrow_mut().settings_win.take() {
                    for f in sw.fonts {
                        let _ = DeleteObject(HGDIOBJ(f.0));
                    }
                    let _ = DeleteObject(HGDIOBJ(sw.bg_brush.0));
                    let _ = DeleteObject(HGDIOBJ(sw.card_brush.0));
                }
            });
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn dirty(hwnd: HWND) -> bool {
    let model = get_ctrl_text(hwnd, IDC_SET_MODEL_EDIT);
    RT.with(|r| {
        let rt = r.borrow();
        rt.settings_win.as_ref().is_some_and(|s| {
            s.initial_toggles != s.toggles
                || s.draft_dirs != rt.settings.dirs
                || s.draft_hotkeys != rt.settings.hotkeys.as_array()
                || model.trim() != rt.settings.resolved_ollama_model()
        })
    })
}
unsafe fn refresh_hint(hwnd: HWND) {
    let Some((page, preview)) = RT.with(|r| {
        r.borrow()
            .settings_win
            .as_ref()
            .map(|s| (s.page, s.preview && !s.offscreen))
    }) else {
        return;
    };
    let hint = if preview {
        "预览模式，不会写入设置。"
    } else if dirty(hwnd) {
        "有未保存的修改"
    } else {
        [HINT, "各项保存位置可以单独恢复默认。", "开关和模型在保存后生效。"][page]
    };
    set_settings_status(hwnd, hint, false);
}
pub unsafe fn settings_key(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let Some((hwnd, capturing)) = RT.with(|r| {
        r.borrow()
            .settings_win
            .as_ref()
            .map(|s| (s.hwnd, s.capturing_slot.is_some()))
    }) else {
        return false;
    };
    if capturing || !(msg.hwnd == hwnd || IsChild(hwnd, msg.hwnd).as_bool()) {
        return false;
    }
    match msg.wParam.0 {
        9 => {
            let next = GetNextDlgTabItem(
                hwnd,
                if msg.hwnd == hwnd {
                    HWND::default()
                } else {
                    msg.hwnd
                },
                GetKeyState(VK_SHIFT.0 as i32) < 0,
            );
            if let Ok(h) = next {
                let _ = SetFocus(h);
            }
            true
        }
        27 => {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            true
        }
        13 if GetDlgCtrlID(msg.hwnd) != IDC_SET_MODEL_EDIT && msg.hwnd != hwnd => {
            SendMessageW(msg.hwnd, BM_CLICK, WPARAM(0), LPARAM(0));
            true
        }
        _ => false,
    }
}
pub unsafe fn preview_settings(path: &str, page: usize) {
    let h = open(true);
    if h.is_invalid() {
        return;
    }
    switch_page(h, page.min(2));
    crate::capture_window_png(h, path);
    let _ = DestroyWindow(h);
}
pub unsafe fn print_settings(hwnd: HWND, dc: HDC) {
    paint(dc);
    let mut child = GetWindow(hwnd, GW_CHILD);
    while let Ok(ctrl) = child {
        if GetWindowLongW(ctrl, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 {
            let mut rc = RECT::default();
            let _ = GetWindowRect(ctrl, &mut rc);
            let mut pt = POINT {
                x: rc.left,
                y: rc.top,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let saved = SaveDC(dc);
            let _ = SetViewportOrgEx(dc, pt.x, pt.y, None);
            let _ = IntersectClipRect(dc, 0, 0, rc.right - rc.left, rc.bottom - rc.top);
            if GetDlgCtrlID(ctrl) == IDC_SET_MODEL_EDIT {
                // The Windows EDIT control does not implement WM_PRINTCLIENT on all builds.
                let font = HFONT(SendMessageW(ctrl, WM_GETFONT, WPARAM(0), LPARAM(0)).0 as *mut _);
                label(
                    dc,
                    font,
                    &get_ctrl_text(hwnd, IDC_SET_MODEL_EDIT),
                    rect(0, 0, 350, 20),
                    ink(),
                );
            } else {
                SendMessageW(ctrl, WM_PRINTCLIENT, WPARAM(dc.0 as usize), LPARAM(12));
            }
            let _ = RestoreDC(dc, saved);
        }
        child = GetWindow(ctrl, GW_HWNDNEXT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_native_draft_and_navigation() {
        unsafe {
            let hwnd = open(true);
            assert!(!hwnd.is_invalid());
            assert_eq!(get_ctrl_text(hwnd, IDC_SET_MODEL_EDIT), DEFAULT_OLLAMA_MODEL);
            assert!(!dirty(hwnd));
            let click = |id| {
                let h = GetDlgItem(hwnd, id).unwrap();
                SendMessageW(h, BM_CLICK, WPARAM(0), LPARAM(0));
            };
            let visible =
                |id| GetWindowLongW(GetDlgItem(hwnd, id).unwrap(), GWL_STYLE) as u32 & WS_VISIBLE.0 != 0;
            click(NAV + 2);
            assert!(visible(IDC_SET_MODEL_EDIT) && !visible(IDC_SET_HK_BASE));
            click(IDC_SET_SPLASH);
            assert!(dirty(hwnd));
            click(NAV + 1);
            assert!(visible(IDC_SET_DIR_PICK_BASE) && !visible(IDC_SET_MODEL_EDIT));
            click(NAV + 2);
            assert!(dirty(hwnd));
            click(IDC_SET_SPLASH);
            assert!(!dirty(hwnd));
            set_ctrl_text(hwnd, IDC_SET_MODEL_EDIT, "test-model");
            assert!(dirty(hwnd));
            click(IDC_SET_MODEL_RESET);
            assert!(!dirty(hwnd));
            click(NAV);
            click(IDC_SET_HK_BASE);
            assert!(get_ctrl_text(hwnd, IDC_SET_HK_BASE).contains("按下"));
            click(NAV + 1);
            assert_eq!(get_ctrl_text(hwnd, IDC_SET_HK_BASE), "Alt+1");
            click(NAV);
            click(IDC_SET_HK_CLR_BASE);
            assert!(get_ctrl_text(hwnd, IDC_SET_HK_BASE).contains("停用"));
            assert!(dirty(hwnd));
            click(IDC_SET_HK_RESET_ALL);
            assert!(!dirty(hwnd));
            click(IDC_SET_APPLY);
            assert!(get_ctrl_text(hwnd, IDC_SET_STATUS).contains("预览"));
            let _ = DestroyWindow(hwnd);
            assert!(RT.with(|r| r.borrow().settings_win.is_none()));
        }
    }
}
