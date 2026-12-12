// All coordinates are physical pixels. The DC target always runs at 96 DPI:
// callers resolve monitor scaling exactly once. No bitmap resampling.
use std::{cell::RefCell, collections::HashMap};
use windows::{
    core::w,
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Gdi::*,
        },
    },
};
pub const INK: u32 = 0x19191c;
pub const SECONDARY: u32 = 0x68686f;
pub const PAPER: u32 = 0xf6f6f8;
pub const WHITE: u32 = 0xffffff;
pub const SOFT: u32 = 0xe8e8ed;
pub const RULE: u32 = 0xdedee3;
pub const RED: u32 = 0xd52f32;
pub fn color(v: u32) -> COLORREF {
    COLORREF(v.swap_bytes() >> 8)
}
pub fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
fn rgba(c: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((c >> 16) & 255) as f32 / 255.,
        g: ((c >> 8) & 255) as f32 / 255.,
        b: (c & 255) as f32 / 255.,
        a: 1.,
    }
}
fn bounds(r: RECT) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left as f32,
        top: r.top as f32,
        right: r.right as f32,
        bottom: r.bottom as f32,
    }
}
struct Engine {
    rt: ID2D1DCRenderTarget,
    write: IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    formats: RefCell<HashMap<(i32, i32, bool, bool), IDWriteTextFormat>>,
}
thread_local! {static ENGINE:RefCell<Option<Engine>>=const{RefCell::new(None)};}
impl Engine {
    unsafe fn new() -> windows::core::Result<Self> {
        let f: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let write = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let rt = f.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.,
            dpiY: 96.,
            ..Default::default()
        })?;
        let brush = rt.CreateSolidColorBrush(&rgba(INK), None)?;
        Ok(Self {
            rt,
            write,
            brush,
            formats: RefCell::new(HashMap::new()),
        })
    }
    unsafe fn paint(&self, col: u32) -> &ID2D1SolidColorBrush {
        self.brush.SetColor(&rgba(col));
        &self.brush
    }
    unsafe fn format(
        &self,
        size: i32,
        weight: i32,
        center: bool,
        latin: bool,
    ) -> windows::core::Result<IDWriteTextFormat> {
        let key = (size, weight, center, latin);
        let mut cache = self.formats.borrow_mut();
        if let Some(f) = cache.get(&key) {
            return Ok(f.clone());
        }
        let font = if latin {
            w!("Segoe UI")
        } else {
            w!("Microsoft YaHei UI")
        };
        let f = self.write.CreateTextFormat(
            font,
            None,
            DWRITE_FONT_WEIGHT(weight),
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size as f32,
            w!("zh-CN"),
        )?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        if center {
            f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        }
        let ellipsis = self.write.CreateEllipsisTrimmingSign(&f)?;
        f.SetTrimming(
            &DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                ..Default::default()
            },
            &ellipsis,
        )?;
        if cache.len() > 96 {
            cache.clear();
        }
        cache.insert(key, f.clone());
        Ok(f)
    }
}
pub struct Painter<'a> {
    dc: HDC,
    engine: Option<&'a Engine>,
}
impl Painter<'_> {
    pub fn round(&self, r: RECT, radius: i32, c: u32) {
        unsafe {
            if r.right <= r.left || r.bottom <= r.top {
                return;
            }
            let radius = radius
                .max(0)
                .min((r.right - r.left) / 2)
                .min((r.bottom - r.top) / 2);
            if let Some(e) = self.engine {
                if radius == 0 {
                    e.rt.FillRectangle(&bounds(r), e.paint(c));
                } else {
                    e.rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: bounds(r),
                            radiusX: radius as f32,
                            radiusY: radius as f32,
                        },
                        e.paint(c),
                    );
                }
            } else {
                let b = CreateSolidBrush(color(c));
                let old = SelectObject(self.dc, HGDIOBJ(b.0));
                let p = SelectObject(self.dc, GetStockObject(NULL_PEN));
                if radius == 0 {
                    FillRect(self.dc, &r, b);
                } else {
                    let _ = RoundRect(self.dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
                }
                SelectObject(self.dc, p);
                SelectObject(self.dc, old);
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
        }
    }
    pub fn line(&self, a: (i32, i32), b: (i32, i32), width: f32, c: u32) {
        unsafe {
            if let Some(e) = self.engine {
                let point = |(x, y): (i32, i32)| D2D_POINT_2F {
                    x: x as f32 + 0.5,
                    y: y as f32 + 0.5,
                };
                e.rt.DrawLine(point(a), point(b), e.paint(c), width, None);
            } else {
                let pen = CreatePen(PS_SOLID, width.round() as i32, color(c));
                let old = SelectObject(self.dc, HGDIOBJ(pen.0));
                let _ = MoveToEx(self.dc, a.0, a.1, None);
                let _ = LineTo(self.dc, b.0, b.1);
                SelectObject(self.dc, old);
                let _ = DeleteObject(HGDIOBJ(pen.0));
            }
        }
    }
    pub fn text(&self, text: &str, mut r: RECT, size: i32, weight: i32, c: u32, center: bool) {
        unsafe {
            let mut t: Vec<u16> = text.encode_utf16().collect();
            if let Some(e) = self.engine {
                if let Ok(f) = e.format(size, weight, center, text.is_ascii()) {
                    e.rt.DrawText(
                        &t,
                        &f,
                        &bounds(r),
                        e.paint(c),
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            } else {
                let font = crate::translate_ui::make_font(size, weight);
                let old = SelectObject(self.dc, HGDIOBJ(font.0));
                SetBkMode(self.dc, TRANSPARENT);
                SetTextColor(self.dc, color(c));
                DrawTextW(
                    self.dc,
                    &mut t,
                    &mut r,
                    DT_SINGLELINE
                        | DT_VCENTER
                        | DT_END_ELLIPSIS
                        | DT_NOPREFIX
                        | if center { DT_CENTER } else { DT_LEFT },
                );
                SelectObject(self.dc, old);
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
    pub fn button(&self, text: &str, r: RECT, size: i32, bg: u32, fg: u32) {
        self.round(r, (r.bottom - r.top) / 2, bg);
        self.text(text, r, size, 600, fg, true);
    }
}
// Bind a local DC so preview viewport offsets and clipped child windows behave identically.
pub unsafe fn surface(dc: HDC, r: RECT, bg: u32, draw: impl Fn(&Painter)) -> bool {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w < 1 || h < 1 {
        return false;
    }
    let mem = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, w, h);
    let old = SelectObject(mem, HGDIOBJ(bmp.0));
    let local = rect(0, 0, w, h);
    let ok = ENGINE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Engine::new().ok();
        }
        let Some(e) = slot.as_ref() else { return false };
        if e.rt.BindDC(mem, &local).is_err() {
            *slot = None;
            return false;
        }
        e.rt.BeginDraw();
        e.rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        e.rt.Clear(Some(&rgba(bg)));
        draw(&Painter {
            dc: mem,
            engine: Some(e),
        });
        if e.rt.EndDraw(None, None).is_err() {
            *slot = None;
            return false;
        }
        true
    });
    if !ok {
        let fallback = Painter {
            dc: mem,
            engine: None,
        };
        fallback.round(local, 0, bg);
        draw(&fallback);
    }
    let _ = BitBlt(dc, r.left, r.top, w, h, mem, 0, 0, SRCCOPY);
    SelectObject(mem, old);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(mem);
    ok
}

