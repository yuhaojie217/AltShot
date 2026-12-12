// Translation popup window UI (moved verbatim from main.rs).
use std::sync::atomic::Ordering;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{log, set_clipboard_text, tray_icon, wide, APP};

const POPUP_BTN_COPY_TRANS: usize = 201;
const POPUP_BTN_COPY_ORIG: usize = 202;
const POPUP_BTN_CLOSE: usize = 203;
const EM_SETSEL: u32 = 0x00B1;
const EM_LINESCROLL: u32 = 0x00B6;
static POPUP_EDIT_OLD_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static POPUP_BTN_OLD_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

// ---------- translation popup window ----------
// Unified AltShot card UI drawn with plain GDI: Win11 native rounded corners
// with pin-style accent border (active blue / inactive slate), 3px top accent
// bar, smooth wave loading indicator, inset rounded text cards, copy feedback
// buttons, dynamic scrollbar management, and 8-way drag resize.

const POPUP_TIMER_ANIM: usize = 1;
const POPUP_TIMER_COPIED: usize = 2;

#[derive(Clone, Copy, PartialEq)]
enum PopupDrag {
    None,
    Move {
        start: POINT,
        rect: RECT,
    },
    Resize {
        ex: i8,
        ey: i8,
        start: POINT,
        rect: RECT,
    },
}

struct PopupUiState {
    active: bool,
    use_rgn: bool,
    user_sized: bool,
    drag: PopupDrag,
    copied_btn: usize,
    brush_err: isize,
    orig_display: String,
    trans_display: String,
    wheel_acc: i32,
}

impl Default for PopupUiState {
    fn default() -> Self {
        Self {
            active: true,
            use_rgn: false,
            user_sized: false,
            drag: PopupDrag::None,
            copied_btn: 0,
            brush_err: 0,
            orig_display: String::new(),
            trans_display: String::new(),
            wheel_acc: 0,
        }
    }
}

thread_local! {
    static POPUP_UI: std::cell::RefCell<PopupUiState> = std::cell::RefCell::new(PopupUiState::default());
}

fn popup_scale(dpi: u32, v: i32) -> i32 {
    (v * dpi as i32 + 48) / 96
}

pub(crate) fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn measure_text_height(text: &str, font: HFONT, width: i32) -> i32 {
    unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return 40;
        }
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width.max(40),
            bottom: 0,
        };
        let mut wide_text: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().collect();
        if wide_text.is_empty() {
            wide_text.push(b' ' as u16);
        }
        let h = DrawTextW(
            dc,
            &mut wide_text,
            &mut rect,
            DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
        );
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        h.max(1)
    }
}

fn measure_line_height(font: HFONT) -> i32 {
    unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return 20;
        }
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(dc, &mut tm).as_bool();
        SelectObject(dc, old);
        ReleaseDC(None, dc);
        if ok && tm.tmHeight > 0 {
            tm.tmHeight + tm.tmExternalLeading
        } else {
            20
        }
    }
}

pub(crate) fn make_font(px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            1,
            0,
            0,
            ANTIALIASED_QUALITY.0 as u32,
            0,
            w!("Microsoft YaHei UI"),
        )
    }
}

fn set_ctrl_text(hwnd: HWND, text: &str) {
    let wide_text = wide(&text.replace('\n', "\r\n"));
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide_text.as_ptr()));
    }
}

fn popup_apply_frame(hwnd: HWND, active: bool) {
    unsafe {
        let corner = DWMWCP_ROUND;
        let round_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        )
        .is_ok();
        let border = if active {
            rgb(0xD1, 0xD1, 0xD6)
        } else {
            rgb(0xE5, 0xE5, 0xEA)
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&border) as u32,
        );
        POPUP_UI.with(|u| {
            let mut st = u.borrow_mut();
            st.active = active;
            st.use_rgn = !round_ok;
        });
    }
}

fn popup_sync_rgn(hwnd: HWND, win_w: i32, win_h: i32, dpi: u32) {
    let need = POPUP_UI.with(|u| u.borrow().use_rgn);
    if !need {
        return;
    }
    unsafe {
        let radius = popup_scale(dpi, 16);
        let rgn = CreateRoundRectRgn(0, 0, win_w + 1, win_h + 1, radius, radius);
        if !rgn.is_invalid() {
            let _ = SetWindowRgn(hwnd, rgn, true);
        }
    }
}

fn popup_update_edit_scrollbar(
    edit: HWND,
    text: &str,
    font: HFONT,
    edit_w: i32,
    edit_h: i32,
    dpi: u32,
    reset_top: bool,
) {
    if edit.is_invalid() {
        return;
    }
    unsafe {
        let sc = |v: i32| popup_scale(dpi, v);
        let line_h = measure_line_height(font);
        let lines = SendMessageW(edit, EM_GETLINECOUNT, WPARAM(0), LPARAM(0)).0 as i32;
        let est_h = measure_text_height(text, font, (edit_w - sc(20)).max(40));
        let overflow = (lines * line_h > edit_h - sc(2)) || (est_h > edit_h - sc(2));
        let _ = ShowScrollBar(edit, SB_VERT, overflow);
        if reset_top {
            SendMessageW(edit, EM_LINESCROLL, WPARAM(0), LPARAM(-100000));
        }
    }
}

