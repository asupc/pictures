//! Pictures 主应用：单个自绘 HWND（Direct2D/DirectWrite 绘制全部界面 chrome）：
//! 深色标题栏、画布与悬浮工具栏、胶片栏、右侧详情/OCR 面板、模态设置弹窗与 toast；
//! 后台解码 / 缩略图 / OCR 线程、键盘鼠标交互、确定性状态文件输出。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, MonitorFromWindow, ScreenToClient,
    UpdateWindow, HBRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::Graphics::Imaging::IWICImagingFactory;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ADD,
    VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RIGHT,
    VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::assoc::{self, Settings};
use crate::decode::{self, DecodedImage, ThumbData};
use crate::ocr::{self, OcrJob, OcrOutcome, OcrShared};
use crate::render::{Align, Color, FontKind, Icon, Rect, Renderer};
use crate::util;
use crate::Args;

// ---------------- 视觉规范（对照 index.html :root 深色主题） ----------------

const BG: Color = Color::hex(0x17181B);
const PANEL: Color = Color::hex(0x202226);
const STAGE: Color = Color::hex(0x141518);
const GRID: Color = Color::hex(0x1D1F24);
const HOVER: Color = Color::hex(0x2C2F36);
const ACTIVE: Color = Color::hex(0x373A44);
const ELEV: Color = Color::hex(0x212328);
const CARD: Color = Color::hex(0x17181B);
const TEXT: Color = Color::hex(0xF2F3F5);
const TEXT2: Color = Color::hex(0xA8ADB8);
const TEXT3: Color = Color::hex(0x6F7582);
const ACCENT: Color = Color::hex(0x3B8BFF);
const BLUE_HOVER: Color = Color::hex(0x4F9AFF);
const GREEN: Color = Color::hex(0x26C281);
const ORANGE: Color = Color::hex(0xFFB347);
const RED: Color = Color::hex(0xE5484D);
const TOAST_BG: Color = Color::hex(0x20242D);
const LINE: Color = Color::rgba(1.0, 1.0, 1.0, 0.08);
const LINE_STRONG: Color = Color::rgba(1.0, 1.0, 1.0, 0.14);
const ACCENT_SOFT: Color = Color::rgba(59.0 / 255.0, 139.0 / 255.0, 1.0, 0.16);
const PILL: Color = Color::rgba(30.0 / 255.0, 32.0 / 255.0, 37.0 / 255.0, 0.94);
const ORANGE_SOFT: Color = Color::rgba(1.0, 179.0 / 255.0, 71.0 / 255.0, 0.14);
const MASK: Color = Color::rgba(0.0, 0.0, 0.0, 0.52);
const CLEAR: Color = Color::rgba(0.0, 0.0, 0.0, 0.0);

// ---------------- 尺寸常量（96 DPI 逻辑像素） ----------------

const TITLE_H: f32 = 36.0;
const PANEL_MIN_W: f32 = 220.0;
const FILM_H: f32 = 102.0;
const TB_H: f32 = 44.0;
const TB_TOP: f32 = 14.0;
const THUMB_W: f32 = 108.0;
const THUMB_H: f32 = 74.0;
const THUMB_GAP: f32 = 8.0;
const FILM_HEAD_W: f32 = 66.0;
const FILM_LEFT_PAD: f32 = 14.0;
const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 32.0;
const MAX_THUMBS: usize = 200;
const MIN_WIN_W: f32 = 900.0;
const MIN_WIN_H: f32 = 560.0;

// 窗口消息
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APP_LOAD_DONE: u32 = WM_APP + 10;
const WM_APP_THUMB_DONE: u32 = WM_APP + 12;

// 定时器
const TIMER_CLOSE: usize = 1;
const TIMER_ANIM: usize = 2;

// ---------------- 后台任务结构 ----------------

struct LoadJob {
    generation: u64,
    path: PathBuf,
}

struct LoadOutcome {
    generation: u64,
    path: PathBuf,
    result: Result<DecodedImage, String>,
}

struct ThumbJob {
    generation: u64,
    items: Vec<(usize, PathBuf)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelTab {
    Info,
    Ocr,
}

impl PanelTab {
    fn as_str(self) -> &'static str {
        match self {
            PanelTab::Info => "info",
            PanelTab::Ocr => "ocr",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OcrStatus {
    Idle,
    Running,
    Done,
    Disabled,
}

impl OcrStatus {
    fn as_str(self) -> &'static str {
        match self {
            OcrStatus::Idle => "idle",
            OcrStatus::Running => "running",
            OcrStatus::Done => "done",
            OcrStatus::Disabled => "disabled",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ButtonJson {
    id: String,
    label: String,
    cx: i32,
    cy: i32,
    w: i32,
    h: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StateJson {
    current_path: String,
    file_name: String,
    index: usize,
    count: usize,
    zoom: f64,
    fit_zoom: f64,
    pan_x: f64,
    pan_y: f64,
    rotation: i32,
    img_width: u32,
    img_height: u32,
    ocr_status: &'static str,
    ocr_lines: Vec<String>,
    ocr_box_count: usize,
    show_ocr_boxes: bool,
    panel_tab: &'static str,
    info_text: String,
    hwnd: isize,
    buttons: Vec<ButtonJson>,
    window_rect: [i32; 4],
}

// ---------------- 界面布局数据结构 ----------------

#[derive(Clone)]
struct UiBtn {
    id: String,
    label: String,
    rect: Rect,
}

#[derive(Clone)]
enum TbKind {
    Icon { icon: Icon },
    IconLabel { icon: Icon, label: String },
    Text { label: String },
    Counter { text: String },
    Sep,
}

#[derive(Clone)]
struct TbItem {
    kind: TbKind,
    rect: Rect,
    id: String,
    active: bool,
}

#[derive(Clone)]
struct PanelTabs {
    bar: Rect,
    info: Rect,
    ocr: Rect,
    close: Rect,
    ocr_count_text: String,
    active: PanelTab,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InfoCardKind {
    Basic,
    Path,
    Exif,
    Gps,
}

#[derive(Clone)]
struct InfoCard {
    kind: InfoCardKind,
    rect: Rect,
    title: Rect,
    edit: Rect,
    title_text: String,
    tag: Option<String>,
    placeholder: Option<Rect>,
}

#[derive(Clone)]
struct InfoLayout {
    cards: Vec<InfoCard>,
    copy_path: Rect,
    open_folder: Rect,
    copy_gps: Option<Rect>,
    open_map: Option<Rect>,
}

#[derive(Clone)]
struct OcrLayout {
    switch_card: Rect,
    sw_auto: Rect,
    sw_boxes: Rect,
    copy_all: Rect,
    export_txt: Rect,
    rerun: Rect,
    batch: Rect,
    hint: Rect,
    result_card: Rect,
    result_title: Rect,
    edit: Rect,
}

#[derive(Clone)]
enum KeyTokKind {
    Kbd,
    Text,
}

#[derive(Clone)]
struct KeyTok {
    kind: KeyTokKind,
    text: String,
    rect: Rect,
}

#[derive(Clone)]
struct ExtCell {
    ext: String,
    rect: Rect,
}

#[derive(Clone)]
struct ModalLayout {
    rect: Rect,
    head: Rect,
    close: Rect,
    nav_rect: Rect,
    nav: [Rect; 3],
    content_clip: Rect,
    content_x: f32,
    content_w: f32,
    banner: Rect,
    banner_btn: Rect,
    banner_btn_label: String,
    heading_y: f32,
    ext_all: Rect,
    ext_none: Rect,
    ext_cells: Vec<ExtCell>,
    note: Rect,
    sys_btn: Rect,
    radio1: Rect,
    radio2: Rect,
    ocr_card: Rect,
    sw_auto: Rect,
    sw_boxes: Rect,
    ocr_hint: Rect,
    key_rows: Vec<(String, Vec<KeyTok>, Rect)>,
}

struct Layout {
    w: f32,
    title: Rect,
    logo: Rect,
    name_text: String,
    name_rect: Rect,
    pics_x: f32,
    show_pics: bool,
    badge: Rect,
    badge_text: String,
    badge_registered: bool,
    crumb: Rect,
    crumb_text: String,
    win_min: Rect,
    win_max: Rect,
    win_close: Rect,
    maximized: bool,
    canvas: Rect,
    film: Rect,
    film_head: Rect,
    film_scroll: Rect,
    thumbs: Vec<(usize, Rect)>,
    panel: Option<Rect>,
    tabs: Option<PanelTabs>,
    body: Option<Rect>,
    tb: Rect,
    tb_items: Vec<TbItem>,
    arrow_prev: Rect,
    arrow_next: Rect,
    status_pill: Option<Rect>,
    status_parts: Vec<(String, bool, bool)>,
    info: Option<InfoLayout>,
    ocr: Option<OcrLayout>,
    panel_max_scroll: f32,
    modal: Option<ModalLayout>,
    buttons: Vec<UiBtn>,
}

// ---------------- 信息文本解析 ----------------

#[derive(Default, Clone)]
struct InfoParts {
    basic: Vec<String>,
    path: String,
    exif: Vec<String>,
    gps: Vec<String>,
    format: String,
}

fn parse_info_parts(info_text: &str) -> InfoParts {
    let mut p = InfoParts::default();
    let mut section = 0u8;
    for raw in info_text.lines() {
        let line = raw.trim_end_matches('\r');
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t == "【EXIF 信息】" {
            section = 1;
            continue;
        }
        if t == "【GPS 位置】" {
            section = 2;
            continue;
        }
        match section {
            0 => {
                if let Some(v) = line.strip_prefix("文件路径：") {
                    p.path = v.to_string();
                } else {
                    if let Some(v) = line.strip_prefix("格式：") {
                        p.format = v.trim().to_string();
                    }
                    p.basic.push(line.to_string());
                }
            }
            1 => p.exif.push(line.to_string()),
            _ => p.gps.push(line.to_string()),
        }
    }
    p
}

// ---------------- 小工具 ----------------

// 解除输入法上下文绑定：本程序无原生文本输入，避免中文输入法把字母快捷键吞成 VK_PROCESSKEY
#[link(name = "imm32")]
extern "system" {
    fn ImmAssociateContext(hwnd: *mut c_void, himc: *mut c_void) -> *mut c_void;
}

unsafe fn detach_ime(hwnd: HWND) {
    let _ = ImmAssociateContext(hwnd.0, std::ptr::null_mut());
}

fn lparam_x(lparam: LPARAM) -> i32 {
    (lparam.0 & 0xFFFF) as i16 as i32
}

fn lparam_y(lparam: LPARAM) -> i32 {
    ((lparam.0 >> 16) & 0xFFFF) as i16 as i32
}

fn is_descendant(mut h: HWND, ancestor: HWND) -> bool {
    unsafe {
        let mut guard = 0;
        loop {
            if h == ancestor {
                return true;
            }
            if h.0.is_null() || guard > 64 {
                return false;
            }
            match GetParent(h) {
                Ok(p) if !p.0.is_null() => h = p,
                _ => return false,
            }
            guard += 1;
        }
    }
}

/// 近似文本宽度（用于布局测量，与 DirectWrite 实际渲染误差在 1-2px 内）
fn tw(s: &str, size: f32, mono: bool) -> f32 {
    let mut w = 0.0;
    for ch in s.chars() {
        w += if ch as u32 >= 0x2E80 {
            size
        } else if mono {
            size * 0.60
        } else {
            size * 0.56
        };
    }
    w
}

/// 双击选词：返回 pos 所在非空白词的 UTF-16 区间（落在空白上时取相邻词）
fn word_bounds_utf16(u: &[u16], pos: usize) -> (usize, usize) {
    let len = u.len();
    if len == 0 {
        return (0, 0);
    }
    let is_ws = |c: u16| char::from_u32(c as u32).map(|ch| ch.is_whitespace()).unwrap_or(false);
    let mut p = pos.min(len);
    if p == len || is_ws(u[p]) {
        let mut q = p;
        while q < len && is_ws(u[q]) {
            q += 1;
        }
        if q < len {
            p = q;
        } else {
            let mut q = p;
            while q > 0 && is_ws(u[q - 1]) {
                q -= 1;
            }
            if q == 0 {
                return (0, 0);
            }
            p = q - 1;
        }
    }
    let mut a = p;
    let mut b = p + 1;
    while a > 0 && !is_ws(u[a - 1]) {
        a -= 1;
    }
    while b < len && !is_ws(u[b]) {
        b += 1;
    }
    (a, b)
}

fn scan_folder(dir: &Path, exts: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                let e = ext.to_lowercase();
                if exts.iter().any(|x| *x == e) {
                    out.push(p);
                }
            }
        }
    }
    util::sort_paths_natural(&mut out);
    out
}

fn key_row_data() -> Vec<(&'static str, Vec<(&'static str, bool)>)> {
    vec![
        ("上一张 / 下一张", vec![("←", true), ("↑", true), ("/", false), ("→", true), ("↓", true), ("或", false), ("PgUp", true), ("PgDn", true)]),
        ("以光标为中心放大 / 缩小", vec![("鼠标滚轮", true), ("或", false), ("+", true), ("-", true)]),
        ("适应窗口 / 原始尺寸 100%", vec![("0", true), ("1", true), ("或", false), ("双击图片", true)]),
        ("向右旋转 90°", vec![("R", true)]),
        ("识别文字 / 切换文字面板", vec![("E", true)]),
        ("复制选中的文字", vec![("Ctrl", true), ("+", false), ("C", true)]),
        ("详情面板", vec![("I", true)]),
        ("关闭弹窗 / 收起面板 / 关闭窗口", vec![("Esc", true)]),
    ]
}

// ---------------- 窗口类注册 ----------------

fn register_classes(hinst: HINSTANCE) -> Result<(), String> {
    unsafe {
        let cursor = LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default();
        let icon = LoadIconW(hinst, PCWSTR(1 as *const u16)).unwrap_or_default();
        let main_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(main_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("PicturesWindowClass"),
        };
        if RegisterClassW(&main_wc) == 0 {
            return Err("RegisterClassW(PicturesWindowClass) 失败".into());
        }
        let host_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(host_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("PicturesHostClass"),
        };
        if RegisterClassW(&host_wc) == 0 {
            return Err("RegisterClassW(PicturesHostClass) 失败".into());
        }
        Ok(())
    }
}

// ---------------- 入口 ----------------

pub fn run(args: Args) {
    unsafe {
        // Per-Monitor V2 DPI 感知
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hmodule = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(hmodule.0);
        if let Err(e) = register_classes(hinst) {
            eprintln!("[Pictures] {e}");
            return;
        }
        let scale = (GetDpiForSystem().max(96) as f32) / 96.0;
        let win_w = ((1320.0 * scale) as i32).min(GetSystemMetrics(SM_CXSCREEN).max(640) - 60);
        let win_h = ((840.0 * scale) as i32).min(GetSystemMetrics(SM_CYSCREEN).max(480) - 60);
        let win_x = (GetSystemMetrics(SM_CXSCREEN) - win_w) / 2;
        let win_y = ((GetSystemMetrics(SM_CYSCREEN) - win_h) / 3).max(0);
        let title = HSTRING::from("Pictures");
        let style = WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU;
        let hwnd = match CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("PicturesWindowClass"),
            &title,
            style,
            win_x,
            win_y,
            win_w.max(200),
            win_h.max(200),
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                eprintln!("[Pictures] 创建主窗口失败: {e}");
                return;
            }
        };

        let app_ptr = match App::create(hwnd, hinst, &args) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[Pictures] 初始化失败：{e}");
                let _ = DestroyWindow(hwnd);
                return;
            }
        };

        // 深色模式 + Windows 11 圆角
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const DWM_WINDOW_CORNER_PREFERENCE as *const c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let host = (&*app_ptr).host;
        let _ = SetFocus(host);
        if let Some(ms) = args.close_after_ms {
            SetTimer(hwnd, TIMER_CLOSE, ms.min(u32::MAX as u64) as u32, None);
        }

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, HWND::default(), 0, 0);
            if ret.0 <= 0 {
                break;
            }
            let app = &mut *app_ptr;
            // 子控件（EDIT）焦点下的快捷键与滚轮在消息泵层面统一拦截
            if msg.message == WM_KEYDOWN && msg.hwnd != hwnd && is_descendant(msg.hwnd, hwnd) {
                if app.handle_key(msg.wParam.0 as u16) {
                    continue;
                }
            } else if msg.message == WM_MOUSEWHEEL && msg.hwnd != hwnd && is_descendant(msg.hwnd, hwnd) {
                let x = lparam_x(msg.lParam);
                let y = lparam_y(msg.lParam);
                let delta = ((msg.wParam.0 >> 16) & 0xFFFF) as i16 as i32;
                app.on_wheel(x, y, delta);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(Box::from_raw(app_ptr));
    }
}

// ---------------- 渲染宿主子窗口过程 ----------------