// Apply coverage only at the outside of a floating panel. The inner text and
// hairlines remain at native resolution, without scaling or colour keys.
pub unsafe fn panel(
    w: i32,
    h: i32,
    radius: i32,
    paint: impl FnOnce(HDC),
    present: impl FnOnce(HDC, &[u8], BLENDFUNCTION),
) {
    if w < 1 || h < 1 {
        return;
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: 40,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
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
    let mem = CreateCompatibleDC(HDC::default());
    let old = SelectObject(mem, HGDIOBJ(bmp.0));
    paint(mem);
    let _ = GdiFlush();
    let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
    let r = radius.min(w.min(h) / 2);
    for (i, p) in px.chunks_exact_mut(4).enumerate() {
        let x = i as i32 % w;
        let y = i as i32 / w;
        let dx = r - x.min(w - 1 - x);
        let dy = r - y.min(h - 1 - y);
        let a = if dx > 0 && dy > 0 {
            ((r as f32 + 0.5) - (dx as f32 - 0.5).hypot(dy as f32 - 0.5)).clamp(0., 1.)
        } else {
            1.
        };
        if a < 1. {
            for v in &mut p[..3] {
                *v = (*v as f32 * a).round() as u8;
            }
        }
        p[3] = (a * 255.).round() as u8;
    }
    present(
        mem,
        px,
        BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        },
    );
    SelectObject(mem, old);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(mem);
}
pub unsafe fn float(hwnd: HWND, w: i32, h: i32, radius: i32, paint: impl FnOnce(HDC)) {
    panel(w, h, radius, paint, |mem, _, blend| {
        let uploaded = UpdateLayeredWindow(
            hwnd,
            HDC::default(),
            None,
            Some(&SIZE { cx: w, cy: h }),
            mem,
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        debug_assert!(uploaded.is_ok(), "Layered surface upload failed");
    });
}
pub unsafe fn badge(dc: HDC, r: RECT, text: &str, px: i32) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    panel(
        w,
        h,
        h / 2,
        |mem| {
            surface(mem, rect(0, 0, w, h), PAPER, |c| {
                c.text(text, rect(0, 0, w, h), px, 600, INK, true)
            });
        },
        |mem, _, blend| {
            let _ = GdiAlphaBlend(dc, r.left, r.top, w, h, mem, 0, 0, w, h, blend);
        },
    );
}
#[cfg(test)]
pub unsafe fn export(name: &str, w: i32, h: i32, radius: i32, paint: impl FnOnce(HDC)) {
    let out = std::path::PathBuf::from(std::env::var("ALTSHOT_PREVIEWS").unwrap());
    panel(w, h, radius, paint, |_, px, _| {
        let mut data = px.to_vec();
        for p in data.chunks_exact_mut(4) {
            p.swap(0, 2);
            let a = p[3] as u32;
            if a > 0 && a < 255 {
                for v in &mut p[..3] {
                    *v = ((*v as u32 * 255) / a).min(255) as u8;
                }
            }
        }
        image::RgbaImage::from_raw(w as u32, h as u32, data)
            .unwrap()
            .save(out.join(name))
            .unwrap();
    });
}

