use super::*;
use std::{
    io::Read,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc::{sync_channel, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Clip {
    pub path: PathBuf,
    pub w: i32,
    pub h: i32,
}
thread_local! {
 static LAST:RefCell<Option<Clip>>=const{RefCell::new(None)};
 static PINS:RefCell<HashMap<isize,Player>>=RefCell::new(HashMap::new());
}
pub fn available() -> bool {
    LAST.with(|s| s.borrow().is_some())
}
pub fn saved(clip: Clip, audio_error: bool) {
    let msg = format!(
        "{} · {}",
        if audio_error {
            "声音异常，已保留原片段"
        } else {
            "录屏已保存"
        },
        clip.path.file_name().unwrap_or_default().to_string_lossy()
    );
    LAST.with(|s| *s.borrow_mut() = Some(clip));
    toast(&msg, true);
}
pub fn pin_last() {
    let clip = LAST.with(|s| s.borrow().clone());
    if let Some(c) = clip {
        if !c.path.is_file() {
            show_toast("找不到这次录屏，文件可能已移动");
            return;
        }
        if unsafe { open(c, true) }.is_err() {
            show_toast("视频贴图启动失败，请检查 FFmpeg");
        }
    }
}
pub fn count() -> usize {
    PINS.with(|s| s.borrow().len())
}
pub fn close_all() {
    let keys = PINS.with(|s| s.borrow().keys().copied().collect::<Vec<_>>());
    for k in keys {
        unsafe {
            let _ = DestroyWindow(HWND(k as *mut _));
        }
    }
}
struct Player {
    child: Child,
    frames: Receiver<Vec<u8>>,
    pixels: Vec<u8>,
    w: i32,
    h: i32,
    next: Instant,
    paused: bool,
    drag: Option<(POINT, RECT, bool)>,
    started: Instant,
}
impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
const STEP: Duration = Duration::from_nanos(1_000_000_000 / 30);
fn fit(w: i32, h: i32, mw: i32, mh: i32) -> (i32, i32) {
    let f = (mw as f64 / w as f64).min(mh as f64 / h as f64);
    (
        ((w as f64 * f).round() as i32).max(1),
        ((h as f64 * f).round() as i32).max(1),
    )
}
impl Player {
    fn start(clip: Clip) -> Result<Self, ()> {
        let exe = crate::ffmpeg_path().ok_or(())?;
        let (w, h) = fit(clip.w, clip.h, 1280.min(clip.w), 900.min(clip.h));
        let mut child = Command::new(exe)
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-stream_loop",
                "-1",
                "-threads",
                "2",
                "-i",
            ])
            .arg(clip.path)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &format!("fps=30,scale={w}:{h}:flags=bilinear"),
                "-pix_fmt",
                "bgra",
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ())?;
        let mut stdout = child.stdout.take().unwrap();
        // Back pressure stops decoding while paused and caps memory for long clips.
        let (tx, frames) = sync_channel(2);
        if std::thread::Builder::new()
            .name("video-pin".into())
            .spawn(move || loop {
                let mut data = vec![0u8; (w * h * 4) as usize];
                if stdout.read_exact(&mut data).is_err() || tx.send(data).is_err() {
                    break;
                }
            })
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(());
        }
        Ok(Self {
            child,
            frames,
            pixels: vec![],
            w,
            h,
            next: Instant::now(),
            paused: false,
            drag: None,
            started: Instant::now(),
        })
    }
    fn tick(&mut self) -> Result<bool, ()> {
        let now = Instant::now();
        if self.paused || now < self.next {
            return Ok(false);
        }
        match self.frames.try_recv() {
            Ok(frame) => {
                self.pixels = frame;
                self.next = if now.duration_since(self.next) > STEP {
                    now + STEP
                } else {
                    self.next + STEP
                };
                Ok(true)
            }
            Err(TryRecvError::Empty) if !self.pixels.is_empty() || self.started.elapsed().as_secs() < 10 => {
                Ok(false)
            }
            _ => Err(()),
        }
    }
}
unsafe fn open(clip: Clip, visible: bool) -> Result<HWND, ()> {
    let p = Player::start(clip)?;
    let inst: HINSTANCE = GetModuleHandleW(None).map_err(|_| ())?.into();
    let cls = w!("AltShot.VideoPin");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: inst,
        hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
        lpszClassName: cls,
        ..Default::default()
    };
    RegisterClassW(&wc);
    let a = primary_work_area();
    let (w, h) = fit(
        p.w,
        p.h,
        dpi_scale(440).min(a.right - a.left - 40),
        dpi_scale(340).min(a.bottom - a.top - 40),
    );
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        cls,
        w!("AltShot 视频贴图"),
        WS_POPUP,
        a.right - w - 20,
        a.bottom - h - 90,
        w,
        h,
        None,
        None,
        inst,
        None,
    )
    .map_err(|_| ())?;
    apply_win11_round(hwnd, Some(crate::ui::color(crate::ui::RULE)));
    PINS.with(|s| s.borrow_mut().insert(hwnd.0 as isize, p));
    if SetTimer(hwnd, 1, 15, None) == 0 {
        let _ = DestroyWindow(hwnd);
        return Err(());
    }
    if visible {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        show_toast("视频已静音循环 · 单击暂停 · 滚轮缩放 · 右键关闭");
    }
    Ok(hwnd)
}
unsafe fn draw(dc: HDC, rc: RECT, p: &Player) {
    if p.pixels.is_empty() {
        let b = CreateSolidBrush(crate::ui::color(crate::ui::INK));
        FillRect(dc, &rc, b);
        let _ = DeleteObject(HGDIOBJ(b.0));
        return;
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: p.w,
        biHeight: -p.h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    SetStretchBltMode(dc, HALFTONE);
    let _ = SetBrushOrgEx(dc, 0, 0, None);
    StretchDIBits(
        dc,
        0,
        0,
        rc.right,
        rc.bottom,
        0,
        0,
        p.w,
        p.h,
        Some(p.pixels.as_ptr() as *const _),
        &info,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    if p.paused {
        crate::ui::badge(
            dc,
            crate::ui::rect(10, 10, dpi_scale(68), dpi_scale(28)),
            "已暂停",
            dpi_scale(13),
        );
    }
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let key = hwnd.0 as isize;
    let mut rc = RECT::default();
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let _ = GetClientRect(hwnd, &mut rc);
            PINS.with(|s| {
                if let Some(p) = s.borrow().get(&key) {
                    draw(dc, rc, p);
                }
            });
            let _ = EndPaint(hwnd, &ps);
        }
        WM_TIMER => {
            let result = PINS.with(|s| s.borrow_mut().get_mut(&key).map(Player::tick));
            match result {
                Some(Ok(true)) => {
                    let _ = InvalidateRect(hwnd, None, false);
                }
                Some(Err(())) => {
                    let _ = DestroyWindow(hwnd);
                    show_toast("录屏无法播放，请检查视频文件");
                }
                _ => {}
            }
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = GetWindowRect(hwnd, &mut rc);
            SetCapture(hwnd);
            PINS.with(|s| {
                if let Some(p) = s.borrow_mut().get_mut(&key) {
                    p.drag = Some((pt, rc, false));
                }
            });
        }
        WM_MOUSEMOVE => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let pos = PINS.with(|s| {
                let mut pins = s.borrow_mut();
                let (start, r, moved) = pins.get_mut(&key)?.drag.as_mut()?;
                let dx = pt.x - start.x;
                let dy = pt.y - start.y;
                *moved |= dx.abs() > 3 || dy.abs() > 3;
                moved.then_some((r.left + dx, r.top + dy))
            });
            if let Some((x, y)) = pos {
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOZORDER | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        WM_CAPTURECHANGED => {
            PINS.with(|s| {
                if let Some(p) = s.borrow_mut().get_mut(&key) {
                    p.drag = None;
                }
            });
        }
        WM_LBUTTONUP => {
            let pause = PINS.with(|s| {
                let mut pins = s.borrow_mut();
                let p = pins.get_mut(&key)?;
                if p.drag.take()?.2 || p.pixels.is_empty() {
                    return None;
                }
                p.paused = !p.paused;
                p.next = Instant::now();
                Some(p.paused)
            });
            let _ = ReleaseCapture();
            if let Some(paused) = pause {
                if paused {
                    let _ = KillTimer(hwnd, 1);
                } else {
                    SetTimer(hwnd, 1, 15, None);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
        WM_MOUSEWHEEL => {
            let _ = GetWindowRect(hwnd, &mut rc);
            let (ow, oh) = (rc.right - rc.left, rc.bottom - rc.top);
            let delta = (wp.0 >> 16) as i16;
            let factor = 1.12_f64.powf(delta as f64 / 120.);
            let a = primary_work_area();
            let side = ((ow.max(oh) as f64 * factor).round() as i32).max(dpi_scale(100));
            let dims = PINS.with(|s| {
                s.borrow()
                    .get(&key)
                    .map(|p| fit(p.w, p.h, side.min(a.right - a.left), side.min(a.bottom - a.top)))
            });
            if let Some((w, h)) = dims {
                let x = (rc.left + (ow - w) / 2).clamp(a.left, a.right - w);
                let y = (rc.top + (oh - h) / 2).clamp(a.top, a.bottom - h);
                let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            let _ = DestroyWindow(hwnd);
        }
        WM_RBUTTONUP => {
            let _ = DestroyWindow(hwnd);
        }
        WM_NCDESTROY => {
            let _ = KillTimer(hwnd, 1);
            PINS.with(|s| s.borrow_mut().remove(&key));
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
pub fn check_player(clip: Clip) {
    unsafe {
        let hwnd = open(clip, false).unwrap();
        let key = hwnd.0 as isize;
        let read = || {
            PINS.with(|s| {
                s.borrow()
                    .get(&key)
                    .unwrap()
                    .frames
                    .recv_timeout(Duration::from_secs(4))
                    .unwrap()
            })
        };
        let first = read();
        assert_eq!(first.len(), 320 * 180 * 4);
        assert!(
            (0..12).any(|_| read() != first),
            "expected motion within 12 frames"
        );
        let mut repeated = false;
        for i in 0..120 {
            if first == read() && i > 35 {
                repeated = true;
                break;
            }
        }
        assert!(repeated, "expected first frame to reappear");
        PINS.with(|s| s.borrow_mut().get_mut(&key).unwrap().pixels = first);
        for expected in [true, false] {
            SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), LPARAM(0));
            SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), LPARAM(0));
            assert_eq!(PINS.with(|s| s.borrow().get(&key).unwrap().paused), expected);
        }
        let mut a = RECT::default();
        let mut b = RECT::default();
        let _ = GetWindowRect(hwnd, &mut a);
        SendMessageW(hwnd, WM_MOUSEWHEEL, WPARAM(120 << 16), LPARAM(0));
        let _ = GetWindowRect(hwnd, &mut b);
        assert!(b.right - b.left > a.right - a.left);
        SendMessageW(hwnd, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
        assert_eq!(count(), 0);
    }
}
