//! WinRT Windows.Media.Ocr 离线文字识别后台工作线程。
//!
//! - 串行队列处理任务；
//! - 通过代数（generation）丢弃已过期的任务与结果；
//! - 超过 OcrEngine::MaxImageDimension 的图片先由 WIC 等比缩小。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::decode;

/// 后台线程向主窗口投递 OCR 完成消息的窗口消息号
pub const WM_APP_OCR_DONE: u32 = WM_APP + 11;

pub struct OcrJob {
    pub generation: u64,
    pub path: PathBuf,
}

#[derive(Clone)]
pub struct OcrOutcome {
    pub generation: u64,
    pub lines: Vec<String>,
    /// 文字行包围盒（原图像素坐标：[x0, y0, x1, y1]）
    pub boxes: Vec<[f32; 4]>,
    pub error: Option<String>,
}

pub struct OcrShared {
    pub outcome: Mutex<Option<OcrOutcome>>,
    pub latest_gen: AtomicU64,
}

/// 创建 OCR 引擎：优先用户配置语言；若不支持中文则回退到 zh-Hans-CN / en-US
fn create_engine() -> Result<OcrEngine, String> {
    let user_engine = OcrEngine::TryCreateFromUserProfileLanguages().ok();
    if let Some(e) = &user_engine {
        if let Ok(lang) = e.RecognizerLanguage() {
            if let Ok(tag) = lang.LanguageTag() {
                let t = tag.to_string().to_lowercase();
                if t.starts_with("zh") {
                    return Ok(e.clone());
                }
            }
        }
    }
    for tag in ["zh-Hans-CN", "zh-Hans", "zh-CN", "en-US"] {
        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(tag)) {
            if let Ok(e) = OcrEngine::TryCreateFromLanguage(&lang) {
                return Ok(e);
            }
        }
    }
    if let Some(e) = user_engine {
        return Ok(e);
    }
    Err("系统未安装可用的 OCR 识别语言（请在 Windows 设置中安装中文或英文 OCR 语言功能）".into())
}

/// 是否为中文汉字或中文标点
fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2FA1F
            | 0x3000..=0x303F
            | 0xFF00..=0xFFEF
    )
}

fn is_ocr_space(c: char) -> bool {
    c == ' ' || c == '\u{3000}' || c == '\u{00A0}'
}

/// WinRT OCR 会在中文汉字之间插入空格（如「图 片 文 字」），
/// 仅移除夹在两个中文字符/中文标点之间的空白，保留中英文、数字之间的空格
fn normalize_cjk_spaces(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if is_ocr_space(chars[i]) {
            let mut j = i + 1;
            while j < chars.len() && is_ocr_space(chars[j]) {
                j += 1;
            }
            let prev = out.chars().last();
            let next = chars.get(j).copied();
            if let (Some(p), Some(n)) = (prev, next) {
                if is_cjk_char(p) && is_cjk_char(n) {
                    i = j;
                    continue;
                }
            }
            for c in &chars[i..j] {
                out.push(*c);
            }
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn recognize_with_engine(
    factory: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
    engine: &OcrEngine,
    path: &Path,
) -> Result<(Vec<String>, Vec<[f32; 4]>), String> {
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600);
    let img = decode::decode_for_ocr(factory, path, max_dim)?;
    let sx = img.orig_width as f32 / img.width as f32;
    let sy = img.orig_height as f32 / img.height as f32;

    {
        let buffer = CryptographicBuffer::CreateFromByteArray(&img.pixels)
            .map_err(|e| format!("创建 OCR 缓冲区失败: {e}"))?;
        let sb = SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            img.width as i32,
            img.height as i32,
        )
        .map_err(|e| format!("创建 SoftwareBitmap 失败: {e}"))?;
        let result = engine
            .RecognizeAsync(&sb)
            .map_err(|e| format!("启动 OCR 失败: {e}"))?
            .get()
            .map_err(|e| format!("OCR 识别失败: {e}"))?;
        let _ = sb.Close();

        let mut lines = Vec::new();
        let mut boxes = Vec::new();
        let ocr_lines = result.Lines().map_err(|e| format!("获取 OCR 行失败: {e}"))?;
        let line_count = ocr_lines.Size().unwrap_or(0);
        for i in 0..line_count {
            let line = ocr_lines
                .GetAt(i)
                .map_err(|e| format!("读取 OCR 行失败: {e}"))?;
            let text = line.Text().map_err(|e| format!("读取 OCR 文本失败: {e}"))?;
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            if let Ok(words) = line.Words() {
                let wc = words.Size().unwrap_or(0);
                for j in 0..wc {
                    if let Ok(word) = words.GetAt(j) {
                        if let Ok(r) = word.BoundingRect() {
                            min_x = min_x.min(r.X);
                            min_y = min_y.min(r.Y);
                            max_x = max_x.max(r.X + r.Width);
                            max_y = max_y.max(r.Y + r.Height);
                        }
                    }
                }
            }
            lines.push(normalize_cjk_spaces(&text.to_string()));
            if min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite() {
                boxes.push([min_x * sx, min_y * sy, max_x * sx, max_y * sy]);
            } else {
                boxes.push([0.0, 0.0, 0.0, 0.0]);
            }
        }
        Ok((lines, boxes))
    }
}

/// 启动 OCR 后台工作线程（串行处理队列）
pub fn spawn_worker(
    main_hwnd: isize,
    rx: Receiver<OcrJob>,
    shared: Arc<OcrShared>,
) {
    std::thread::Builder::new()
        .name("pictures-ocr".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
            }
            let factory = decode::create_wic_factory();
            let engine = create_engine();
            if let Err(e) = &engine {
                eprintln!("[Pictures] OCR 引擎初始化失败: {e}");
            }
            for job in rx {
                if job.generation != shared.latest_gen.load(Ordering::SeqCst) {
                    continue;
                }
                let outcome = match (&factory, &engine) {
                    (Ok(f), Ok(e)) => match recognize_with_engine(f, e, &job.path) {
                        Ok((lines, boxes)) => OcrOutcome {
                            generation: job.generation,
                            lines,
                            boxes,
                            error: None,
                        },
                        Err(err) => OcrOutcome {
                            generation: job.generation,
                            lines: Vec::new(),
                            boxes: Vec::new(),
                            error: Some(err),
                        },
                    },
                    (Err(err), _) => OcrOutcome {
                        generation: job.generation,
                        lines: Vec::new(),
                        boxes: Vec::new(),
                        error: Some(err.clone()),
                    },
                    (_, Err(err)) => OcrOutcome {
                        generation: job.generation,
                        lines: Vec::new(),
                        boxes: Vec::new(),
                        error: Some(err.clone()),
                    },
                };
                // 结果若已过期则直接丢弃，不覆盖新图结果
                if job.generation != shared.latest_gen.load(Ordering::SeqCst) {
                    continue;
                }
                if let Ok(mut guard) = shared.outcome.lock() {
                    *guard = Some(outcome);
                }
                unsafe {
                    let _ = PostMessageW(
                        HWND(main_hwnd as *mut core::ffi::c_void),
                        WM_APP_OCR_DONE,
                        WPARAM(job.generation as usize),
                        LPARAM(0),
                    );
                }
            }
        })
        .expect("启动 OCR 线程失败");
}