unsafe extern "system" fn host_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            app.render_now();
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            app.on_mouse_move(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            app.on_mouse_leave();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            app.on_lbutton_down(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            app.on_lbutton_up(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            app.on_dblclick(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let x = lparam_x(lparam);
            let y = lparam_y(lparam);
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            app.on_wheel(x, y, delta);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if hit_test == (HTCLIENT as u32) {
                let cur = app.cursor_for_pos();
                SetCursor(cur);
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_KEYDOWN => {
            app.handle_key(wparam.0 as u16);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------- 主窗口过程 ----------------

unsafe extern "system" fn main_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;
    match msg {
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_NCACTIVATE => LRESULT(1),
        WM_NCHITTEST => {
            let sx = lparam_x(lparam);
            let sy = lparam_y(lparam);
            let mut rc = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rc);
            if !IsZoomed(hwnd).as_bool() {
                let b = (7.0 * app.scale) as i32;
                let c = (10.0 * app.scale) as i32;
                let left = sx < rc.left + b;
                let right = sx >= rc.right - b;
                let top = sy < rc.top + b;
                let bottom = sy >= rc.bottom - b;
                let cl = sx < rc.left + c;
                let cr = sx >= rc.right - c;
                let ct = sy < rc.top + c;
                let cb = sy >= rc.bottom - c;
                if cl && ct {
                    return LRESULT(HTTOPLEFT as isize);
                }
                if cr && ct {
                    return LRESULT(HTTOPRIGHT as isize);
                }
                if cl && cb {
                    return LRESULT(HTBOTTOMLEFT as isize);
                }
                if cr && cb {
                    return LRESULT(HTBOTTOMRIGHT as isize);
                }
                if left {
                    return LRESULT(HTLEFT as isize);
                }
                if right {
                    return LRESULT(HTRIGHT as isize);
                }
                if top {
                    return LRESULT(HTTOP as isize);
                }
                if bottom {
                    return LRESULT(HTBOTTOM as isize);
                }
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = (MIN_WIN_W * app.scale) as i32;
            mmi.ptMinTrackSize.y = (MIN_WIN_H * app.scale) as i32;
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                mmi.ptMaxPosition.x = mi.rcWork.left - mi.rcMonitor.left;
                mmi.ptMaxPosition.y = mi.rcWork.top - mi.rcMonitor.top;
                mmi.ptMaxSize.x = mi.rcWork.right - mi.rcWork.left;
                mmi.ptMaxSize.y = mi.rcWork.bottom - mi.rcWork.top;
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                let _ = MoveWindow(app.host, 0, 0, w as i32, h as i32, false);
                app.renderer.resize(w, h);
                app.on_client_size_changed();
            }
            LRESULT(0)
        }
        WM_MOVE => {
            if app.ready {
                app.write_state();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi >= 48 {
                app.scale = new_dpi as f32 / 96.0;
            }
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            app.on_client_size_changed();
            LRESULT(0)
        }
        WM_NCLBUTTONDBLCLK => {
            if wparam.0 as u32 == HTCAPTION {
                app.toggle_maximize();
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_MOUSEMOVE => {
            app.on_mouse_move(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            app.on_mouse_leave();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            app.on_lbutton_down(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            app.on_lbutton_up(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            app.on_dblclick(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let x = lparam_x(lparam);
            let y = lparam_y(lparam);
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            app.on_wheel(x, y, delta);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_test = (lparam.0 & 0xFFFF) as u32;
            if hit_test == (HTCLIENT as u32) {
                let cur = app.cursor_for_pos();
                SetCursor(cur);
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_KEYDOWN => {
            app.handle_key(wparam.0 as u16);
            LRESULT(0)
        }
        WM_APP_LOAD_DONE => {
            app.on_load_done();
            LRESULT(0)
        }
        ocr::WM_APP_OCR_DONE => {
            app.on_ocr_done();
            LRESULT(0)
        }
        WM_APP_THUMB_DONE => {
            app.on_thumb_done();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_CLOSE {
                let _ = DestroyWindow(hwnd);
            } else if wparam.0 == TIMER_ANIM {
                app.render_now();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[derive(Clone)]
struct TextRegion {
    idx: usize,
    text: String,
    rect: Rect,
    /// 可见视口（面板内容区），命中测试必须同时落在视口内
    clip: Rect,
}

#[derive(Clone, Copy)]
struct Sel {
    region: usize,
    anchor: usize,
    focus: usize,
}

/// 图片 OCR 文本层中的位置（行号 + 该行 UTF-16 字符下标）
#[derive(Clone, Copy, PartialEq, Eq)]
struct ImgTextPos {
    line: usize,
    pos: usize,
}

impl ImgTextPos {
    fn key(self) -> (usize, usize) {
        (self.line, self.pos)
    }
}

/// 图片 OCR 文本层选区
#[derive(Clone, Copy)]
struct ImgSel {
    anchor: ImgTextPos,
    focus: ImgTextPos,
}

// ---------------- App 主体 ----------------

pub struct App {
    hwnd: HWND,
    host: HWND,
    wic: IWICImagingFactory,
    renderer: Renderer,
    scale: f32,
    client_w: f32,
    client_h: f32,
    ready: bool,
    supported_exts: Vec<String>,
    settings: Settings,
    registered: bool,

    info_parts: InfoParts,
    // 自绘可选择文本块
    text_regions: Vec<TextRegion>,
    sel: Option<Sel>,
    selecting: bool,
    img_sel: Option<ImgSel>,
    img_selecting: bool,

    // 文件列表
    folder: Option<PathBuf>,
    files: Vec<PathBuf>,
    index: usize,

    // 当前图片
    loaded_path: Option<PathBuf>,
    img_w: u32,
    img_h: u32,
    info_text: String,
    gps_plain: Option<String>,

    // 视图
    zoom: f32,
    fit_zoom: f32,
    pan_x: f32,
    pan_y: f32,
    rotation: i32,
    fit_mode: bool,
    dragging: bool,
    drag_last: (f32, f32),

    // 面板
    panel_open: bool,
    panel_tab: PanelTab,
    panel_w: f32,
    panel_resizing: bool,
    panel_drag_offset: f32,
    panel_scroll: f32,

    // 胶片栏
    film_offset: usize,

    // 设置弹窗（自绘模态）
    modal_open: bool,
    modal_nav: usize,
    modal_scroll: f32,
    modal_max_scroll: f32,

    // 交互缓存
    hover: Option<String>,
    pressed: Option<String>,
    mouse_in_stage: bool,
    cur_buttons: Vec<UiBtn>,
    cur_canvas: Rect,
    cur_film: Rect,
    cur_title: Rect,
    cur_panel: Option<Rect>,
    cur_panel_body: Option<Rect>,
    cur_modal: Option<Rect>,

    // Toast / 动画
    toast_text: String,
    toast_until: Option<Instant>,
    ocr_done_at: Option<Instant>,
    ocr_started: Instant,
    anim_on: bool,

    // OCR
    ocr_status: OcrStatus,
    ocr_lines: Vec<String>,
    ocr_boxes: Vec<[f32; 4]>,
    ocr_show_boxes: bool,
    ocr_gen: u64,
    ocr_error: Option<String>,
    ocr_tx: Sender<OcrJob>,
    ocr_shared: Arc<OcrShared>,

    // 解码
    load_gen: u64,
    load_tx: Sender<LoadJob>,
    load_latest: Arc<AtomicU64>,
    load_shared: Arc<Mutex<Option<LoadOutcome>>>,
    loading: bool,

    // 缩略图
    thumb_gen: u64,
    thumb_tx: Sender<ThumbJob>,
    thumb_latest: Arc<AtomicU64>,
    thumb_shared: Arc<Mutex<Vec<(u64, ThumbData)>>>,

    state_file: Option<PathBuf>,
}

// ---------------- App 实现 ----------------

impl App {
    unsafe fn create(hwnd: HWND, hinst: HINSTANCE, args: &Args) -> Result<*mut App, String> {
        let wic = decode::create_wic_factory()?;
        let mut supported_exts = decode::base_ext_list();
        for e in assoc::EXTRA_EXTS {
            if decode::has_wic_codec(&wic, e) {
                supported_exts.push((*e).to_string());
            }
        }
        let settings = assoc::load_settings(&supported_exts);

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let scale = (GetDpiForWindow(hwnd).max(96) as f32) / 96.0;
        let host = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PicturesHostClass"),
            w!(""),
            WS_CHILD | WS_VISIBLE,
            0,
            0,
            rc.right.max(1),
            rc.bottom.max(1),
            hwnd,
            HMENU::default(),
            hinst,
            None,
        )
        .map_err(|e| format!("创建渲染宿主窗口失败: {e}"))?;
        let renderer = Renderer::new(host, rc.right.max(1) as u32, rc.bottom.max(1) as u32)?;
        detach_ime(hwnd);
        detach_ime(host);

        // ---- 后台线程 ----
        let (ocr_tx, ocr_rx) = channel::<OcrJob>();
        let ocr_shared = Arc::new(OcrShared {
            outcome: Mutex::new(None),
            latest_gen: AtomicU64::new(0),
        });
        ocr::spawn_worker(hwnd.0 as isize, ocr_rx, ocr_shared.clone());

        let (load_tx, load_rx) = channel::<LoadJob>();
        let load_latest = Arc::new(AtomicU64::new(0));
        let load_shared: Arc<Mutex<Option<LoadOutcome>>> = Arc::new(Mutex::new(None));
        {
            let latest = load_latest.clone();
            let shared = load_shared.clone();
            let hwnd_val = hwnd.0 as isize;
            std::thread::Builder::new()
                .name("pictures-loader".into())
                .spawn(move || {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    }
                    let factory = decode::create_wic_factory();
                    for job in load_rx {
                        if job.generation != latest.load(Ordering::SeqCst) {
                            continue;
                        }
                        let result = match &factory {
                            Ok(f) => decode::decode_full(f, &job.path),
                            Err(e) => Err(e.clone()),
                        };
                        if job.generation != latest.load(Ordering::SeqCst) {
                            continue;
                        }
                        if let Ok(mut g) = shared.lock() {
                            *g = Some(LoadOutcome {
                                generation: job.generation,
                                path: job.path,
                                result,
                            });
                        }
                        unsafe {
                            let _ = PostMessageW(HWND(hwnd_val as *mut c_void), WM_APP_LOAD_DONE, WPARAM(0), LPARAM(0));
                        }
                    }
                })
                .map_err(|e| format!("启动解码线程失败: {e}"))?;
        }

        let (thumb_tx, thumb_rx) = channel::<ThumbJob>();
        let thumb_latest = Arc::new(AtomicU64::new(0));
        let thumb_shared: Arc<Mutex<Vec<(u64, ThumbData)>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let latest = thumb_latest.clone();
            let shared = thumb_shared.clone();
            let hwnd_val = hwnd.0 as isize;
            std::thread::Builder::new()
                .name("pictures-thumbs".into())
                .spawn(move || {
                    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    }
                    let factory = decode::create_wic_factory();
                    let Ok(f) = factory else { return };
                    for job in thumb_rx {
                        if job.generation != latest.load(Ordering::SeqCst) {
                            continue;
                        }
                        for (idx, path) in job.items {
                            if job.generation != latest.load(Ordering::SeqCst) {
                                break;
                            }
                            if let Ok((w, h, pixels)) = decode::decode_thumb(&f, &path, 160) {
                                if job.generation != latest.load(Ordering::SeqCst) {
                                    break;
                                }
                                if let Ok(mut g) = shared.lock() {
                                    g.push((
                                        job.generation,
                                        ThumbData {
                                            index: idx,
                                            width: w,
                                            height: h,
                                            pixels,
                                        },
                                    ));
                                }
                                unsafe {
                                    let _ = PostMessageW(HWND(hwnd_val as *mut c_void), WM_APP_THUMB_DONE, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                    }
                })
                .map_err(|e| format!("启动缩略图线程失败: {e}"))?;
        }

        // ---- 初始文件列表 ----
        let mut files: Vec<PathBuf> = Vec::new();
        let mut folder: Option<PathBuf> = None;
        let mut start_index = 0usize;
        if let Some(dir_arg) = &args.folder {
            let dir = util::abs_path(Path::new(dir_arg));
            files = scan_folder(&dir, &supported_exts);
            start_index = args.index.unwrap_or(0);
            folder = Some(dir);
        } else if let Some(path_arg) = &args.path {
            let abs = util::abs_path(Path::new(path_arg));
            if let Some(dir) = abs.parent().map(|d| d.to_path_buf()) {
                let scanned = scan_folder(&dir, &supported_exts);
                let target = abs.to_string_lossy().to_lowercase();
                if let Some(pos) = scanned.iter().position(|x| x.to_string_lossy().to_lowercase() == target) {
                    files = scanned;
                    start_index = pos;
                } else {
                    files = vec![abs.clone()];
                    start_index = 0;
                }
                folder = Some(dir);
            } else {
                files = vec![abs];
            }
        }

        let state_file = args.state_file.as_ref().map(PathBuf::from);
        let registered = assoc::is_registered();

        let cw = (rc.right as f32) / scale;
        let ch = (rc.bottom as f32) / scale;
        let initial_panel_tab = if settings.panel_tab == "ocr" { PanelTab::Ocr } else { PanelTab::Info };
        let initial_panel_w = (settings.panel_width as f32).max(PANEL_MIN_W);

        let mut app = Box::new(App {
            hwnd,
            host,
            wic,
            renderer,
            scale,
            client_w: cw.max(1.0),
            client_h: ch.max(1.0),
            ready: false,
            supported_exts,
            settings,
            registered,
            info_parts: InfoParts::default(),
            text_regions: Vec::new(),
            sel: None,
            selecting: false,
            img_sel: None,
            img_selecting: false,
            folder,
            files,
            index: 0,
            loaded_path: None,
            img_w: 0,
            img_h: 0,
            info_text: String::new(),
            gps_plain: None,
            zoom: 1.0,
            fit_zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            rotation: 0,
            fit_mode: true,
            dragging: false,
            drag_last: (0.0, 0.0),
            panel_open: true,
            panel_tab: initial_panel_tab,
            panel_w: initial_panel_w,
            panel_resizing: false,
            panel_drag_offset: 0.0,
            panel_scroll: 0.0,
            film_offset: 0,
            modal_open: false,
            modal_nav: 0,
            modal_scroll: 0.0,
            modal_max_scroll: 0.0,
            hover: None,
            pressed: None,
            mouse_in_stage: false,
            cur_buttons: Vec::new(),
            cur_canvas: Rect::default(),
            cur_film: Rect::default(),
            cur_title: Rect::default(),
            cur_panel: None,
            cur_panel_body: None,
            cur_modal: None,
            toast_text: String::new(),
            toast_until: None,
            ocr_done_at: None,
            ocr_started: Instant::now(),
            anim_on: false,
            ocr_status: OcrStatus::Idle,
            ocr_lines: Vec::new(),
            ocr_boxes: Vec::new(),
            ocr_show_boxes: false,
            ocr_gen: 0,
            ocr_error: None,
            ocr_tx,
            ocr_shared,
            load_gen: 0,
            load_tx,
            load_latest,
            load_shared,
            loading: false,
            thumb_gen: 0,
            thumb_tx,
            thumb_latest,
            thumb_shared,
            state_file,
        });

        let ptr: *mut App = &mut *app;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        SetWindowLongPtrW(host, GWLP_USERDATA, ptr as isize);

        app.update_client_size();
        app.ready = true;
        app.layout_all();
        app.update_title();
        app.render_now();
        if !app.files.is_empty() {
            let idx = start_index % app.files.len();
            app.open_index(idx);
            app.start_thumbs();
        } else {
            app.write_state();
        }
        Ok(Box::into_raw(app))
    }

    fn update_client_size(&mut self) {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            self.client_w = (rc.right as f32 / self.scale).max(1.0);
            self.client_h = (rc.bottom as f32 / self.scale).max(1.0);
        }
    }

    fn on_client_size_changed(&mut self) {
        self.update_client_size();
        self.layout_all();
        self.render_now();
        self.write_state();
    }

    /// 重新布局相关状态（保持与旧接口兼容的入口名）
    fn layout_all(&mut self) {
        // 布局为即时计算（build_layout），这里只做滚动钳制与面板尺寸重算
        self.update_client_size();
        if self.fit_mode && self.img_w > 0 {
            self.recompute_fit();
            self.zoom = self.fit_zoom;
            self.pan_x = 0.0;
            self.pan_y = 0.0;
        } else {
            self.recompute_fit();
        }
    }

    fn update_title(&mut self) {
        let title = match self.files.get(self.index) {
            Some(p) => {
                let name = p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                if name.is_empty() {
                    "Pictures".to_string()
                } else {
                    format!("{} — Pictures", name)
                }
            }
            None => "Pictures".to_string(),
        };
        unsafe {
            let hs = HSTRING::from(title);
            let _ = SetWindowTextW(self.hwnd, &hs);
        }
    }

    fn current_file_name(&self) -> String {
        self.files
            .get(self.index)
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    fn ocr_edit_text(&self) -> String {
        match self.ocr_status {
            OcrStatus::Idle => "尚未识别当前图片文字。\r\n点击「重新识别」或按 E 识别。".to_string(),
            OcrStatus::Running => "正在识别，请稍候…".to_string(),
            OcrStatus::Disabled => {
                "自动文字识别已关闭。\r\n点击「重新识别」或工具栏「文字识别」可识别当前图片。".to_string()
            }
            OcrStatus::Done => {
                if let Some(err) = &self.ocr_error {
                    format!("识别失败：{}", err)
                } else if self.ocr_lines.is_empty() {
                    "未识别到文字".to_string()
                } else {
                    self.ocr_lines.join("\r\n")
                }
            }
        }
    }

    // ---------------- 布局计算 ----------------

    fn build_layout(&mut self) -> Layout {
        let w = self.client_w.max(1.0);
        let h = self.client_h.max(1.0);
        let mut buttons: Vec<UiBtn> = Vec::new();
        let mut pushb = |id: &str, label: &str, rect: Rect| {
            buttons.push(UiBtn { id: id.to_string(), label: label.to_string(), rect });
        };

        let title = Rect::new(0.0, 0.0, w, TITLE_H);

        // ---- 主区域划分 ----
        let panel_open = self.panel_open;
        let panel_w = if panel_open { self.panel_width_effective() } else { 0.0 };
        let stage_w = (w - panel_w).max(80.0);
        let canvas = Rect::new(0.0, TITLE_H, stage_w, (h - TITLE_H - FILM_H).max(40.0));
        let film = Rect::new(0.0, h - FILM_H, stage_w, FILM_H);
        let panel_rect = if panel_open {
            Some(Rect::new(w - panel_w, TITLE_H, panel_w, (h - TITLE_H).max(40.0)))
        } else {
            None
        };

        // ---- 标题栏 ----
        let logo = Rect::new(12.0, 8.0, 20.0, 20.0);
        let win_close = Rect::new(w - 12.0 - 30.0, 5.0, 30.0, 26.0);
        let win_max = Rect::new(win_close.x - 4.0 - 30.0, 5.0, 30.0, 26.0);
        let win_min = Rect::new(win_max.x - 4.0 - 30.0, 5.0, 30.0, 26.0);
        let right_limit = win_min.x - 10.0;

        let file_name = self.current_file_name();
        let name_x = 40.0;
        let pics_w = tw("— Pictures", 12.0, false);
        let (badge_label, badge_text, badge_registered, badge_w) = if self.registered {
            let t = "默认图片查看器".to_string();
            let bw = 8.0 + 10.0 + 3.0 + tw(&t, 11.0, false) + 8.0;
            (t.clone(), t, true, bw)
        } else {
            let t = "设为默认图片查看器".to_string();
            let bw = 8.0 + tw(&t, 11.0, false) + 8.0;
            (t.clone(), t, false, bw)
        };
        let (name_text, name_rect, pics_x, show_pics, badge_x) = if file_name.is_empty() {
            let nm = "Pictures".to_string();
            let r = Rect::new(name_x, 0.0, (right_limit - name_x).max(20.0), TITLE_H);
            let bx = name_x + tw(&nm, 12.0, false) + 12.0;
            (nm, r, 4000.0, false, bx)
        } else {
            let max_name = (right_limit - 10.0 - badge_w - 8.0 - 6.0 - pics_w - name_x).max(36.0);
            let nw = tw(&file_name, 12.0, false).min(max_name);
            let bx = name_x + nw + 6.0 + pics_w + 10.0;
            (
                file_name.clone(),
                Rect::new(name_x, 0.0, max_name, TITLE_H),
                name_x + nw + 6.0,
                true,
                bx,
            )
        };
        let badge = Rect::new(badge_x, 8.0, badge_w, 20.0);
        let crumb_x = badge.right() + 8.0;
        let crumb = Rect::new(crumb_x, 0.0, (right_limit - crumb_x).max(0.0), TITLE_H);
        let crumb_text = self
            .files
            .get(self.index)
            .and_then(|p| p.parent().map(|d| {
                let mut s = d.to_string_lossy().to_string();
                if !s.ends_with('\\') {
                    s.push('\\');
                }
                s
            }))
            .unwrap_or_default();
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        pushb("titleDefault", &badge_label, badge);
        pushb("winMin", "最小化", win_min);
        pushb("winMax", if maximized { "还原" } else { "最大化" }, win_max);
        pushb("winClose", "关闭", win_close);

        // ---- 胶片栏 ----
        let film_head = Rect::new(
            FILM_LEFT_PAD,
            film.y + (FILM_H - 66.0) / 2.0,
            FILM_HEAD_W,
            66.0,
        );
        let film_scroll = Rect::new(film_head.right() + THUMB_GAP, film.y, (film.w - film_head.right() - THUMB_GAP - FILM_LEFT_PAD).max(10.0), FILM_H);
        let step = THUMB_W + THUMB_GAP;
        let vis = (((film_scroll.w + THUMB_GAP) / step).floor() as usize).max(1);
        let len = self.files.len();
        let mut thumbs: Vec<(usize, Rect)> = Vec::new();
        if len > 0 {
            let mut off = self.film_offset;
            if self.index < off {
                off = self.index;
            }
            if self.index >= off + vis {
                off = self.index + 1 - vis;
            }
            let max_off = len.saturating_sub(vis);
            off = off.min(max_off);
            self.film_offset = off;
            let end = (off + vis).min(len);
            for i in off..end {
                let slot = (i - off) as f32;
                let r = Rect::new(
                    film_scroll.x + slot * step,
                    film.y + (FILM_H - THUMB_H) / 2.0,
                    THUMB_W,
                    THUMB_H,
                );
                thumbs.push((i, r));
                let name = self
                    .files
                    .get(i)
                    .and_then(|p| p.file_name())
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                pushb(&format!("thumb_{}", i), &name, r);
            }
        }

        // ---- 悬浮工具栏 ----
        let counter_text = if self.files.is_empty() {
            "0 / 0".to_string()
        } else {
            format!("{} / {}", self.index + 1, self.files.len())
        };
        let zoom_label = util::fmt_zoom(self.zoom);
        let ocr_active = self.panel_open && self.panel_tab == PanelTab::Ocr;
        let info_active = self.panel_open && self.panel_tab == PanelTab::Info;
        let (tb, tb_items) = make_toolbar(canvas, &counter_text, &zoom_label, ocr_active, info_active);
        for it in &tb_items {
            if it.id.is_empty() {
                continue;
            }
            let label = match &it.kind {
                TbKind::Icon { .. } => match it.id.as_str() {
                    "prev" => "上一张",
                    "next" => "下一张",
                    "zoomOut" => "缩小",
                    "zoomIn" => "放大",
                    "fit" => "适应窗口",
                    "rotate" => "旋转",
                    "settings" => "设置",
                    _ => "",
                },
                TbKind::IconLabel { label, .. } => label.as_str(),
                TbKind::Text { label } => label.as_str(),
                _ => "",
            };
            let label = if it.id == "fit" { "适应窗口" } else { label };
            pushb(&it.id, label, it.rect);
        }

        // ---- 左右翻页箭头 ----
        let arrow_prev = Rect::new(canvas.x + 14.0, canvas.y + (canvas.h - 56.0) / 2.0, 42.0, 56.0);
        let arrow_next = Rect::new(canvas.right() - 14.0 - 42.0, canvas.y + (canvas.h - 56.0) / 2.0, 42.0, 56.0);
        pushb("navPrev", "上一张", arrow_prev);
        pushb("navNext", "下一张", arrow_next);

        // ---- 左下状态胶囊 ----
        let mut status_parts: Vec<(String, bool, bool)> = Vec::new();
        let mut status_pill = None;
        if self.loaded_path.is_some() && self.img_w > 0 && self.img_h > 0 {
            let p = self.files.get(self.index);
            let fmt = if !self.info_parts.format.is_empty() {
                self.info_parts.format.clone()
            } else {
                p.and_then(|x| x.extension()).map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default()
            };
            let size = p.and_then(|x| std::fs::metadata(x).ok()).map(|m| util::format_size_short(m.len())).unwrap_or_default();
            status_parts.push((fmt, false, false));
            status_parts.push(("·".into(), false, true));
            status_parts.push((format!("{} × {}", self.img_w, self.img_h), true, false));
            status_parts.push(("·".into(), false, true));
            status_parts.push((size, false, false));
            status_parts.push(("·".into(), false, true));
            status_parts.push((util::fmt_zoom(self.zoom), true, false));
            let mut pw = 22.0;
            for (i, part) in status_parts.iter().enumerate() {
                if i > 0 {
                    pw += 6.0;
                }
                pw += tw(&part.0, if part.1 { 11.0 } else { 11.5 }, part.1);
            }
            let pill = Rect::new(canvas.x + 14.0, canvas.bottom() - 12.0 - 28.0, pw, 28.0);
            status_pill = Some(pill);
        }

        // ---- 面板 ----
        let mut tabs_out = None;
        let mut body_out = None;
        let mut info_out = None;
        let mut ocr_out = None;
        let mut panel_max_scroll = 0.0f32;

        if let Some(panel) = panel_rect {
            let body = Rect::new(panel.x, panel.y + 42.0, panel.w, (panel.h - 42.0).max(10.0));
            body_out = Some(body);

            // 页签栏
            let ocr_count_text = if self.ocr_status == OcrStatus::Running {
                "…".to_string()
            } else {
                format!("{}", self.ocr_lines.len())
            };
            let tab_info_w = 12.0 + tw("详情", 13.0, false) + 12.0;
            let badge_w = tw(&ocr_count_text, 10.0, true) + 10.0;
            let tab_ocr_w = 12.0 + tw("文字", 13.0, false) + 6.0 + badge_w + 12.0;
            let info_tab = Rect::new(panel.x + 12.0, panel.y + 8.0, tab_info_w, 34.0);
            let ocr_tab = Rect::new(info_tab.right() + 4.0, panel.y + 8.0, tab_ocr_w, 34.0);
            let close_tab = Rect::new(panel.right() - 12.0 - 26.0, panel.y + 8.0, 26.0, 26.0);
            let tabs = PanelTabs {
                bar: Rect::new(panel.x, panel.y, panel.w, 42.0),
                info: info_tab,
                ocr: ocr_tab,
                close: close_tab,
                ocr_count_text,
                active: self.panel_tab,
            };
            pushb("panelTabInfo", "详情", info_tab);
            pushb("panelTabOcr", "文字", ocr_tab);
            pushb("panelClose", "收起面板", close_tab);
            tabs_out = Some(tabs);

            let content_x = panel.x + 14.0;
            let cw = panel_w - 28.0;
            let ex = content_x + 12.0;
            let ew = cw - 24.0;

            match self.panel_tab {
                PanelTab::Info => {
                    if self.loaded_path.is_some() && !self.info_text.is_empty() {
                        let parts = self.info_parts.clone();
                        let basic_text = parts.basic.join("\r\n");
                        let exif_text = parts.exif.join("\r\n");
                        let gps_text = parts.gps.join("\r\n");
                        let path_text = if parts.path.is_empty() { "—".to_string() } else { parts.path.clone() };
                        let basic_h = self.renderer.measure_block_height(&basic_text, ew, FontKind::Sans, 12.0, 400) + 2.0;
                        let path_h = self.renderer.measure_block_height(&path_text, ew, FontKind::Sans, 12.0, 400) + 2.0;
                        let exif_h = self.renderer.measure_block_height(&exif_text, ew, FontKind::Sans, 12.0, 400) + 2.0;
                        let has_gps = self.gps_plain.is_some();
                        let gps_h = if has_gps { self.renderer.measure_block_height(&gps_text, ew, FontKind::Sans, 12.0, 400) + 2.0 } else { 20.0 };
                        let h1 = 11.0 + 16.0 + 8.0 + basic_h + 11.0;
                        let h2 = 11.0 + 16.0 + 8.0 + path_h + 8.0 + 28.0 + 11.0;
                        let h3 = 11.0 + 16.0 + 8.0 + exif_h + 11.0;
                        let h4 = if has_gps {
                            11.0 + 16.0 + 8.0 + gps_h + 8.0 + 28.0 + 11.0
                        } else {
                            11.0 + 16.0 + 8.0 + 20.0 + 11.0
                        };
                        let total = 12.0 + h1 + 8.0 + h2 + 8.0 + h3 + 8.0 + h4 + 16.0;
                        panel_max_scroll = (total - body.h).max(0.0);
                        self.panel_scroll = self.panel_scroll.clamp(0.0, panel_max_scroll);
                        let mut y = body.y + 12.0 - self.panel_scroll;

                        let mut cards = Vec::new();
                        // 基本信息
                        let r1 = Rect::new(content_x, y, cw, h1);
                        cards.push(InfoCard {
                            kind: InfoCardKind::Basic,
                            rect: r1,
                            title: Rect::new(ex, y + 11.0, ew, 16.0),
                            edit: Rect::new(ex, y + 35.0, ew, basic_h),
                            title_text: "基本信息".into(),
                            tag: if parts.format.is_empty() { None } else { Some(parts.format.clone()) },
                            placeholder: None,
                        });
                        y += h1 + 8.0;
                        // 存储位置
                        let r2 = Rect::new(content_x, y, cw, h2);
                        let edit2 = Rect::new(ex, y + 35.0, ew, path_h);
                        let btn_y2 = edit2.bottom() + 8.0;
                        let bw2 = (ew - 6.0) / 2.0;
                        let copy_path = Rect::new(ex, btn_y2, bw2, 28.0);
                        let open_folder = Rect::new(ex + bw2 + 6.0, btn_y2, bw2, 28.0);
                        cards.push(InfoCard {
                            kind: InfoCardKind::Path,
                            rect: r2,
                            title: Rect::new(ex, y + 11.0, ew, 16.0),
                            edit: edit2,
                            title_text: "存储位置".into(),
                            tag: None,
                            placeholder: None,
                        });
                        pushb("copyPath", "复制完整路径", copy_path);
                        pushb("openFolder", "打开所在文件夹", open_folder);
                        y += h2 + 8.0;
                        // EXIF
                        let r3 = Rect::new(content_x, y, cw, h3);
                        cards.push(InfoCard {
                            kind: InfoCardKind::Exif,
                            rect: r3,
                            title: Rect::new(ex, y + 11.0, ew, 16.0),
                            edit: Rect::new(ex, y + 35.0, ew, exif_h),
                            title_text: "EXIF 信息".into(),
                            tag: None,
                            placeholder: None,
                        });
                        y += h3 + 8.0;
                        // GPS
                        let r4 = Rect::new(content_x, y, cw, h4);
                        let mut edit4 = Rect::new(ex, y + 35.0, ew, gps_h);
                        let mut copy_gps = None;
                        let mut open_map = None;
                        let mut placeholder = None;
                        if has_gps {
                            let btn_y4 = edit4.bottom() + 8.0;
                            let bw4 = (ew - 6.0) / 2.0;
                            let cg = Rect::new(ex, btn_y4, bw4, 28.0);
                            let om = Rect::new(ex + bw4 + 6.0, btn_y4, bw4, 28.0);
                            pushb("copyGps", "复制经纬度", cg);
                            pushb("openMap", "在地图中查看", om);
                            copy_gps = Some(cg);
                            open_map = Some(om);
                        } else {
                            edit4 = Rect::new(0.0, 0.0, 0.0, 0.0);
                            placeholder = Some(Rect::new(ex, y + 35.0, ew, 20.0));
                        }
                        cards.push(InfoCard {
                            kind: InfoCardKind::Gps,
                            rect: r4,
                            title: Rect::new(ex, y + 11.0, ew, 16.0),
                            edit: edit4,
                            title_text: "拍摄位置（GPS）".into(),
                            tag: if has_gps { Some("● 已读取".into()) } else { None },
                            placeholder,
                        });
                        info_out = Some(InfoLayout {
                            cards,
                            copy_path,
                            open_folder,
                            copy_gps,
                            open_map,
                        });
                    }
                }
                PanelTab::Ocr => {
                    let card_h = 82.0;
                    let rows_h = 28.0;
                    let hint_h = 36.0;
                    let ocr_text = self.ocr_edit_text();
                    let edit_h = self.renderer.measure_block_height(&ocr_text, ew, FontKind::Sans, 12.0, 400) + 2.0;
                    let result_h = 11.0 + 16.0 + 8.0 + edit_h + 11.0;
                    let total = 12.0 + card_h + 10.0 + rows_h + 6.0 + rows_h + 8.0 + hint_h + 8.0 + result_h + 16.0;
                    panel_max_scroll = (total - body.h).max(0.0);
                    self.panel_scroll = self.panel_scroll.clamp(0.0, panel_max_scroll);
                    let mut y = body.y + 12.0 - self.panel_scroll;

                    let switch_card = Rect::new(content_x, y, cw, card_h);
                    let inner_x = content_x + 12.0;
                    let inner_r = content_x + cw - 12.0;
                    let row1 = Rect::new(inner_x, y + 11.0, inner_r - inner_x, 30.0);
                    let sw_w = 30.0;
                    let sw_h = 17.0;
                    let sw_auto = Rect::new(inner_r - sw_w, row1.cy() - sw_h / 2.0, sw_w, sw_h);
                    let row2 = Rect::new(inner_x, y + 11.0 + 30.0, inner_r - inner_x, 30.0);
                    let sw_boxes = Rect::new(inner_r - sw_w, row2.cy() - sw_h / 2.0, sw_w, sw_h);
                    let sw_auto_row = sw_auto.expand(6.0);
                    let sw_boxes_row = sw_boxes.expand(6.0);
                    pushb("ocrAuto", "打开图片后自动识别", sw_auto_row);
                    pushb("ocrBoxes", "显示文字框与文字高亮", sw_boxes_row);
                    y += card_h + 10.0;
                    let bw = (cw - 6.0) / 2.0;
                    let copy_all = Rect::new(content_x, y, bw, rows_h);
                    let export_txt = Rect::new(content_x + bw + 6.0, y, bw, rows_h);
                    pushb("copyAllOcr", "复制全部", copy_all);
                    pushb("exportTxt", "导出 TXT", export_txt);
                    y += rows_h + 6.0;
                    let rerun = Rect::new(content_x, y, bw, rows_h);
                    let batch = Rect::new(content_x + bw + 6.0, y, bw, rows_h);
                    pushb("rerunOcr", "重新识别", rerun);
                    pushb("batchOcr", "批量识别", batch);
                    y += rows_h + 8.0;
                    let hint = Rect::new(content_x + 2.0, y, cw - 4.0, hint_h);
                    y += hint_h + 8.0;
                    let result_card = Rect::new(content_x, y, cw, result_h);
                    let result_title = Rect::new(ex, y + 11.0, ew, 16.0);
                    let edit = Rect::new(ex, y + 35.0, ew, edit_h);
                    ocr_out = Some(OcrLayout {
                        switch_card,
                        sw_auto,
                        sw_boxes,
                        copy_all,
                        export_txt,
                        rerun,
                        batch,
                        hint,
                        result_card,
                        result_title,
                        edit,
                    });
                }
            }
        }

        // ---- 设置模态 ----
        let (modal, mut modal_buttons) = if self.modal_open {
            self.build_modal()
        } else {
            (None, Vec::new())
        };
        if self.modal_open {
            buttons = std::mem::take(&mut modal_buttons);
        }

        Layout {
            w,
            title,
            logo,
            name_text,
            name_rect,
            pics_x,
            show_pics,
            badge,
            badge_text,
            badge_registered,
            crumb,
            crumb_text,
            win_min,
            win_max,
            win_close,
            maximized,
            canvas,
            film,
            film_head,
            film_scroll,
            thumbs,
            panel: panel_rect,
            tabs: tabs_out,
            body: body_out,
            tb,
            tb_items,
            arrow_prev,
            arrow_next,
            status_pill,
            status_parts,
            info: info_out,
            ocr: ocr_out,
            panel_max_scroll,
            modal,
            buttons,
        }
    }

    fn build_modal(&mut self) -> (Option<ModalLayout>, Vec<UiBtn>) {
        let w = self.client_w;
        let h = self.client_h;
        let mw = 760.0f32.min(w - 40.0).max(320.0);
        let mh = 540.0f32.min(h - 40.0).max(240.0);
        let mx = (w - mw) / 2.0;
        let my = (h - mh) / 2.0;
        let rect = Rect::new(mx, my, mw, mh);
        let head = Rect::new(mx, my, mw, 50.0);
        let close = Rect::new(mx + mw - 18.0 - 26.0, my + 12.0, 26.0, 26.0);
        let nav_rect = Rect::new(mx, my + 50.0, 168.0, mh - 50.0);
        let mut nav = [Rect::default(); 3];
        for (i, r) in nav.iter_mut().enumerate() {
            *r = Rect::new(nav_rect.x + 10.0, nav_rect.y + 12.0 + i as f32 * 39.0, 148.0, 36.0);
        }
        let content_clip = Rect::new(mx + 168.0, my + 50.0, mw - 168.0, mh - 50.0);
        let content_x = mx + 168.0 + 24.0;
        let content_w = mw - 168.0 - 48.0;
        let top_y = my + 50.0 + 20.0; // 内容基准 y（滚动为 0 时）
        let clip_h = mh - 50.0;

        let mut btns: Vec<UiBtn> = Vec::new();
        let mut pushb = |id: &str, label: &str, r: Rect| {
            btns.push(UiBtn { id: id.to_string(), label: label.to_string(), rect: r });
        };
        pushb("settingsClose", "关闭设置", close);
        pushb("mnavAssoc", "默认图片查看器", nav[0]);
        pushb("mnavOcr", "OCR 文字识别", nav[1]);
        pushb("mnavKeys", "快捷键一览", nav[2]);

        let mut banner = Rect::default();
        let mut banner_btn = Rect::default();
        let mut banner_btn_label = String::new();
        let mut heading_y = 0.0;
        let mut ext_all = Rect::default();
        let mut ext_none = Rect::default();
        let mut ext_cells = Vec::new();
        let mut note = Rect::default();
        let mut sys_btn = Rect::default();
        let mut radio1 = Rect::default();
        let mut radio2 = Rect::default();
        let mut ocr_card = Rect::default();
        let mut sw_auto = Rect::default();
        let mut sw_boxes = Rect::default();
        let mut ocr_hint = Rect::default();
        let mut key_rows = Vec::new();

        // 先计算内容总高度以钳制滚动
        let note_text = "Windows 11 权限说明：微软从 Win10 1803 起禁止程序静默修改 UserChoice 默认应用。Pictures 仅写入当前用户（HKCU）下的 ProgID、Capabilities 与 OpenWithProgids，不篡改系统默认。\r\n① Windows 10 可直接生效；Windows 11 会打开系统「默认应用」设置，请选择 Pictures 确认。\r\n② 全程无需管理员权限，可随时在设置中重新应用或清理。";
        let ocr_hint_text = "性能原则：OCR 后台工作线程并发数固定为 1，优先级低于图像解码；切换图片时立即丢弃过期任务与结果，保证切图帧率不受影响。当前引擎由系统 WinRT OCR 提供（离线 · 中英混排）。";
        let ext_rows = (self.supported_exts.len() + 3) / 4;
        let note_text_h = self.renderer.measure_block_height(note_text, content_w - 26.0, FontKind::Sans, 12.0, 400) + 4.0;
        let note_h = 11.0 + note_text_h + 10.0 + 28.0 + 11.0;
        let ocr_hint_h = self.renderer.measure_block_height(ocr_hint_text, content_w - 4.0, FontKind::Sans, 12.0, 400) + 4.0;
        let content_h = match self.modal_nav {
            0 => 20.0 + 78.0 + 18.0 + 30.0 + ext_rows as f32 * 46.0 - 8.0 + 16.0 + note_h + 20.0,
            1 => 20.0 + 22.0 + 14.0 + 64.0 + 10.0 + 64.0 + 16.0 + 90.0 + 14.0 + ocr_hint_h + 20.0,
            _ => 20.0 + 22.0 + 12.0 + 8.0 * 38.0 + 20.0,
        };
        let max_scroll = (content_h - clip_h).max(0.0);
        self.modal_max_scroll = max_scroll;
        self.modal_scroll = self.modal_scroll.clamp(0.0, max_scroll);
        let scroll = self.modal_scroll;
        let mut y = top_y - scroll;

        match self.modal_nav {
            0 => {
                banner = Rect::new(content_x, y, content_w, 78.0);
                let label = if self.registered { "重新应用关联" } else { "设为默认图片查看器" };
                let bw = (tw(label, 12.0, false) + 28.0).max(150.0);
                banner_btn = Rect::new(content_x + content_w - 18.0 - bw, y + 23.0, bw, 32.0);
                banner_btn_label = label.to_string();
                pushb("setDefault", label, banner_btn);
                y += 78.0 + 18.0;
                heading_y = y + 4.0;
                let none_w = tw("清空", 11.5, false) + 22.0;
                let all_w = tw("全选", 11.5, false) + 22.0;
                ext_none = Rect::new(content_x + content_w - none_w, y - 2.0, none_w, 26.0);
                ext_all = Rect::new(ext_none.x - 6.0 - all_w, y - 2.0, all_w, 26.0);
                pushb("extAll", "全选", ext_all);
                pushb("extNone", "清空", ext_none);
                y += 30.0;
                let cols = 4usize;
                let gap = 8.0f32;
                let cell_w = (content_w - gap * (cols as f32 - 1.0)) / cols as f32;
                let cell_h = 38.0;
                for (i, ext) in self.supported_exts.clone().iter().enumerate() {
                    let col = i % cols;
                    let row = i / cols;
                    let r = Rect::new(
                        content_x + col as f32 * (cell_w + gap),
                        y + row as f32 * (cell_h + gap),
                        cell_w,
                        cell_h,
                    );
                    ext_cells.push(ExtCell { ext: ext.clone(), rect: r });
                    pushb(&format!("ext_{}", ext), &format!(".{}", ext), r);
                }
                y += ext_rows as f32 * (cell_h + gap) - gap + 16.0;
                note = Rect::new(content_x, y, content_w, note_h);
                let sbw = tw("打开系统「默认应用」设置", 11.5, false) + 26.0;
                sys_btn = Rect::new(note.x + 13.0, note.y + 11.0 + note_text_h + 10.0, sbw, 28.0);
                pushb("openSysSettings", "打开系统「默认应用」设置", sys_btn);
            }
            1 => {
                radio1 = Rect::new(content_x, y + 36.0, content_w, 64.0);
                radio2 = Rect::new(content_x, radio1.bottom() + 10.0, content_w, 64.0);
                y = radio2.bottom() + 16.0;
                ocr_card = Rect::new(content_x, y, content_w, 90.0);
                let row1 = Rect::new(ocr_card.x + 12.0, ocr_card.y + 11.0, ocr_card.w - 24.0, 34.0);
                sw_auto = Rect::new(row1.right() - 30.0, row1.cy() - 8.5, 30.0, 17.0);
                let sw_auto_row = sw_auto.expand(6.0);
                let row2 = Rect::new(ocr_card.x + 12.0, ocr_card.y + 11.0 + 34.0, ocr_card.w - 24.0, 34.0);
                sw_boxes = Rect::new(row2.right() - 30.0, row2.cy() - 8.5, 30.0, 17.0);
                let sw_boxes_row = sw_boxes.expand(6.0);
                pushb("setOcrAuto", "打开图片后自动识别文字", sw_auto_row);
                pushb("setOcrBoxes", "识别时显示文字框细边框", sw_boxes_row);
                y = ocr_card.bottom() + 14.0;
                ocr_hint = Rect::new(content_x, y, content_w, ocr_hint_h);
            }
            _ => {
                let data = key_row_data();
                y += 36.0;
                for (desc, toks) in data {
                    let row_rect = Rect::new(content_x, y, content_w, 38.0);
                    // 右侧从右向左排布
                    let mut total_w = 0.0;
                    let mut widths = Vec::new();
                    for (t, is_kbd) in &toks {
                        let w = if *is_kbd { tw(t, 11.0, true) + 14.0 } else { tw(t, 11.5, false) + 4.0 };
                        widths.push(w);
                        total_w += w + 4.0;
                    }
                    let mut cx = content_x + content_w - total_w + 4.0;
                    let mut items = Vec::new();
                    for ((t, is_kbd), tw_) in toks.iter().zip(widths.iter()) {
                        let tr = if *is_kbd {
                            Rect::new(cx, row_rect.cy() - 11.0, *tw_, 22.0)
                        } else {
                            Rect::new(cx, row_rect.cy() - 11.0, *tw_, 22.0)
                        };
                        items.push(KeyTok {
                            kind: if *is_kbd { KeyTokKind::Kbd } else { KeyTokKind::Text },
                            text: t.to_string(),
                            rect: tr,
                        });
                        cx += tw_ + 4.0;
                    }
                    key_rows.push((desc.to_string(), items, row_rect));
                    y += 38.0;
                }
            }
        }

        let ml = ModalLayout {
            rect,
            head,
            close,
            nav_rect,
            nav,
            content_clip,
            content_x,
            content_w,
            banner,
            banner_btn,
            banner_btn_label,
            heading_y,
            ext_all,
            ext_none,
            ext_cells,
            note,
            sys_btn,
            radio1,
            radio2,
            ocr_card,
            sw_auto,
            sw_boxes,
            ocr_hint,
            key_rows,
        };
        (Some(ml), btns)
    }

    // ---------------- 自绘文本区域与选择 ----------------

    fn compute_text_regions(&mut self, layout: &Layout) {
        self.text_regions.clear();
        if !self.panel_open || self.modal_open {
            return;
        }
        let Some(body) = layout.body else { return };
        match self.panel_tab {
            PanelTab::Info => {
                if let Some(info) = &layout.info {
                    let parts = self.info_parts.clone();
                    let texts = [
                        parts.basic.join("\r\n"),
                        if parts.path.is_empty() { "—".to_string() } else { parts.path.clone() },
                        parts.exif.join("\r\n"),
                        parts.gps.join("\r\n"),
                    ];
                    for card in &info.cards {
                        if card.edit.w <= 0.0 || card.edit.h <= 0.0 {
                            continue;
                        }
                        if card.rect.y < body.y - 0.5 || card.rect.bottom() > body.bottom() + 0.5 {
                            continue;
                        }
                        let idx = match card.kind {
                            InfoCardKind::Basic => 0,
                            InfoCardKind::Path => 1,
                            InfoCardKind::Exif => 2,
                            InfoCardKind::Gps => 3,
                        };
                        self.text_regions.push(TextRegion {
                            idx,
                            text: texts[idx].clone(),
                            rect: card.edit,
                            clip: body,
                        });
                    }
                }
            }
            PanelTab::Ocr => {
                if let Some(ocr) = &layout.ocr {
                    // 结果文本只要有一部分位于视口内即可选中（长文本/滚动后仍可自由选择）
                    if ocr.edit.w > 0.0
                        && ocr.edit.h > 0.0
                        && ocr.edit.bottom() > body.y
                        && ocr.edit.y < body.bottom()
                    {
                        self.text_regions.push(TextRegion {
                            idx: 4,
                            text: self.ocr_edit_text(),
                            rect: ocr.edit,
                            clip: body,
                        });
                    }
                }
            }
        }
    }

    fn text_region_at(&self, lx: f32, ly: f32) -> Option<TextRegion> {
        self.text_regions
            .iter()
            .find(|r| r.rect.contains(lx, ly) && r.clip.contains(lx, ly))
            .cloned()
    }

    fn sel_range(&self, idx: usize) -> Option<(usize, usize)> {
        let s = self.sel.as_ref()?;
        if s.region != idx || s.anchor == s.focus {
            return None;
        }
        Some((s.anchor.min(s.focus), s.anchor.max(s.focus)))
    }

    fn char_pos_in_region(&mut self, region: &TextRegion, lx: f32, ly: f32) -> usize {
        self.renderer
            .text_char_at(region.rect, &region.text, FontKind::Sans, 12.0, 400, lx, ly)
    }

    fn copy_selection(&mut self) -> bool {
        if self.copy_panel_selection() {
            return true;
        }
        self.copy_image_selection()
    }

    fn copy_panel_selection(&mut self) -> bool {
        let Some(sel) = self.sel else { return false };
        let a = sel.anchor.min(sel.focus);
        let b = sel.anchor.max(sel.focus);
        if a == b {
            return false;
        }
        let Some(region) = self.text_regions.iter().find(|r| r.idx == sel.region).cloned() else {
            return false;
        };
        let u: Vec<u16> = region.text.encode_utf16().collect();
        let a = a.min(u.len());
        let b = b.min(u.len());
        if a >= b {
            return false;
        }
        let text = String::from_utf16_lossy(&u[a..b]);
        self.copy_text_to_clipboard(&text);
        true
    }

    fn copy_text_to_clipboard(&mut self, text: &str) {
        if util::set_clipboard_text(self.hwnd, text) {
            self.toast(format!("已复制选中文字（{} 字）", text.chars().count()));
        } else {
            self.toast("复制失败：无法访问剪贴板");
        }
    }

    // ---------------- 图片 OCR 透明文本层 ----------------

    fn image_ocr_ready(&self) -> bool {
        self.ocr_status == OcrStatus::Done
            && !self.ocr_lines.is_empty()
            && self.ocr_boxes.len() == self.ocr_lines.len()
    }

    /// 图像像素坐标 → 逻辑画布坐标矩阵
    fn image_matrix(&self, canvas: Rect) -> Option<windows::Foundation::Numerics::Matrix3x2> {
        if self.img_w == 0 || self.img_h == 0 {
            return None;
        }
        let cx = self.img_w as f32 / 2.0;
        let cy = self.img_h as f32 / 2.0;
        let center_x = canvas.x + canvas.w / 2.0 + self.pan_x;
        let center_y = canvas.y + canvas.h / 2.0 + self.pan_y;
        let (s, c) = (self.rotation as f32).to_radians().sin_cos();
        let z = self.zoom;
        Some(windows::Foundation::Numerics::Matrix3x2 {
            M11: z * c,
            M12: z * s,
            M21: -z * s,
            M22: z * c,
            M31: center_x - z * (cx * c - cy * s),
            M32: center_y - z * (cx * s + cy * c),
        })
    }

    /// 逻辑画布坐标 → 图像像素坐标（image_matrix 的逆变换）
    fn canvas_to_image(&self, lx: f32, ly: f32) -> Option<(f32, f32)> {
        if self.img_w == 0 || self.img_h == 0 {
            return None;
        }
        let canvas = self.cur_canvas;
        let center_x = canvas.x + canvas.w / 2.0 + self.pan_x;
        let center_y = canvas.y + canvas.h / 2.0 + self.pan_y;
        let dx = lx - center_x;
        let dy = ly - center_y;
        let (s, c) = (self.rotation as f32).to_radians().sin_cos();
        let z = self.zoom.max(1e-6);
        Some((
            (dx * c + dy * s) / z + self.img_w as f32 / 2.0,
            (-dx * s + dy * c) / z + self.img_h as f32 / 2.0,
        ))
    }

    /// 鼠标下的 OCR 行（按行包围盒命中，供光标与选择起点使用）
    fn image_ocr_line_at(&self, lx: f32, ly: f32) -> Option<usize> {
        if !self.image_ocr_ready() || !self.cur_canvas.contains(lx, ly) {
            return None;
        }
        let (ix, iy) = self.canvas_to_image(lx, ly)?;
        for (i, b) in self.ocr_boxes.iter().enumerate().rev() {
            if b[2] > b[0] && b[3] > b[1] && ix >= b[0] && ix <= b[2] && iy >= b[1] && iy <= b[3] {
                return Some(i);
            }
        }
        None
    }

    fn image_ocr_char_at_line(&mut self, line: usize, lx: f32, ly: f32) -> Option<usize> {
        let (ix, iy) = self.canvas_to_image(lx, ly)?;
        let box_rect = *self.ocr_boxes.get(line)?;
        let text = self.ocr_lines.get(line)?.clone();
        Some(self.renderer.ocr_line_char_at(&text, box_rect, ix, iy))
    }

    /// 拖选目标：命中包围盒优先，否则取距离最近的行并按横向位置定位字符
    fn image_ocr_pos_at(&mut self, lx: f32, ly: f32) -> Option<ImgTextPos> {
        if !self.image_ocr_ready() {
            return None;
        }
        let (ix, iy) = self.canvas_to_image(lx, ly)?;
        let mut best: Option<(usize, f32)> = None;
        for (i, b) in self.ocr_boxes.iter().enumerate() {
            if b[2] <= b[0] || b[3] <= b[1] {
                continue;
            }
            if ix >= b[0] && ix <= b[2] && iy >= b[1] && iy <= b[3] {
                best = Some((i, 0.0));
                break;
            }
            let dx = if ix < b[0] {
                b[0] - ix
            } else if ix > b[2] {
                ix - b[2]
            } else {
                0.0
            };
            let dy = if iy < b[1] {
                b[1] - iy
            } else if iy > b[3] {
                iy - b[3]
            } else {
                0.0
            };
            let d = dx * dx + dy * dy;
            if best.map(|(_, bd)| d < bd).unwrap_or(true) {
                best = Some((i, d));
            }
        }
        let (line, _) = best?;
        let b = self.ocr_boxes[line];
        let text = self.ocr_lines.get(line)?.clone();
        let len = text.encode_utf16().count();
        let pos = if ix <= b[0] {
            0
        } else if ix >= b[2] {
            len
        } else {
            self.renderer.ocr_line_char_at(&text, b, ix, iy)
        };
        Some(ImgTextPos { line, pos })
    }

    fn img_selection_range(&self, line: usize, len: usize) -> Option<(usize, usize)> {
        let sel = self.img_sel?;
        let (a, b) = if sel.anchor.key() <= sel.focus.key() {
            (sel.anchor, sel.focus)
        } else {
            (sel.focus, sel.anchor)
        };
        if a.key() == b.key() || line < a.line || line > b.line {
            return None;
        }
        let s = if line == a.line { a.pos.min(len) } else { 0 };
        let e = if line == b.line { b.pos.min(len) } else { len };
        if e > s {
            Some((s, e))
        } else {
            None
        }
    }

    fn copy_image_selection(&mut self) -> bool {
        let Some(sel) = self.img_sel else { return false };
        let (a, b) = if sel.anchor.key() <= sel.focus.key() {
            (sel.anchor, sel.focus)
        } else {
            (sel.focus, sel.anchor)
        };
        if a.key() == b.key() || !self.image_ocr_ready() {
            return false;
        }
        // 终点恰在下一行行首时不包含该空行，避免多出尾随换行
        let end_line = if b.pos == 0 && b.line > a.line { b.line - 1 } else { b.line };
        let mut parts: Vec<String> = Vec::new();
        for line in a.line..=end_line {
            let Some(text) = self.ocr_lines.get(line) else {
                return false;
            };
            let u: Vec<u16> = text.encode_utf16().collect();
            let len = u.len();
            let s = if line == a.line { a.pos.min(len) } else { 0 };
            let e = if line == b.line { b.pos.min(len) } else { len };
            let e = e.max(s);
            parts.push(String::from_utf16_lossy(&u[s..e]));
        }
        let text = parts.join("\r\n");
        if text.is_empty() {
            return false;
        }
        self.copy_text_to_clipboard(&text);
        true
    }

    fn draw_image_text_selection(&mut self, matrix: &windows::Foundation::Numerics::Matrix3x2) {
        if self.img_sel.is_none() || self.ocr_status != OcrStatus::Done {
            return;
        }
        let n = self.ocr_lines.len().min(self.ocr_boxes.len());
        let mut draws: Vec<([f32; 4], String, (usize, usize))> = Vec::new();
        for i in 0..n {
            let text = &self.ocr_lines[i];
            let len = text.encode_utf16().count();
            if let Some(range) = self.img_selection_range(i, len) {
                draws.push((self.ocr_boxes[i], text.clone(), range));
            }
        }
        for (b, text, range) in draws {
            self.renderer.draw_ocr_line_highlight(matrix, b, &text, range);
        }
    }

    fn clear_selection(&mut self) {
        self.sel = None;
        self.selecting = false;
        self.img_sel = None;
        self.img_selecting = false;
    }

    // ---------------- 渲染 ----------------

    fn render_now(&mut self) {
        if self.client_w <= 0.0 || self.client_h <= 0.0 {
            return;
        }
        let layout = self.build_layout();
        self.compute_text_regions(&layout);
        self.cur_buttons = layout.buttons.clone();
        self.cur_canvas = layout.canvas;
        self.cur_film = layout.film;
        self.cur_title = layout.title;
        self.cur_panel = layout.panel;
        self.cur_panel_body = layout.body;
        self.cur_modal = layout.modal.as_ref().map(|m| m.rect);

        self.renderer.begin(self.scale, BG);
        self.draw_stage(&layout);
        self.draw_film(&layout);
        if layout.panel.is_some() {
            self.draw_panel(&layout);
        }
        self.draw_titlebar(&layout);
        if let Some(m) = &layout.modal {
            self.draw_modal(&layout, m);
        }
        self.draw_toast(&layout);
        if let Err(e) = self.renderer.end() {
            if let Ok(p) = std::env::var("PICTURES_LOG") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                    let _ = writeln!(f, "渲染失败: {e}");
                }
            }
        }
        self.sync_anim();
    }

    fn is_hover(&self, id: &str) -> bool {
        self.hover.as_deref() == Some(id)
    }

    fn is_pressed(&self, id: &str) -> bool {
        self.pressed.as_deref() == Some(id)
    }

    fn draw_stage(&mut self, layout: &Layout) {
        let canvas = layout.canvas;
        self.renderer.fill_rect(canvas, STAGE);
        // 22px 点阵
        let mut gy = 11.0f32;
        while gy < canvas.h {
            let mut gx = 11.0f32;
            while gx < canvas.w {
                self.renderer.fill_rect(Rect::new(canvas.x + gx, canvas.y + gy, 1.2, 1.2), GRID);
                gx += 22.0;
            }
            gy += 22.0;
        }

        self.renderer.push_clip(canvas);
        if self.renderer.image_bitmap.is_some() && self.img_w > 0 && self.img_h > 0 {
            if let Some(matrix) = self.image_matrix(canvas) {
                let boxes: &[[f32; 4]] = if self.ocr_show_boxes { &self.ocr_boxes } else { &[] };
                self.renderer.draw_image(&matrix, boxes, self.ocr_show_boxes, self.zoom);
                self.draw_image_text_selection(&matrix);
            }
        } else if self.files.is_empty() {
            self.renderer.draw_text(
                Rect::new(canvas.x + 24.0, canvas.cy() - 30.0, canvas.w - 48.0, 60.0),
                "未打开图片\r\n可运行 Pictures.exe <图片路径> 或 Pictures.exe --folder <目录>",
                FontKind::Sans,
                13.0,
                400,
                TEXT3,
                Align::Center,
                true,
                true,
            );
        } else if self.loading {
            self.renderer.draw_text(
                Rect::new(canvas.x + 24.0, canvas.cy() - 20.0, canvas.w - 48.0, 40.0),
                "正在加载图片…",
                FontKind::Sans,
                13.0,
                400,
                TEXT2,
                Align::Center,
                true,
                false,
            );
        } else if self.info_text.starts_with("无法加载图片") || self.info_text.starts_with("渲染位图上传失败") {
            self.renderer.draw_text(
                Rect::new(canvas.x + 24.0, canvas.cy() - 30.0, canvas.w - 48.0, 60.0),
                &self.info_text,
                FontKind::Sans,
                13.0,
                400,
                TEXT2,
                Align::Center,
                true,
                true,
            );
        }
        self.renderer.pop_clip();

        // 左右翻页悬浮箭头
        let arrows_visible = !self.modal_open
            && !self.files.is_empty()
            && (self.mouse_in_stage || self.is_hover("navPrev") || self.is_hover("navNext"));
        if arrows_visible {
            for (id, rect, icon) in [
                ("navPrev", layout.arrow_prev, Icon::ChevronLeftBig),
                ("navNext", layout.arrow_next, Icon::ChevronRightBig),
            ] {
                let hovered = self.is_hover(id);
                let pressed = self.is_pressed(id);
                let alpha = if hovered || pressed { 1.0 } else { 0.85 };
                let bg = if hovered || pressed { ELEV } else { PILL };
                self.renderer.fill_rrect(rect.expand(6.0), 16.0, Color::rgba(0.0, 0.0, 0.0, 0.10 * alpha));
                self.renderer.fill_rrect(rect, 10.0, bg.with_alpha(if hovered || pressed { 0.98 } else { PILL.a * alpha }));
                self.renderer.stroke_rrect(rect.inset(0.5), 9.5, LINE.with_alpha(0.09 * alpha), 1.0);
                let fg = if hovered || pressed { TEXT } else { TEXT2 };
                self.renderer.draw_icon(icon, rect.cx(), rect.cy(), 22.0, fg.with_alpha(alpha));
            }
        }

        // 左下状态胶囊
        if let Some(pill) = layout.status_pill {
            self.renderer.fill_rrect(pill, 8.0, PILL);
            self.renderer.stroke_rrect(pill.inset(0.5), 7.5, LINE, 1.0);
            let mut x = pill.x + 11.0;
            for (text, mono, dim) in &layout.status_parts {
                let size = if *mono { 11.0 } else { 11.5 };
                let kind = if *mono { FontKind::Mono } else { FontKind::Sans };
                let w = tw(text, size, *mono);
                let c = if *dim { TEXT3 } else { TEXT2 };
                self.renderer.draw_text(
                    Rect::new(x, pill.y, w + 4.0, pill.h),
                    text,
                    kind,
                    size,
                    400,
                    c,
                    Align::Left,
                    true,
                    false,
                );
                x += w + 6.0;
            }
        }

        // 顶部悬浮工具栏
        self.draw_toolbar(layout);

        // OCR 状态胶囊
        self.draw_ocr_toast(layout);
    }

    fn draw_toolbar(&mut self, layout: &Layout) {
        let tb = layout.tb;
        self.renderer.fill_rrect(tb.expand(12.0), 22.0, Color::rgba(0.0, 0.0, 0.0, 0.08));
        self.renderer.fill_rrect(tb.expand(5.0), 16.0, Color::rgba(0.0, 0.0, 0.0, 0.12));
        self.renderer.fill_rrect(tb, 12.0, PILL);
        self.renderer.stroke_rrect(tb.inset(0.5), 11.5, LINE_STRONG, 1.0);
        for it in &layout.tb_items {
            let hovered = !it.id.is_empty() && self.is_hover(&it.id);
            let pressed = !it.id.is_empty() && self.is_pressed(&it.id);
            match &it.kind {
                TbKind::Sep => {
                    self.renderer.fill_rect(Rect::new(it.rect.cx() - 0.5, it.rect.y + 12.0, 1.0, 20.0), LINE_STRONG);
                }
                TbKind::Counter { text } => {
                    self.renderer.draw_text(it.rect, text, FontKind::Mono, 12.0, 400, TEXT, Align::Center, true, false);
                }
                TbKind::Text { label } => {
                    let bg = if pressed { ACTIVE } else if hovered { HOVER } else { CLEAR };
                    if bg.a > 0.0 {
                        self.renderer.fill_rrect(it.rect, 8.0, bg);
                    }
                    let fg = if hovered || pressed { TEXT } else { TEXT2 };
                    self.renderer.draw_text(it.rect, label, FontKind::Mono, 12.0, 400, fg, Align::Center, true, false);
                }
                TbKind::Icon { icon } => {
                    let (bg, fg) = if pressed {
                        (ACTIVE, TEXT)
                    } else if it.active {
                        (ACCENT_SOFT, ACCENT)
                    } else if hovered {
                        (HOVER, TEXT)
                    } else {
                        (CLEAR, TEXT2)
                    };
                    if bg.a > 0.0 {
                        self.renderer.fill_rrect(it.rect, 8.0, bg);
                    }
                    self.renderer.draw_icon(*icon, it.rect.cx(), it.rect.cy(), 16.0, fg);
                }
                TbKind::IconLabel { icon, label } => {
                    let (bg, fg) = if pressed {
                        (ACTIVE, TEXT)
                    } else if it.active {
                        (ACCENT_SOFT, ACCENT)
                    } else if hovered {
                        (HOVER, TEXT)
                    } else {
                        (CLEAR, TEXT2)
                    };
                    if bg.a > 0.0 {
                        self.renderer.fill_rrect(it.rect, 8.0, bg);
                    }
                    self.renderer.draw_icon(*icon, it.rect.x + 8.0 + 8.0, it.rect.cy(), 16.0, fg);
                    self.renderer.draw_text(
                        Rect::new(it.rect.x + 8.0 + 16.0 + 5.0, it.rect.y, it.rect.w - 29.0 + 4.0, it.rect.h),
                        label,
                        FontKind::Sans,
                        12.0,
                        400,
                        fg,
                        Align::Left,
                        true,
                        false,
                    );
                }
            }
        }
    }

    fn draw_ocr_toast(&mut self, layout: &Layout) {
        if self.modal_open {
            return;
        }
        let now = Instant::now();
        let (text, kind, show) = match self.ocr_status {
            OcrStatus::Running => ("正在识别图中文字…".to_string(), 0u8, true),
            OcrStatus::Done => {
                let recent = self
                    .ocr_done_at
                    .map(|t| now.duration_since(t) < Duration::from_millis(4000))
                    .unwrap_or(false);
                if !recent {
                    (String::new(), 1, false)
                } else if let Some(err) = &self.ocr_error {
                    let mut e = err.clone();
                    if e.chars().count() > 40 {
                        e = e.chars().take(40).collect::<String>() + "…";
                    }
                    (format!("识别失败：{}", e), 2, true)
                } else {
                    (format!("已识别 {} 处文字", self.ocr_lines.len()), 1, true)
                }
            }
            _ => (String::new(), 1, false),
        };
        if !show {
            return;
        }
        let icon_w = 12.0;
        let w = 14.0 + icon_w + 7.0 + tw(&text, 11.5, false) + 14.0;
        let canvas = layout.canvas;
        let rect = Rect::new(canvas.x + (canvas.w - w) / 2.0, canvas.y + 66.0, w, 30.0);
        self.renderer.fill_rrect(rect.expand(5.0), 20.0, Color::rgba(0.0, 0.0, 0.0, 0.10));
        self.renderer.fill_rrect(rect, 15.0, PILL);
        self.renderer.stroke_rrect(rect.inset(0.5), 14.5, LINE_STRONG, 1.0);
        let ix = rect.x + 14.0 + icon_w / 2.0;
        let iy = rect.cy();
        match kind {
            0 => {
                // 旋转指示器
                let phase = (now.duration_since(self.ocr_started).as_millis() % 800) as f32 / 800.0 * 360.0;
                self.renderer.stroke_circle(ix, iy, 5.5, ACCENT_SOFT, 2.0);
                self.renderer.draw_arc(ix, iy, 4.5, phase, phase + 110.0, ACCENT, 2.0);
            }
            1 => {
                self.renderer.draw_icon(Icon::Check, ix, iy, 13.0, GREEN);
            }
            _ => {
                self.renderer.draw_icon(Icon::Close, ix, iy, 12.0, RED);
            }
        }
        self.renderer.draw_text(
            Rect::new(rect.x + 14.0 + icon_w + 7.0, rect.y, tw(&text, 11.5, false) + 6.0, rect.h),
            &text,
            FontKind::Sans,
            11.5,
            400,
            TEXT2,
            Align::Left,
            true,
            false,
        );
    }

    fn draw_film(&mut self, layout: &Layout) {
        let film = layout.film;
        self.renderer.fill_rect(film, BG);
        self.renderer.fill_rect(Rect::new(film.x, film.y, film.w, 1.0), LINE);

        // 左侧信息头
        let head = layout.film_head;
        self.renderer.draw_text(Rect::new(head.x, head.y + 6.0, head.w, 15.0), "当前文件夹", FontKind::Sans, 11.0, 400, TEXT3, Align::Left, true, false);
        self.renderer.draw_text(
            Rect::new(head.x, head.y + 22.0, head.w, 22.0),
            &format!("{}", self.files.len()),
            FontKind::Mono,
            15.0,
            700,
            TEXT,
            Align::Left,
            true,
            false,
        );
        self.renderer.draw_text(Rect::new(head.x, head.y + 45.0, head.w, 15.0), "张图片", FontKind::Sans, 11.0, 400, TEXT3, Align::Left, true, false);
        self.renderer.fill_rect(Rect::new(head.right() - 1.0, head.y, 1.0, head.h), LINE);

        // 缩略图
        self.renderer.push_clip(layout.film_scroll);
        for (i, rect) in &layout.thumbs {
            let id = format!("thumb_{}", i);
            let is_cur = *i == self.index;
            let hovered = self.is_hover(&id);
            self.renderer.fill_rrect(*rect, 7.0, ELEV);
            let opacity = if is_cur {
                1.0
            } else if hovered {
                0.92
            } else {
                0.62
            };
            if let Some(bmp) = self.renderer.thumb_bitmaps.get(i).cloned() {
                self.renderer.draw_bitmap_in(&bmp, *rect, opacity);
                if !is_cur && opacity < 1.0 {
                    // 叠加半透明深色遮罩，进一步压暗未选中项
                    self.renderer.fill_rrect(*rect, 7.0, Color::rgba(0.0, 0.0, 0.0, (1.0 - opacity) * 0.6));
                }
            } else {
                let ext = self
                    .files
                    .get(*i)
                    .and_then(|p| p.extension())
                    .map(|e| e.to_string_lossy().to_uppercase())
                    .unwrap_or_default();
                self.renderer.fill_rrect(*rect, 7.0, Color::hex(0x24272D));
                self.renderer.draw_text(
                    Rect::new(rect.x, rect.y, rect.w, rect.h),
                    &ext,
                    FontKind::Mono,
                    12.0,
                    600,
                    TEXT3,
                    Align::Center,
                    true,
                    false,
                );
            }
            // 序号角标
            let label = format!("{}", i + 1);
            let bw = tw(&label, 10.0, true) + 8.0;
            let badge = Rect::new(rect.x + 4.0, rect.bottom() - 3.0 - 14.0, bw, 14.0);
            self.renderer.fill_rrect(badge, 3.0, Color::rgba(0.0, 0.0, 0.0, 0.60));
            self.renderer.draw_text(badge, &label, FontKind::Mono, 10.0, 400, Color::hex(0xFFFFFF), Align::Center, true, false);
            if is_cur {
                self.renderer.stroke_rrect(rect.inset(1.0), 6.0, ACCENT, 2.0);
            } else if hovered {
                self.renderer.stroke_rrect(rect.inset(0.5), 6.5, LINE_STRONG, 1.0);
            }
        }
        self.renderer.pop_clip();
    }

    fn draw_chip(&mut self, rect: Rect, text: &str, id: &str) {
        let hovered = self.is_hover(id);
        let pressed = self.is_pressed(id);
        let bg = if hovered || pressed { ACTIVE } else { HOVER };
        let fg = if hovered || pressed { TEXT } else { TEXT2 };
        self.renderer.fill_rrect(rect, 6.0, bg);
        self.renderer.draw_text(rect, text, FontKind::Sans, 11.5, 400, fg, Align::Center, true, false);
    }

    fn draw_switch(&mut self, track: Rect, on: bool) {
        if on {
            self.renderer.fill_rrect(track, track.h / 2.0, ACCENT);
            let kx = track.right() - 2.0 - 5.5;
            self.renderer.fill_circle(kx, track.cy(), 5.5, Color::hex(0xFFFFFF));
        } else {
            self.renderer.fill_rrect(track, track.h / 2.0, ACTIVE);
            self.renderer.stroke_rrect(track.inset(0.5), track.h / 2.0 - 0.5, LINE_STRONG, 1.0);
            self.renderer.fill_circle(track.x + 2.0 + 5.5, track.cy(), 5.5, TEXT2);
        }
    }

    fn draw_panel(&mut self, layout: &Layout) {
        let Some(panel) = layout.panel else { return };
        let Some(tabs) = &layout.tabs else { return };
        let Some(body) = layout.body else { return };
        self.renderer.fill_rect(panel, PANEL);
        let splitter_c = if self.panel_resizing { ACCENT } else { LINE };
        self.renderer.fill_rect(Rect::new(panel.x, panel.y, 1.0, panel.h), splitter_c);

        // 页签栏
        self.renderer.fill_rect(Rect::new(tabs.bar.x, tabs.bar.bottom() - 1.0, tabs.bar.w, 1.0), LINE);
        for (rect, text, active, id, count) in [
            (tabs.info, "详情", tabs.active == PanelTab::Info, "panelTabInfo", None),
            (tabs.ocr, "文字", tabs.active == PanelTab::Ocr, "panelTabOcr", Some(tabs.ocr_count_text.as_str())),
        ] {
            let hovered = self.is_hover(id);
            let color = if active {
                ACCENT
            } else if hovered {
                TEXT
            } else {
                TEXT2
            };
            let tx = rect.x + 12.0;
            let twd = tw(text, 13.0, false);
            self.renderer.draw_text(
                Rect::new(tx, rect.y, twd + 6.0, rect.h),
                text,
                FontKind::Sans,
                13.0,
                500,
                color,
                Align::Left,
                true,
                false,
            );
            if let Some(cnt) = count {
                let bw = tw(cnt, 10.0, true) + 10.0;
                let bx = tx + twd + 6.0;
                let br = Rect::new(bx, rect.cy() - 7.0, bw, 14.0);
                self.renderer.fill_rrect(br, 7.0, HOVER);
                self.renderer.draw_text(br, cnt, FontKind::Mono, 10.0, 400, TEXT2, Align::Center, true, false);
            }
            if active {
                self.renderer.fill_rect(Rect::new(rect.x, tabs.bar.bottom() - 2.0, rect.w, 2.0), ACCENT);
            }
        }
        // 关闭按钮
        let close = tabs.close;
        if self.is_hover("panelClose") || self.is_pressed("panelClose") {
            self.renderer.fill_rrect(close, 6.0, HOVER);
        }
        let close_c = if self.is_hover("panelClose") { TEXT } else { TEXT3 };
        self.renderer.draw_icon(Icon::Close, close.cx(), close.cy(), 15.0, close_c);

        // 内容区
        self.renderer.push_clip(body);
        if self.panel_tab == PanelTab::Info {
            self.draw_info_body(layout, body);
        } else {
            self.draw_ocr_body(layout);
        }
        self.renderer.pop_clip();

        // 滚动条
        if layout.panel_max_scroll > 0.5 {
            let track = Rect::new(panel.right() - 5.0, body.y + 4.0, 3.0, body.h - 8.0);
            self.renderer.fill_rrect(track, 1.5, LINE);
            let thumb_h = (body.h * body.h / (body.h + layout.panel_max_scroll)).max(24.0).min(track.h);
            let t = if layout.panel_max_scroll > 0.0 {
                (self.panel_scroll / layout.panel_max_scroll).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ty = track.y + (track.h - thumb_h) * t;
            self.renderer.fill_rrect(Rect::new(track.x, ty, 3.0, thumb_h), 1.5, LINE_STRONG);
        }
    }

    fn draw_info_body(&mut self, layout: &Layout, body: Rect) {
        let Some(info) = &layout.info else {
            let msg = if self.loaded_path.is_some() && self.info_text.is_empty() {
                "正在加载图片信息…"
            } else if self.files.is_empty() {
                "未打开图片"
            } else {
                "正在加载图片信息…"
            };
            self.renderer.draw_text(
                Rect::new(body.x + 14.0, body.y + 60.0, body.w - 28.0, 30.0),
                msg,
                FontKind::Sans,
                12.0,
                400,
                TEXT3,
                Align::Center,
                true,
                false,
            );
            return;
        };
        for card in &info.cards {
            self.renderer.fill_rrect(card.rect, 9.0, CARD);
            self.renderer.stroke_rrect(card.rect.inset(0.5), 8.5, LINE, 1.0);
            self.renderer.draw_text(
                card.title,
                &card.title_text,
                FontKind::Sans,
                11.5,
                600,
                TEXT2,
                Align::Left,
                true,
                false,
            );
            if let Some(tag) = &card.tag {
                let is_gps = tag.starts_with('●');
                let w = tw(tag, if is_gps { 10.0 } else { 11.0 }, !is_gps) + 4.0;
                let tag_rect = Rect::new(card.title.right() - w, card.title.y, w, card.title.h);
                self.renderer.draw_text(
                    tag_rect,
                    tag,
                    if is_gps { FontKind::Sans } else { FontKind::Mono },
                    if is_gps { 10.0 } else { 11.0 },
                    600,
                    if is_gps { GREEN } else { ACCENT },
                    Align::Right,
                    true,
                    false,
                );
            }
            if let Some(ph) = &card.placeholder {
                self.renderer.draw_text(*ph, "该图片未包含 GPS 位置信息", FontKind::Sans, 12.0, 400, TEXT3, Align::Center, true, false);
            }
            if card.edit.w > 0.0 && card.edit.h > 0.0 {
                let idx = match card.kind {
                    InfoCardKind::Basic => 0,
                    InfoCardKind::Path => 1,
                    InfoCardKind::Exif => 2,
                    InfoCardKind::Gps => 3,
                };
                let parts = &self.info_parts;
                let text = match idx {
                    0 => parts.basic.join("\r\n"),
                    1 => {
                        if parts.path.is_empty() {
                            "—".to_string()
                        } else {
                            parts.path.clone()
                        }
                    }
                    2 => parts.exif.join("\r\n"),
                    _ => parts.gps.join("\r\n"),
                };
                let sel = self.sel_range(idx);
                self.renderer.draw_text_block(card.edit, &text, FontKind::Sans, 12.0, 400, TEXT, sel);
            }
        }
        self.draw_chip(info.copy_path, "复制完整路径", "copyPath");
        self.draw_chip(info.open_folder, "打开所在文件夹", "openFolder");
        if let (Some(a), Some(b)) = (info.copy_gps, info.open_map) {
            self.draw_chip(a, "复制经纬度", "copyGps");
            self.draw_chip(b, "在地图中查看", "openMap");
        }
    }

    fn draw_ocr_body(&mut self, layout: &Layout) {
        let Some(ocr) = &layout.ocr else { return };
        // 开关卡片
        self.renderer.fill_rrect(ocr.switch_card, 9.0, CARD);
        self.renderer.stroke_rrect(ocr.switch_card.inset(0.5), 8.5, LINE, 1.0);
        let lx = ocr.switch_card.x + 12.0;
        let row1_y = ocr.switch_card.y + 11.0;
        self.renderer.draw_text(
            Rect::new(lx, row1_y, 200.0, 30.0),
            "打开图片后自动识别",
            FontKind::Sans,
            12.0,
            400,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        self.draw_switch(ocr.sw_auto, self.settings.auto_ocr);
        let row2_y = row1_y + 30.0;
        self.renderer.draw_text(
            Rect::new(lx, row2_y, 200.0, 30.0),
            "显示文字框与文字高亮",
            FontKind::Sans,
            12.0,
            400,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        self.draw_switch(ocr.sw_boxes, self.ocr_show_boxes);

        self.draw_chip(ocr.copy_all, "复制全部", "copyAllOcr");
        self.draw_chip(ocr.export_txt, "导出 TXT", "exportTxt");
        self.draw_chip(ocr.rerun, "重新识别", "rerunOcr");
        self.draw_chip(ocr.batch, "批量识别", "batchOcr");

        self.renderer.draw_text(
            Rect::new(ocr.hint.x, ocr.hint.y, ocr.hint.w, 17.0),
            "引擎：Windows 系统自带 WinRT OCR（离线 · 中英混排）",
            FontKind::Sans,
            11.0,
            400,
            TEXT3,
            Align::Left,
            true,
            false,
        );
        self.renderer.draw_text(
            Rect::new(ocr.hint.x, ocr.hint.y + 17.0, ocr.hint.w, 17.0),
            "提示：可在图片文字或下方文本框中拖选，Ctrl+C 复制",
            FontKind::Sans,
            11.0,
            400,
            TEXT3,
            Align::Left,
            true,
            false,
        );

        // 识别结果卡片
        self.renderer.fill_rrect(ocr.result_card, 9.0, CARD);
        self.renderer.stroke_rrect(ocr.result_card.inset(0.5), 8.5, LINE, 1.0);
        self.renderer.draw_text(
            ocr.result_title,
            "识别结果",
            FontKind::Sans,
            11.5,
            600,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        if self.ocr_status == OcrStatus::Running {
            let now = Instant::now();
            let _ = now;
            let phase = ((Instant::now().duration_since(self.ocr_started).as_millis()) % 800) as f32 / 800.0 * 360.0;
            let sx = ocr.result_title.x + tw("识别结果", 11.5, false) + 12.0;
            self.renderer.stroke_circle(sx, ocr.result_title.cy(), 5.0, ACCENT_SOFT, 2.0);
            self.renderer.draw_arc(sx, ocr.result_title.cy(), 4.0, phase, phase + 110.0, ACCENT, 2.0);
        } else {
            let info = match self.ocr_status {
                OcrStatus::Done => {
                    if let Some(e) = &self.ocr_error {
                        let mut s = format!("失败：{}", e);
                        if s.chars().count() > 18 {
                            s = s.chars().take(18).collect::<String>() + "…";
                        }
                        s
                    } else {
                        format!("{} 行", self.ocr_lines.len())
                    }
                }
                OcrStatus::Disabled => "已关闭".into(),
                _ => "未识别".into(),
            };
            let w = tw(&info, 11.0, false) + 4.0;
            self.renderer.draw_text(
                Rect::new(ocr.result_title.right() - w, ocr.result_title.y, w, ocr.result_title.h),
                &info,
                FontKind::Sans,
                11.0,
                400,
                TEXT3,
                Align::Right,
                true,
                false,
            );
        }
        let text = self.ocr_edit_text();
        let sel = self.sel_range(4);
        let body_c = if self.ocr_status == OcrStatus::Done && self.ocr_error.is_none() && !self.ocr_lines.is_empty() {
            TEXT
        } else {
            TEXT2
        };
        self.renderer.draw_text_block(ocr.edit, &text, FontKind::Sans, 12.0, 400, body_c, sel);
    }

    fn draw_titlebar(&mut self, layout: &Layout) {
        self.renderer.fill_rect(layout.title, BG);
        self.renderer.fill_rect(Rect::new(0.0, TITLE_H - 1.0, layout.w, 1.0), LINE);
        let logo = layout.logo;
        self.renderer.draw_logo(logo.x, logo.y, logo.w);

        if layout.name_text == "Pictures" {
            self.renderer.draw_text(
                Rect::new(layout.name_rect.x, 0.0, 160.0, TITLE_H),
                "Pictures",
                FontKind::Sans,
                12.0,
                600,
                TEXT,
                Align::Left,
                true,
                false,
            );
        } else {
            self.renderer.draw_text_trim(layout.name_rect, &layout.name_text, FontKind::Sans, 12.0, 600, TEXT, Align::Left);
            if layout.show_pics {
                self.renderer.draw_text(
                    Rect::new(layout.pics_x, 0.0, tw("— Pictures", 12.0, false) + 8.0, TITLE_H),
                    "— Pictures",
                    FontKind::Sans,
                    12.0,
                    400,
                    TEXT2,
                    Align::Left,
                    true,
                    false,
                );
            }
        }

        // 默认查看器徽章
        let badge = layout.badge;
        let hovered = self.is_hover("titleDefault");
        let pressed = self.is_pressed("titleDefault");
        let (bg, fg) = if layout.badge_registered {
            (ACCENT_SOFT, ACCENT)
        } else {
            (ORANGE_SOFT, ORANGE)
        };
        self.renderer.fill_rrect(badge, badge.h / 2.0, if hovered || pressed { bg.with_alpha(bg.a + 0.06) } else { bg });
        let mut tx = badge.x + 8.0;
        if layout.badge_registered {
            self.renderer.draw_icon(Icon::Check, tx + 5.0, badge.cy(), 11.0, fg);
            tx += 10.0 + 3.0;
        }
        self.renderer.draw_text(
            Rect::new(tx, badge.y, badge.w - (tx - badge.x) - 2.0, badge.h),
            &layout.badge_text,
            FontKind::Sans,
            11.0,
            400,
            fg,
            Align::Left,
            true,
            false,
        );

        // 路径面包屑
        if layout.crumb.w > 10.0 {
            self.renderer.draw_text_trim(layout.crumb, &layout.crumb_text, FontKind::Mono, 11.5, 400, TEXT3, Align::Left);
        }

        // 窗口按钮
        for (id, rect, icon, is_close) in [
            ("winMin", layout.win_min, Icon::Min, false),
            (
                "winMax",
                layout.win_max,
                if layout.maximized { Icon::Restore } else { Icon::Max },
                false,
            ),
            ("winClose", layout.win_close, Icon::Close, true),
        ] {
            let hovered = self.is_hover(id);
            let pressed = self.is_pressed(id);
            if is_close && (hovered || pressed) {
                self.renderer.fill_rrect(rect, 5.0, RED);
                self.renderer.draw_icon(icon, rect.cx(), rect.cy(), 15.0, Color::hex(0xFFFFFF));
            } else {
                if hovered || pressed {
                    self.renderer.fill_rrect(rect, 5.0, if pressed { ACTIVE } else { HOVER });
                }
                let fg = if hovered || pressed { TEXT } else { TEXT2 };
                self.renderer.draw_icon(icon, rect.cx(), rect.cy(), 15.0, fg);
            }
        }
    }

    fn draw_modal(&mut self, _layout: &Layout, m: &ModalLayout) {
        // 遮罩
        self.renderer.fill_rect(Rect::new(0.0, 0.0, self.client_w, self.client_h), MASK);
        // 阴影
        self.renderer.fill_rrect(m.rect.expand(24.0), 32.0, Color::rgba(0.0, 0.0, 0.0, 0.16));
        self.renderer.fill_rrect(m.rect.expand(10.0), 20.0, Color::rgba(0.0, 0.0, 0.0, 0.22));
        self.renderer.fill_rrect(m.rect, 14.0, PANEL);
        self.renderer.stroke_rrect(m.rect.inset(0.5), 13.5, LINE_STRONG, 1.0);

        // 标题栏
        let head = m.head;
        self.renderer.fill_rect(Rect::new(head.x + 1.0, head.bottom() - 1.0, head.w - 2.0, 1.0), LINE);
        self.renderer.draw_text(
            Rect::new(head.x + 18.0, head.y, 60.0, head.h),
            "设置",
            FontKind::Sans,
            14.0,
            600,
            TEXT,
            Align::Left,
            true,
            false,
        );
        self.renderer.draw_text(
            Rect::new(head.x + 18.0 + tw("设置", 14.0, false) + 10.0, head.y, 260.0, head.h),
            "Pictures · 让看图成为默认",
            FontKind::Sans,
            12.0,
            400,
            TEXT3,
            Align::Left,
            true,
            false,
        );
        if self.is_hover("settingsClose") || self.is_pressed("settingsClose") {
            self.renderer.fill_rrect(m.close, 6.0, HOVER);
        }
        let cc = if self.is_hover("settingsClose") { TEXT } else { TEXT3 };
        self.renderer.draw_icon(Icon::Close, m.close.cx(), m.close.cy(), 16.0, cc);

        // 左侧导航（左下角保留弹窗圆角）
        self.renderer.fill_rect_corners(
            Rect::new(m.nav_rect.x + 1.0, m.nav_rect.y, m.nav_rect.w, m.nav_rect.h - 1.0),
            [0.0, 0.0, 0.0, 13.0],
            BG,
        );
        self.renderer.fill_rect(Rect::new(m.nav_rect.right() - 1.0, m.nav_rect.y, 1.0, m.nav_rect.h), LINE);
        for (i, (rect, label, icon)) in [
            (m.nav[0], "默认图片查看器", Icon::File),
            (m.nav[1], "OCR 文字识别", Icon::TextT),
            (m.nav[2], "快捷键一览", Icon::Key),
        ]
        .iter()
        .enumerate()
        {
            let active = self.modal_nav == i;
            let hovered = match i {
                0 => self.is_hover("mnavAssoc"),
                1 => self.is_hover("mnavOcr"),
                _ => self.is_hover("mnavKeys"),
            };
            if active {
                self.renderer.fill_rrect(*rect, 8.0, ACCENT_SOFT);
            } else if hovered {
                self.renderer.fill_rrect(*rect, 8.0, HOVER);
            }
            let fg = if active { ACCENT } else { TEXT2 };
            self.renderer.draw_icon(*icon, rect.x + 11.0 + 8.0, rect.cy(), 16.0, fg);
            self.renderer.draw_text(
                Rect::new(rect.x + 11.0 + 16.0 + 9.0, rect.y, rect.w - 40.0, rect.h),
                label,
                FontKind::Sans,
                12.5,
                if active { 600 } else { 400 },
                fg,
                Align::Left,
                true,
                false,
            );
        }

        // 内容区
        self.renderer.push_clip(m.content_clip);
        match self.modal_nav {
            0 => self.draw_modal_assoc(m),
            1 => self.draw_modal_ocr(m),
            _ => self.draw_modal_keys(m),
        }
        self.renderer.pop_clip();

        // 弹窗内滚动条
        let maxs = self.modal_max_scroll;
        if maxs > 0.5 {
            let track = Rect::new(m.content_clip.right() - 7.0, m.content_clip.y + 6.0, 3.0, m.content_clip.h - 12.0);
            self.renderer.fill_rrect(track, 1.5, LINE);
            let thumb_h = (m.content_clip.h * m.content_clip.h / (m.content_clip.h + maxs)).max(24.0).min(track.h);
            let t = (self.modal_scroll / maxs).clamp(0.0, 1.0);
            let ty = track.y + (track.h - thumb_h) * t;
            self.renderer.fill_rrect(Rect::new(track.x, ty, 3.0, thumb_h), 1.5, LINE_STRONG);
        }
    }

    fn draw_modal_assoc(&mut self, m: &ModalLayout) {
        let b = m.banner;
        self.renderer.fill_rrect(b, 11.0, Color::hex(0x1B2029));
        self.renderer.stroke_rrect(b.inset(0.5), 10.5, LINE_STRONG, 1.0);
        self.renderer.draw_logo(b.x + 18.0, b.y + 17.0, 44.0);
        let tx = b.x + 18.0 + 44.0 + 14.0;
        if self.registered {
            self.renderer.draw_text(
                Rect::new(tx, b.y + 16.0, b.w - (tx - b.x) - 190.0, 20.0),
                "当前状态：已设为默认图片查看器",
                FontKind::Sans,
                14.0,
                600,
                GREEN,
                Align::Left,
                true,
                false,
            );
            self.renderer.draw_text(
                Rect::new(tx, b.y + 40.0, b.w - (tx - b.x) - 190.0, 20.0),
                "双击已勾选的图片格式将使用 Pictures 打开。",
                FontKind::Sans,
                12.0,
                400,
                TEXT2,
                Align::Left,
                true,
                false,
            );
        } else {
            self.renderer.draw_text(
                Rect::new(tx, b.y + 16.0, b.w - (tx - b.x) - 190.0, 20.0),
                "当前状态：尚未设为默认图片查看器",
                FontKind::Sans,
                14.0,
                600,
                ORANGE,
                Align::Left,
                true,
                false,
            );
            self.renderer.draw_text(
                Rect::new(tx, b.y + 40.0, b.w - (tx - b.x) - 190.0, 20.0),
                "勾选下方图片格式，一键注册 ProgID 并写入当前用户关联。",
                FontKind::Sans,
                12.0,
                400,
                TEXT2,
                Align::Left,
                true,
                false,
            );
        }
        let hov = self.is_hover("setDefault");
        let prs = self.is_pressed("setDefault");
        let bg = if prs {
            Color::hex(0x2F74DB)
        } else if hov {
            BLUE_HOVER
        } else {
            ACCENT
        };
        self.renderer.fill_rrect(m.banner_btn, 7.0, bg);
        self.renderer.draw_text(
            m.banner_btn,
            &m.banner_btn_label,
            FontKind::Sans,
            12.0,
            500,
            Color::hex(0xFFFFFF),
            Align::Center,
            true,
            false,
        );

        let selected = self.settings.exts.len().min(self.supported_exts.len());
        let heading = format!("关联文件格式（已选 {} / {}）", selected, self.supported_exts.len());
        self.renderer.draw_text(
            Rect::new(m.content_x, m.heading_y, m.content_w - 120.0, 20.0),
            &heading,
            FontKind::Sans,
            13.0,
            600,
            TEXT,
            Align::Left,
            true,
            false,
        );
        let h_all = self.is_hover("extAll") || self.is_pressed("extAll");
        let h_none = self.is_hover("extNone") || self.is_pressed("extNone");
        for (rect, label, h) in [(m.ext_all, "全选", h_all), (m.ext_none, "清空", h_none)] {
            let bg = if h { ACTIVE } else { HOVER };
            let fg = if h { TEXT } else { TEXT2 };
            self.renderer.fill_rrect(rect, 6.0, bg);
            self.renderer.draw_text(rect, label, FontKind::Sans, 11.5, 400, fg, Align::Center, true, false);
        }

        for cell in &m.ext_cells {
            let id = format!("ext_{}", cell.ext);
            let hovered = self.is_hover(&id);
            let pressed = self.is_pressed(&id);
            let checked = self.settings.exts.iter().any(|e| e.eq_ignore_ascii_case(&cell.ext));
            self.renderer.fill_rrect(cell.rect, 8.0, CARD);
            self.renderer.stroke_rrect(
                cell.rect.inset(0.5),
                7.5,
                if hovered || pressed { LINE_STRONG } else { LINE },
                1.0,
            );
            self.renderer.draw_text(
                Rect::new(cell.rect.x + 11.0, cell.rect.y, cell.rect.w - 44.0, cell.rect.h),
                &format!(".{}", cell.ext),
                FontKind::Mono,
                13.0,
                600,
                TEXT,
                Align::Left,
                true,
                false,
            );
            if checked {
                let dot = Rect::new(cell.rect.right() - 11.0 - 16.0, cell.rect.cy() - 8.0, 16.0, 16.0);
                self.renderer.fill_rrect(dot, 4.0, ACCENT);
                self.renderer.draw_icon(Icon::Check, dot.cx(), dot.cy(), 12.0, Color::hex(0xFFFFFF));
            } else {
                let box_r = Rect::new(cell.rect.right() - 11.0 - 16.0, cell.rect.cy() - 8.0, 16.0, 16.0);
                self.renderer.stroke_rrect(box_r.inset(0.5), 3.5, LINE_STRONG, 1.4);
            }
        }

        // 说明卡片
        let n = m.note;
        self.renderer.fill_rrect(n, 8.0, CARD);
        self.renderer.stroke_rrect(n.inset(0.5), 7.5, LINE, 1.0);
        let note_text = "Windows 11 权限说明：微软从 Win10 1803 起禁止程序静默修改 UserChoice 默认应用。Pictures 仅写入当前用户（HKCU）下的 ProgID、Capabilities 与 OpenWithProgids，不篡改系统默认。\n① Windows 10 可直接生效；Windows 11 会打开系统「默认应用」设置，请选择 Pictures 确认。\n② 全程无需管理员权限，可随时在设置中重新应用或清理。";
        self.renderer.draw_text(
            Rect::new(n.x + 13.0, n.y + 11.0, n.w - 26.0, m.sys_btn.y - n.y - 11.0 - 10.0),
            note_text,
            FontKind::Sans,
            12.0,
            400,
            TEXT2,
            Align::Left,
            false,
            true,
        );
        let sb_h = self.is_hover("openSysSettings") || self.is_pressed("openSysSettings");
        self.renderer.fill_rrect(m.sys_btn, 7.0, if sb_h { HOVER } else { PANEL });
        self.renderer.stroke_rrect(m.sys_btn.inset(0.5), 6.5, LINE_STRONG, 1.0);
        self.renderer.draw_text(
            m.sys_btn,
            "打开系统「默认应用」设置",
            FontKind::Sans,
            11.5,
            400,
            if sb_h { TEXT } else { TEXT2 },
            Align::Center,
            true,
            false,
        );
    }

    fn draw_modal_ocr(&mut self, m: &ModalLayout) {
        let title_y = m.radio1.y - 36.0;
        self.renderer.draw_text(
            Rect::new(m.content_x, title_y, m.content_w, 22.0),
            "OCR 文字识别引擎与触发方式",
            FontKind::Sans,
            15.0,
            600,
            TEXT,
            Align::Left,
            true,
            false,
        );
        // 选中卡片：WinRT OCR
        let r1 = m.radio1;
        self.renderer.fill_rrect(r1, 9.0, ACCENT_SOFT);
        self.renderer.stroke_rrect(r1.inset(0.5), 8.5, ACCENT, 1.2);
        self.renderer.stroke_circle(r1.x + 22.0, r1.y + 21.0, 7.0, ACCENT, 1.6);
        self.renderer.fill_circle(r1.x + 22.0, r1.y + 21.0, 3.5, ACCENT);
        self.renderer.draw_text(
            Rect::new(r1.x + 40.0, r1.y + 9.0, r1.w - 54.0, 20.0),
            "Windows 系统自带 WinRT OCR（推荐 · 默认）",
            FontKind::Sans,
            13.0,
            600,
            TEXT,
            Align::Left,
            true,
            false,
        );
        self.renderer.draw_text(
            Rect::new(r1.x + 40.0, r1.y + 31.0, r1.w - 54.0, 22.0),
            "零安装体积、完全离线、支持简体中文/繁体中文/英文等。利用系统语言包，不捆绑第三方模型。",
            FontKind::Sans,
            12.0,
            400,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        // 未内置的 PaddleOCR 选项
        let r2 = m.radio2;
        self.renderer.fill_rrect(r2, 9.0, CARD);
        self.renderer.stroke_rrect(r2.inset(0.5), 8.5, LINE, 1.0);
        self.renderer.stroke_circle(r2.x + 22.0, r2.y + 21.0, 7.0, LINE_STRONG, 1.4);
        self.renderer.draw_text(
            Rect::new(r2.x + 40.0, r2.y + 9.0, r2.w - 54.0, 20.0),
            "PaddleOCR 本地高精度引擎（可选插件）",
            FontKind::Sans,
            13.0,
            600,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        self.renderer.draw_text(
            Rect::new(r2.x + 40.0, r2.y + 31.0, r2.w - 54.0, 22.0),
            "未内置：适合竖排文字、手写体与密集表格，后续版本可作为可选插件提供。",
            FontKind::Sans,
            12.0,
            400,
            TEXT3,
            Align::Left,
            true,
            false,
        );

        // 开关卡片
        let c = m.ocr_card;
        self.renderer.fill_rrect(c, 9.0, CARD);
        self.renderer.stroke_rrect(c.inset(0.5), 8.5, LINE, 1.0);
        let row1_y = c.y + 11.0;
        self.renderer.draw_text(
            Rect::new(c.x + 12.0, row1_y, c.w - 70.0, 34.0),
            "打开图片后自动识别文字（空闲队列调度）",
            FontKind::Sans,
            12.0,
            400,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        self.draw_switch(m.sw_auto, self.settings.auto_ocr);
        let row2_y = row1_y + 34.0;
        self.renderer.draw_text(
            Rect::new(c.x + 12.0, row2_y, c.w - 70.0, 34.0),
            "识别时显示文字框细边框",
            FontKind::Sans,
            12.0,
            400,
            TEXT2,
            Align::Left,
            true,
            false,
        );
        self.draw_switch(m.sw_boxes, self.ocr_show_boxes);

        let hint_text = "性能原则：OCR 后台工作线程并发数固定为 1，优先级低于图像解码；切换图片时立即丢弃过期任务与结果，保证切图帧率不受影响。当前引擎由系统 WinRT OCR 提供（离线 · 中英混排）。";
        self.renderer.draw_text(
            Rect::new(m.ocr_hint.x, m.ocr_hint.y, m.ocr_hint.w, m.ocr_hint.h.max(20.0)),
            hint_text,
            FontKind::Sans,
            12.0,
            400,
            TEXT3,
            Align::Left,
            false,
            true,
        );
    }

    fn draw_modal_keys(&mut self, m: &ModalLayout) {
        let title_y = m.key_rows.first().map(|r| r.2.y - 36.0).unwrap_or(m.content_clip.y);
        self.renderer.draw_text(
            Rect::new(m.content_x, title_y, m.content_w, 22.0),
            "快捷键一览",
            FontKind::Sans,
            15.0,
            600,
            TEXT,
            Align::Left,
            true,
            false,
        );
        for (desc, toks, row) in &m.key_rows {
            self.renderer.fill_rect(Rect::new(row.x, row.bottom() - 1.0, row.w, 1.0), LINE);
            self.renderer.draw_text(
                Rect::new(row.x, row.y, row.w * 0.55, row.h),
                desc,
                FontKind::Sans,
                12.5,
                400,
                TEXT2,
                Align::Left,
                true,
                false,
            );
            for tok in toks {
                match tok.kind {
                    KeyTokKind::Kbd => {
                        self.renderer.fill_rrect(tok.rect, 5.0, CARD);
                        self.renderer.stroke_rrect(tok.rect.inset(0.5), 4.5, LINE_STRONG, 1.0);
                        self.renderer.fill_rect(Rect::new(tok.rect.x + 4.0, tok.rect.bottom() - 2.0, tok.rect.w - 8.0, 1.0), LINE_STRONG);
                        self.renderer.draw_text(tok.rect, &tok.text, FontKind::Mono, 11.0, 400, TEXT, Align::Center, true, false);
                    }
                    KeyTokKind::Text => {
                        self.renderer.draw_text(tok.rect, &tok.text, FontKind::Sans, 11.5, 400, TEXT3, Align::Center, true, false);
                    }
                }
            }
        }
    }

    fn draw_toast(&mut self, _layout: &Layout) {
        let Some(until) = self.toast_until else { return };
        let now = Instant::now();
        if now >= until || self.toast_text.is_empty() {
            return;
        }
        let remaining = until.duration_since(now).as_secs_f32();
        let alpha = (remaining / 0.4).clamp(0.0, 1.0);
        let text = self.toast_text.clone();
        let w = tw(&text, 12.5, false) + 32.0;
        let h = 36.0;
        let rect = Rect::new((self.client_w - w) / 2.0, self.client_h - 26.0 - h, w, h);
        self.renderer.fill_rrect(rect.expand(6.0), 14.0, Color::rgba(0.0, 0.0, 0.0, 0.18 * alpha));
        self.renderer.fill_rrect(rect, 9.0, TOAST_BG.with_alpha(0.98 * alpha));
        self.renderer.stroke_rrect(rect.inset(0.5), 8.5, LINE.with_alpha(LINE.a * alpha), 1.0);
        self.renderer.draw_text(
            rect,
            &text,
            FontKind::Sans,
            12.5,
            400,
            Color::rgba(1.0, 1.0, 1.0, alpha),
            Align::Center,
            true,
            false,
        );
    }

    // ---------------- 动画定时器 ----------------

    fn sync_anim(&mut self) {
        let now = Instant::now();
        let toast_on = self.toast_until.map(|t| now < t).unwrap_or(false);
        let ocr_running = self.ocr_status == OcrStatus::Running;
        let ocr_fade = self
            .ocr_done_at
            .map(|t| self.ocr_status == OcrStatus::Done && now.duration_since(t) < Duration::from_millis(4100))
            .unwrap_or(false);
        let need = toast_on || ocr_running || ocr_fade;
        unsafe {
            if need && !self.anim_on {
                SetTimer(self.hwnd, TIMER_ANIM, 33, None);
                self.anim_on = true;
            } else if !need && self.anim_on {
                let _ = KillTimer(self.hwnd, TIMER_ANIM);
                self.anim_on = false;
            }
        }
    }

    // ---------------- 状态文件 ----------------

    fn write_state(&mut self) {
        let Some(path) = self.state_file.clone() else { return };
        let layout = self.build_layout();
        let origin = unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            let _ = ClientToScreen(self.hwnd, &mut pt);
            pt
        };
        let s = self.scale;
        let buttons: Vec<ButtonJson> = layout
            .buttons
            .iter()
            .map(|b| {
                let px = origin.x as f32 + b.rect.x * s;
                let py = origin.y as f32 + b.rect.y * s;
                let pw = b.rect.w * s;
                let ph = b.rect.h * s;
                ButtonJson {
                    id: b.id.clone(),
                    label: b.label.clone(),
                    cx: (px + pw / 2.0).round() as i32,
                    cy: (py + ph / 2.0).round() as i32,
                    w: pw.round() as i32,
                    h: ph.round() as i32,
                }
            })
            .collect();
        let window_rect = unsafe {
            let mut rc = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rc);
            [rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top]
        };

        let (current_path, file_name) = match self.files.get(self.index) {
            Some(p) => (
                p.to_string_lossy().to_string(),
                p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            ),
            None => (String::new(), String::new()),
        };
        let round4 = |v: f32| -> f64 { ((v as f64) * 10000.0).round() / 10000.0 };
        let st = StateJson {
            current_path,
            file_name,
            index: if self.files.is_empty() { 0 } else { self.index },
            count: self.files.len(),
            zoom: round4(self.zoom),
            fit_zoom: round4(self.fit_zoom),
            pan_x: round4(self.pan_x),
            pan_y: round4(self.pan_y),
            rotation: self.rotation,
            img_width: self.img_w,
            img_height: self.img_h,
            ocr_status: self.ocr_status.as_str(),
            ocr_lines: self.ocr_lines.clone(),
            ocr_box_count: self.ocr_boxes.len(),
            show_ocr_boxes: self.ocr_show_boxes,
            panel_tab: self.panel_tab.as_str(),
            info_text: self.info_text.clone(),
            hwnd: self.hwnd.0 as isize,
            buttons,
            window_rect,
        };
        let Ok(json) = serde_json::to_string_pretty(&st) else { return };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        let mut tmp_os = path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        if std::fs::write(&tmp, json.as_bytes()).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    // ---------------- 文件切换与加载 ----------------

    fn open_index(&mut self, idx: usize) {
        if self.files.is_empty() {
            return;
        }
        let len = self.files.len();
        let idx = idx % len;
        self.index = idx;
        let path = self.files[idx].clone();

        self.load_gen += 1;
        let gen = self.load_gen;
        self.load_latest.store(gen, Ordering::SeqCst);
        self.loading = true;
        self.loaded_path = None;
        self.img_w = 0;
        self.img_h = 0;
        self.info_text.clear();
        self.info_parts = InfoParts::default();
        self.gps_plain = None;
        self.renderer.clear_image();
        self.panel_scroll = 0.0;

        self.rotation = 0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.fit_mode = true;
        self.recompute_fit();
        self.zoom = self.fit_zoom;

        self.ocr_gen += 1;
        self.ocr_shared.latest_gen.store(self.ocr_gen, Ordering::SeqCst);
        self.ocr_lines.clear();
        self.ocr_boxes.clear();
        self.ocr_error = None;
        self.ocr_status = OcrStatus::Idle;
        self.ocr_done_at = None;
        self.clear_selection();

        self.update_title();
        self.render_now();

        let _ = self.load_tx.send(LoadJob { generation: gen, path });
    }

    fn start_thumbs(&mut self) {
        self.thumb_gen += 1;
        let gen = self.thumb_gen;
        self.thumb_latest.store(gen, Ordering::SeqCst);
        self.renderer.clear_thumbs();
        let items: Vec<(usize, PathBuf)> = self
            .files
            .iter()
            .take(MAX_THUMBS)
            .enumerate()
            .map(|(i, p)| (i, p.clone()))
            .collect();
        if !items.is_empty() && self.folder.is_some() {
            let _ = self.thumb_tx.send(ThumbJob { generation: gen, items });
        }
    }

    fn on_load_done(&mut self) {
        let outcome = {
            let mut g = match self.load_shared.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            g.take()
        };
        let Some(o) = outcome else { return };
        if o.generation != self.load_gen {
            return;
        }
        self.apply_load(o);
    }

    fn apply_load(&mut self, outcome: LoadOutcome) {
        self.loading = false;
        match outcome.result {
            Ok(img) => {
                let DecodedImage { width, height, pixels, info_text, gps_plain } = img;
                let mut upload_err = None;
                if let Err(e) = self.renderer.upload_image(&self.wic, &pixels, width, height) {
                    upload_err = Some(e);
                }
                match upload_err {
                    None => {
                        self.img_w = width;
                        self.img_h = height;
                        self.info_text = info_text;
                        self.info_parts = parse_info_parts(&self.info_text);
                    }
                    Some(e) => {
                        self.renderer.clear_image();
                        self.img_w = 0;
                        self.img_h = 0;
                        self.info_text = format!("渲染位图上传失败：{e}");
                        self.info_parts = InfoParts::default();
                    }
                }
                self.gps_plain = gps_plain;
                self.loaded_path = Some(outcome.path.clone());
                self.rotation = 0;
                self.pan_x = 0.0;
                self.pan_y = 0.0;
                self.fit_mode = true;
                self.recompute_fit();
                self.zoom = self.fit_zoom;
                self.update_title();
                self.render_now();
                if self.img_w > 0 && self.settings.auto_ocr {
                    self.start_ocr();
                } else {
                    self.ocr_status = if self.settings.auto_ocr {
                        OcrStatus::Idle
                    } else {
                        OcrStatus::Disabled
                    };
                    self.render_now();
                    self.write_state();
                }
            }
            Err(e) => {
                self.renderer.clear_image();
                self.img_w = 0;
                self.img_h = 0;
                self.info_text = format!("无法加载图片：{e}");
                self.info_parts = InfoParts::default();
                self.gps_plain = None;
                self.loaded_path = Some(outcome.path.clone());
                self.ocr_lines.clear();
                self.ocr_boxes.clear();
                self.ocr_status = if self.settings.auto_ocr {
                    OcrStatus::Idle
                } else {
                    OcrStatus::Disabled
                };
                self.update_title();
                self.render_now();
                self.write_state();
            }
        }
    }

    fn on_thumb_done(&mut self) {
        let items: Vec<(u64, ThumbData)> = {
            let mut g = match self.thumb_shared.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            std::mem::take(&mut *g)
        };
        if items.is_empty() {
            return;
        }
        let mut uploaded = false;
        for (gen, td) in items {
            if gen != self.thumb_gen {
                continue;
            }
            if self
                .renderer
                .upload_thumb(&self.wic, td.index, &td.pixels, td.width, td.height)
                .is_ok()
            {
                uploaded = true;
            }
        }
        if uploaded {
            self.render_now();
        }
    }

    // ---------------- OCR ----------------

    fn start_ocr(&mut self) {
        let Some(path) = self.loaded_path.clone() else { return };
        if self.img_w == 0 || self.img_h == 0 {
            return;
        }
        self.ocr_gen += 1;
        let gen = self.ocr_gen;
        self.ocr_shared.latest_gen.store(gen, Ordering::SeqCst);
        self.ocr_lines.clear();
        self.ocr_boxes.clear();
        self.img_sel = None;
        self.img_selecting = false;
        self.ocr_error = None;
        self.ocr_status = OcrStatus::Running;
        self.ocr_started = Instant::now();
        self.ocr_done_at = None;
        let _ = self.ocr_tx.send(OcrJob { generation: gen, path });
        self.render_now();
        self.write_state();
    }

    fn on_ocr_done(&mut self) {
        let outcome: Option<OcrOutcome> = {
            let mut g = match self.ocr_shared.outcome.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            g.take()
        };
        let Some(o) = outcome else { return };
        if o.generation != self.ocr_gen {
            return;
        }
        self.ocr_status = OcrStatus::Done;
        self.ocr_done_at = Some(Instant::now());
        self.img_sel = None;
        self.img_selecting = false;
        match o.error {
            Some(err) => {
                self.ocr_error = Some(err);
                self.ocr_lines.clear();
                self.ocr_boxes.clear();
            }
            None => {
                self.ocr_error = None;
                self.ocr_lines = o.lines;
                self.ocr_boxes = o.boxes;
            }
        }
        self.render_now();
        self.write_state();
    }

    // ---------------- 视图操作 ----------------

    fn recompute_fit(&mut self) {
        let canvas_w = (self.client_w - self.panel_width_effective()).max(1.0);
        let area_h = (self.client_h - TITLE_H - FILM_H).max(1.0);
        if self.img_w == 0 || self.img_h == 0 {
            self.fit_zoom = 1.0;
            return;
        }
        let (rw, rh) = if self.rotation % 180 != 0 {
            (self.img_h as f32, self.img_w as f32)
        } else {
            (self.img_w as f32, self.img_h as f32)
        };
        self.fit_zoom = (canvas_w / rw).min(area_h / rh).clamp(MIN_ZOOM, MAX_ZOOM);
    }

    fn after_view_change(&mut self) {
        self.render_now();
        self.write_state();
    }

    fn set_zoom_center(&mut self, nz: f32) {
        if self.renderer.image_bitmap.is_none() {
            return;
        }
        let z = self.zoom;
        let nz = nz.clamp(MIN_ZOOM, MAX_ZOOM);
        if (nz - z).abs() < 1e-7 {
            return;
        }
        let ratio = nz / z;
        self.pan_x *= ratio;
        self.pan_y *= ratio;
        self.zoom = nz;
        self.fit_mode = false;
        self.after_view_change();
    }

    fn set_zoom_100(&mut self) {
        if self.renderer.image_bitmap.is_none() {
            return;
        }
        self.zoom = 1.0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.fit_mode = false;
        self.after_view_change();
    }

    fn do_fit(&mut self) {
        if self.renderer.image_bitmap.is_none() {
            return;
        }
        self.recompute_fit();
        self.zoom = self.fit_zoom;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.fit_mode = true;
        self.after_view_change();
    }

    fn rotate(&mut self) {
        if self.renderer.image_bitmap.is_none() {
            return;
        }
        self.rotation = (self.rotation + 90) % 360;
        self.recompute_fit();
        if self.fit_mode {
            self.zoom = self.fit_zoom;
        }
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.after_view_change();
    }

    fn on_wheel(&mut self, screen_x: i32, screen_y: i32, delta: i32) {
        if delta == 0 {
            return;
        }
        let (lx, ly) = self.screen_to_logical(screen_x, screen_y);
        let notches = (delta as f32) / 120.0;

        if self.modal_open {
            if let Some(m) = self.cur_modal {
                let inside = m.contains(lx, ly) && lx > m.x + 168.0;
                if inside {
                    self.modal_scroll = (self.modal_scroll - notches * 46.0).clamp(0.0, self.modal_max_scroll.max(0.0));
                    self.render_now();
                }
            }
            return;
        }

        // 右侧面板区域：滚动面板内容
        if let (Some(panel), Some(body)) = (self.cur_panel, self.cur_panel_body) {
            if panel.contains(lx, ly) && body.contains(lx, ly) {
                self.panel_scroll = (self.panel_scroll - notches * 48.0).max(0.0);
                self.render_now();
                return;
            }
        }

        // 胶片栏：横向滚动
        let film = self.cur_film;
        if film.w > 0.0 && film.contains(lx, ly) && !self.files.is_empty() {
            let step = notches.abs().max(1.0).round() as usize;
            if delta > 0 {
                self.film_offset = self.film_offset.saturating_sub(step);
            } else {
                self.film_offset = self.film_offset.saturating_add(step);
            }
            self.render_now();
            return;
        }

        // 画布：以光标为锚点缩放
        let canvas = self.cur_canvas;
        if !canvas.contains(lx, ly) {
            return;
        }
        if self.renderer.image_bitmap.is_none() {
            return;
        }
        let z = self.zoom;
        let factor = 1.12_f32.powf(delta as f32 / 120.0);
        let nz = (z * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        if (nz - z).abs() < 1e-7 {
            return;
        }
        let mx = lx - (canvas.x + canvas.w / 2.0);
        let my = ly - (canvas.y + canvas.h / 2.0);
        self.pan_x += (mx - self.pan_x) * (1.0 - nz / z);
        self.pan_y += (my - self.pan_y) * (1.0 - nz / z);
        self.zoom = nz;
        self.fit_mode = false;
        self.after_view_change();
    }

    fn screen_to_logical(&self, sx: i32, sy: i32) -> (f32, f32) {
        unsafe {
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(self.hwnd, &mut pt);
            (pt.x as f32 / self.scale, pt.y as f32 / self.scale)
        }
    }

    fn client_to_logical(&self, px: i32, py: i32) -> (f32, f32) {
        (px as f32 / self.scale, py as f32 / self.scale)
    }

    /// 判断逻辑客户区坐标是否位于窗口缩放边框（返回 HT* 命中码）
    fn resize_hit(&self, lx: f32, ly: f32) -> Option<u32> {
        if self.modal_open {
            return None;
        }
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        if maximized {
            return None;
        }
        let b = 7.0f32;
        let c = 10.0f32;
        let left = lx < b;
        let right = lx >= self.client_w - b;
        let top = ly < b;
        let bottom = ly >= self.client_h - b;
        let cl = lx < c;
        let cr = lx >= self.client_w - c;
        let ct = ly < c;
        let cb = ly >= self.client_h - c;
        if cl && ct {
            return Some(HTTOPLEFT);
        }
        if cr && ct {
            return Some(HTTOPRIGHT);
        }
        if cl && cb {
            return Some(HTBOTTOMLEFT);
        }
        if cr && cb {
            return Some(HTBOTTOMRIGHT);
        }
        if left {
            return Some(HTLEFT);
        }
        if right {
            return Some(HTRIGHT);
        }
        if top {
            return Some(HTTOP);
        }
        if bottom {
            return Some(HTBOTTOM);
        }
        None
    }

    fn hit_button(&self, lx: f32, ly: f32) -> Option<String> {
        // 反向遍历：后绘制的在上层
        for b in self.cur_buttons.iter().rev() {
            if b.rect.contains(lx, ly) {
                return Some(b.id.clone());
            }
        }
        None
    }

    // ---------------- 鼠标 ----------------

    fn on_mouse_move(&mut self, px: i32, py: i32) {
        if self.panel_resizing {
            let (lx, _) = self.client_to_logical(px, py);
            let max_w = (self.client_w - 80.0).max(PANEL_MIN_W);
            let divider_x = lx + self.panel_drag_offset;
            let nw = (self.client_w - divider_x).clamp(PANEL_MIN_W, max_w).round();
            if (nw - self.panel_w).abs() > 0.01 {
                self.panel_w = nw;
                self.layout_all();
                self.render_now();
            }
            return;
        }
        if self.img_selecting {
            let (lx, ly) = self.client_to_logical(px, py);
            if let Some(pos) = self.image_ocr_pos_at(lx, ly) {
                if let Some(sel) = self.img_sel.as_mut() {
                    if sel.focus.key() != pos.key() {
                        sel.focus = pos;
                        self.render_now();
                    }
                }
            }
            return;
        }
        if self.selecting {
            let (lx, ly) = self.client_to_logical(px, py);
            if let Some(sel) = self.sel {
                if let Some(reg) = self.text_regions.iter().find(|r| r.idx == sel.region).cloned() {
                    let pos = self.char_pos_in_region(&reg, lx, ly);
                    if let Some(s) = self.sel.as_mut() {
                        s.focus = pos;
                    }
                    self.render_now();
                    return;
                }
            }
        }
        unsafe {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.host,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
        }
        let (lx, ly) = self.client_to_logical(px, py);
        let new_hover = self.hit_button(lx, ly);
        let in_stage = self.cur_canvas.w > 0.0 && self.cur_canvas.contains(lx, ly) && !self.modal_open;
        let hover_changed = new_hover != self.hover;
        let stage_changed = in_stage != self.mouse_in_stage;
        self.hover = new_hover;
        self.mouse_in_stage = in_stage;

        if self.dragging {
            let dx = lx - self.drag_last.0;
            let dy = ly - self.drag_last.1;
            if dx != 0.0 || dy != 0.0 {
                self.drag_last = (lx, ly);
                self.pan_x += dx;
                self.pan_y += dy;
                self.fit_mode = false;
                self.render_now();
                self.write_state();
            }
            return;
        }
        if hover_changed || stage_changed {
            self.render_now();
        }
    }

    fn on_mouse_leave(&mut self) {
        let changed = self.hover.is_some() || self.mouse_in_stage;
        self.hover = None;
        self.mouse_in_stage = false;
        if changed {
            self.render_now();
        }
    }

    fn on_lbutton_down(&mut self, px: i32, py: i32) {
        let (lx, ly) = self.client_to_logical(px, py);
        if let Some(code) = self.resize_hit(lx, ly) {
            unsafe {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ReleaseCapture();
                SendMessageW(
                    self.hwnd,
                    WM_NCLBUTTONDOWN,
                    WPARAM(code as usize),
                    LPARAM(((pt.y as isize) << 16) | ((pt.x as isize) & 0xFFFF)),
                );
            }
            return;
        }
        let hit = self.hit_button(lx, ly);
        if self.modal_open {
            if let Some(id) = hit {
                self.pressed = Some(id);
                self.hover = self.hit_button(lx, ly);
                unsafe {
                    SetCapture(self.host);
                }
                self.render_now();
            } else if let Some(m) = self.cur_modal {
                if !m.contains(lx, ly) {
                    self.close_settings_modal();
                }
            }
            return;
        }

        if self.panel_splitter_at(lx, ly) {
            self.panel_resizing = true;
            self.panel_drag_offset = (self.client_w - self.panel_width_effective()) - lx;
            self.pressed = None;
            self.hover = None;
            self.clear_selection();
            unsafe {
                let _ = SetFocus(self.host);
                SetCapture(self.host);
            }
            self.render_now();
            return;
        }

        if hit.is_none() {
            if let Some(line) = self.image_ocr_line_at(lx, ly) {
                if let Some(pos) = self.image_ocr_char_at_line(line, lx, ly) {
                    self.clear_selection();
                    self.img_sel = Some(ImgSel {
                        anchor: ImgTextPos { line, pos },
                        focus: ImgTextPos { line, pos },
                    });
                    self.img_selecting = true;
                    self.pressed = None;
                    self.hover = None;
                    unsafe {
                        let _ = SetFocus(self.host);
                        SetCapture(self.host);
                    }
                    self.render_now();
                    return;
                }
            }
            if let Some(reg) = self.text_region_at(lx, ly) {
                let pos = self.char_pos_in_region(&reg, lx, ly);
                self.clear_selection();
                self.sel = Some(Sel { region: reg.idx, anchor: pos, focus: pos });
                self.selecting = true;
                unsafe {
                    let _ = SetFocus(self.host);
                    SetCapture(self.host);
                }
                self.render_now();
                return;
            }
        }
        if self.sel.is_some() || self.img_sel.is_some() {
            self.clear_selection();
            self.render_now();
        }

        self.hover = hit.clone();
        if let Some(id) = hit {
            self.pressed = Some(id);
            unsafe {
                SetCapture(self.host);
            }
            self.render_now();
            return;
        }
        if self.cur_title.contains(lx, ly) {
            // 标题栏空白处拖动窗口
            unsafe {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ReleaseCapture();
                SendMessageW(
                    self.hwnd,
                    WM_NCLBUTTONDOWN,
                    WPARAM(HTCAPTION as usize),
                    LPARAM(((pt.y as isize) << 16) | ((pt.x as isize) & 0xFFFF)),
                );
            }
            return;
        }
        if self.cur_canvas.contains(lx, ly) {
            unsafe {
                let _ = SetFocus(self.host);
            }
            if self.renderer.image_bitmap.is_some() {
                self.dragging = true;
                self.drag_last = (lx, ly);
                unsafe {
                    SetCapture(self.host);
                }
                self.render_now();
            }
            return;
        }
        if self.cur_panel.map(|p| p.contains(lx, ly)).unwrap_or(false) {
            unsafe {
                let _ = SetFocus(self.host);
            }
        }
    }

    fn on_lbutton_up(&mut self, px: i32, py: i32) {
        if self.panel_resizing {
            self.panel_resizing = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            self.persist_panel_prefs();
            self.write_state();
            return;
        }
        if self.img_selecting {
            self.img_selecting = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            self.render_now();
            return;
        }
        let (lx, ly) = self.client_to_logical(px, py);
        if self.selecting {
            self.selecting = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            self.render_now();
            return;
        }
        if let Some(pid) = self.pressed.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            let hit = self.hit_button(lx, ly);
            if hit.as_deref() == Some(pid.as_str()) {
                self.on_click(&pid);
            } else {
                self.render_now();
            }
            return;
        }
        if self.dragging {
            self.dragging = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            self.write_state();
        }
    }

    fn on_dblclick(&mut self, px: i32, py: i32) {
        let (lx, ly) = self.client_to_logical(px, py);
        // 快速连点时第二次按下以 WM_LBUTTONDBLCLK 形式到达：自绘按钮同样响应
        if let Some(id) = self.hit_button(lx, ly) {
            self.pressed = None;
            self.on_click(&id);
            return;
        }
        if self.modal_open {
            return;
        }
        if let Some(reg) = self.text_region_at(lx, ly) {
            let pos = self.char_pos_in_region(&reg, lx, ly);
            let u: Vec<u16> = reg.text.encode_utf16().collect();
            let (a, b) = word_bounds_utf16(&u, pos);
            self.clear_selection();
            self.sel = Some(Sel { region: reg.idx, anchor: a, focus: b });
            self.render_now();
            return;
        }
        if let Some(line) = self.image_ocr_line_at(lx, ly) {
            if let Some(pos) = self.image_ocr_char_at_line(line, lx, ly) {
                if let Some(text) = self.ocr_lines.get(line).cloned() {
                    let u: Vec<u16> = text.encode_utf16().collect();
                    let (a, b) = word_bounds_utf16(&u, pos);
                    self.clear_selection();
                    self.img_sel = Some(ImgSel {
                        anchor: ImgTextPos { line, pos: a },
                        focus: ImgTextPos { line, pos: b },
                    });
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.dragging = false;
                    self.render_now();
                    return;
                }
            }
        }
        if self.hit_button(lx, ly).is_some() {
            return;
        }
        if self.cur_title.contains(lx, ly) {
            self.toggle_maximize();
            return;
        }
        if self.cur_canvas.contains(lx, ly) && self.renderer.image_bitmap.is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.dragging = false;
            if (self.zoom - self.fit_zoom).abs() < 0.001
                && self.pan_x.abs() < 0.5
                && self.pan_y.abs() < 0.5
            {
                self.zoom = 1.0;
                self.pan_x = 0.0;
                self.pan_y = 0.0;
                self.fit_mode = false;
            } else {
                self.recompute_fit();
                self.zoom = self.fit_zoom;
                self.pan_x = 0.0;
                self.pan_y = 0.0;
                self.fit_mode = true;
            }
            self.after_view_change();
        }
    }

    fn cursor_for_pos(&self) -> HCURSOR {
        unsafe {
            let arrow = LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default();
            let hand = LoadCursorW(HINSTANCE::default(), IDC_HAND).unwrap_or_default();
            let sizeall = LoadCursorW(HINSTANCE::default(), IDC_SIZEALL).unwrap_or_default();
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return arrow;
            }
            let (lx, ly) = self.screen_to_logical(pt.x, pt.y);
            if let Some(code) = self.resize_hit(lx, ly) {
                let name: PCWSTR = match code {
                    x if x == HTLEFT || x == HTRIGHT => PCWSTR(32644 as *const u16),
                    x if x == HTTOP || x == HTBOTTOM => PCWSTR(32645 as *const u16),
                    x if x == HTTOPLEFT || x == HTBOTTOMRIGHT => PCWSTR(32642 as *const u16),
                    _ => PCWSTR(32643 as *const u16),
                };
                return LoadCursorW(HINSTANCE::default(), name).unwrap_or(arrow);
            }
            if self.panel_resizing || self.panel_splitter_at(lx, ly) {
                return LoadCursorW(HINSTANCE::default(), PCWSTR(32644 as *const u16)).unwrap_or(arrow);
            }
            if self.modal_open {
                if self.cur_buttons.iter().any(|b| b.rect.contains(lx, ly)) {
                    return hand;
                }
                return arrow;
            }
            if self.selecting || self.img_selecting || self.text_region_at(lx, ly).is_some() {
                return LoadCursorW(HINSTANCE::default(), PCWSTR(32513 as *const u16)).unwrap_or(arrow);
            }
            if self.dragging {
                return sizeall;
            }
            if self.cur_buttons.iter().any(|b| b.rect.contains(lx, ly)) {
                return hand;
            }
            if self.cur_canvas.contains(lx, ly) && self.renderer.image_bitmap.is_some() {
                if self.image_ocr_line_at(lx, ly).is_some() {
                    return LoadCursorW(HINSTANCE::default(), PCWSTR(32513 as *const u16)).unwrap_or(arrow);
                }
                return sizeall;
            }
            arrow
        }
    }

    // ---------------- 面板与命令 ----------------

    /// 右侧面板当前生效宽度（含最小宽度与画布保留宽度钳制）
    fn panel_width_effective(&self) -> f32 {
        if !self.panel_open {
            return 0.0;
        }
        self.panel_w
            .clamp(PANEL_MIN_W, (self.client_w - 80.0).max(PANEL_MIN_W))
    }

    /// 鼠标是否位于面板与画布的分隔条上
    fn panel_splitter_at(&self, lx: f32, ly: f32) -> bool {
        if !self.panel_open || self.modal_open {
            return false;
        }
        let px = self.client_w - self.panel_width_effective();
        lx >= px - 4.0 && lx <= px + 4.0 && ly >= TITLE_H && ly < self.client_h
    }

    /// 将面板宽度与选中页签写入设置
    fn persist_panel_prefs(&mut self) {
        let tab = self.panel_tab.as_str().to_string();
        let pw = self.panel_w.round() as u32;
        if self.settings.panel_tab != tab || self.settings.panel_width != pw {
            self.settings.panel_tab = tab;
            self.settings.panel_width = pw;
            assoc::save_settings(&self.settings);
        }
    }

    fn after_panel_change(&mut self) {
        self.persist_panel_prefs();
        self.layout_all();
        self.render_now();
        self.write_state();
    }

    fn set_panel_tab(&mut self, tab: PanelTab) {
        let changed = self.panel_tab != tab || !self.panel_open;
        self.panel_tab = tab;
        self.panel_open = true;
        if changed {
            self.panel_scroll = 0.0;
            self.clear_selection();
            self.after_panel_change();
        }
    }

    fn toggle_panel(&mut self) {
        self.panel_open = !self.panel_open;
        self.panel_scroll = 0.0;
        self.clear_selection();
        self.after_panel_change();
    }

    fn toggle_info_panel(&mut self) {
        if self.panel_open && self.panel_tab == PanelTab::Info {
            self.panel_open = false;
            self.panel_scroll = 0.0;
        } else {
            self.panel_open = true;
            self.panel_tab = PanelTab::Info;
            if self.panel_scroll > 0.0 {
                self.panel_scroll = 0.0;
            }
            self.clear_selection();
        }
        self.after_panel_change();
    }

    fn open_ocr_panel(&mut self) {
        self.set_panel_tab(PanelTab::Ocr);
    }

    fn prev_image(&mut self) {
        if self.files.is_empty() {
            return;
        }
        let n = self.files.len();
        self.open_index((self.index + n - 1) % n);
    }

    fn next_image(&mut self) {
        if self.files.is_empty() {
            return;
        }
        let n = self.files.len();
        self.open_index((self.index + 1) % n);
    }

    fn toggle_maximize(&mut self) {
        unsafe {
            let cmd = if IsZoomed(self.hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE };
            let _ = ShowWindow(self.hwnd, cmd);
        }
    }

    fn close_settings_modal(&mut self) {
        if !self.modal_open {
            return;
        }
        self.modal_open = false;
        self.modal_scroll = 0.0;
        self.pressed = None;
        self.hover = None;
        self.render_now();
        self.write_state();
    }

    fn open_settings_modal(&mut self) {
        if self.modal_open {
            return;
        }
        self.modal_open = true;
        self.modal_nav = 0;
        self.modal_scroll = 0.0;
        self.pressed = None;
        self.hover = None;
        self.clear_selection();
        self.registered = assoc::is_registered();
        self.render_now();
        self.write_state();
    }

    fn toast(&mut self, msg: impl Into<String>) {
        self.toast_text = msg.into();
        self.toast_until = Some(Instant::now() + Duration::from_millis(2200));
    }

    /// 处理快捷键，返回是否已消费该按键
    fn handle_key(&mut self, vk: u16) -> bool {
        if self.modal_open {
            if vk == 0x1B {
                self.close_settings_modal();
            }
            return true;
        }
        match vk {
            v if v == VK_LEFT.0 || v == VK_UP.0 || v == VK_PRIOR.0 => {
                self.prev_image();
                true
            }
            v if v == VK_RIGHT.0 || v == VK_DOWN.0 || v == VK_NEXT.0 => {
                self.next_image();
                true
            }
            v if v == VK_HOME.0 => {
                if !self.files.is_empty() {
                    self.open_index(0);
                }
                true
            }
            v if v == VK_END.0 => {
                if !self.files.is_empty() {
                    self.open_index(self.files.len() - 1);
                }
                true
            }
            v if v == VK_ADD.0 || v == VK_OEM_PLUS.0 => {
                self.zoom_by(1.25);
                true
            }
            v if v == VK_SUBTRACT.0 || v == VK_OEM_MINUS.0 => {
                self.zoom_by(1.0 / 1.25);
                true
            }
            0x30 => {
                self.do_fit();
                true
            }
            0x31 => {
                self.set_zoom_100();
                true
            }
            0x52 => {
                self.rotate();
                true
            }
            0x43 => {
                if unsafe { GetKeyState(0x11) } < 0 {
                    if self.copy_selection() {
                        return true;
                    }
                }
                false
            }
            0x45 => {
                self.open_ocr_panel();
                self.start_ocr();
                true
            }
            0x49 => {
                self.toggle_info_panel();
                true
            }
            0x1B => {
                if self.panel_open {
                    self.toggle_panel();
                } else {
                    unsafe {
                        let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn zoom_by(&mut self, factor: f32) {
        let nz = self.zoom * factor;
        self.set_zoom_center(nz);
    }

    fn toggle_auto_ocr(&mut self) {
        self.settings.auto_ocr = !self.settings.auto_ocr;
        assoc::save_settings(&self.settings);
        self.apply_auto_ocr_change();
        self.render_now();
        self.write_state();
    }

    fn apply_auto_ocr_change(&mut self) {
        if self.settings.auto_ocr {
            if self.loaded_path.is_some()
                && self.img_w > 0
                && matches!(self.ocr_status, OcrStatus::Disabled | OcrStatus::Idle)
            {
                self.start_ocr();
            }
        } else {
            match self.ocr_status {
                OcrStatus::Running => {
                    self.ocr_gen += 1;
                    self.ocr_shared.latest_gen.store(self.ocr_gen, Ordering::SeqCst);
                    self.ocr_status = OcrStatus::Disabled;
                    self.ocr_lines.clear();
                    self.ocr_boxes.clear();
                    self.img_sel = None;
                    self.img_selecting = false;
                    self.ocr_error = None;
                    self.ocr_done_at = Some(Instant::now());
                    self.render_now();
                    self.write_state();
                }
                OcrStatus::Idle => {
                    self.ocr_status = OcrStatus::Disabled;
                    self.render_now();
                    self.write_state();
                }
                _ => {}
            }
        }
    }

    fn toggle_ocr_boxes(&mut self) {
        self.ocr_show_boxes = !self.ocr_show_boxes;
        self.render_now();
        self.write_state();
    }

    fn copy_ocr_text(&mut self) {
        let text = self.ocr_lines.join("\n");
        let ok = util::set_clipboard_text(self.hwnd, &text);
        if ok {
            self.toast(format!("已复制全部识别文字（{} 行）", self.ocr_lines.len()));
        } else {
            self.toast("复制失败：无法访问剪贴板");
        }
    }

    fn export_ocr_txt(&mut self) {
        let Some(p) = self.loaded_path.clone() else {
            self.toast("请先打开图片并完成识别");
            return;
        };
        let txt = p.with_extension("txt");
        let content = self.ocr_lines.join("\r\n");
        match std::fs::write(&txt, content.as_bytes()) {
            Ok(()) => {
                let name = txt.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                self.toast(format!("已导出 TXT：{}", name));
            }
            Err(e) => self.toast(format!("导出 TXT 失败：{e}")),
        }
    }

    fn copy_path(&mut self) {
        if let Some(p) = self.files.get(self.index) {
            let s = p.to_string_lossy().to_string();
            let ok = util::set_clipboard_text(self.hwnd, &s);
            if ok {
                self.toast("已复制完整路径");
            } else {
                self.toast("复制失败：无法访问剪贴板");
            }
        }
    }

    fn copy_gps(&mut self) {
        if let Some(g) = self.gps_plain.clone() {
            let ok = util::set_clipboard_text(self.hwnd, &g);
            if ok {
                self.toast("已复制经纬度");
            } else {
                self.toast("复制失败：无法访问剪贴板");
            }
        } else {
            self.toast("当前图片没有 GPS 位置信息");
        }
    }

    fn open_in_map(&mut self) {
        let Some(g) = self.gps_plain.clone() else {
            self.toast("当前图片没有 GPS 位置信息");
            return;
        };
        let nums: Vec<&str> = g.split(',').map(|s| s.trim()).collect();
        if nums.len() == 2 {
            let url = format!("https://www.bing.com/maps?cp={}~{}&lvl=14", nums[0], nums[1]);
            let url_w = util::to_wide(&url);
            unsafe {
                ShellExecuteW(
                    self.hwnd,
                    w!("open"),
                    PCWSTR(url_w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
            self.toast(format!("已在地图中打开坐标：{}", g));
        }
    }

    fn open_in_explorer(&mut self) {
        let Some(p) = self.files.get(self.index) else { return };
        let params = format!("/select,\"{}\"", p.to_string_lossy());
        let params_w = util::to_wide(&params);
        unsafe {
            ShellExecuteW(
                self.hwnd,
                w!("open"),
                w!("explorer.exe"),
                PCWSTR(params_w.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn open_default_apps_settings(&self) {
        unsafe {
            ShellExecuteW(
                self.hwnd,
                w!("open"),
                w!("ms-settings:defaultapps"),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn apply_defaults(&mut self) {
        let exts = self.settings.exts.clone();
        match assoc::register_defaults(&exts) {
            Ok(()) => {
                self.registered = true;
                self.toast("已注册所选格式关联；Windows 11 请前往系统设置确认默认应用");
                self.open_default_apps_settings();
            }
            Err(e) => {
                self.toast(format!("注册默认图片查看器失败：{e}"));
            }
        }
    }

    fn toggle_ext(&mut self, ext: &str) {
        if let Some(pos) = self.settings.exts.iter().position(|e| e.eq_ignore_ascii_case(ext)) {
            self.settings.exts.remove(pos);
        } else if self.supported_exts.iter().any(|e| e == ext) {
            self.settings.exts.push(ext.to_string());
        }
        assoc::save_settings(&self.settings);
    }

    fn on_click(&mut self, id: &str) {
        let mut keep_state = false;
        let mut skip_write = false;
        match id {
            "prev" | "navPrev" => {
                self.prev_image();
                skip_write = true;
            }
            "next" | "navNext" => {
                self.next_image();
                skip_write = true;
            }
            "zoomOut" => self.zoom_by(1.0 / 1.25),
            "zoomIn" => self.zoom_by(1.25),
            "zoomLabel" | "fit" => self.do_fit(),
            "rotate" => self.rotate(),
            "ocr" => {
                self.open_ocr_panel();
                self.start_ocr();
            }
            "info" => self.toggle_info_panel(),
            "settings" | "titleDefault" => self.open_settings_modal(),
            "winMin" => unsafe {
                let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
            },
            "winMax" => self.toggle_maximize(),
            "winClose" => unsafe {
                let _ = DestroyWindow(self.hwnd);
                keep_state = true;
            },
            "panelTabInfo" => self.set_panel_tab(PanelTab::Info),
            "panelTabOcr" => self.set_panel_tab(PanelTab::Ocr),
            "panelClose" => self.toggle_panel(),
            "copyPath" => self.copy_path(),
            "openFolder" => self.open_in_explorer(),
            "copyGps" => self.copy_gps(),
            "openMap" => self.open_in_map(),
            "ocrAuto" | "setOcrAuto" => self.toggle_auto_ocr(),
            "ocrBoxes" | "setOcrBoxes" => self.toggle_ocr_boxes(),
            "copyAllOcr" => self.copy_ocr_text(),
            "exportTxt" => self.export_ocr_txt(),
            "rerunOcr" => self.start_ocr(),
            "batchOcr" => {
                let n = self.files.len();
                self.toast(format!("批量识别暂未实现：当前仅识别当前图片（本文件夹共 {} 张）", n));
            }
            "settingsClose" => self.close_settings_modal(),
            "mnavAssoc" => {
                self.modal_nav = 0;
                self.modal_scroll = 0.0;
            }
            "mnavOcr" => {
                self.modal_nav = 1;
                self.modal_scroll = 0.0;
            }
            "mnavKeys" => {
                self.modal_nav = 2;
                self.modal_scroll = 0.0;
            }
            "setDefault" => self.apply_defaults(),
            "extAll" => {
                self.settings.exts = self.supported_exts.clone();
                assoc::save_settings(&self.settings);
            }
            "extNone" => {
                self.settings.exts.clear();
                assoc::save_settings(&self.settings);
            }
            "openSysSettings" => {
                self.open_default_apps_settings();
                self.toast("已打开系统「默认应用」设置");
            }
            other => {
                if let Some(ext) = other.strip_prefix("ext_") {
                    self.toggle_ext(ext);
                } else if let Some(num) = other.strip_prefix("thumb_") {
                    if let Ok(idx) = num.parse::<usize>() {
                        self.open_index(idx);
                        skip_write = true;
                    }
                }
            }
        }
        if keep_state {
            return;
        }
        if unsafe { IsWindow(self.hwnd).as_bool() } {
            self.render_now();
            if !skip_write {
                self.write_state();
            }
        }
    }
}

// ---------------- 悬浮工具栏构造 ----------------

fn make_toolbar(canvas: Rect, counter: &str, zoom_txt: &str, ocr_active: bool, info_active: bool) -> (Rect, Vec<TbItem>) {
    // 尝试标准布局；若超出画布宽度则切换紧凑布局（上一张/下一张仅图标）
    for compact in [false, true] {
        let gap = if compact { 3.0 } else { 4.0 };
        let mut items: Vec<TbItem> = Vec::new();
        let mut x = 0.0f32;
        let add_btn = |items: &mut Vec<TbItem>, x: &mut f32, id: &str, kind: TbKind, w: f32, active: bool| {
            let r = Rect::new(*x, 6.0, w, 32.0);
            items.push(TbItem { kind, rect: r, id: id.to_string(), active });
            *x += w + gap;
        };
        let add_sep = |items: &mut Vec<TbItem>, x: &mut f32| {
            let r = Rect::new(*x, 6.0, 7.0, 32.0);
            items.push(TbItem { kind: TbKind::Sep, rect: r, id: String::new(), active: false });
            *x += 7.0 + gap;
        };
        let w_icon_label = |label: &str| 8.0 + 16.0 + 5.0 + tw(label, 12.0, false) + 8.0;

        // 上一张
        if compact {
            add_btn(&mut items, &mut x, "prev", TbKind::Icon { icon: Icon::ChevronLeft }, 32.0, false);
        } else {
            add_btn(&mut items, &mut x, "prev", TbKind::IconLabel { icon: Icon::ChevronLeft, label: "上一张".into() }, w_icon_label("上一张"), false);
        }
        // 序号
        let cw = tw(counter, 12.0, true) + 10.0;
        items.push(TbItem {
            kind: TbKind::Counter { text: counter.to_string() },
            rect: Rect::new(x, 6.0, cw, 32.0),
            id: String::new(),
            active: false,
        });
        x += cw + gap;
        // 下一张
        if compact {
            add_btn(&mut items, &mut x, "next", TbKind::Icon { icon: Icon::ChevronRight }, 32.0, false);
        } else {
            add_btn(&mut items, &mut x, "next", TbKind::IconLabel { icon: Icon::ChevronRight, label: "下一张".into() }, w_icon_label("下一张"), false);
        }
        add_sep(&mut items, &mut x);
        add_btn(&mut items, &mut x, "zoomOut", TbKind::Icon { icon: Icon::ZoomOut }, 32.0, false);
        let zlw = tw(zoom_txt, 12.0, true).max(28.0) + 16.0;
        add_btn(&mut items, &mut x, "zoomLabel", TbKind::Text { label: zoom_txt.to_string() }, zlw.max(52.0), false);
        add_btn(&mut items, &mut x, "zoomIn", TbKind::Icon { icon: Icon::ZoomIn }, 32.0, false);
        add_btn(&mut items, &mut x, "fit", TbKind::Icon { icon: Icon::Fit }, 32.0, false);
        add_sep(&mut items, &mut x);
        add_btn(&mut items, &mut x, "rotate", TbKind::Icon { icon: Icon::Rotate }, 32.0, false);
        add_sep(&mut items, &mut x);
        add_btn(&mut items, &mut x, "ocr", TbKind::IconLabel { icon: Icon::Ocr, label: "文字识别".into() }, w_icon_label("文字识别"), ocr_active);
        add_btn(&mut items, &mut x, "info", TbKind::IconLabel { icon: Icon::Info, label: "详情".into() }, w_icon_label("详情"), info_active);
        add_sep(&mut items, &mut x);
        add_btn(&mut items, &mut x, "settings", TbKind::Icon { icon: Icon::Settings }, 32.0, false);

        let total_w = x - gap + 14.0; // 左右 padding 7px
        if total_w <= canvas.w - 16.0 || compact {
            let tb_w = total_w.min(canvas.w - 12.0);
            let tb_x = canvas.x + ((canvas.w - tb_w) / 2.0).max(6.0);
            let tb_y = canvas.y + TB_TOP;
            let tb = Rect::new(tb_x, tb_y, tb_w, TB_H);
            let ox = tb_x + 7.0;
            let oy = tb_y;
            for it in &mut items {
                it.rect.x += ox;
                it.rect.y += oy;
            }
            return (tb, items);
        }
    }
    unreachable!()
}
