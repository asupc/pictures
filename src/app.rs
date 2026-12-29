//! 主应用：原生 Win32 窗口、工具栏 / 右侧详情与 OCR 面板 / 底部胶片栏、
//! 后台解码与缩略图、OCR 队列调度、确定性状态文件输出。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, GetStockObject, ScreenToClient,
    SetBkColor, SetTextColor, UpdateWindow, COLOR_BTNFACE, COLOR_WINDOW, DEFAULT_GUI_FONT, HBRUSH, HFONT,
    HGDIOBJ, PAINTSTRUCT,
};
use windows::Win32::Graphics::Imaging::IWICImagingFactory;

use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, ReleaseCapture, SetCapture, SetFocus, VK_ADD, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RIGHT, VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::assoc::{self, Settings};
use crate::decode::{self, DecodedImage, ThumbData};
use crate::ocr::{self, OcrJob, OcrOutcome, OcrShared};
use crate::render::{FilmCell, Renderer};
use crate::util;
use crate::Args;

// ---------------- 常量 ----------------

const TOOLBAR_H: i32 = 44;
const PANEL_W: i32 = 340;
const FILMSTRIP_H: i32 = 92;
const BTN_H: i32 = 30;
const TAB_H: i32 = 32;
const PANEL_BTN_H: i32 = 30;
const FILM_CELL_W: f32 = 84.0;
const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 32.0;
const MAX_THUMBS: usize = 200;

const WM_APP_LOAD_DONE: u32 = WM_APP + 10;
const WM_APP_THUMB_DONE: u32 = WM_APP + 12;
const WM_APP_SETTINGS_SYNC: u32 = WM_APP + 20;
const WM_APP_SETTINGS_APPLY: u32 = WM_APP + 21;

const TIMER_CLOSE: usize = 1;

// 控件 ID
const ID_BTN_PREV: usize = 1001;
const ID_BTN_NEXT: usize = 1002;
const ID_BTN_ZOOM_OUT: usize = 1003;
const ID_BTN_ZOOM_100: usize = 1004;
const ID_BTN_ZOOM_IN: usize = 1005;
const ID_BTN_FIT: usize = 1006;
const ID_BTN_ROTATE: usize = 1007;
const ID_BTN_OCR: usize = 1008;
const ID_BTN_INFO: usize = 1009;
const ID_BTN_DEFAULT: usize = 1010;
const ID_BTN_SETTINGS: usize = 1011;
const ID_STATUS: usize = 1020;
const ID_TAB_INFO: usize = 1030;
const ID_TAB_OCR: usize = 1031;
const ID_EDIT_INFO: usize = 1032;
const ID_EDIT_OCR: usize = 1033;
const ID_OCR_COPY: usize = 1034;
const ID_OCR_EXPORT: usize = 1035;
const ID_OCR_REDO: usize = 1036;
const ID_OCR_BOXES: usize = 1037;
const ID_INFO_COPY_PATH: usize = 1038;
const ID_INFO_OPEN_DIR: usize = 1039;
const ID_INFO_COPY_GPS: usize = 1040;

const ID_SET_AUTO: usize = 1100;
const ID_SET_EXT_BASE: usize = 1101;
const ID_SET_APPLY: usize = 1130;
const ID_SET_CLOSE: usize = 1131;
const ID_NOTICE_OK: usize = 1200;

// 原始控件样式数值（避免不同版本常量类型差异）
const ST_CHILD_VISIBLE: u32 = 0x5000_0000; // WS_CHILD | WS_VISIBLE
const ST_TABSTOP: u32 = 0x0001_0000;
const ST_BORDER: u32 = 0x0080_0000;
const ST_VSCROLL: u32 = 0x0020_0000;
const ST_CLIPCHILDREN: u32 = 0x0200_0000;
const BST_PUSHBUTTON: u32 = 0x0000_0000;
const BST_DEFPUSHBUTTON: u32 = 0x0000_0001;
const BST_AUTOCHECKBOX: u32 = 0x0000_0003;
const ES_MULTILINE: u32 = 0x0004;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_READONLY: u32 = 0x0800;
const SS_RIGHT: u32 = 0x0000_0002;
const SS_CENTERIMAGE: u32 = 0x0000_0200;
const BM_GETCHECK_V: u32 = 0x00F0;
const BM_SETCHECK_V: u32 = 0x00F1;
const BST_CHECKED_V: usize = 1;
const BN_CLICKED_V: u32 = 0;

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
}

// ---------------- App 主体 ----------------

pub struct App {
    hwnd: HWND,
    hinst: HINSTANCE,
    canvas_hwnd: HWND,
    wic: IWICImagingFactory,
    renderer: Renderer,
    bg_brush: HBRUSH,
    supported_exts: Vec<String>,
    settings: Settings,

    // 控件
    status: HWND,
    tab_info: HWND,
    tab_ocr: HWND,
    edit_info: HWND,
    edit_ocr: HWND,
    ocr_op_btns: [HWND; 4],
    info_op_btns: [HWND; 3],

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
    drag_last: (i32, i32),

    // 布局
    canvas_x: i32,
    canvas_y: i32,
    canvas_w: i32,
    canvas_h: i32,
    panel_open: bool,
    panel_tab: PanelTab,

    // 胶片栏
    film_offset: usize,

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
    settings_hwnd: HWND,
}

// ---------------- 小型辅助函数 ----------------

