use std::{
    borrow::Cow,
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use arboard::{Clipboard, ImageData};
use serde::{Deserialize, Serialize};
use windows::{
    core::PCWSTR,
    Win32::{
        Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH},
        System::{Com::CoTaskMemFree, SystemInformation::GetLocalTime},
        UI::{
            Input::KeyboardAndMouse::{
                MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_F1, VK_OEM_1, VK_OEM_2,
                VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS,
                VK_OEM_PERIOD, VK_OEM_PLUS, VK_SNAPSHOT, VK_SPACE,
            },
            Shell::{
                FOLDERID_Desktop, FOLDERID_Pictures, FOLDERID_Videos, SHGetKnownFolderPath,
                KF_FLAG_DEFAULT,
            },
        },
    },
};

pub const SETTINGS_VERSION: u32 = 2;
pub const DEFAULT_OLLAMA_MODEL: &str = "s2021008840/hy-mt2:1.8b-q4_k_m";

fn atomic_temp_file(dir: &Path) -> io::Result<(File, PathBuf)> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..1024 {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".altshot_tmp_{pid}_{n}.tmp"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("unable to create temporary file"))
}

fn move_file(src: &Path, dst: &Path, replace: bool) -> io::Result<()> {
    let s: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let d: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut flags = MOVEFILE_WRITE_THROUGH;
    if replace {
        flags |= MOVEFILE_REPLACE_EXISTING;
    }
    unsafe {
        MoveFileExW(PCWSTR(s.as_ptr()), PCWSTR(d.as_ptr()), flags)
            .map_err(|_| io::Error::last_os_error())
    }
}

struct PendingFile {
    path: PathBuf,
    published: bool,
}

impl PendingFile {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            published: false,
        }
    }

    fn publish(&mut self, dest: &Path, replace: bool) -> io::Result<()> {
        move_file(&self.path, dest, replace)?;
        self.published = true;
        Ok(())
    }

    fn replace(mut self, dest: &Path) -> Result<(), String> {
        self.publish(dest, true).map_err(|e| e.to_string())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    Shot = 0,
    Long = 1,
    Record = 2,
    Ocr = 3,
    Translate = 4,
    Pin = 5,
    QuickSave = 6,
}