fn popup_layout_controls(hwnd: HWND, win_w: i32, win_h: i32, reset_scroll: bool) {
    let (dpi, edit_orig, edit_trans, btn_trans, btn_orig, btn_close, fonts) = {
        let guard = APP.lock().unwrap();
        match guard.as_ref() {
            Some(a) => (
                a.popup_dpi,
                a.popup_edit_orig,
                a.popup_edit_trans,
                a.popup_btn_trans,
                a.popup_btn_orig,
                a.popup_btn_close,
                a.popup_fonts.clone(),
            ),
            None => return,
        }
    };
    let (orig_display, trans_display) = POPUP_UI.with(|u| {
        let st = u.borrow();
        (st.orig_display.clone(), st.trans_display.clone())
    });
    let sc = |v: i32| popup_scale(dpi, v);
    let pad = sc(28);
    let header_h = sc(36);
    let label_h = sc(20);
    let box_inset_x = 0;
    let box_inset_y = sc(6);
    let btn_h = sc(44);
    let content_w = (win_w - pad * 2).max(sc(160));
    let fixed_h = header_h + sc(12) + label_h + sc(6) + sc(12) + label_h + sc(6) + sc(14) + btn_h + sc(24);
    let avail_boxes = (win_h - fixed_h).max(sc(104));

    let font_orig = fonts
        .get(2)
        .map(|f| HFONT(*f as *mut core::ffi::c_void))
        .unwrap_or_default();
    let font_trans = fonts
        .get(3)
        .map(|f| HFONT(*f as *mut core::ffi::c_void))
        .unwrap_or_default();
    let text_w = (content_w - box_inset_x * 2 - sc(22)).max(sc(100));
    let orig_need = if !font_orig.is_invalid() {
        measure_text_height(&orig_display, font_orig, text_w) + box_inset_y * 2 + sc(4)
    } else {
        sc(52)
    };
    let trans_need = if !font_trans.is_invalid() {
        measure_text_height(&trans_display, font_trans, text_w) + box_inset_y * 2 + sc(4)
    } else {
        sc(72)
    };

    let min_orig = sc(46).min(avail_boxes / 2);
    let min_trans = sc(58).min(avail_boxes - min_orig);
    // Give original text what it needs up to ~38% of box height (or more when
    // translation is short), leaving the rest for the translation pane.
    let cap_orig = (avail_boxes * 38 / 100).max(min_orig);
    let mut orig_box_h = orig_need.clamp(min_orig, cap_orig);
    if orig_need > orig_box_h && trans_need < avail_boxes - orig_box_h {
        let spare = (avail_boxes - orig_box_h - trans_need.max(min_trans)).max(0);
        orig_box_h = (orig_box_h + spare).min(orig_need).min(avail_boxes - min_trans);
    }
    let trans_box_h = (avail_boxes - orig_box_h).max(min_trans);

    let orig_label_y = header_h + sc(12);
    let orig_box = RECT {
        left: pad,
        top: orig_label_y + label_h + sc(6),
        right: pad + content_w,
        bottom: orig_label_y + label_h + sc(6) + orig_box_h,
    };
    let trans_label_y = orig_box.bottom + sc(12);
    let trans_box = RECT {
        left: pad,
        top: trans_label_y + label_h + sc(6),
        right: pad + content_w,
        bottom: trans_label_y + label_h + sc(6) + trans_box_h,
    };

    if let Some(app) = APP.lock().unwrap().as_mut() {
        app.popup_header_h = header_h;
        app.popup_orig_label_y = orig_label_y;
        app.popup_trans_label_y = trans_label_y;
        app.popup_orig_box = orig_box;
        app.popup_trans_box = trans_box;
    }

    unsafe {
        let place = |ctrl: HWND, cx: i32, cy: i32, cw: i32, ch: i32| {
            if !ctrl.is_invalid() {
                let _ = MoveWindow(ctrl, cx, cy, cw.max(10), ch.max(10), true);
            }
        };
        let edit_w = (content_w - box_inset_x * 2).max(sc(80));
        let edit_orig_h = (orig_box_h - box_inset_y * 2).max(sc(22));
        let edit_trans_h = (trans_box_h - box_inset_y * 2).max(sc(24));
        place(
            edit_orig,
            orig_box.left + box_inset_x,
            orig_box.top + box_inset_y,
            edit_w,
            edit_orig_h,
        );
        place(
            edit_trans,
            trans_box.left + box_inset_x,
            trans_box.top + box_inset_y,
            edit_w,
            edit_trans_h,
        );

        let btn_y = trans_box.bottom + sc(14);
        let gap = sc(16);
        let btn_w = (content_w - gap) / 2;
        place(btn_trans, pad, btn_y, btn_w, btn_h);
        place(btn_orig, pad + btn_w + gap, btn_y, content_w - gap - btn_w, btn_h);
        let _ = ShowWindow(btn_close, SW_HIDE);

        if !font_orig.is_invalid() {
            popup_update_edit_scrollbar(
                edit_orig,
                &orig_display,
                font_orig,
                edit_w,
                edit_orig_h,
                dpi,
                reset_scroll,
            );
        }
        if !font_trans.is_invalid() {
            popup_update_edit_scrollbar(
                edit_trans,
                &trans_display,
                font_trans,
                edit_w,
                edit_trans_h,
                dpi,
                reset_scroll,
            );
        }
        popup_sync_rgn(hwnd, win_w, win_h, dpi);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn create_popup_controls(popup: HWND) {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let mk = |class: PCWSTR, text: &str, style: WINDOW_STYLE, id: usize| -> HWND {
            let wide_text = wide(text);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(wide_text.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                popup,
                HMENU(id as *mut core::ffi::c_void),
                instance,
                None,
            )
            .unwrap_or_default()
        };
        let edit_style = WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_WANTRETURN) as u32)
            | WS_TABSTOP
            | WS_VSCROLL;
        let edit_orig = mk(w!("EDIT"), "", edit_style, 211);
        let edit_trans = mk(w!("EDIT"), "", edit_style, 212);
        let btn_style = WINDOW_STYLE(BS_OWNERDRAW as u32) | WS_TABSTOP;
        let btn_trans = mk(w!("BUTTON"), "复制译文", btn_style, POPUP_BTN_COPY_TRANS);
        let btn_orig = mk(w!("BUTTON"), "复制原文", btn_style, POPUP_BTN_COPY_ORIG);
        let btn_close = mk(w!("BUTTON"), "关闭", btn_style, POPUP_BTN_CLOSE);
        for edit in [edit_orig, edit_trans] {
            if !edit.is_invalid() {
                let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, popup_edit_proc as *const () as isize);
                if old != 0 {
                    POPUP_EDIT_OLD_PROC.store(old, Ordering::Relaxed);
                }
            }
        }
        for btn in [btn_trans, btn_orig, btn_close] {
            if !btn.is_invalid() {
                let old = SetWindowLongPtrW(btn, GWLP_WNDPROC, popup_btn_proc as *const () as isize);
                if old != 0 {
                    POPUP_BTN_OLD_PROC.store(old, Ordering::Relaxed);
                }
            }
        }
        if let Some(app) = APP.lock().unwrap().as_mut() {
            app.popup_edit_orig = edit_orig;
            app.popup_edit_trans = edit_trans;
            app.popup_btn_trans = btn_trans;
            app.popup_btn_orig = btn_orig;
            app.popup_btn_close = btn_close;
        }
    }
}