unsafe fn hmenu_id(id: usize) -> HMENU {
    HMENU(id as *mut c_void)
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


/// 创建子控件并设置字体
#[allow(clippy::too_many_arguments)]
unsafe fn make_control(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    ex_style: u32,
    id: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    hinst: HINSTANCE,
    font: HFONT,
) -> HWND {
    let text_w = util::to_wide(text);
    let hwnd = CreateWindowExW(
        WINDOW_EX_STYLE(ex_style),
        class,
        PCWSTR(text_w.as_ptr()),
        WINDOW_STYLE(style),
        x,
        y,
        w,
        h,
        parent,
        hmenu_id(id),
        hinst,
        None,
    )
    .unwrap_or_default();
    if !hwnd.0.is_null() && !font.0.is_null() {
        SendMessageW(hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    hwnd
}

unsafe fn set_text(ctrl: HWND, text: &str) {
    if !ctrl.0.is_null() {
        let hs = HSTRING::from(text);
        let _ = SetWindowTextW(ctrl, &hs);
    }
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

fn visible_cells(canvas_w: i32) -> usize {
    (((canvas_w as f32 - 8.0) / FILM_CELL_W).floor().max(1.0)) as usize
}

// ---------------- 窗口类注册 ----------------

fn register_classes(hinst: HINSTANCE) -> Result<(), String> {
    unsafe {
        let cursor = LoadCursorW(HINSTANCE::default(), PCWSTR(IDC_ARROW.0)).unwrap_or_default();
        let icon = LoadIconW(hinst, PCWSTR(1 as *const u16)).unwrap_or_default();
        let bg = CreateSolidBrush(COLORREF(0x00201F1E));
        let bg_canvas = CreateSolidBrush(COLORREF(0x00161514));

        let main_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(main_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: bg,
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("PicturesWindowClass"),
        };
        if RegisterClassW(&main_wc) == 0 {
            return Err("RegisterClassW(PicturesWindowClass) 失败".into());
        }

        let canvas_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(canvas_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: bg_canvas,
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("PicturesCanvasClass"),
        };
        if RegisterClassW(&canvas_wc) == 0 {
            return Err("RegisterClassW(PicturesCanvasClass) 失败".into());
        }

        let dlg_bg = HBRUSH((COLOR_BTNFACE.0 as usize + 1) as *mut c_void);
        let win_bg = HBRUSH((COLOR_WINDOW.0 as usize + 1) as *mut c_void);

        let settings_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: dlg_bg,
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("PicturesSettingsClass"),
        };
        if RegisterClassW(&settings_wc) == 0 {
            return Err("RegisterClassW(PicturesSettingsClass) 失败".into());
        }

        let notice_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(notice_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: icon,
            hCursor: cursor,
            hbrBackground: win_bg,
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("PicturesNoticeClass"),
        };
        if RegisterClassW(&notice_wc) == 0 {
            return Err("RegisterClassW(PicturesNoticeClass) 失败".into());
        }
        Ok(())
    }
}

// ---------------- 入口 ----------------

pub fn run(args: Args) {
    unsafe {

        let hmodule = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(hmodule.0);
        if let Err(e) = register_classes(hinst) {
            eprintln!("[Pictures] {e}");
            return;
        }
        let title = HSTRING::from("Pictures");
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PicturesWindowClass"),
            &title,
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            820,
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
                let msg = HSTRING::from(format!("Pictures 初始化失败：{e}"));
                MessageBoxW(hwnd, &msg, w!("Pictures"), MB_OK | MB_ICONERROR);
                let _ = DestroyWindow(hwnd);
                return;
            }
        };

        // 深色标题栏（Windows 10 20H1+ / Windows 11）
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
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
            // 焦点位于子控件（按钮、文本框等）时，也在消息泵层面拦截快捷键与滚轮
            if msg.message == WM_KEYDOWN && msg.hwnd != hwnd && is_descendant(msg.hwnd, hwnd) {
                if app.handle_key(msg.wParam.0 as u16) {
                    continue;
                }
            } else if msg.message == WM_MOUSEWHEEL
                && msg.hwnd != app.canvas_hwnd
                && is_descendant(msg.hwnd, hwnd)
            {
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

// ---------------- 窗口过程 ----------------

unsafe extern "system" fn main_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;
    match msg {
        WM_SIZE => {
            app.on_main_resize();
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            app.on_command(id);
            if app.settings_hwnd.0.is_null() && IsWindow(app.hwnd).as_bool() {
                let _ = SetFocus(app.canvas_hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            app.handle_key(wparam.0 as u16);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let x = lparam_x(lparam);
            let y = lparam_y(lparam);
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            app.on_wheel(x, y, delta);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            app.on_main_lbutton_down(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            app.on_main_mouse_move(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            app.on_canvas_mouse_up(0, 0);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let cx = lparam_x(lparam) - app.canvas_x;
            let cy = lparam_y(lparam) - app.canvas_y;
            app.on_canvas_dblclick(cx, cy);
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut c_void);
            let _ = SetTextColor(hdc, COLORREF(0x00E6E6E6));
            let _ = SetBkColor(hdc, COLORREF(0x00201F1E));
            LRESULT(app.bg_brush.0 as isize)
        }
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = 900;
            mmi.ptMinTrackSize.y = 560;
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
        WM_APP_SETTINGS_SYNC => {
            app.on_settings_sync(wparam.0 != 0);
            LRESULT(0)
        }
        WM_APP_SETTINGS_APPLY => {
            app.on_settings_apply();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_CLOSE {
                let _ = DestroyWindow(hwnd);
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

unsafe extern "system" fn canvas_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            app.render_now();
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEWHEEL => {
            let x = lparam_x(lparam);
            let y = lparam_y(lparam);
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            app.on_wheel(x, y, delta);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            app.on_canvas_mouse_down(lparam_x(lparam), lparam_y(lparam), hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            app.on_canvas_mouse_move(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            app.on_canvas_mouse_up(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            app.on_canvas_dblclick(lparam_x(lparam), lparam_y(lparam));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------- 设置窗口 ----------------

struct SettingsInit {
    exts: Vec<String>,
    checked: Vec<String>,
    auto_ocr: bool,
    font: HFONT,
}

unsafe fn settings_apply_font(hwnd: HWND, font: HFONT) {
    // 遍历子控件设置字体
    let mut child = GetWindow(hwnd, GW_CHILD).unwrap_or_default();
    while !child.0.is_null() {
        SendMessageW(child, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
    }
}

unsafe fn create_settings_controls(hwnd: HWND, init: &mut SettingsInit) {
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let hinst = HINSTANCE(hinst.0);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let cw = rc.right;
    let ch = rc.bottom;
    let font = init.font;

    make_control(hwnd, w!("STATIC"), "文字识别", ST_CHILD_VISIBLE, 0, 0, 20, 14, 240, 20, hinst, font);
    let auto = make_control(
        hwnd,
        w!("BUTTON"),
        "自动识别图片中的文字（OCR）",
        ST_CHILD_VISIBLE | ST_TABSTOP | BST_AUTOCHECKBOX,
        0,
        ID_SET_AUTO,
        20,
        38,
        380,
        24,
        hinst,
        font,
    );
    if init.auto_ocr {
        SendMessageW(auto, BM_SETCHECK_V, WPARAM(BST_CHECKED_V), LPARAM(0));
    }
    make_control(
        hwnd,
        w!("STATIC"),
        "文件关联扩展名（勾选后点击下方按钮注册为默认图片查看器）：",
        ST_CHILD_VISIBLE,
        0,
        0,
        20,
        78,
        cw - 40,
        20,
        hinst,
        font,
    );

    let cols = 4usize;
    let col_w = 104i32;
    let row_h = 26i32;
    for (i, ext) in init.exts.iter().enumerate() {
        let col = (i % cols) as i32;
        let row = (i / cols) as i32;
        let label = format!(".{}", ext);
        let cb = make_control(
            hwnd,
            w!("BUTTON"),
            &label,
            ST_CHILD_VISIBLE | ST_TABSTOP | BST_AUTOCHECKBOX,
            0,
            ID_SET_EXT_BASE + i,
            24 + col * col_w,
            104 + row * row_h,
            col_w - 8,
            24,
            hinst,
            font,
        );
        if init.checked.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
            SendMessageW(cb, BM_SETCHECK_V, WPARAM(BST_CHECKED_V), LPARAM(0));
        }
    }

    let bottom_y = ch - 46;
    make_control(
        hwnd,
        w!("BUTTON"),
        "设为默认图片查看器",
        ST_CHILD_VISIBLE | ST_TABSTOP | BST_DEFPUSHBUTTON,
        0,
        ID_SET_APPLY,
        20,
        bottom_y,
        190,
        30,
        hinst,
        font,
    );
    make_control(
        hwnd,
        w!("BUTTON"),
        "关闭",
        ST_CHILD_VISIBLE | ST_TABSTOP | BST_PUSHBUTTON,
        0,
        ID_SET_CLOSE,
        cw - 20 - 100,
        bottom_y,
        100,
        30,
        hinst,
        font,
    );
}

unsafe extern "system" fn settings_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            LRESULT(1)
        }
        WM_CREATE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsInit;
            if !ptr.is_null() {
                create_settings_controls(hwnd, &mut *ptr);
                settings_apply_font(hwnd, (*ptr).font);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsInit;
            if !ptr.is_null() {
                let init = Box::from_raw(ptr);
                if !init.font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(init.font.0));
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            if code == BN_CLICKED_V {
                match id {
                    ID_SET_AUTO => {
                        let h = GetDlgItem(hwnd, ID_SET_AUTO as i32).unwrap_or_default();
                        let checked = SendMessageW(h, BM_GETCHECK_V, WPARAM(0), LPARAM(0)).0 != 0;
                        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                            SendMessageW(
                                owner,
                                WM_APP_SETTINGS_SYNC,
                                WPARAM(checked as usize),
                                LPARAM(0),
                            );
                        }
                    }
                    ID_SET_APPLY => {
                        if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                            SendMessageW(owner, WM_APP_SETTINGS_APPLY, WPARAM(0), LPARAM(0));
                        }
                    }
                    ID_SET_CLOSE => {
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------- 非模态提示窗口 ----------------

unsafe fn show_notice_popup(owner: HWND, text: &str) {
    let hmodule = GetModuleHandleW(None).unwrap_or_default();
    let hinst = HINSTANCE(hmodule.0);
    let boxed = Box::new(text.to_string());
    let mut rc = RECT::default();
    let _ = GetWindowRect(owner, &mut rc);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let ex_style = WS_EX_DLGMODALFRAME | WS_EX_TOPMOST;
    let mut adj = RECT {
        left: 0,
        top: 0,
        right: 560,
        bottom: 190,
    };
    let _ = AdjustWindowRectEx(&mut adj, style, false, ex_style);
    let w = adj.right - adj.left;
    let h = adj.bottom - adj.top;
    let x = rc.left + ((rc.right - rc.left) - w) / 2;
    let y = rc.top + ((rc.bottom - rc.top) - h) / 2;
    let title = HSTRING::from("Pictures 提示");
    if let Ok(hwnd) = CreateWindowExW(
        ex_style,
        w!("PicturesNoticeClass"),
        &title,
        style,
        x,
        y,
        w,
        h,
        owner,
        HMENU::default(),
        hinst,
        Some(Box::into_raw(boxed) as *const c_void),
    ) {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, 1, 12000, None);
    }
}

unsafe extern "system" fn notice_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            LRESULT(1)
        }
        WM_CREATE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut String;
            if !ptr.is_null() {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let hinst = HINSTANCE(hinst.0);
                let font = HFONT(GetStockObject(DEFAULT_GUI_FONT).0);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let text = (*ptr).clone();
                make_control(
                    hwnd,
                    w!("STATIC"),
                    &text,
                    ST_CHILD_VISIBLE,
                    0,
                    0,
                    18,
                    14,
                    rc.right - 36,
                    rc.bottom - 74,
                    hinst,
                    font,
                );
                make_control(
                    hwnd,
                    w!("BUTTON"),
                    "确定",
                    ST_CHILD_VISIBLE | ST_TABSTOP | BST_DEFPUSHBUTTON,
                    0,
                    ID_NOTICE_OK,
                    rc.right / 2 - 45,
                    rc.bottom - 44,
                    90,
                    28,
                    hinst,
                    font,
                );
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut String;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as usize;
            if id == ID_NOTICE_OK {
                let _ = KillTimer(hwnd, 1);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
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

        let font_ui = CreateFontW(
            -13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Microsoft YaHei UI"),
        );
        let font_ui = if font_ui.0.is_null() {
            HFONT(GetStockObject(DEFAULT_GUI_FONT).0)
        } else {
            font_ui
        };
        let font_edit = CreateFontW(
            -14, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Microsoft YaHei UI"),
        );
        let font_edit = if font_edit.0.is_null() {
            font_ui
        } else {
            font_edit
        };
        let bg_brush = CreateSolidBrush(COLORREF(0x00201F1E));

        // ---- 工具栏按钮 ----
        let btn_style = ST_CHILD_VISIBLE | ST_TABSTOP | BST_PUSHBUTTON;
        let mut x = 8i32;
        let mut mk_btn = |text: &str, id: usize, w: i32| -> HWND {
            let b = make_control(hwnd, w!("BUTTON"), text, btn_style, 0, id, x, 7, w, BTN_H, hinst, font_ui);
            x += w + 4;
            b
        };
        mk_btn("上一张", ID_BTN_PREV, 64);
        mk_btn("下一张", ID_BTN_NEXT, 64);
        mk_btn("缩小", ID_BTN_ZOOM_OUT, 56);
        mk_btn("100%", ID_BTN_ZOOM_100, 56);
        mk_btn("放大", ID_BTN_ZOOM_IN, 56);
        mk_btn("适应", ID_BTN_FIT, 56);
        mk_btn("旋转", ID_BTN_ROTATE, 56);
        mk_btn("文字识别", ID_BTN_OCR, 78);
        mk_btn("详情", ID_BTN_INFO, 56);
        mk_btn("设为默认", ID_BTN_DEFAULT, 76);
        mk_btn("设置", ID_BTN_SETTINGS, 56);
        let toolbar_end = x;

        let status = make_control(
            hwnd,
            w!("STATIC"),
            "",
            ST_CHILD_VISIBLE | SS_RIGHT | SS_CENTERIMAGE,
            0,
            ID_STATUS,
            toolbar_end,
            7,
            200,
            BTN_H,
            hinst,
            font_ui,
        );

        // ---- 右侧面板 ----
        let tab_style = ST_CHILD_VISIBLE | ST_TABSTOP | BST_PUSHBUTTON;
        let tab_info = make_control(hwnd, w!("BUTTON"), "详情", tab_style, 0, ID_TAB_INFO, 0, 0, 158, TAB_H, hinst, font_ui);
        let tab_ocr = make_control(hwnd, w!("BUTTON"), "文字", tab_style, 0, ID_TAB_OCR, 0, 0, 158, TAB_H, hinst, font_ui);


        let edit_style = ST_CHILD_VISIBLE | ST_VSCROLL | ST_BORDER | ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY;
        let edit_info = make_control(hwnd, w!("EDIT"), "", edit_style, 0, ID_EDIT_INFO, 0, 0, 100, 100, hinst, font_edit);
        let edit_ocr = make_control(hwnd, w!("EDIT"), "", edit_style, 0, ID_EDIT_OCR, 0, 0, 100, 100, hinst, font_edit);

        let small_style = ST_CHILD_VISIBLE | ST_TABSTOP | BST_PUSHBUTTON;
        let ocr_copy = make_control(hwnd, w!("BUTTON"), "复制全部", small_style, 0, ID_OCR_COPY, 0, 0, 76, PANEL_BTN_H, hinst, font_ui);
        let ocr_export = make_control(hwnd, w!("BUTTON"), "导出 TXT", small_style, 0, ID_OCR_EXPORT, 0, 0, 80, PANEL_BTN_H, hinst, font_ui);
        let ocr_redo = make_control(hwnd, w!("BUTTON"), "重新识别", small_style, 0, ID_OCR_REDO, 0, 0, 82, PANEL_BTN_H, hinst, font_ui);
        let ocr_boxes = make_control(hwnd, w!("BUTTON"), "文字框开关", small_style, 0, ID_OCR_BOXES, 0, 0, 80, PANEL_BTN_H, hinst, font_ui);

        let info_copy = make_control(hwnd, w!("BUTTON"), "复制路径", small_style, 0, ID_INFO_COPY_PATH, 0, 0, 100, PANEL_BTN_H, hinst, font_ui);
        let info_open = make_control(hwnd, w!("BUTTON"), "打开所在位置", small_style, 0, ID_INFO_OPEN_DIR, 0, 0, 116, PANEL_BTN_H, hinst, font_ui);
        let info_gps = make_control(hwnd, w!("BUTTON"), "复制坐标", small_style, 0, ID_INFO_COPY_GPS, 0, 0, 100, PANEL_BTN_H, hinst, font_ui);

        // ---- 画布子窗口 ----
        let canvas_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("PicturesCanvasClass"),
            w!(""),
            WINDOW_STYLE(ST_CHILD_VISIBLE | ST_CLIPCHILDREN),
            0,
            TOOLBAR_H,
            900,
            600,
            hwnd,
            HMENU::default(),
            hinst,
            None,
        )
        .map_err(|e| format!("创建画布窗口失败: {e}"))?;

        let renderer = Renderer::new(canvas_hwnd, 900, 600)?;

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
                            let _ = PostMessageW(
                                HWND(hwnd_val as *mut c_void),
                                WM_APP_LOAD_DONE,
                                WPARAM(0),
                                LPARAM(0),
                            );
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
                            if let Ok((w, h, pixels)) = decode::decode_thumb(&f, &path, 72) {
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
                                    let _ = PostMessageW(
                                        HWND(hwnd_val as *mut c_void),
                                        WM_APP_THUMB_DONE,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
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
                if let Some(pos) = scanned
                    .iter()
                    .position(|x| x.to_string_lossy().to_lowercase() == target)
                {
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

        let mut app = Box::new(App {
            hwnd,
            hinst,
            canvas_hwnd,
            wic,
            renderer,
            bg_brush,
            supported_exts,
            settings,
            status,
            tab_info,
            tab_ocr,
            edit_info,
            edit_ocr,
            ocr_op_btns: [ocr_copy, ocr_export, ocr_redo, ocr_boxes],
            info_op_btns: [info_copy, info_open, info_gps],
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
            drag_last: (0, 0),
            canvas_x: 0,
            canvas_y: TOOLBAR_H,
            canvas_w: 900,
            canvas_h: 600,
            panel_open: true,
            panel_tab: PanelTab::Info,
            film_offset: 0,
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
            settings_hwnd: HWND::default(),
        });

        let ptr: *mut App = &mut *app;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        SetWindowLongPtrW(canvas_hwnd, GWLP_USERDATA, ptr as isize);

        app.layout();
        app.update_panel_visibility();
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

    // ---------------- 布局 ----------------

    fn layout(&mut self) {
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rc);
            let cw = rc.right.max(1);
            let ch = rc.bottom.max(1);

            // 工具栏状态文字铺满按钮右侧剩余空间
            let status_x = 730.min(cw.saturating_sub(60));
            let _ = MoveWindow(self.status, status_x, 7, (cw - status_x - 8).max(0), BTN_H, true);

            let panel_open = self.panel_open;
            let panel_x = if panel_open { (cw - PANEL_W).max(0) } else { cw };
            if panel_open && panel_x > 0 {
                let tab_w = 158;
                let _ = MoveWindow(self.tab_info, panel_x + 8, TOOLBAR_H + 8, tab_w, TAB_H, true);
                let _ = MoveWindow(
                    self.tab_ocr,
                    panel_x + PANEL_W - 8 - tab_w,
                    TOOLBAR_H + 8,
                    tab_w,
                    TAB_H,
                    true,
                );
                let edit_x = panel_x + 8;
                let edit_y = TOOLBAR_H + 48;
                let edit_w = PANEL_W - 16;
                let btn_y = ch - 8 - PANEL_BTN_H;
                let edit_h = (btn_y - 8 - edit_y).max(20);
                let _ = MoveWindow(self.edit_info, edit_x, edit_y, edit_w, edit_h, true);
                let _ = MoveWindow(self.edit_ocr, edit_x, edit_y, edit_w, edit_h, true);

                // 详情页按钮：100 + 116 + 100 + 2*4 = 324
                let info_xs = [edit_x, edit_x + 104, edit_x + 224];
                let info_ws = [100, 116, 100];
                for i in 0..3 {
                    let _ = MoveWindow(
                        self.info_op_btns[i],
                        info_xs[i],
                        btn_y,
                        info_ws[i],
                        PANEL_BTN_H,
                        true,
                    );
                }
                // OCR 页按钮：76 + 80 + 82 + 80 + 3*2 = 324
                let ocr_xs = [edit_x, edit_x + 78, edit_x + 160, edit_x + 244];
                let ocr_ws = [76, 80, 82, 80];
                for i in 0..4 {
                    let _ = MoveWindow(
                        self.ocr_op_btns[i],
                        ocr_xs[i],
                        btn_y,
                        ocr_ws[i],
                        PANEL_BTN_H,
                        true,
                    );
                }
            }

            // 画布区域：工具栏下方、面板左侧
            self.canvas_x = 0;
            self.canvas_y = TOOLBAR_H;
            self.canvas_w = panel_x.max(1);
            self.canvas_h = (ch - TOOLBAR_H).max(1);
            let _ = MoveWindow(
                self.canvas_hwnd,
                0,
                TOOLBAR_H,
                self.canvas_w,
                self.canvas_h,
                true,
            );
            self.renderer
                .resize(self.canvas_w as u32, self.canvas_h as u32);
            self.recompute_fit();
            if self.fit_mode && self.img_w > 0 {
                self.zoom = self.fit_zoom;
                self.pan_x = 0.0;
                self.pan_y = 0.0;
            }
            self.update_status();
        }
    }

    /// 按面板开关与页签更新控件可见性
    fn update_panel_visibility(&mut self) {
        unsafe {
            let show = self.panel_open;
            let info = show && self.panel_tab == PanelTab::Info;
            let ocr = show && self.panel_tab == PanelTab::Ocr;
            for (h, vis) in [
                (self.tab_info, show),
                (self.tab_ocr, show),
                (self.edit_info, info),
                (self.edit_ocr, ocr),
                (self.info_op_btns[0], info),
                (self.info_op_btns[1], info),
                (self.info_op_btns[2], info),
                (self.ocr_op_btns[0], ocr),
                (self.ocr_op_btns[1], ocr),
                (self.ocr_op_btns[2], ocr),
                (self.ocr_op_btns[3], ocr),
            ] {
                let _ = ShowWindow(h, if vis { SW_SHOW } else { SW_HIDE });
            }
        }
    }


    fn update_status(&mut self) {
        let text = if self.files.is_empty() {
            String::new()
        } else {
            format!(
                "{} / {}    {}",
                self.index + 1,
                self.files.len(),
                util::fmt_zoom(self.zoom)
            )
        };
        unsafe { set_text(self.status, &text) };

    }

    fn update_title(&mut self) {
        let title = match self.files.get(self.index) {
            Some(p) => {
                let name = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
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

    fn update_info_edit(&mut self) {
        unsafe { set_text(self.edit_info, &self.info_text) };
    }

    fn update_ocr_edit(&mut self) {
        let text = match self.ocr_status {
            OcrStatus::Idle => String::new(),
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
        };
        unsafe { set_text(self.edit_ocr, &text) };
    }

    // ---------------- 渲染 ----------------

    fn render_now(&mut self) {
        if self.canvas_w <= 0 || self.canvas_h <= 0 {
            return;
        }
        self.renderer.begin();
        let cw = self.canvas_w as f32;
        let ch = self.canvas_h as f32;
        let film_h = FILMSTRIP_H as f32;
        let img_area_h = (ch - film_h).max(1.0);

        if self.renderer.image_bitmap.is_some() && self.img_w > 0 && self.img_h > 0 {
            let cx = self.img_w as f32 / 2.0;
            let cy = self.img_h as f32 / 2.0;
            let center_x = cw / 2.0 + self.pan_x;
            let center_y = img_area_h / 2.0 + self.pan_y;
            let (s, c) = (self.rotation as f32).to_radians().sin_cos();
            let z = self.zoom;
            let matrix = windows::Foundation::Numerics::Matrix3x2 {
                M11: z * c,
                M12: z * s,
                M21: -z * s,
                M22: z * c,
                M31: center_x - z * (cx * c - cy * s),
                M32: center_y - z * (cx * s + cy * c),
            };
            let boxes: &[[f32; 4]] = if self.ocr_show_boxes {
                &self.ocr_boxes
            } else {
                &[]
            };
            self.renderer
                .draw_image(&matrix, boxes, self.ocr_show_boxes, z);
        } else if self.files.is_empty() {
            self.renderer.draw_hint(
                24.0,
                24.0,
                (cw - 48.0).max(100.0),
                40.0,
                "未打开图片：可运行 Pictures.exe <图片路径> 或 Pictures.exe --folder <目录>",
            );
        } else if self.loading {
            self.renderer
                .draw_hint(24.0, 24.0, (cw - 48.0).max(100.0), 40.0, "正在加载图片…");
        }

        if !self.files.is_empty() {
            let cells = self.build_film_cells(ch, film_h);
            self.renderer.draw_filmstrip(cw, ch, film_h, &cells);
        }
        if let Err(e) = self.renderer.end() {
            eprintln!("[Pictures] 渲染失败: {e}");
        }
    }

    fn build_film_cells(&mut self, ch: f32, film_h: f32) -> Vec<FilmCell> {
        let mut cells = Vec::new();
        let len = self.files.len();
        if len == 0 {
            return cells;
        }
        let vis = visible_cells(self.canvas_w);
        let max_off = len.saturating_sub(vis);
        if self.index < self.film_offset {
            self.film_offset = self.index;
        }
        if self.index >= self.film_offset + vis {
            self.film_offset = self.index + 1 - vis;
        }
        self.film_offset = self.film_offset.min(max_off);
        let top = ch - film_h + 6.0;
        let bottom = ch - 6.0;
        let end = (self.film_offset + vis).min(len);
        for i in self.film_offset..end {
            let slot = (i - self.film_offset) as f32;
            let left = 4.0 + slot * FILM_CELL_W;
            cells.push(FilmCell {
                rect: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                    left,
                    top,
                    right: left + 78.0,
                    bottom,
                },
                current: i == self.index,
                thumb_index: i,
                label: format!("{}", i + 1),
            });
        }
        cells
    }

    // ---------------- 状态文件 ----------------

    fn write_state(&self) {
        let Some(path) = &self.state_file else { return };
        let (current_path, file_name) = match self.files.get(self.index) {
            Some(p) => (
                p.to_string_lossy().to_string(),
                p.file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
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
            let _ = std::fs::rename(&tmp, path);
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

        // 使旧加载任务过期
        self.load_gen += 1;
        let gen = self.load_gen;
        self.load_latest.store(gen, Ordering::SeqCst);
        self.loading = true;
        self.loaded_path = None;
        self.img_w = 0;
        self.img_h = 0;
        self.info_text.clear();
        self.gps_plain = None;
        self.renderer.clear_image();

        self.rotation = 0;
        self.pan_x = 0.0;
        self.pan_y = 0.0;
        self.fit_mode = true;
        self.recompute_fit();
        self.zoom = self.fit_zoom;

        // 清空上一张 OCR 展示，并使进行中的 OCR 任务过期
        self.ocr_gen += 1;
        self.ocr_shared.latest_gen.store(self.ocr_gen, Ordering::SeqCst);
        self.ocr_lines.clear();
        self.ocr_boxes.clear();
        self.ocr_error = None;
        self.ocr_status = OcrStatus::Idle;

        self.update_info_edit();
        self.update_ocr_edit();
        self.update_title();
        self.update_status();
        self.render_now();

        let _ = self.load_tx.send(LoadJob {
            generation: gen,
            path,
        });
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
            let _ = self.thumb_tx.send(ThumbJob {
                generation: gen,
                items,
            });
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
                let DecodedImage {
                    width,
                    height,
                    pixels,
                    info_text,
                    gps_plain,
                } = img;
                let mut upload_err = None;
                if let Err(e) = self.renderer.upload_image(&self.wic, &pixels, width, height) {
                    upload_err = Some(e);
                }
                match upload_err {
                    None => {
                        self.img_w = width;
                        self.img_h = height;
                        self.info_text = info_text;
                    }
                    Some(e) => {
                        self.renderer.clear_image();
                        self.img_w = 0;
                        self.img_h = 0;
                        self.info_text = format!("渲染位图上传失败：{e}");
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
                self.update_info_edit();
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
                    self.update_ocr_edit();
                    self.update_status();
                    self.write_state();
                }
            }
            Err(e) => {
                self.renderer.clear_image();
                self.img_w = 0;
                self.img_h = 0;
                self.info_text = format!("无法加载图片：{e}");
                self.gps_plain = None;
                self.loaded_path = Some(outcome.path.clone());
                self.ocr_lines.clear();
                self.ocr_boxes.clear();
                self.ocr_status = if self.settings.auto_ocr {
                    OcrStatus::Idle
                } else {
                    OcrStatus::Disabled
                };
                self.update_info_edit();
                self.update_ocr_edit();
                self.update_title();
                self.update_status();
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
        let Some(path) = self.loaded_path.clone() else {
            return;
        };
        if self.img_w == 0 || self.img_h == 0 {
            return;
        }
        self.ocr_gen += 1;
        let gen = self.ocr_gen;
        self.ocr_shared.latest_gen.store(gen, Ordering::SeqCst);
        self.ocr_lines.clear();
        self.ocr_boxes.clear();
        self.ocr_error = None;
        self.ocr_status = OcrStatus::Running;
        let _ = self.ocr_tx.send(OcrJob {
            generation: gen,
            path,
        });
        self.update_ocr_edit();
        self.update_status();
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
        self.update_ocr_edit();
        self.update_status();
        self.render_now();
        self.write_state();
    }

    // ---------------- 视图操作 ----------------

    fn recompute_fit(&mut self) {
        let area_w = self.canvas_w.max(1) as f32;
        let area_h = (self.canvas_h - FILMSTRIP_H).max(1) as f32;
        if self.img_w == 0 || self.img_h == 0 {
            self.fit_zoom = 1.0;
            return;
        }
        let (rw, rh) = if self.rotation % 180 != 0 {
            (self.img_h as f32, self.img_w as f32)
        } else {
            (self.img_w as f32, self.img_h as f32)
        };
        self.fit_zoom = (area_w / rw).min(area_h / rh).clamp(MIN_ZOOM, MAX_ZOOM);
    }

    fn after_view_change(&mut self) {
        self.update_status();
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
        let (cx, cy) = self.screen_to_canvas(screen_x, screen_y);
        // 胶片栏区域：滚轮滚动胶片栏
        if self.canvas_h > 0 && cy >= self.canvas_h - FILMSTRIP_H && !self.files.is_empty() {
            let vis = visible_cells(self.canvas_w);
            let max_off = self.files.len().saturating_sub(vis);
            let step = ((delta.abs() / 120).max(1)) as usize;
            if delta > 0 {
                self.film_offset = self.film_offset.saturating_sub(step);
            } else {
                self.film_offset = (self.film_offset + step).min(max_off);
            }
            self.render_now();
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
        // 以光标为锚点：光标下的图像点在缩放前后保持在同一屏幕位置
        let area_h = (self.canvas_h - FILMSTRIP_H).max(1) as f32;
        let mx = cx as f32 - self.canvas_w as f32 / 2.0;
        let my = cy as f32 - area_h / 2.0;
        self.pan_x += (mx - self.pan_x) * (1.0 - nz / z);
        self.pan_y += (my - self.pan_y) * (1.0 - nz / z);
        self.zoom = nz;
        self.fit_mode = false;
        self.update_status();
        self.render_now();
        self.write_state();
    }

    fn screen_to_canvas(&self, sx: i32, sy: i32) -> (i32, i32) {
        unsafe {
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(self.hwnd, &mut pt);
            (pt.x - self.canvas_x, pt.y - self.canvas_y)
        }
    }

    // ---------------- 鼠标 ----------------

    fn film_hit(&self, x: i32, y: i32) -> Option<usize> {
        if self.files.is_empty() || self.canvas_h <= 0 {
            return None;
        }
        let film_top = self.canvas_h - FILMSTRIP_H;
        if y < film_top || y >= self.canvas_h || x < 4 {
            return None;
        }
        let cell = (((x - 4) as f32) / FILM_CELL_W).floor();
        if cell < 0.0 {
            return None;
        }
        let cell = cell as usize;
        if cell >= visible_cells(self.canvas_w) {
            return None;
        }
        let idx = self.film_offset + cell;
        if idx < self.files.len() {
            Some(idx)
        } else {
            None
        }
    }

    fn in_filmstrip(&self, y: i32) -> bool {
        self.canvas_h > 0 && y >= self.canvas_h - FILMSTRIP_H
    }

    fn on_canvas_mouse_down(&mut self, x: i32, y: i32, capture_hwnd: HWND) {
        if let Some(idx) = self.film_hit(x, y) {
            self.open_index(idx);
            return;
        }
        if self.in_filmstrip(y) {
            return;
        }
        if self.renderer.image_bitmap.is_some() {
            self.dragging = true;
            self.drag_last = (x, y);
            unsafe {
                SetCapture(capture_hwnd);
            }
        }
    }

    fn on_main_lbutton_down(&mut self, mx: i32, my: i32) {
        let cx = mx - self.canvas_x;
        let cy = my - self.canvas_y;
        if cx >= 0 && cy >= 0 && cx < self.canvas_w && cy < self.canvas_h {
            self.on_canvas_mouse_down(cx, cy, self.canvas_hwnd);
        }
    }

    fn on_canvas_mouse_move(&mut self, x: i32, y: i32) {
        if !self.dragging {
            return;
        }
        let dx = x - self.drag_last.0;
        let dy = y - self.drag_last.1;
        if dx == 0 && dy == 0 {
            return;
        }
        self.drag_last = (x, y);
        self.pan_x += dx as f32;
        self.pan_y += dy as f32;
        self.fit_mode = false;
        self.render_now();
        self.write_state();
    }

    fn on_main_mouse_move(&mut self, mx: i32, my: i32) {
        if !self.dragging {
            return;
        }
        let cx = mx - self.canvas_x;
        let cy = my - self.canvas_y;
        self.on_canvas_mouse_move(cx, cy);
    }

    fn on_canvas_mouse_up(&mut self, _x: i32, _y: i32) {
        if self.dragging {
            self.dragging = false;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn on_canvas_dblclick(&mut self, _x: i32, y: i32) {
        if self.in_filmstrip(y) || self.renderer.image_bitmap.is_none() {
            return;
        }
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

    // ---------------- 面板与命令 ----------------

    fn on_main_resize(&mut self) {
        self.layout();
        self.render_now();
        self.write_state();
    }

    fn set_panel_tab(&mut self, tab: PanelTab) {
        let changed = self.panel_tab != tab || !self.panel_open;
        self.panel_tab = tab;
        self.panel_open = true;
        if changed {
            self.update_panel_visibility();
            self.layout();
            self.render_now();
            self.write_state();
        }
    }

    fn toggle_info_panel(&mut self) {
        if self.panel_open && self.panel_tab == PanelTab::Info {
            self.panel_open = false;
        } else {
            self.panel_open = true;
            self.panel_tab = PanelTab::Info;
        }
        self.update_panel_visibility();
        self.layout();
        self.render_now();
        self.write_state();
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

    /// 处理快捷键，返回是否已消费该按键
    fn handle_key(&mut self, vk: u16) -> bool {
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
            0x45 => {
                self.open_ocr_panel();
                self.start_ocr();
                true
            }
            0x49 => {
                self.toggle_info_panel();
                true
            }
            _ => false,
        }
    }

    fn zoom_by(&mut self, factor: f32) {
        let nz = self.zoom * factor;
        self.set_zoom_center(nz);
    }

    fn on_command(&mut self, id: usize) {
        match id {
            ID_BTN_PREV => self.prev_image(),
            ID_BTN_NEXT => self.next_image(),
            ID_BTN_ZOOM_OUT => self.zoom_by(1.0 / 1.25),
            ID_BTN_ZOOM_100 => self.set_zoom_100(),
            ID_BTN_ZOOM_IN => self.zoom_by(1.25),
            ID_BTN_FIT => self.do_fit(),
            ID_BTN_ROTATE => self.rotate(),
            ID_BTN_OCR => {
                self.open_ocr_panel();
                self.start_ocr();
            }
            ID_BTN_INFO => self.toggle_info_panel(),
            ID_BTN_DEFAULT => self.set_default_viewer(),
            ID_BTN_SETTINGS => self.open_settings(),
            ID_TAB_INFO => self.set_panel_tab(PanelTab::Info),
            ID_TAB_OCR => self.set_panel_tab(PanelTab::Ocr),
            ID_OCR_COPY => self.copy_ocr_text(),
            ID_OCR_EXPORT => self.export_ocr_txt(),
            ID_OCR_REDO => self.start_ocr(),
            ID_OCR_BOXES => self.toggle_ocr_boxes(),
            ID_INFO_COPY_PATH => self.copy_path(),
            ID_INFO_OPEN_DIR => self.open_in_explorer(),
            ID_INFO_COPY_GPS => self.copy_gps(),
            _ => {}
        }
    }

    fn toggle_ocr_boxes(&mut self) {
        self.ocr_show_boxes = !self.ocr_show_boxes;
        self.render_now();
        self.write_state();
    }

    fn copy_ocr_text(&mut self) {
        let text = self.ocr_lines.join("\r\n");
        let _ = util::set_clipboard_text(self.hwnd, &text);
    }

    fn export_ocr_txt(&mut self) {
        let Some(p) = self.loaded_path.clone() else {
            return;
        };
        let txt = p.with_extension("txt");
        let content = self.ocr_lines.join("\r\n");
        match std::fs::write(&txt, content.as_bytes()) {
            Ok(()) => unsafe {
                show_notice_popup(self.hwnd, &format!("已导出识别文字到：\n{}", txt.to_string_lossy()));
            },
            Err(e) => unsafe {
                show_notice_popup(self.hwnd, &format!("导出 TXT 失败：{e}"));
            },
        }
    }

    fn copy_path(&mut self) {
        if let Some(p) = self.files.get(self.index) {
            let s = p.to_string_lossy().to_string();
            let _ = util::set_clipboard_text(self.hwnd, &s);
        }
    }

    fn copy_gps(&mut self) {
        if let Some(g) = &self.gps_plain {
            let g = g.clone();
            let _ = util::set_clipboard_text(self.hwnd, &g);
        } else {
            unsafe {
                show_notice_popup(self.hwnd, "当前图片没有 GPS 位置信息。");
            }
        }
    }

    fn open_in_explorer(&mut self) {
        let Some(p) = self.files.get(self.index) else {
            return;
        };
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

    fn set_default_viewer(&mut self) {
        let exts = self.settings.exts.clone();
        match assoc::register_defaults(&exts) {
            Ok(()) => {
                self.open_default_apps_settings();
                unsafe {
                    show_notice_popup(
                        self.hwnd,
                        "已将 Pictures 注册为图片查看器候选。\n\nWindows 11 请在已打开的“默认应用”设置中，将 Pictures 设为默认图片查看器。",
                    );
                }
            }
            Err(e) => unsafe {
                show_notice_popup(self.hwnd, &format!("注册默认图片查看器失败：{e}"));
            },
        }
    }

    // ---------------- 设置窗口 ----------------

    fn on_settings_sync(&mut self, auto_ocr: bool) {
        self.settings.auto_ocr = auto_ocr;
        assoc::save_settings(&self.settings);
        self.apply_auto_ocr_change();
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
                    // 取消进行中的自动识别任务
                    self.ocr_gen += 1;
                    self.ocr_shared.latest_gen.store(self.ocr_gen, Ordering::SeqCst);
                    self.ocr_status = OcrStatus::Disabled;
                    self.ocr_lines.clear();
                    self.ocr_boxes.clear();
                    self.ocr_error = None;
                    self.update_ocr_edit();
                    self.render_now();
                    self.write_state();
                }
                OcrStatus::Idle => {
                    self.ocr_status = OcrStatus::Disabled;
                    self.update_ocr_edit();
                    self.write_state();
                }
                _ => {}
            }
        }
    }

    fn on_settings_apply(&mut self) {
        let sw = self.settings_hwnd;
        if sw.0.is_null() {
            return;
        }
        unsafe {
            let auto_h = GetDlgItem(sw, ID_SET_AUTO as i32).unwrap_or_default();
            let auto_ocr = SendMessageW(auto_h, BM_GETCHECK_V, WPARAM(0), LPARAM(0)).0 != 0;
            let mut exts = Vec::new();
            for (i, ext) in self.supported_exts.iter().enumerate() {
                let h = GetDlgItem(sw, (ID_SET_EXT_BASE + i) as i32).unwrap_or_default();
                let checked = SendMessageW(h, BM_GETCHECK_V, WPARAM(0), LPARAM(0)).0 != 0;
                if checked {
                    exts.push(ext.clone());
                }
            }
            self.settings.auto_ocr = auto_ocr;
            self.settings.exts = exts;
            assoc::save_settings(&self.settings);
            self.apply_auto_ocr_change();
            let exts = self.settings.exts.clone();
            let res = assoc::register_defaults(&exts);
            match res {
                Ok(()) => {
                    self.open_default_apps_settings();
                    show_notice_popup(
                        self.hwnd,
                        "已将 Pictures 注册为所选扩展名的默认图片查看器候选。\n\nWindows 11 请在已打开的“默认应用”设置中，将 Pictures 设为默认图片查看器。",
                    );
                }
                Err(e) => {
                    show_notice_popup(self.hwnd, &format!("注册默认图片查看器失败：{e}"));
                }
            }
        }
    }

    fn open_settings(&mut self) {
        unsafe {
            if !self.settings_hwnd.0.is_null() {
                let _ = SetForegroundWindow(self.settings_hwnd);
                return;
            }
            let font = CreateFontW(
                -13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Microsoft YaHei UI"),
            );
            let font = if font.0.is_null() {
                HFONT(GetStockObject(DEFAULT_GUI_FONT).0)
            } else {
                font
            };
            let init = Box::new(SettingsInit {
                exts: self.supported_exts.clone(),
                checked: self.settings.exts.clone(),
                auto_ocr: self.settings.auto_ocr,
                font,
            });
            let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
            let ex_style = WS_EX_DLGMODALFRAME;
            let rows = (init.exts.len() + 3) / 4;
            let client_h = 104 + (rows as i32) * 26 + 62;
            let mut adj = RECT {
                left: 0,
                top: 0,
                right: 480,
                bottom: client_h,
            };
            let _ = AdjustWindowRectEx(&mut adj, style, false, ex_style);
            let w = adj.right - adj.left;
            let h = adj.bottom - adj.top;
            let mut rc_main = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut rc_main);
            let x = rc_main.left + ((rc_main.right - rc_main.left) - w) / 2;
            let y = rc_main.top + ((rc_main.bottom - rc_main.top) - h) / 2;
            let title = HSTRING::from("Pictures 设置");
            let hwnd = match CreateWindowExW(
                ex_style,
                w!("PicturesSettingsClass"),
                &title,
                style,
                x,
                y,
                w,
                h,
                self.hwnd,
                HMENU::default(),
                self.hinst,
                Some(Box::into_raw(init) as *const c_void),
            ) {
                Ok(h) => h,
                Err(_) => return,
            };
            self.settings_hwnd = hwnd;
            let _ = EnableWindow(self.hwnd, false);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);

            // 模态消息循环，直到设置窗口销毁
            let mut msg = MSG::default();
            loop {
                let ret = GetMessageW(&mut msg, HWND::default(), 0, 0);
                if ret.0 <= 0 {
                    if ret.0 == 0 {
                        PostQuitMessage(msg.wParam.0 as i32);
                    }
                    break;
                }
                if IsDialogMessageW(hwnd, &msg).as_bool() {
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                if !IsWindow(hwnd).as_bool() {
                    break;
                }
            }
            self.settings_hwnd = HWND::default();
            if IsWindow(self.hwnd).as_bool() {
                let _ = EnableWindow(self.hwnd, true);
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }
}