impl HotkeyAction {
    pub const ALL: [Self; 7] = [
        Self::Shot,
        Self::Long,
        Self::Record,
        Self::Ocr,
        Self::Translate,
        Self::Pin,
        Self::QuickSave,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Shot => "区域截图",
            Self::Long => "长截图",
            Self::Record => "区域录屏",
            Self::Ocr => "文字识别",
            Self::Translate => "截图翻译",
            Self::Pin => "贴图到屏幕",
            Self::QuickSave => "剪贴板秒存",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeySettings {
    pub shot: String,
    pub long: String,
    pub record: String,
    pub ocr: String,
    pub translate: String,
    pub pin: String,
    pub quick_save: String,
}

impl Default for HotkeySettings {
    fn default() -> Self {
        Self {
            shot: "Alt+1".into(),
            long: "Alt+2".into(),
            record: "Alt+3".into(),
            ocr: "Alt+4".into(),
            translate: "Alt+5".into(),
            pin: "Alt+F".into(),
            quick_save: "Alt+S".into(),
        }
    }
}

impl HotkeySettings {
    pub fn get(&self, action: HotkeyAction) -> &str {
        match action {
            HotkeyAction::Shot => &self.shot,
            HotkeyAction::Long => &self.long,
            HotkeyAction::Record => &self.record,
            HotkeyAction::Ocr => &self.ocr,
            HotkeyAction::Translate => &self.translate,
            HotkeyAction::Pin => &self.pin,
            HotkeyAction::QuickSave => &self.quick_save,
        }
    }

    pub fn as_array(&self) -> [String; 7] {
        [
            self.shot.clone(),
            self.long.clone(),
            self.record.clone(),
            self.ocr.clone(),
            self.translate.clone(),
            self.pin.clone(),
            self.quick_save.clone(),
        ]
    }

    pub fn from_array(arr: [String; 7]) -> Self {
        let [shot, long, record, ocr, translate, pin, quick_save] = arr;
        Self {
            shot,
            long,
            record,
            ocr,
            translate,
            pin,
            quick_save,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DirSettings {
    pub shots: PathBuf,
    pub long: PathBuf,
    pub recordings: PathBuf,
    pub quick_save: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub version: u32,
    pub hotkeys: HotkeySettings,
    pub dirs: DirSettings,
    pub ollama_model: String,
    /// Startup splash animation. Default on; user can turn it off in settings.
    pub show_splash: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            hotkeys: HotkeySettings::default(),
            dirs: DirSettings::default(),
            ollama_model: DEFAULT_OLLAMA_MODEL.into(),
            show_splash: true,
        }
    }
}

// Legacy v1 pin_settings.json schema used for automatic migration.
#[derive(Clone, Debug, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
struct LegacyPinSettingsV1 {
    folder: PathBuf,
    pin_key: Option<String>,
    save_key: Option<String>,
}

fn known_folder_opt(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let ptr = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let text = ptr.to_string().ok();
        CoTaskMemFree(Some(ptr.0 as *const core::ffi::c_void));
        text.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

pub fn desktop_dir() -> Result<PathBuf, String> {
    known_folder_opt(&FOLDERID_Desktop)
        .ok_or_else(|| "Windows 无法定位桌面，请在设置中手动选择保存目录。".to_string())
}

fn known_folder_or_profile(id: &windows::core::GUID, fallback: &str) -> PathBuf {
    if let Some(p) = known_folder_opt(id) {
        return p;
    }
    env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(fallback)
}

// Preserve DeskBox layout automatically when the user already has DeskBox;
// otherwise default to standard Pictures/AltShot and Videos/AltShot folders.
pub fn detected_deskbox_base() -> Option<PathBuf> {
    let home = env::var_os("USERPROFILE")?;
    let deskbox = PathBuf::from(home).join("DeskBox");
    if deskbox.is_dir() {
        Some(deskbox.join("Agent\u{4f5c}\u{54c1}\u{96c6}").join("AltShot"))
    } else {
        None
    }
}

pub fn default_shots_dir() -> PathBuf {
    match detected_deskbox_base() {
        Some(base) => base.join("\u{622a}\u{56fe}"),
        None => known_folder_or_profile(&FOLDERID_Pictures, "Pictures")
            .join("AltShot")
            .join("\u{622a}\u{56fe}"),
    }
}

pub fn default_long_dir() -> PathBuf {
    match detected_deskbox_base() {
        Some(base) => base.join("\u{957f}\u{622a}\u{56fe}"),
        None => known_folder_or_profile(&FOLDERID_Pictures, "Pictures")
            .join("AltShot")
            .join("\u{957f}\u{622a}\u{56fe}"),
    }
}

pub fn default_recordings_dir() -> PathBuf {
    match detected_deskbox_base() {
        Some(base) => base.join("\u{5f55}\u{5236}"),
        None => known_folder_or_profile(&FOLDERID_Videos, "Videos")
            .join("AltShot")
            .join("\u{5f55}\u{5236}"),
    }
}

pub fn default_open_folder_dir() -> PathBuf {
    match detected_deskbox_base() {
        Some(base) => base,
        None => known_folder_or_profile(&FOLDERID_Pictures, "Pictures").join("AltShot"),
    }
}

pub fn settings_path() -> PathBuf {
    if let Ok(custom) = env::var("ALTSHOT_CONFIG") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(custom) = env::var("ALTSHOT_PIN_CONFIG") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(appdata) = env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata).join("AltShot").join("settings.json");
        }
    }
    PathBuf::from("altshot-settings.json")
}

pub fn legacy_v1_path_for(v2_path: &Path) -> Option<PathBuf> {
    let fname = v2_path.file_name()?.to_string_lossy();
    if fname.eq_ignore_ascii_case("settings.json") {
        Some(v2_path.with_file_name("pin_settings.json"))
    } else {
        None
    }
}

fn parse_settings_bytes(bytes: &[u8]) -> Option<(AppSettings, bool)> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let obj = val.as_object()?;
    let ver = obj.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    if ver >= 2 || obj.contains_key("hotkeys") || obj.contains_key("dirs") {
        let mut s: AppSettings = serde_json::from_value(val).ok()?;
        s.version = SETTINGS_VERSION;
        if s.ollama_model.trim().is_empty() {
            s.ollama_model = DEFAULT_OLLAMA_MODEL.into();
        }
        return Some((s, ver < 2));
    }
    // Migrate legacy v1 pin_settings.json fields without data loss.
    if obj.contains_key("pin_key") || obj.contains_key("save_key") || obj.contains_key("folder") {
        let legacy: LegacyPinSettingsV1 = serde_json::from_value(val).ok()?;
        let mut s = AppSettings::default();
        s.dirs.quick_save = legacy.folder;
        if let Some(k) = legacy.pin_key {
            s.hotkeys.pin = k;
        }
        if let Some(k) = legacy.save_key {
            s.hotkeys.quick_save = k;
        }
        return Some((s, true));
    }
    None
}