/// Show (or reuse) the translation popup near the selection rect.
/// UI thread only. `loading` shows a translating state with copy
/// buttons disabled; `error` shows the reason in the translated pane.
pub(crate) fn show_translate_popup(
    rect: (i32, i32, i32, i32),
    original: &str,
    translated: &str,
    loading: bool,
    error: Option<&str>,
) {
    unsafe {
        let center = POINT {
            x: rect.0 + rect.2 / 2,
            y: rect.1 + rect.3 / 2,
        };
        let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let dpi = if dpi_x == 0 { 96 } else { dpi_x };
        let sc = |v: i32| popup_scale(dpi, v);

        let existing = APP.lock().unwrap().as_ref().map(|a| a.popup).unwrap_or_default();
        let reused = !existing.is_invalid() && IsWindow(existing).as_bool();
        let popup = if reused {
            existing
        } else {
            let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
            let class = w!("AltShotTranslatePopup");
            let wc = WNDCLASSW {
                style: CS_DROPSHADOW | CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(popup_proc),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: tray_icon(),
                hbrBackground: HBRUSH::default(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let prev_focus = if cfg!(test) {
                HWND::default()
            } else {
                GetForegroundWindow()
            };
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class,
                w!("截图翻译"),
                WS_POPUP | WS_CLIPCHILDREN,
                work.left,
                work.top,
                sc(480),
                sc(320),
                None,
                None,
                instance,
                None,
            )
            .unwrap_or_default();
            if hwnd.is_invalid() {
                log("translate popup create failed");
                return;
            }
            POPUP_UI.with(|u| {
                let mut st = u.borrow_mut();
                st.user_sized = false;
                st.drag = PopupDrag::None;
                st.copied_btn = 0;
                st.wheel_acc = 0;
            });
            popup_apply_frame(hwnd, true);
            if let Some(app) = APP.lock().unwrap().as_mut() {
                app.popup = hwnd;
                app.popup_prev_focus = prev_focus;
            }
            create_popup_controls(hwnd);
            hwnd
        };

        // Fonts + edit background brushes (recreated per show).
        let font_title = make_font(sc(15), 600);
        let font_label = make_font(sc(13), 600);
        let font_orig = make_font(sc(18), 400);
        let font_trans = make_font(sc(20), 600);
        let font_btn = make_font(sc(16), 600);
        let font_meta = make_font(sc(12), 400);
        let brush_orig = CreateSolidBrush(crate::ui::color(crate::ui::PAPER));
        let brush_trans = CreateSolidBrush(crate::ui::color(crate::ui::PAPER));
        let brush_err = CreateSolidBrush(crate::ui::color(crate::ui::PAPER));
        {
            let mut guard = APP.lock().unwrap();
            if let Some(app) = guard.as_mut() {
                for f in app.popup_fonts.drain(..) {
                    let _ = DeleteObject(HGDIOBJ(f as *mut core::ffi::c_void));
                }
                app.popup_fonts = vec![
                    font_title.0 as isize,
                    font_label.0 as isize,
                    font_orig.0 as isize,
                    font_trans.0 as isize,
                    font_btn.0 as isize,
                    font_meta.0 as isize,
                ];
                if app.popup_brush_orig != 0 {
                    let _ = DeleteObject(HGDIOBJ(app.popup_brush_orig as *mut core::ffi::c_void));
                }
                if app.popup_brush_trans != 0 {
                    let _ = DeleteObject(HGDIOBJ(app.popup_brush_trans as *mut core::ffi::c_void));
                }
                app.popup_brush_orig = brush_orig.0 as isize;
                app.popup_brush_trans = brush_trans.0 as isize;
                app.popup_original = original.to_string();
                app.popup_translated = translated.to_string();
                app.popup_loading = loading;
                app.popup_error = error.is_some();
                app.popup_dpi = dpi;
                app.popup_dot_phase = 0;
            }
        }

        let orig_display = if original.is_empty() {
            "正在识别文字，请稍候…"
        } else {
            original
        };
        let trans_display = if loading {
            if original.is_empty() {
                "等待文字识别完成…"
            } else {
                "正在翻译，请稍候…"
            }
        } else if let Some(e) = error {
            e
        } else {
            translated
        };

        POPUP_UI.with(|u| {
            let mut st = u.borrow_mut();
            if st.brush_err != 0 {
                let _ = DeleteObject(HGDIOBJ(st.brush_err as *mut core::ffi::c_void));
            }
            st.brush_err = brush_err.0 as isize;
            st.orig_display = orig_display.to_string();
            st.trans_display = trans_display.to_string();
            st.copied_btn = 0;
        });
        let _ = KillTimer(popup, POPUP_TIMER_COPIED);

        let (edit_orig, edit_trans, btn_trans, btn_orig, btn_close) = {
            let guard = APP.lock().unwrap();
            match guard.as_ref() {
                Some(a) => (
                    a.popup_edit_orig,
                    a.popup_edit_trans,
                    a.popup_btn_trans,
                    a.popup_btn_orig,
                    a.popup_btn_close,
                ),
                None => return,
            }
        };
        for (ctrl, font) in [
            (edit_orig, font_orig),
            (edit_trans, font_trans),
            (btn_trans, font_btn),
            (btn_orig, font_btn),
            (btn_close, font_btn),
        ] {
            if !ctrl.is_invalid() {
                SendMessageW(ctrl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
        for edit in [edit_orig, edit_trans] {
            if !edit.is_invalid() {
                let m = 0usize;
                SendMessageW(
                    edit,
                    EM_SETMARGINS,
                    WPARAM(0x0003),
                    LPARAM((m | (m << 16)) as isize),
                );
            }
        }

        set_ctrl_text(edit_orig, orig_display);
        set_ctrl_text(edit_trans, trans_display);
        set_ctrl_text(btn_trans, "复制译文");
        set_ctrl_text(btn_orig, "复制原文");
        let _ = EnableWindow(btn_trans, !loading && error.is_none() && !translated.is_empty());
        let _ = EnableWindow(btn_orig, !original.is_empty());
        if loading {
            SetTimer(popup, POPUP_TIMER_ANIM, 120, None);
        } else {
            let _ = KillTimer(popup, POPUP_TIMER_ANIM);
        }

        let user_sized = POPUP_UI.with(|u| u.borrow().user_sized);
        let (x, y, win_w, win_h) = if reused && user_sized {
            let mut wr = RECT::default();
            let _ = GetWindowRect(popup, &mut wr);
            (
                wr.left,
                wr.top,
                (wr.right - wr.left).max(sc(340)),
                (wr.bottom - wr.top).max(sc(308)),
            )
        } else {
            let work_w = work.right - work.left;
            let work_h = work.bottom - work.top;
            let width = rect.2.clamp(sc(460), sc(600)).min(work_w - sc(16)).max(sc(340));
            let pad = sc(28);
            let content_w = width - pad * 2;
            let header_h = sc(36);
            let label_h = sc(20);
            let box_inset_x = 0;
            let box_inset_y = sc(6);
            let text_w = content_w - box_inset_x * 2 - sc(22);
            let orig_text_h = measure_text_height(orig_display, font_orig, text_w);
            let trans_text_h = measure_text_height(trans_display, font_trans, text_w);
            let mut orig_box_h = (orig_text_h + box_inset_y * 2 + sc(4)).clamp(sc(48), sc(150));
            let mut trans_box_h = (trans_text_h + box_inset_y * 2 + sc(4)).clamp(sc(64), sc(340));
            let btn_h = sc(44);
            let total = |ob: i32, tb: i32| {
                header_h
                    + sc(12)
                    + label_h
                    + sc(6)
                    + ob
                    + sc(12)
                    + label_h
                    + sc(6)
                    + tb
                    + sc(14)
                    + btn_h
                    + sc(24)
            };
            let max_h = (work_h * 76 / 100).max(sc(308));
            if total(orig_box_h, trans_box_h) > max_h {
                let over = total(orig_box_h, trans_box_h) - max_h;
                let cut = over.min((trans_box_h - sc(64)).max(0));
                trans_box_h -= cut;
                let over2 = total(orig_box_h, trans_box_h) - max_h;
                if over2 > 0 {
                    orig_box_h = (orig_box_h - over2).max(sc(46));
                }
            }
            let wh = total(orig_box_h, trans_box_h);
            let mut px = rect
                .0
                .clamp(work.left + sc(8), (work.right - width - sc(8)).max(work.left));
            let mut py = rect.1 + rect.3 + sc(10);
            if py + wh > work.bottom - sc(8) {
                py = rect.1 - wh - sc(10);
            }
            py = py.clamp(work.top + sc(8), (work.bottom - wh - sc(8)).max(work.top));
            px = px.clamp(work.left, (work.right - width).max(work.left));
            (px, py, width, wh)
        };

        let _ = SetWindowPos(
            popup,
            HWND_TOPMOST,
            x,
            y,
            win_w,
            win_h,
            if cfg!(test) {
                SWP_NOACTIVATE
            } else {
                SWP_SHOWWINDOW
            },
        );
        popup_layout_controls(popup, win_w, win_h, true);
        if cfg!(test) {
            return;
        }
        let _ = ShowWindow(popup, SW_SHOW);
        let _ = SetForegroundWindow(popup);
        if !edit_trans.is_invalid() {
            let _ = SetFocus(edit_trans);
            SendMessageW(edit_trans, EM_SETSEL, WPARAM(0), LPARAM(0));
            let _ = HideCaret(edit_trans);
        }
        log(&format!(
            "translate popup shown {}x{} at {},{} loading={} error={}",
            win_w,
            win_h,
            x,
            y,
            loading,
            error.is_some()
        ));
    }
}

fn close_translate_popup() {
    let (popup, prev_focus) = {
        let mut guard = APP.lock().unwrap();
        match guard.as_mut() {
            Some(app) => {
                let p = app.popup;
                let f = app.popup_prev_focus;
                app.popup = HWND::default();
                app.popup_prev_focus = HWND::default();
                app.popup_loading = false;
                for font in app.popup_fonts.drain(..) {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(font as *mut core::ffi::c_void));
                    }
                }
                if app.popup_brush_orig != 0 {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(app.popup_brush_orig as *mut core::ffi::c_void));
                    }
                    app.popup_brush_orig = 0;
                }
                if app.popup_brush_trans != 0 {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(app.popup_brush_trans as *mut core::ffi::c_void));
                    }
                    app.popup_brush_trans = 0;
                }
                (p, f)
            }
            None => (HWND::default(), HWND::default()),
        }
    };
    POPUP_UI.with(|u| {
        let mut st = u.borrow_mut();
        if st.brush_err != 0 {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(st.brush_err as *mut core::ffi::c_void));
            }
            st.brush_err = 0;
        }
        st.drag = PopupDrag::None;
        st.user_sized = false;
        st.copied_btn = 0;
        st.wheel_acc = 0;
    });
    unsafe {
        if !popup.is_invalid() && IsWindow(popup).as_bool() {
            let _ = KillTimer(popup, POPUP_TIMER_ANIM);
            let _ = KillTimer(popup, POPUP_TIMER_COPIED);
            let _ = DestroyWindow(popup);
        }
        if !prev_focus.is_invalid() && IsWindow(prev_focus).as_bool() {
            let _ = SetForegroundWindow(prev_focus);
        }
    }
    log("translate popup closed");
}