use windows::Win32::UI::{Controls::*, HiDpi::GetDpiForSystem, WindowsAndMessaging::*};
// Keep the native popup loop (keyboard navigation, check state and dismissal).
// The scope holds the labels until TrackPopupMenu returns.
thread_local! {static MENUS:RefCell<Vec<HashMap<u32,String>>>=const{RefCell::new(Vec::new())};}
pub struct MenuStyle;
impl Drop for MenuStyle {
    fn drop(&mut self) {
        MENUS.with(|m| {
            m.borrow_mut().pop();
        });
    }
}
pub unsafe fn menu_style(menu: HMENU) -> MenuStyle {
    let mut items = HashMap::new();
    for i in 0..GetMenuItemCount(menu) {
        let id = GetMenuItemID(menu, i);
        let mut label = [0u16; 256];
        let n = GetMenuStringW(menu, i as u32, Some(&mut label), MF_BYPOSITION);
        if n <= 0 {
            continue;
        }
        let info = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE,
            fType: MFT_OWNERDRAW,
            ..Default::default()
        };
        if SetMenuItemInfoW(menu, i as u32, true, &info).is_ok() {
            items.insert(id, String::from_utf16_lossy(&label[..n as usize]));
        }
    }
    MENUS.with(|m| m.borrow_mut().push(items));
    MenuStyle
}
pub unsafe fn menu_event(msg: u32, lp: LPARAM) -> bool {
    if lp.0 == 0 {
        return false;
    }
    let dpi = GetDpiForSystem() as i32;
    let sc = |n: i32| (n * dpi + 48) / 96;
    if msg == WM_MEASUREITEM {
        let e = &mut *(lp.0 as *mut MEASUREITEMSTRUCT);
        if e.CtlType != ODT_MENU {
            return false;
        }
        e.itemWidth = sc(290) as u32;
        e.itemHeight = sc(32).min((GetSystemMetrics(SM_CYSCREEN) - 96) / 15).max(22) as u32;
        return true;
    }
    let e = &*(lp.0 as *const DRAWITEMSTRUCT);
    if e.CtlType != ODT_MENU {
        return false;
    }
    let Some(label) = MENUS.with(|m| m.borrow().last()?.get(&e.itemID).cloned()) else {
        return false;
    };
    let (name, key) = label.split_once("  ").unwrap_or((&label, ""));
    let selected = e.itemState.0 & ODS_SELECTED.0 != 0;
    let check = e.itemState.0 & ODS_CHECKED.0 != 0;
    let w = e.rcItem.right - e.rcItem.left;
    let h = e.rcItem.bottom - e.rcItem.top;
    surface(e.hDC, e.rcItem, WHITE, |c| {
        if selected {
            c.round(rect(sc(4), 1, w - sc(8), h - 2), sc(8), SOFT);
        }
        let right = if key.is_empty() { w - sc(12) } else { w - sc(128) };
        c.text(name, rect(sc(27), 0, right - sc(27), h), sc(14), 400, INK, false);
        if check {
            let y = h / 2;
            c.line((sc(10), y), (sc(14), y + sc(4)), 1.7, INK);
            c.line((sc(14), y + sc(4)), (sc(21), y - sc(4)), 1.7, INK);
        }
        if !key.is_empty() {
            c.text(
                key.trim(),
                rect(right, 0, sc(120), h),
                sc(13),
                400,
                SECONDARY,
                true,
            );
        }
    });
    true
}