pub fn load_settings(path: &Path) -> AppSettings {
    if let Ok(bytes) = fs::read(path) {
        if let Some((settings, migrated)) = parse_settings_bytes(&bytes) {
            if migrated {
                let _ = settings.store(path);
            }
            return settings;
        }
    }
    if let Some(legacy_path) = legacy_v1_path_for(path) {
        if let Ok(bytes) = fs::read(&legacy_path) {
            if let Some((settings, _)) = parse_settings_bytes(&bytes) {
                // Persist migrated v2 settings while keeping legacy v1 file intact.
                let _ = settings.store(path);
                return settings;
            }
        }
    }
    AppSettings::default()
}

impl AppSettings {
    pub fn quick_save_directory(&self) -> Result<PathBuf, String> {
        if self.dirs.quick_save.as_os_str().is_empty() {
            desktop_dir()
        } else {
            Ok(self.dirs.quick_save.clone())
        }
    }

    pub fn is_default_quick_save(&self) -> bool {
        self.dirs.quick_save.as_os_str().is_empty()
    }

    // Compatibility aliases kept for existing pin_ui pin-window callers.
    pub fn directory(&self) -> Result<PathBuf, String> {
        self.quick_save_directory()
    }

    pub fn is_default_desktop(&self) -> bool {
        self.is_default_quick_save()
    }

    pub fn resolved_shots_dir(&self) -> PathBuf {
        if self.dirs.shots.as_os_str().is_empty() {
            default_shots_dir()
        } else {
            self.dirs.shots.clone()
        }
    }

    pub fn resolved_long_dir(&self) -> PathBuf {
        if self.dirs.long.as_os_str().is_empty() {
            default_long_dir()
        } else {
            self.dirs.long.clone()
        }
    }

    pub fn resolved_recordings_dir(&self) -> PathBuf {
        if self.dirs.recordings.as_os_str().is_empty() {
            default_recordings_dir()
        } else {
            self.dirs.recordings.clone()
        }
    }

    pub fn resolved_open_folder_dir(&self) -> PathBuf {
        if !self.dirs.shots.as_os_str().is_empty() {
            self.dirs.shots.clone()
        } else {
            default_open_folder_dir()
        }
    }

    pub fn resolved_ollama_model(&self) -> &str {
        let m = self.ollama_model.trim();
        if m.is_empty() {
            DEFAULT_OLLAMA_MODEL
        } else {
            m
        }
    }

    pub fn store(&self, dest: &Path) -> Result<(), String> {
        let mut normalized = self.clone();
        normalized.version = SETTINGS_VERSION;
        if normalized.ollama_model.trim().is_empty() {
            normalized.ollama_model = DEFAULT_OLLAMA_MODEL.into();
        }
        let parent = dest.parent().ok_or("设置目录无效")?;
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let (mut file, tmp_path) = atomic_temp_file(if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        })
        .map_err(|e| e.to_string())?;
        let temp = PendingFile::new(tmp_path);
        let written = serde_json::to_writer_pretty(&mut file, &normalized)
            .map_err(|e| e.to_string())
            .and_then(|_| file.flush().map_err(|e| e.to_string()));
        drop(file);
        written?;
        temp.replace(dest)
    }
}

pub fn parse_optional_hotkey(input: &str) -> Result<Option<(u32, u32)>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    parse_hotkey(trimmed).map(Some)
}

