//! 通用工具：自然排序、路径规范化、剪贴板、时间与大小格式化。

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};

pub const CF_UNICODETEXT: u32 = 13;

/// 转换为以 0 结尾的 UTF-16 序列
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 将路径转换为绝对路径，并去掉 `\\?\` 前缀，便于显示与打开资源管理器
pub fn abs_path(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    let canon = std::fs::canonicalize(&abs).unwrap_or(abs);
    let s = canon.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        // UNC 路径保持 \\?\UNC\ 形式转换
        if let Some(unc) = rest.strip_prefix("UNC\\") {
            return PathBuf::from(format!(r"\\{}", unc));
        }
        return PathBuf::from(rest);
    }
    canon
}

/// 自然排序比较：数字段按数值大小比较，非数字段不区分大小写
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let ca = a[i];
        let cb = b[j];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let si = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let sj = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            // 去掉前导 0
            let mut da = &a[si..i];
            while da.len() > 1 && da[0] == '0' {
                da = &da[1..];
            }
            let mut db = &b[sj..j];
            while db.len() > 1 && db[0] == '0' {
                db = &db[1..];
            }
            match da.len().cmp(&db.len()) {
                Ordering::Equal => {}
                o => return o,
            }
            for (x, y) in da.iter().zip(db.iter()) {
                match x.cmp(y) {
                    Ordering::Equal => {}
                    o => return o,
                }
            }
            // 数值相同：原始位数少的在前，保证稳定
            match (i - si).cmp(&(j - sj)) {
                Ordering::Equal => {}
                o => return o,
            }
        } else {
            let la: Vec<char> = ca.to_lowercase().collect();
            let lb: Vec<char> = cb.to_lowercase().collect();
            match la.cmp(&lb) {
                Ordering::Equal => {}
                o => return o,
            }
            i += 1;
            j += 1;
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

/// 按文件名的自然顺序对路径列表排序
pub fn sort_paths_natural(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let na = a.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        let nb = b.file_name().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        natural_cmp(&na, &nb)
    });
}

/// 将字节数格式化为 `123456 字节 (120.6 KB)` 或 `8.42 MB` 结合形式
pub fn format_size(bytes: u64) -> String {
    let human = if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} 字节", bytes)
    };
    if bytes >= 1024 {
        format!("{} 字节 ({})", bytes, human)
    } else {
        human
    }
}

/// 短字节数格式（用于左下角状态胶囊，如 `8.42 MB`）
pub fn format_size_short(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

/// 将 SystemTime 格式化为本地时间 `YYYY-MM-DD HH:MM:SS`
pub fn format_local_time(t: SystemTime) -> String {
    let dur = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    // 1601-01-01 至 1970-01-01 的秒数差为 11644473600
    let total_100ns = 11644473600u64
        .wrapping_add(dur.as_secs())
        .wrapping_mul(10_000_000)
        .wrapping_add((dur.subsec_nanos() / 100) as u64);
    let ft = FILETIME {
        dwLowDateTime: (total_100ns & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (total_100ns >> 32) as u32,
    };
    unsafe {
        let mut lft = FILETIME::default();
        if FileTimeToLocalFileTime(&ft, &mut lft).is_err() {
            return "未知".into();
        }
        let mut st = SYSTEMTIME::default();
        if FileTimeToSystemTime(&lft, &mut st).is_err() {
            return "未知".into();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    }
}

/// 将文本以 CF_UNICODETEXT 写入系统剪贴板
pub fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let wide = to_wide(text);
        let bytes = wide.len() * 2;
        let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hglobal) as *mut u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hglobal);
        let ok = SetClipboardData(CF_UNICODETEXT, HANDLE(hglobal.0)).is_ok();
        let _ = CloseClipboard();
        ok
    }
}

/// 判断字符是否为十六进制颜色
pub fn fmt_zoom(z: f32) -> String {
    format!("{:.0}%", (z * 100.0).round())
}
