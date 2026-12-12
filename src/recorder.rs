use super::*;
use crate::pin_ui::video::{self, Clip};
use std::{
    cell::RefCell,
    os::windows::process::CommandExt,
    sync::Arc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub const ESC_ID: i32 = 98;
pub const TIMER: usize = 802;
type Part = JoinHandle<Option<(PathBuf, bool)>>;
type ResultFile = Result<Option<(Clip, bool)>, String>;
struct Segment {
    child: Child,
    path: PathBuf,
    started: Instant,
    audio: Option<(Arc<AtomicBool>, JoinHandle<Option<PathBuf>>)>,
}
struct Session {
    main: HWND,
    bar: HWND,
    border: HWND,
    region: (i32, i32, i32, i32),
    exe: PathBuf,
    dir: PathBuf,
    dest: PathBuf,
    audio: bool,
    live: Option<Segment>,
    parts: Vec<Part>,
    elapsed: Duration,
    confirm: Option<Instant>,
    esc: bool,
}
thread_local! {
 static ACTIVE:RefCell<Option<Session>>=const{RefCell::new(None)};
 static SAVING:RefCell<Option<JoinHandle<ResultFile>>>=const{RefCell::new(None)};
}
pub fn recording() -> bool {
    ACTIVE.with(|a| a.borrow().is_some())
}
pub fn active() -> bool {
    recording() || SAVING.with(|a| a.borrow().is_some())
}
fn ffmpeg(exe: &PathBuf) -> Command {
    let mut c = Command::new(exe);
    c.creation_flags(0x08000000)
        .args(["-hide_banner", "-loglevel", "error", "-n"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    c
}
impl Session {
    fn resume(&mut self) -> std::io::Result<()> {
        let (x, y, w, h) = self.region;
        let path = self.dir.join(format!("part{}.mp4", self.parts.len()));
        let mut cmd = ffmpeg(&self.exe);
        #[cfg(not(test))]
        cmd.args([
            "-f",
            "gdigrab",
            "-probesize",
            "32",
            "-framerate",
            "30",
            "-offset_x",
            &x.to_string(),
            "-offset_y",
            &y.to_string(),
            "-video_size",
            &format!("{w}x{h}"),
            "-i",
            "desktop",
        ]);
        #[cfg(test)]
        {
            let _ = (x, y);
            cmd.args([
                "-re",
                "-readrate_initial_burst",
                "0.001",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size={w}x{h}:rate=30"),
            ]);
        }
        #[cfg(test)]
        if !self.parts.is_empty() {
            cmd.args(["-vf", "hflip"]);
        }
        let child = cmd
            .args([
                "-c:v",
                "libx264",
                "-preset",
                "fast",
                "-crf",
                "16",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()?;
        let audio = if self.audio {
            let signal = Arc::new(AtomicBool::new(false));
            let flag = signal.clone();
            let wav = path.with_extension("wav");
            #[cfg(not(test))]
            let worker = std::thread::spawn(move || audio_capture_thread(flag, wav));
            #[cfg(test)]
            let worker = std::thread::spawn(move || {
                let _ = flag;
                ffmpeg(&ffmpeg_path()?)
                    .args([
                        "-f",
                        "lavfi",
                        "-i",
                        "sine=frequency=440:duration=0.45",
                        "-c:a",
                        "pcm_s16le",
                    ])
                    .arg(&wav)
                    .status()
                    .ok()?
                    .success()
                    .then_some(wav)
            });
            Some((signal, worker))
        } else {
            None
        };
        self.live = Some(Segment {
            child,
            path,
            started: Instant::now(),
            audio,
        });
        Ok(())
    }
    fn pause(&mut self) {
        let Some(mut part) = self.live.take() else {
            return;
        };
        self.elapsed += part.started.elapsed();
        if let Some((flag, _)) = &part.audio {
            flag.store(true, Ordering::Relaxed);
        }
        if let Some(mut stdin) = part.child.stdin.take() {
            let _ = stdin.write_all(b"q\n");
        }
        let exe = self.exe.clone();
        self.parts
            .push(std::thread::spawn(move || finish_part(part, exe)));
    }
    fn time(&self) -> Duration {
        self.elapsed
            + self
                .live
                .as_ref()
                .map(|v| v.started.elapsed())
                .unwrap_or_default()
    }
}
fn finish_part(mut part: Segment, exe: PathBuf) -> Option<(PathBuf, bool)> {
    let started = Instant::now();
    let success = loop {
        match part.child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = part.child.kill();
                let _ = part.child.wait();
                break false;
            }
        }
    };
    let wav = part.audio.and_then(|(_, t)| t.join().ok().flatten());
    if !success || std::fs::metadata(&part.path).map_or(true, |m| m.len() < 512) {
        return None;
    }
    if let Some(wav) = wav {
        let mux = part.path.with_extension("mux.mp4");
        if ffmpeg(&exe)
            .arg("-i")
            .arg(&part.path)
            .arg("-i")
            .arg(&wav)
            .args([
                "-c:v",
                "copy",
                "-af",
                "apad",
                "-c:a",
                "aac",
                "-b:a",
                "160k",
                "-shortest",
                "-movflags",
                "+faststart",
            ])
            .arg(&mux)
            .status()
            .is_ok_and(|s| s.success())
        {
            return Some((mux, true));
        }
    }
    Some((part.path, false))
}
fn complete(
    parts: Vec<Part>,
    exe: PathBuf,
    dir: PathBuf,
    clip: Clip,
    audio: bool,
    discard: bool,
) -> ResultFile {
    let total = parts.len();
    let good: Vec<_> = parts
        .into_iter()
        .filter_map(|p| p.join().ok().flatten())
        .collect();
    // Only remove files created by this session. Never recurse into a user folder.
    let cleanup = || {
        for i in 0..total {
            for ext in ["mp4", "mux.mp4", "wav"] {
                let _ = std::fs::remove_file(dir.join(format!("part{i}.{ext}")));
            }
        }
        for f in ["list.txt", "joined.mp4"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        let _ = std::fs::remove_dir(&dir);
    };
    if discard {
        cleanup();
        if dir.exists() {
            return Err(format!("部分临时文件未清理，请检查 {}", dir.display()));
        }
        return Ok(None);
    }
    if good.is_empty() {
        return Err(format!("没有可用画面，临时文件保留在 {}", dir.display()));
    }
    let sound = audio && good.iter().all(|(_, a)| *a);
    let failed = || format!("无法完成保存，已保留录屏片段：{}", dir.display());
    let src = if good.len() == 1 {
        good[0].0.clone()
    } else {
        let list = good
            .iter()
            .map(|(p, _)| format!("file '{}'\n", p.file_name().unwrap().to_string_lossy()))
            .collect::<String>();
        std::fs::write(dir.join("list.txt"), list).map_err(|_| failed())?;
        let mut cmd = ffmpeg(&exe);
        cmd.args(["-f", "concat", "-safe", "1", "-i"])
            .arg(dir.join("list.txt"))
            .args(["-c", "copy", "-movflags", "+faststart"]);
        if !sound {
            cmd.arg("-an");
        }
        let result = dir.join("joined.mp4");
        if !cmd.arg(&result).status().is_ok_and(|s| s.success()) {
            return Err(failed());
        }
        result
    };
    if clip.path.exists() {
        return Err(failed());
    }
    std::fs::rename(src, &clip.path).map_err(|_| failed())?;
    if good.len() == total {
        if !audio || sound {
            cleanup();
        } else {
            log(&format!("Kept originals after audio failure: {}", dir.display()));
        }
    } else {
        return Err(format!("已保存可用画面，部分片段异常，请检查 {}", dir.display()));
    }
    Ok(Some((clip, audio && !sound)))
}

pub fn start(x: i32, y: i32, w: i32, h: i32) {
    if active() {
        return;
    }
    let (w, h) = (w & !1, h & !1);
    if w < 16 || h < 16 {
        pin_ui::show_toast("录制区域太小");
        return;
    }
    let Some(exe) = ffmpeg_path() else {
        show_guide_dialog_async("AltShot 区域录屏需要 ffmpeg", &ffmpeg_missing_guide());
        return;
    };
    let main = APP.lock().unwrap().as_ref().unwrap().main_hwnd;
    let root = videos_dir();
    let mut dest = root.join(timestamp_name("mp4"));
    let base = dest.file_stem().unwrap().to_string_lossy().to_string();
    let mut n = 0;
    let dir = loop {
        let d = dest.with_extension("parts");
        if !dest.exists() && !d.exists() {
            break d;
        }
        n += 1;
        dest = root.join(format!("{base}_{n}.mp4"));
    };
    if std::fs::create_dir(&dir).is_err() {
        pin_ui::show_toast("无法创建录屏目录，请检查保存位置");
        return;
    }
    let mut s = Session {
        main,
        bar: HWND::default(),
        border: HWND::default(),
        region: (x, y, w, h),
        exe,
        dir,
        dest,
        audio: record_audio_enabled(),
        live: None,
        parts: vec![],
        elapsed: Duration::ZERO,
        confirm: None,
        esc: false,
    };
    unsafe {
        s.esc = RegisterHotKey(main, ESC_ID, MOD_NOREPEAT, VK_ESCAPE.0 as u32).is_ok();
        if s.resume().is_err() {
            if s.esc {
                let _ = UnregisterHotKey(main, ESC_ID);
            }
            let _ = std::fs::remove_dir(s.dir);
            pin_ui::show_toast("录屏启动失败，请检查 FFmpeg");
            return;
        }
        s.border = create_border(x, y, w, h);
        s.bar = bar_window(s.region);
        let bar = s.bar;
        let esc = s.esc;
        ACTIVE.with(|a| *a.borrow_mut() = Some(s));
        if !bar.is_invalid() {
            refresh_bar(bar);
            let _ = ShowWindow(bar, SW_SHOWNOACTIVATE);
        } else {
            pin_ui::show_toast("录制中，再按录屏快捷键停止");
        }
        if SetTimer(main, TIMER, 100, None) == 0 {
            stop(false);
            let _ = take_result(true);
            pin_ui::show_toast("录屏计时器启动失败，已停止");
            return;
        }
        if !esc {
            pin_ui::show_toast("Esc 已被占用，请点停止或再按录屏快捷键");
        }
    }
}
pub fn stop(discard: bool) {
    let Some(mut s) = ACTIVE.with(|a| a.borrow_mut().take()) else {
        if active() {
            pin_ui::show_toast("上一段录屏正在保存");
        }
        return;
    };
    s.pause();
    unsafe {
        if s.esc {
            let _ = UnregisterHotKey(s.main, ESC_ID);
        }
        for win in [s.bar, s.border] {
            if !win.is_invalid() {
                let _ = DestroyWindow(win);
            }
        }
    }
    let clip = Clip {
        path: s.dest,
        w: s.region.2,
        h: s.region.3,
    };
    SAVING.with(|a| {
        *a.borrow_mut() = Some(std::thread::spawn(move || {
            complete(s.parts, s.exe, s.dir, clip, s.audio, discard)
        }))
    });
    #[cfg(not(test))]
    pin_ui::show_toast(if discard {
        "正在清理本次录屏…"
    } else {
        "已停止 · 正在保存录屏…"
    });
}
fn take_result(wait: bool) -> Option<ResultFile> {
    let job = SAVING.with(|a| {
        let mut j = a.borrow_mut();
        if wait || j.as_ref().is_some_and(|h| h.is_finished()) {
            j.take()
        } else {
            None
        }
    })?;
    Some(job.join().unwrap_or_else(|_| Err("保存录屏时发生错误".into())))
}
pub fn shutdown() {
    stop(false);
    let _ = take_result(true);
}
pub fn poll() {
    let state = ACTIVE.with(|a| {
        let mut lock = a.borrow_mut();
        let s = lock.as_mut()?;
        if s.confirm.is_some_and(|t| t.elapsed().as_secs() >= 4) {
            s.confirm = None;
        }
        Some((
            s.bar,
            s.live
                .as_mut()
                .is_some_and(|p| matches!(p.child.try_wait(), Ok(Some(_)))),
        ))
    });
    if let Some((bar, ended)) = state {
        if ended {
            stop(false);
        } else if !bar.is_invalid() {
            unsafe {
                refresh_bar(bar);
            }
        }
        return;
    }
    if let Some(result) = take_result(false) {
        let main = APP.lock().unwrap().as_ref().unwrap().main_hwnd;
        unsafe {
            let _ = KillTimer(main, TIMER);
        }
        match result {
            Ok(Some((clip, bad))) => video::saved(clip, bad),
            Ok(None) => pin_ui::show_toast("已放弃本次录屏"),
            Err(e) => {
                log(&e);
                pin_ui::show_toast(&e);
            }
        }
    }
}
fn sc(v: i32) -> i32 {
    (unsafe { GetDpiForSystem() } as i32 * v + 48) / 96
}
const WIDTH: i32 = 354;
const HEIGHT: i32 = 48;
unsafe fn bar_window((x, y, w, h): (i32, i32, i32, i32)) -> HWND {
    let inst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let class = w!("AltShot.RecordBar");
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(bar_proc),
        hInstance: inst,
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    });
    let (bw, bh) = (sc(WIDTH), sc(HEIGHT));
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let _ = GetMonitorInfoW(
        MonitorFromPoint(
            POINT {
                x: x + w / 2,
                y: y + h / 2,
            },
            MONITOR_DEFAULTTONEAREST,
        ),
        &mut info,
    );
    let a = info.rcWork;
    let bx = (x + (w - bw) / 2).clamp(a.left, (a.right - bw).max(a.left));
    let by = if y + h + bh + 10 <= a.bottom {
        y + h + 10
    } else if y - bh - 10 >= a.top {
        y - bh - 10
    } else {
        a.bottom - bh - 10
    };
    let win = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        class,
        w!("AltShot 录屏控制"),
        WS_POPUP,
        bx,
        by,
        bw,
        bh,
        None,
        None,
        inst,
        None,
    )
    .unwrap_or_default();
    if !win.is_invalid() {
        let _ = SetWindowDisplayAffinity(win, WDA_EXCLUDEFROMCAPTURE);
    }
    win
}
fn button_at(x: i32, y: i32) -> usize {
    if y < sc(7) || y >= sc(41) {
        return 0;
    }
    [(110, 180), (186, 269), (275, 346)]
        .iter()
        .position(|&(l, r)| x >= sc(l) && x < sc(r))
        .map_or(0, |i| i + 1)
}
fn command(id: usize) {
    if id == 2 {
        stop(false);
        return;
    }
    let result = ACTIVE.with(|a| {
        let mut lock = a.borrow_mut();
        let s = lock.as_mut()?;
        if id == 3 {
            if s.confirm.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) {
                return Some(true);
            }
            s.confirm = Some(Instant::now());
            return None;
        }
        if id == 1 {
            s.confirm = None;
            if s.live.is_some() {
                s.pause();
            } else if s.resume().is_err() {
                return Some(false);
            }
        }
        None
    });
    match result {
        Some(true) => stop(true),
        Some(false) => pin_ui::show_toast("无法继续录制，已录片段仍可保存"),
        _ => {}
    }
}
unsafe fn paint_bar(dc: HDC, elapsed: Duration, paused: bool, confirm: bool, pressed: usize) {
    use crate::ui::*;
    let secs = elapsed.as_secs();
    let stamp = if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    };
    let r = |x, y, w, h| rect(sc(x), sc(y), sc(w), sc(h));
    surface(dc, r(0, 0, WIDTH, HEIGHT), PAPER, |p| {
        if paused {
            for x in [15, 21] {
                p.round(r(x, 18, 4, 12), sc(2), SECONDARY);
            }
        } else {
            let d = if elapsed.subsec_millis() < 500 { 6 } else { 5 };
            p.round(r(20 - d, 24 - d, 2 * d, 2 * d), sc(d), 0xf3413d);
        }
        p.text(&stamp, r(27, 0, 80, 48), sc(15), 600, INK, true);
        for (i, (x, w, t)) in [
            (110, 70, if paused { "继续" } else { "暂停" }),
            (186, 83, "停止保存"),
            (275, 71, if confirm { "确认放弃" } else { "放弃" }),
        ]
        .into_iter()
        .enumerate()
        {
            let danger = i == 2 && confirm;
            let down = pressed == i + 1;
            let b = if danger {
                RED
            } else if i == 1 {
                if down {
                    0x45454a
                } else {
                    INK
                }
            } else if down {
                RULE
            } else {
                SOFT
            };
            let fg = if i == 1 || danger {
                WHITE
            } else if i == 2 {
                RED
            } else {
                INK
            };
            let d = if down { 1 } else { 0 };
            p.button(t, r(x + d, 7 + d, w - 2 * d, 34 - 2 * d), sc(13), b, fg);
        }
    });
}
unsafe fn refresh_bar(hwnd: HWND) {
    let state = ACTIVE.with(|a| {
        a.borrow()
            .as_ref()
            .map(|s| (s.time(), s.live.is_none(), s.confirm.is_some()))
    });
    if let Some((t, paused, confirm)) = state {
        let press = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize;
        crate::ui::float(hwnd, sc(WIDTH), sc(HEIGHT), sc(22), |dc| {
            paint_bar(dc, t, paused, confirm, press)
        });
    }
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let hit = || button_at(lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    match msg {
        WM_ERASEBKGND => return LRESULT(1),

        WM_LBUTTONDOWN => {
            if hit() == 0 {
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
            } else {
                SetCapture(hwnd);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, hit() as isize);
                refresh_bar(hwnd);
            }
        }
        WM_CAPTURECHANGED => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            refresh_bar(hwnd);
        }
        WM_LBUTTONUP => {
            let id = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize;
            let _ = ReleaseCapture();
            if id != 0 && id == hit() {
                command(id);
                if IsWindow(hwnd).as_bool() {
                    refresh_bar(hwnd);
                }
            }
        }
        WM_CLOSE => stop(false),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Session {
        let dir = std::env::temp_dir().join(format!(
            "altshot-loop-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        Session {
            main: HWND::default(),
            bar: HWND::default(),
            border: HWND::default(),
            region: (0, 0, 320, 180),
            exe: ffmpeg_path().unwrap(),
            dest: dir.with_extension("mp4"),
            dir,
            audio: false,
            live: None,
            parts: vec![],
            elapsed: Duration::ZERO,
            confirm: None,
            esc: false,
        }
    }
    #[test]
    #[ignore = "requires local ffmpeg and ffprobe"]
    fn split_pause_resume_join_and_play() {
        let mut s = sample();
        s.audio = true;
        s.resume().unwrap();
        std::thread::sleep(Duration::from_millis(950));
        s.pause();
        let elapsed = s.time();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(s.time(), elapsed);
        s.resume().unwrap();
        std::thread::sleep(Duration::from_millis(900));
        let stop = Instant::now();
        s.pause();
        println!("UI stop {:?}", stop.elapsed());
        let clip = Clip {
            path: s.dest,
            w: 320,
            h: 180,
        };
        let (result, warning) = complete(s.parts, s.exe, s.dir, clip, true, false)
            .unwrap()
            .unwrap();
        assert!(!warning);
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "csv=p=0",
            ])
            .arg(&result.path)
            .output()
            .unwrap();
        let seconds = String::from_utf8(probe.stdout)
            .unwrap()
            .trim()
            .parse::<f64>()
            .unwrap();
        println!("duration {seconds}");
        assert!((1.2..2.35).contains(&seconds));
        let tracks = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "csv=p=0",
            ])
            .arg(&result.path)
            .output()
            .unwrap();
        let tracks = String::from_utf8(tracks.stdout).unwrap();
        assert!(tracks.contains("aac") && tracks.contains("h264"));
        let path = result.path.clone();
        video::check_player(result);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    #[ignore = "requires local ffmpeg"]
    fn discard_session() {
        let mut s = sample();
        s.resume().unwrap();
        std::thread::sleep(Duration::from_millis(360));
        let dir = s.dir.clone();
        let path = s.dest.clone();
        let bar = unsafe { bar_window(s.region) };
        assert!(!bar.is_invalid());
        s.bar = bar;
        let click = |x| unsafe {
            let point = LPARAM((sc(24) << 16 | sc(x)) as isize);
            SendMessageW(bar, WM_LBUTTONDOWN, WPARAM(1), point);
            SendMessageW(bar, WM_LBUTTONUP, WPARAM(0), point);
        };
        ACTIVE.with(|a| *a.borrow_mut() = Some(s));
        click(143);
        assert!(ACTIVE.with(|s| s.borrow().as_ref().unwrap().live.is_none()));
        click(143);
        assert!(ACTIVE.with(|s| s.borrow().as_ref().unwrap().live.is_some()));
        click(307);
        assert!(ACTIVE.with(|a| a.borrow().as_ref().unwrap().confirm.is_some()));
        click(307);
        assert!(!unsafe { IsWindow(bar).as_bool() });
        let result = take_result(true).unwrap().unwrap();
        assert!(result.is_none());
        assert!(!dir.exists());
        assert!(!path.exists());
    }
    #[test]
    #[ignore = "requires local ffmpeg"]
    fn early_hotkey_stop() {
        for id in [ESC_ID, pin_ui::simulate_record_binding()] {
            let mut s = sample();
            s.resume().unwrap();
            std::thread::sleep(Duration::from_millis(450));
            ACTIVE.with(|a| *a.borrow_mut() = Some(s));
            let start = Instant::now();
            main_proc(HWND::default(), WM_HOTKEY, WPARAM(id as usize), LPARAM(0));
            assert!(!recording());
            println!("hotkey {id} UI returned in {:?}", start.elapsed());
            let (clip, _) = take_result(true).unwrap().unwrap().unwrap();
            assert!(clip.path.is_file());
            std::fs::remove_file(clip.path).unwrap();
        }
    }
    #[test]
    fn bar_hit_zones() {
        assert_eq!(button_at(sc(46), sc(20)), 0);
        assert_eq!(button_at(sc(120), sc(20)), 1);
        assert_eq!(button_at(sc(228), sc(20)), 2);
        assert_eq!(button_at(sc(310), sc(20)), 3);
        assert_eq!(button_at(sc(310), 0), 0);
    }
    #[test]
    #[ignore = "optional preview export"]
    fn export_controls() {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let (w, h) = (sc(WIDTH), sc(HEIGHT));
            for (i, file) in ["bar.png", "pause.png", "discard.png"].iter().enumerate() {
                crate::ui::export(file, w, h, sc(22), |dc| {
                    paint_bar(dc, Duration::from_secs(12), i == 1, i == 2, 0)
                });
            }
        }
    }
}