pub fn parse_hotkey(input: &str) -> Result<(u32, u32), String> {
    let mut mods = 0u32;
    let mut key = None;
    for s in input.split('+').map(|s| s.trim().to_ascii_uppercase()) {
        if s.is_empty() {
            return Err("快捷键格式有空段，请写成类似 Alt+1 或 Alt+F".into());
        }
        let m = match s.as_str() {
            "CTRL" | "CONTROL" => MOD_CONTROL.0,
            "ALT" => MOD_ALT.0,
            "SHIFT" => MOD_SHIFT.0,
            "WIN" => MOD_WIN.0,
            _ => 0,
        };
        if m != 0 {
            if mods & m != 0 {
                return Err("同一个修饰键不能重复填写".into());
            }
            mods |= m;
            continue;
        }
        let code = if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() {
            s.as_bytes()[0] as u32
        } else if s == "~" || s == "`" || s == "TILDE" {
            VK_OEM_3.0 as u32
        } else if s == "-" || s == "MINUS" {
            VK_OEM_MINUS.0 as u32
        } else if s == "=" || s == "PLUS" || s == "EQUALS" {
            VK_OEM_PLUS.0 as u32
        } else if s == "[" {
            VK_OEM_4.0 as u32
        } else if s == "]" {
            VK_OEM_6.0 as u32
        } else if s == ";" {
            VK_OEM_1.0 as u32
        } else if s == "'" {
            VK_OEM_7.0 as u32
        } else if s == "," {
            VK_OEM_COMMA.0 as u32
        } else if s == "." {
            VK_OEM_PERIOD.0 as u32
        } else if s == "/" {
            VK_OEM_2.0 as u32
        } else if s == "\\" {
            VK_OEM_5.0 as u32
        } else if s == "SPACE" {
            VK_SPACE.0 as u32
        } else if s == "PRINTSCREEN" || s == "PRTSC" {
            VK_SNAPSHOT.0 as u32
        } else if let Some(v) = s
            .strip_prefix('F')
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|v| (1..=24).contains(v))
        {
            VK_F1.0 as u32 + v - 1
        } else {
            return Err("支持字母、数字、常见符号或 F1–F24，搭配 Alt / Ctrl / Shift / Win".into());
        };
        if key.replace(code).is_some() {
            return Err("每组快捷键只能填一个主键".into());
        }
    }
    let code = key.ok_or("快捷键缺少主键")?;
    let is_fn_or_prtsc =
        (VK_F1.0 as u32..=VK_F1.0 as u32 + 23).contains(&code) || code == VK_SNAPSHOT.0 as u32;
    if mods == 0 && !is_fn_or_prtsc {
        return Err("普通按键至少要搭配一个修饰键（例如 Alt 或 Ctrl）".into());
    }
    Ok((mods | MOD_NOREPEAT.0, code))
}

pub fn format_hotkey(mods: u32, vk: u32) -> Option<String> {
    let clean_mods = mods & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_WIN.0);
    let key_name = match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        v if (VK_F1.0 as u32..=VK_F1.0 as u32 + 23).contains(&v) => {
            format!("F{}", v - VK_F1.0 as u32 + 1)
        }
        v if v == VK_OEM_3.0 as u32 => "~".into(),
        v if v == VK_OEM_MINUS.0 as u32 => "-".into(),
        v if v == VK_OEM_PLUS.0 as u32 => "=".into(),
        v if v == VK_OEM_4.0 as u32 => "[".into(),
        v if v == VK_OEM_6.0 as u32 => "]".into(),
        v if v == VK_OEM_1.0 as u32 => ";".into(),
        v if v == VK_OEM_7.0 as u32 => "'".into(),
        v if v == VK_OEM_COMMA.0 as u32 => ",".into(),
        v if v == VK_OEM_PERIOD.0 as u32 => ".".into(),
        v if v == VK_OEM_2.0 as u32 => "/".into(),
        v if v == VK_OEM_5.0 as u32 => "\\".into(),
        v if v == VK_SPACE.0 as u32 => "Space".into(),
        v if v == VK_SNAPSHOT.0 as u32 => "PrintScreen".into(),
        _ => return None,
    };
    let is_fn_or_prtsc =
        (VK_F1.0 as u32..=VK_F1.0 as u32 + 23).contains(&vk) || vk == VK_SNAPSHOT.0 as u32;
    if clean_mods == 0 && !is_fn_or_prtsc {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if clean_mods & MOD_CONTROL.0 != 0 {
        parts.push("Ctrl".into());
    }
    if clean_mods & MOD_ALT.0 != 0 {
        parts.push("Alt".into());
    }
    if clean_mods & MOD_SHIFT.0 != 0 {
        parts.push("Shift".into());
    }
    if clean_mods & MOD_WIN.0 != 0 {
        parts.push("Win".into());
    }
    parts.push(key_name);
    Some(parts.join("+"))
}

#[derive(Clone)]
pub enum PinContent {
    Image { width: u32, height: u32, rgba: Vec<u8> },
    Text(String),
}