/// Smoothly scroll a popup edit by mouse-wheel delta (supports high-res touchpads).
fn popup_wheel_scroll(edit: HWND, wp: WPARAM) {
    unsafe {
        let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
        if delta == 0 || edit.is_invalid() {
            return;
        }
        let lines = POPUP_UI.with(|u| {
            let mut st = u.borrow_mut();
            if st.wheel_acc.signum() != 0 && st.wheel_acc.signum() != delta.signum() {
                st.wheel_acc = 0;
            }
            st.wheel_acc += delta;
            let step = 40;
            let n = st.wheel_acc / step;
            st.wheel_acc -= n * step;
            n.clamp(-12, 12)
        });
        if lines != 0 {
            SendMessageW(edit, EM_LINESCROLL, WPARAM(0), LPARAM(-lines as isize));
        }
    }
}

extern "system" fn popup_edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_MOUSEWHEEL {
            popup_wheel_scroll(hwnd, wp);
            return LRESULT(0);
        }
        if msg == WM_KEYDOWN && wp.0 == VK_ESCAPE.0 as usize {
            close_translate_popup();
            return LRESULT(0);
        }
        if msg == WM_KEYDOWN && wp.0 == 0x41 && GetKeyState(VK_CONTROL.0 as i32) < 0 {
            SendMessageW(hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));
            return LRESULT(0);
        }
        let old = POPUP_EDIT_OLD_PROC.load(Ordering::Relaxed);
        if old != 0 {
            let proc: WNDPROC = std::mem::transmute(old);
            return CallWindowProcW(proc, hwnd, msg, wp, lp);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

extern "system" fn popup_btn_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SETCURSOR => {
                if IsWindowEnabled(hwnd).as_bool() {
                    if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
            }
            WM_MOUSEMOVE => {
                let id = GetDlgCtrlID(hwnd) as usize;
                let changed = {
                    let mut guard = APP.lock().unwrap();
                    match guard.as_mut() {
                        Some(app) if app.popup_hover_btn != id => {
                            app.popup_hover_btn = id;
                            true
                        }
                        _ => false,
                    }
                };
                if changed {
                    let _ = InvalidateRect(hwnd, None, false);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            WM_MOUSELEAVE => {
                if let Some(app) = APP.lock().unwrap().as_mut() {
                    app.popup_hover_btn = 0;
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
                close_translate_popup();
                return LRESULT(0);
            }
            _ => {}
        }
        let old = POPUP_BTN_OLD_PROC.load(Ordering::Relaxed);
        if old != 0 {
            let proc: WNDPROC = std::mem::transmute(old);
            return CallWindowProcW(proc, hwnd, msg, wp, lp);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn popup_close_rect(client_w: i32, header_h: i32, dpi: u32) -> RECT {
    let sc = |v: i32| popup_scale(dpi, v);
    let size = sc(26);
    let top_bar = sc(10);
    let top = top_bar + (header_h - top_bar - size) / 2;
    RECT {
        left: client_w - sc(12) - size,
        top,
        right: client_w - sc(12),
        bottom: top + size,
    }
}

fn popup_resize_edges(pt: POINT, client: &RECT, dpi: u32) -> (i8, i8) {
    let sc = |v: i32| popup_scale(dpi, v);
    let edge = sc(7);
    let corner = sc(16);
    // Corner priority for easy diagonal grabbing (especially bottom-right grip).
    let near_l = pt.x < edge;
    let near_r = pt.x >= client.right - edge;
    let near_t = pt.y < edge;
    let near_b = pt.y >= client.bottom - edge;
    if pt.x >= client.right - corner && pt.y >= client.bottom - corner {
        return (1, 1);
    }
    if pt.x < corner && pt.y < corner && (near_l || near_t) {
        return (-1, -1);
    }
    if pt.x >= client.right - corner && pt.y < corner && (near_r || near_t) {
        return (1, -1);
    }
    if pt.x < corner && pt.y >= client.bottom - corner && (near_l || near_b) {
        return (-1, 1);
    }
    let ex = if near_l {
        -1
    } else if near_r {
        1
    } else {
        0
    };
    let ey = if near_t {
        -1
    } else if near_b {
        1
    } else {
        0
    };
    (ex, ey)
}

unsafe fn popup_edge_cursor(ex: i8, ey: i8) -> PCWSTR {
    match (ex, ey) {
        (-1, -1) | (1, 1) => IDC_SIZENWSE,
        (1, -1) | (-1, 1) => IDC_SIZENESW,
        (-1, 0) | (1, 0) => IDC_SIZEWE,
        (0, -1) | (0, 1) => IDC_SIZENS,
        _ => IDC_ARROW,
    }
}

fn popup_trigger_copied(hwnd: HWND, btn_id: usize) {
    let (btn_trans, btn_orig) = {
        let guard = APP.lock().unwrap();
        guard
            .as_ref()
            .map(|a| (a.popup_btn_trans, a.popup_btn_orig))
            .unwrap_or_default()
    };
    POPUP_UI.with(|u| u.borrow_mut().copied_btn = btn_id);
    if btn_id == POPUP_BTN_COPY_TRANS {
        set_ctrl_text(btn_trans, "已复制 ✓");
        set_ctrl_text(btn_orig, "复制原文");
    } else if btn_id == POPUP_BTN_COPY_ORIG {
        set_ctrl_text(btn_orig, "已复制 ✓");
        set_ctrl_text(btn_trans, "复制译文");
    }
    unsafe {
        if !btn_trans.is_invalid() {
            let _ = InvalidateRect(btn_trans, None, false);
        }
        if !btn_orig.is_invalid() {
            let _ = InvalidateRect(btn_orig, None, false);
        }
        SetTimer(hwnd, POPUP_TIMER_COPIED, 1200, None);
    }
}

fn paint_translate_popup(hwnd: HWND, dc: HDC) {
    use crate::ui::*;
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (dpi, header, oy, ty, orig, trans, loading, error, hover, phase, has_text, to_en) = {
            let g = APP.lock().unwrap();
            let Some(a) = g.as_ref() else { return };
            (
                a.popup_dpi,
                a.popup_header_h,
                a.popup_orig_label_y,
                a.popup_trans_label_y,
                a.popup_orig_box,
                a.popup_trans_box,
                a.popup_loading,
                a.popup_error,
                a.popup_hover_close,
                a.popup_dot_phase,
                !a.popup_original.is_empty(),
                crate::to_english(&a.popup_original),
            )
        };
        let sc = |n| popup_scale(dpi, n);
        let close = popup_close_rect(rc.right, header, dpi);
        surface(dc, rc, PAPER, |c| {
            let x = (close.left + close.right) / 2;
            let y = (close.top + close.bottom) / 2;
            let d = sc(5);
            c.round(close, sc(15), if hover { 0xd4d4da } else { 0xe3e3e8 });
            for sign in [-1, 1] {
                c.line((x - d, y - sign * d), (x + d, y + sign * d), 1.7, 0x74747b);
            }
            if loading {
                for i in 0..3 {
                    let r = if (phase / 2) % 3 == i { sc(3) } else { sc(2) };
                    let cx = orig.left + sc(6 + i as i32 * 10);
                    c.round(rect(cx - r, y - r, 2 * r, 2 * r), r, SECONDARY);
                }
                c.text(
                    if has_text { "翻译中" } else { "识别中" },
                    rect(orig.left + sc(38), 0, sc(100), header + sc(10)),
                    sc(12),
                    400,
                    SECONDARY,
                    false,
                );
            }
            c.text(
                "原文",
                rect(orig.left, oy, sc(120), sc(20)),
                sc(15),
                400,
                SECONDARY,
                false,
            );
            c.round(
                rect(orig.left, orig.bottom, orig.right - orig.left, 1),
                0,
                0xd8d8de,
            );
            let title = if error {
                "翻译异常"
            } else if !has_text {
                "译文"
            } else if to_en {
                "English"
            } else {
                "简体中文"
            };
            c.text(
                title,
                rect(trans.left, ty, sc(150), sc(20)),
                sc(15),
                400,
                if error { RED } else { SECONDARY },
                false,
            );
        });
    }
}
fn draw_popup_button(dis: &DRAWITEMSTRUCT) {
    use crate::ui::*;
    unsafe {
        let id = dis.CtlID as usize;
        let (hover, dpi) = {
            let g = APP.lock().unwrap();
            let Some(a) = g.as_ref() else { return };
            (a.popup_hover_btn == id, a.popup_dpi)
        };
        let copied = POPUP_UI.with(|s| s.borrow().copied_btn == id);
        let disabled = dis.itemState.0 & ODS_DISABLED.0 != 0;
        let down = dis.itemState.0 & ODS_SELECTED.0 != 0;
        let main = id == POPUP_BTN_COPY_TRANS || copied;
        let bg = if disabled {
            SOFT
        } else if main {
            if down {
                0x000000
            } else if hover {
                0x38383d
            } else {
                INK
            }
        } else if down {
            0xceced2
        } else if hover {
            0xd8d8de
        } else {
            0xe2e2e7
        };
        let fg = if disabled {
            0x9999a1
        } else if main {
            WHITE
        } else {
            INK
        };
        let mut buf = [0u16; 64];
        let n = GetWindowTextW(dis.hwndItem, &mut buf);
        let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        surface(dis.hDC, dis.rcItem, PAPER, |c| {
            let mut r = dis.rcItem;
            if down {
                let _ = InflateRect(&mut r, -2, -2);
            }
            c.button(&text, r, popup_scale(dpi, 16), bg, fg);
        });
    }
}

extern "system" fn popup_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let mem = CreateCompatibleDC(dc);
                let bmp = CreateCompatibleBitmap(dc, client.right.max(1), client.bottom.max(1));
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                paint_translate_popup(hwnd, mem);
                let _ = BitBlt(dc, 0, 0, client.right, client.bottom, mem, 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_ACTIVATE => {
                let active = (wp.0 & 0xFFFF) != 0;
                popup_apply_frame(hwnd, active);
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_DRAWITEM => {
                let dis = &*(lp.0 as *const DRAWITEMSTRUCT);
                draw_popup_button(dis);
                LRESULT(1)
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                    let drag = POPUP_UI.with(|u| u.borrow().drag);
                    let cur_id = match drag {
                        PopupDrag::Resize { ex, ey, .. } => popup_edge_cursor(ex, ey),
                        PopupDrag::Move { .. } => IDC_SIZEALL,
                        PopupDrag::None => {
                            let mut pt = POINT::default();
                            let _ = GetCursorPos(&mut pt);
                            let _ = ScreenToClient(hwnd, &mut pt);
                            let (header_h, dpi) = {
                                let guard = APP.lock().unwrap();
                                guard
                                    .as_ref()
                                    .map(|a| (a.popup_header_h, a.popup_dpi))
                                    .unwrap_or((46, 96))
                            };
                            let mut client = RECT::default();
                            let _ = GetClientRect(hwnd, &mut client);
                            let close_rect = popup_close_rect(client.right, header_h, dpi);
                            let (ex, ey) = popup_resize_edges(pt, &client, dpi);
                            if pt.x >= close_rect.left
                                && pt.x < close_rect.right
                                && pt.y >= close_rect.top
                                && pt.y < close_rect.bottom
                            {
                                IDC_HAND
                            } else if ex != 0 || ey != 0 {
                                popup_edge_cursor(ex, ey)
                            } else {
                                IDC_ARROW
                            }
                        }
                    };
                    if let Ok(cur) = LoadCursorW(None, cur_id) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_LBUTTONDOWN => {
                let pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let (header_h, dpi) = {
                    let guard = APP.lock().unwrap();
                    guard
                        .as_ref()
                        .map(|a| (a.popup_header_h, a.popup_dpi))
                        .unwrap_or((46, 96))
                };
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let close_rect = popup_close_rect(client.right, header_h, dpi);
                if pt.x >= close_rect.left
                    && pt.x < close_rect.right
                    && pt.y >= close_rect.top
                    && pt.y < close_rect.bottom
                {
                    close_translate_popup();
                    return LRESULT(0);
                }
                let mut scr = POINT::default();
                let _ = GetCursorPos(&mut scr);
                let mut wr = RECT::default();
                let _ = GetWindowRect(hwnd, &mut wr);
                let (ex, ey) = popup_resize_edges(pt, &client, dpi);
                let mode = if ex != 0 || ey != 0 {
                    PopupDrag::Resize {
                        ex,
                        ey,
                        start: scr,
                        rect: wr,
                    }
                } else {
                    PopupDrag::Move { start: scr, rect: wr }
                };
                POPUP_UI.with(|u| u.borrow_mut().drag = mode);
                SetCapture(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                // Double-click the header to toggle an expanded reading size.
                let pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let (header_h, dpi) = {
                    let guard = APP.lock().unwrap();
                    guard
                        .as_ref()
                        .map(|a| (a.popup_header_h, a.popup_dpi))
                        .unwrap_or((46, 96))
                };
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let close_rect = popup_close_rect(client.right, header_h, dpi);
                if pt.y < header_h && !(pt.x >= close_rect.left && pt.x < close_rect.right) {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(mon, &mut mi).as_bool() {
                        let work = mi.rcWork;
                        let sc = |v: i32| popup_scale(dpi, v);
                        let cur_w = wr.right - wr.left;
                        let cur_h = wr.bottom - wr.top;
                        let big_w = ((work.right - work.left) * 58 / 100).clamp(sc(620), sc(860));
                        let big_h = ((work.bottom - work.top) * 72 / 100).clamp(sc(460), sc(760));
                        let (nw, nh) = if cur_w < big_w - sc(40) || cur_h < big_h - sc(40) {
                            (big_w, big_h)
                        } else {
                            (sc(500), sc(360))
                        };
                        let nx = wr
                            .left
                            .clamp(work.left + sc(8), (work.right - nw - sc(8)).max(work.left));
                        let ny = wr
                            .top
                            .clamp(work.top + sc(8), (work.bottom - nh - sc(8)).max(work.top));
                        POPUP_UI.with(|u| u.borrow_mut().user_sized = true);
                        let _ = SetWindowPos(
                            hwnd,
                            HWND::default(),
                            nx,
                            ny,
                            nw,
                            nh,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        popup_layout_controls(hwnd, nw, nh, false);
                    }
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let drag = POPUP_UI.with(|u| u.borrow().drag);
                match drag {
                    PopupDrag::Move { start, rect } => {
                        let mut now = POINT::default();
                        let _ = GetCursorPos(&mut now);
                        let _ = SetWindowPos(
                            hwnd,
                            HWND::default(),
                            rect.left + now.x - start.x,
                            rect.top + now.y - start.y,
                            0,
                            0,
                            SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                        return LRESULT(0);
                    }
                    PopupDrag::Resize { ex, ey, start, rect } => {
                        let mut now = POINT::default();
                        let _ = GetCursorPos(&mut now);
                        let dpi = APP.lock().unwrap().as_ref().map(|a| a.popup_dpi).unwrap_or(96);
                        let sc = |v: i32| popup_scale(dpi, v);
                        let min_w = sc(340);
                        let min_h = sc(308);
                        let dx = now.x - start.x;
                        let dy = now.y - start.y;
                        let (mut l, mut t, mut r, mut b) = (rect.left, rect.top, rect.right, rect.bottom);
                        if ex < 0 {
                            l = (rect.left + dx).min(rect.right - min_w);
                        } else if ex > 0 {
                            r = (rect.right + dx).max(rect.left + min_w);
                        }
                        if ey < 0 {
                            t = (rect.top + dy).min(rect.bottom - min_h);
                        } else if ey > 0 {
                            b = (rect.bottom + dy).max(rect.top + min_h);
                        }
                        let nw = r - l;
                        let nh = b - t;
                        POPUP_UI.with(|u| u.borrow_mut().user_sized = true);
                        let _ =
                            SetWindowPos(hwnd, HWND::default(), l, t, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE);
                        popup_layout_controls(hwnd, nw, nh, false);
                        return LRESULT(0);
                    }
                    PopupDrag::None => {}
                }

                let pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let (header_h, dpi) = {
                    let guard = APP.lock().unwrap();
                    guard
                        .as_ref()
                        .map(|a| (a.popup_header_h, a.popup_dpi))
                        .unwrap_or((46, 96))
                };
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let close_rect = popup_close_rect(client.right, header_h, dpi);
                let hover = pt.x >= close_rect.left
                    && pt.x < close_rect.right
                    && pt.y >= close_rect.top
                    && pt.y < close_rect.bottom;
                let changed = {
                    let mut guard = APP.lock().unwrap();
                    match guard.as_mut() {
                        Some(app) if app.popup_hover_close != hover => {
                            app.popup_hover_close = hover;
                            true
                        }
                        _ => false,
                    }
                };
                if changed {
                    let _ = InvalidateRect(hwnd, None, false);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                POPUP_UI.with(|u| u.borrow_mut().drag = PopupDrag::None);
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                POPUP_UI.with(|u| u.borrow_mut().drag = PopupDrag::None);
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                if let Some(app) = APP.lock().unwrap().as_mut() {
                    app.popup_hover_close = false;
                }
                let _ = InvalidateRect(hwnd, None, false);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT {
                    x: (lp.0 & 0xFFFF) as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                let (edit_orig, edit_trans, orig_box, trans_box) = {
                    let guard = APP.lock().unwrap();
                    guard
                        .as_ref()
                        .map(|a| {
                            (
                                a.popup_edit_orig,
                                a.popup_edit_trans,
                                a.popup_orig_box,
                                a.popup_trans_box,
                            )
                        })
                        .unwrap_or_default()
                };
                let in_orig = pt.x >= orig_box.left
                    && pt.x < orig_box.right
                    && pt.y >= orig_box.top
                    && pt.y < orig_box.bottom;
                let in_trans = pt.x >= trans_box.left
                    && pt.x < trans_box.right
                    && pt.y >= trans_box.top
                    && pt.y < trans_box.bottom;
                if in_orig {
                    popup_wheel_scroll(edit_orig, wp);
                } else if in_trans || pt.y >= trans_box.top {
                    popup_wheel_scroll(edit_trans, wp);
                } else {
                    popup_wheel_scroll(edit_orig, wp);
                }
                LRESULT(0)
            }
            WM_TIMER => {
                if wp.0 == POPUP_TIMER_ANIM {
                    let (loading, header_h) = {
                        let mut guard = APP.lock().unwrap();
                        match guard.as_mut() {
                            Some(a) => {
                                if a.popup_loading {
                                    a.popup_dot_phase = a.popup_dot_phase.wrapping_add(1);
                                }
                                (a.popup_loading, a.popup_header_h)
                            }
                            None => (false, 46),
                        }
                    };
                    if loading {
                        let mut client = RECT::default();
                        let _ = GetClientRect(hwnd, &mut client);
                        let hdr = RECT {
                            left: 0,
                            top: 0,
                            right: client.right,
                            bottom: header_h,
                        };
                        let _ = InvalidateRect(hwnd, Some(&hdr), false);
                    } else {
                        let _ = KillTimer(hwnd, POPUP_TIMER_ANIM);
                    }
                } else if wp.0 == POPUP_TIMER_COPIED {
                    let _ = KillTimer(hwnd, POPUP_TIMER_COPIED);
                    POPUP_UI.with(|u| u.borrow_mut().copied_btn = 0);
                    let (btn_trans, btn_orig) = {
                        let guard = APP.lock().unwrap();
                        guard
                            .as_ref()
                            .map(|a| (a.popup_btn_trans, a.popup_btn_orig))
                            .unwrap_or_default()
                    };
                    set_ctrl_text(btn_trans, "复制译文");
                    set_ctrl_text(btn_orig, "复制原文");
                    if !btn_trans.is_invalid() {
                        let _ = InvalidateRect(btn_trans, None, false);
                    }
                    if !btn_orig.is_invalid() {
                        let _ = InvalidateRect(btn_orig, None, false);
                    }
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                match wp.0 & 0xFFFF {
                    POPUP_BTN_COPY_TRANS => {
                        let text = APP
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|a| a.popup_translated.clone())
                            .unwrap_or_default();
                        if !text.is_empty() {
                            set_clipboard_text(&text);
                            popup_trigger_copied(hwnd, POPUP_BTN_COPY_TRANS);
                        }
                    }
                    POPUP_BTN_COPY_ORIG => {
                        let text = APP
                            .lock()
                            .unwrap()
                            .as_ref()
                            .map(|a| a.popup_original.clone())
                            .unwrap_or_default();
                        if !text.is_empty() {
                            set_clipboard_text(&text);
                            popup_trigger_copied(hwnd, POPUP_BTN_COPY_ORIG);
                        }
                    }
                    POPUP_BTN_CLOSE => close_translate_popup(),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
                close_translate_popup();
                LRESULT(0)
            }
            WM_CLOSE => {
                close_translate_popup();
                LRESULT(0)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                let dc = HDC(wp.0 as *mut core::ffi::c_void);
                let ctrl = HWND(lp.0 as *mut core::ffi::c_void);
                let (edit_orig, brush_orig, brush_trans, error) = {
                    let guard = APP.lock().unwrap();
                    guard
                        .as_ref()
                        .map(|a| {
                            (
                                a.popup_edit_orig,
                                a.popup_brush_orig,
                                a.popup_brush_trans,
                                a.popup_error,
                            )
                        })
                        .unwrap_or_default()
                };
                if ctrl == edit_orig {
                    SetBkColor(dc, crate::ui::color(crate::ui::PAPER));
                    SetTextColor(dc, rgb(0x3A, 0x3A, 0x3C));
                    LRESULT(brush_orig)
                } else if error {
                    let brush_err = POPUP_UI.with(|u| u.borrow().brush_err);
                    SetBkColor(dc, crate::ui::color(crate::ui::PAPER));
                    SetTextColor(dc, rgb(0xB9, 0x1C, 0x1C));
                    LRESULT(if brush_err != 0 { brush_err } else { brush_trans })
                } else {
                    SetBkColor(dc, crate::ui::color(crate::ui::PAPER));
                    SetTextColor(dc, rgb(0x1D, 0x1D, 0x1F));
                    LRESULT(brush_trans)
                }
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "optional preview export"]
fn translation_preview() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        crate::init_state(HWND::default());
        let original = "The quick brown fox jumps over the lazy dog.";
        let translated = "敏捷的棕色狐狸跳过了那只懒狗。";
        show_translate_popup((30, 30, 684, 45), original, translated, false, None);
        let (h, orig, trans, bt, bo) = {
            let g = APP.lock().unwrap();
            let a = g.as_ref().unwrap();
            (
                a.popup,
                a.popup_edit_orig,
                a.popup_edit_trans,
                a.popup_btn_trans,
                a.popup_btn_orig,
            )
        };
        assert!(!h.is_invalid());
        let mut r = RECT::default();
        let _ = GetClientRect(h, &mut r);
        crate::ui::export("translate.png", r.right, r.bottom, 0, |dc| {
            paint_translate_popup(h, dc);
            for ctrl in [orig, trans, bt, bo] {
                let mut rc = RECT::default();
                let _ = GetWindowRect(ctrl, &mut rc);
                let mut pt = POINT {
                    x: rc.left,
                    y: rc.top,
                };
                let _ = ScreenToClient(h, &mut pt);
                let saved = SaveDC(dc);
                let _ = SetViewportOrgEx(dc, pt.x, pt.y, None);
                let _ = IntersectClipRect(dc, 0, 0, rc.right - rc.left, rc.bottom - rc.top);
                SendMessageW(ctrl, WM_PRINT, WPARAM(dc.0 as usize), LPARAM(12));
                let _ = RestoreDC(dc, saved);
            }
        });
        show_translate_popup((30, 30, 684, 45), original, &translated.repeat(180), false, None);
        assert!(SendMessageW(trans, EM_GETLINECOUNT, WPARAM(0), LPARAM(0)).0 > 10);
        SendMessageW(trans, EM_LINESCROLL, WPARAM(0), LPARAM(6));
        assert!(SendMessageW(trans, EM_GETFIRSTVISIBLELINE, WPARAM(0), LPARAM(0)).0 > 0);
        close_translate_popup();
        *APP.lock().unwrap() = None;
    }
}