pub unsafe fn selection(dc: HDC, mut area: RECT) {
    // One pixel each way keeps the edge readable on black and white images.
    for c in [WHITE, INK] {
        let b = CreateSolidBrush(color(c));
        FrameRect(dc, &area, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
        let _ = InflateRect(&mut area, 1, 1);
    }
}

#[cfg(test)]
#[test]
#[ignore = "optional preview export"]
fn native_rendering() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let menu = CreatePopupMenu().unwrap();
        AppendMenuW(menu, MF_STRING, 101, w!("区域截图  Alt+1")).unwrap();
        AppendMenuW(menu, MF_STRING, 102, w!("长截图  Alt+2")).unwrap();
        AppendMenuW(menu, MF_STRING, 103, w!("区域录屏  Alt+3")).unwrap();
        AppendMenuW(menu, MF_CHECKED, 104, w!("录制系统声音")).unwrap();
        let _scope = menu_style(menu);
        let mut size = MEASUREITEMSTRUCT {
            CtlType: ODT_MENU,
            itemID: 101,
            ..Default::default()
        };
        assert!(menu_event(
            WM_MEASUREITEM,
            LPARAM((&mut size as *mut MEASUREITEMSTRUCT) as isize)
        ));
        let (w, h) = (size.itemWidth as i32, size.itemHeight as i32);
        export("menu.png", w, h * 4, 0, |dc| {
            assert!(
                surface(dc, rect(0, 0, w, h * 4), WHITE, |_| {}),
                "Direct2D unavailable"
            );
            for i in 0..4 {
                let e = DRAWITEMSTRUCT {
                    CtlType: ODT_MENU,
                    itemID: i + 101,
                    hDC: dc,
                    rcItem: rect(0, i as i32 * h, w, h),
                    itemState: match i {
                        1 => ODS_SELECTED,
                        3 => ODS_CHECKED,
                        _ => Default::default(),
                    },
                    ..Default::default()
                };
                assert!(menu_event(
                    WM_DRAWITEM,
                    LPARAM((&e as *const DRAWITEMSTRUCT) as isize)
                ));
            }
        });
        DestroyMenu(menu).unwrap();
        panel(
            152,
            60,
            25,
            |dc| {
                surface(dc, rect(0, 0, 152, 60), PAPER, |_| {});
            },
            |_, data, _| {
                assert_eq!(data[3], 0);
                assert_eq!(data[4 * 76 + 3], 255);
                assert!(data.chunks_exact(4).any(|p| p[3] != 0 && p[3] != 255));
            },
        );
    }
}

pub struct GraphicsLifetime;
impl Drop for GraphicsLifetime {
    fn drop(&mut self) {
        ENGINE.with(|slot| drop(slot.take()));
    }
}