impl PinContent {
    pub fn from_bgra(width: i32, height: i32, bgra: &[u8]) -> Result<Self, String> {
        if width <= 0 || height <= 0 {
            return Err("无效的截图尺寸".into());
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or("截图尺寸溢出")?;
        if bgra.len() != expected {
            return Err("截图像素数据长度不匹配".into());
        }
        let mut rgba = Vec::with_capacity(bgra.len());
        for px in bgra.chunks_exact(4) {
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
        Ok(Self::Image {
            width: width as u32,
            height: height as u32,
            rgba,
        })
    }

    pub fn from_clipboard(allow_text: bool) -> Result<Self, String> {
        let mut cb = Clipboard::new().map_err(|e| format!("打开剪贴板失败：{e}"))?;
        match cb.get_image() {
            Ok(im) => {
                return Ok(Self::Image {
                    width: im.width as u32,
                    height: im.height as u32,
                    rgba: im.bytes.into_owned(),
                });
            }
            Err(arboard::Error::ContentNotAvailable) => (),
            Err(e) => return Err(format!("读取剪贴板图片失败：{e}")),
        }
        if let Ok(paths) = cb.get().file_list() {
            if let [path] = paths.as_slice() {
                let ext = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ["png", "jpg", "jpeg", "bmp", "gif", "webp"].contains(&ext.as_str()) {
                    let im = image::open(path)
                        .map_err(|e| format!("读取图片文件失败：{e}"))?
                        .into_rgba8();
                    return Ok(Self::Image {
                        width: im.width(),
                        height: im.height(),
                        rgba: im.into_raw(),
                    });
                }
            }
        }
        if allow_text {
            if let Ok(text) = cb.get_text() {
                if !text.trim().is_empty() {
                    return Ok(Self::Text(text));
                }
            }
            return Err("剪贴板里还没有图片或文字，先复制再按贴图键".into());
        }
        Err("剪贴板里没有图片，先复制图片再按秒存键".into())
    }

    pub fn copy(&self) -> Result<(), String> {
        let mut cb = Clipboard::new().map_err(|e| e.to_string())?;
        match self {
            Self::Image { width, height, rgba } => cb.set_image(ImageData {
                width: *width as usize,
                height: *height as usize,
                bytes: Cow::Borrowed(rgba),
            }),
            Self::Text(s) => cb.set_text(s.as_str()),
        }
        .map_err(|e| e.to_string())
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Self::Image { .. } => "png",
            Self::Text(_) => "txt",
        }
    }

    fn encode(&self, destination: &mut impl Write) -> Result<(), String> {
        match self {
            Self::Text(s) => destination.write_all(s.as_bytes()).map_err(|e| e.to_string()),
            Self::Image { width, height, rgba } => {
                let mut enc = png::Encoder::new(destination, *width, *height);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                let mut out = enc.write_header().map_err(|e| e.to_string())?;
                out.write_image_data(rgba).map_err(|e| e.to_string())?;
                out.finish().map_err(|e| e.to_string())
            }
        }
    }

    fn write_to_temp(&self, folder: &Path) -> Result<PendingFile, String> {
        fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let (file, tmp_path) = atomic_temp_file(folder).map_err(|e| e.to_string())?;
        let pending = PendingFile::new(tmp_path);
        {
            let mut out = io::BufWriter::new(file);
            self.encode(&mut out)?;
            out.flush().map_err(|e| e.to_string())?;
        }
        Ok(pending)
    }

    pub fn save_unique(&self, folder: &Path, stamp: &str) -> Result<PathBuf, String> {
        let mut pending = self.write_to_temp(folder)?;
        for i in 0u32..10000 {
            let suffix = if i == 0 {
                String::new()
            } else {
                format!("_{i}")
            };
            let dest = folder.join(format!("{stamp}{suffix}.{}", self.extension()));
            match pending.publish(&dest, false) {
                Ok(()) => return Ok(dest),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("找不到空闲文件名".into())
    }

    pub fn save_as(&self, dest: &Path) -> Result<(), String> {
        let parent = dest.parent().ok_or("无效的保存路径")?;
        self.write_to_temp(parent)?.replace(dest)
    }
}

pub fn timestamp_name() -> String {
    let t = unsafe { GetLocalTime() };
    format!(
        "Pin_{:04}{:02}{:02}_{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static IDX: AtomicU64 = AtomicU64::new(0);
            loop {
                let n = IDX.fetch_add(1, Ordering::Relaxed);
                let p = std::env::temp_dir().join(format!("altshot_pin_t_{}_{}", std::process::id(), n));
                match fs::create_dir(&p) {
                    Ok(()) => return Self(p),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create temp dir: {e}"),
                }
            }
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn hotkey_parser_supports_all_7_keys_and_empty_disable() {
        assert_eq!(parse_hotkey("Alt+1").unwrap(), (MOD_NOREPEAT.0 | MOD_ALT.0, b'1' as u32));
        assert_eq!(parse_hotkey("Alt+5").unwrap(), (MOD_NOREPEAT.0 | MOD_ALT.0, b'5' as u32));
        assert_eq!(parse_hotkey("Alt+F").unwrap(), (MOD_NOREPEAT.0 | MOD_ALT.0, b'F' as u32));
        assert_eq!(parse_hotkey("Alt+S").unwrap(), (MOD_NOREPEAT.0 | MOD_ALT.0, b'S' as u32));
        assert_eq!(parse_hotkey("Alt+~").unwrap(), (MOD_NOREPEAT.0 | MOD_ALT.0, VK_OEM_3.0 as u32));
        assert!(parse_hotkey("F3").is_ok());
        assert!(parse_hotkey("PrintScreen").is_ok());
        assert_eq!(parse_optional_hotkey("  ").unwrap(), None);
        for bad in ["Alt", "S", "Alt+F+S", "Alt+Alt+F", "Alt++F"] {
            assert!(parse_hotkey(bad).is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn hotkey_format_roundtrips_with_parser() {
        for sample in ["Alt+1", "Ctrl+Shift+A", "Alt+~", "F4", "PrintScreen"] {
            let (mods, vk) = parse_hotkey(sample).unwrap();
            let formatted = format_hotkey(mods, vk).unwrap();
            assert_eq!(formatted, sample);
            assert_eq!(parse_hotkey(&formatted).unwrap(), (mods, vk));
        }
        assert!(format_hotkey(0, b'A' as u32).is_none());
    }

    #[test]
    fn png_save_unique_and_bgra_conversion_roundtrip() {
        let dir = TempDir::new();
        let bgra = vec![40, 10, 240, 255, 5, 4, 3, 255];
        let c = PinContent::from_bgra(2, 1, &bgra).unwrap();
        let p1 = c.save_unique(dir.path(), "Pin_20261211_100000").unwrap();
        let p2 = c.save_unique(dir.path(), "Pin_20261211_100000").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(
            image::open(&p1).unwrap().into_rgba8().into_raw(),
            vec![240, 10, 40, 255, 3, 4, 5, 255]
        );
        assert_eq!(p2.file_name().unwrap(), "Pin_20261211_100000_1.png");
    }

    #[test]
    fn failed_encoding_preserves_existing_file_and_leaves_no_temp() {
        let dir = TempDir::new();
        let dest = dir.path().join("keep.png");
        fs::write(&dest, b"original").unwrap();
        let bad = PinContent::Image { width: 2, height: 2, rgba: vec![0; 4] };
        assert!(bad.save_unique(dir.path(), "keep").is_err());
        assert!(bad.save_as(&dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn settings_v2_atomic_store_and_load() {
        let dir = TempDir::new();
        let path = dir.path().join("settings.json");
        let mut s = AppSettings::default();
        s.hotkeys.shot = "Ctrl+Alt+1".into();
        s.hotkeys.pin = "Alt+~".into();
        s.hotkeys.ocr = String::new();
        s.dirs.shots = dir.path().join("Shots");
        s.dirs.quick_save = dir.path().join("DesktopOut");
        s.ollama_model = "qwen2.5:3b".into();
        s.store(&path).unwrap();
        let loaded = load_settings(&path);
        assert_eq!(loaded, s);
    }

    #[test]
    fn legacy_v1_pin_settings_migrates_without_losing_data() {
        let dir = TempDir::new();
        let legacy_path = dir.path().join("pin_settings.json");
        let v2_path = dir.path().join("settings.json");
        fs::write(
            &legacy_path,
            r#"{"folder":"D:\\MyShots","pin_key":"Alt+~","save_key":"Alt+A"}"#,
        )
        .unwrap();

        let loaded = load_settings(&v2_path);
        assert_eq!(loaded.version, SETTINGS_VERSION);
        assert_eq!(loaded.dirs.quick_save, PathBuf::from(r"D:\MyShots"));
        assert_eq!(loaded.hotkeys.pin, "Alt+~");
        assert_eq!(loaded.hotkeys.quick_save, "Alt+A");
        assert_eq!(loaded.hotkeys.shot, "Alt+1");
        assert_eq!(loaded.hotkeys.translate, "Alt+5");
        assert_eq!(loaded.ollama_model, DEFAULT_OLLAMA_MODEL);
        // Migrated v2 file is created and legacy file stays untouched.
        assert!(v2_path.exists());
        assert!(legacy_path.exists());
    }
}
