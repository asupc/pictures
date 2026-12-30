//! 文件关联注册（仅写 HKEY_CURRENT_USER，无需管理员权限）与设置存取。

use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE,
    REG_DWORD, REG_NONE, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::util::to_wide;

pub const PROGID: &str = "Pictures.Image";
pub const PROGID_DESC: &str = "Pictures 图片";
pub const APP_EXE: &str = "Pictures.exe";
/// 基础支持扩展名（不依赖额外 WIC 编解码器）
pub const BASE_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "bmp", "gif", "webp", "tif", "tiff", "ico",
];
/// 需要系统安装对应 WIC 编解码器才支持的扩展名
pub const EXTRA_EXTS: &[&str] = &["heic", "heif", "avif"];

/// 当前可执行文件的绝对路径
pub fn exe_path() -> String {
    let p = std::env::current_exe().unwrap_or_else(|_| Path::new(APP_EXE).to_path_buf());
    let s = p.to_string_lossy().to_string();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// 规范化扩展名：去空白、前导点，转小写
pub fn normalize_ext(s: &str) -> Option<String> {
    let t = s.trim().trim_start_matches('.').to_lowercase();
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_alphanumeric()) {
        None
    } else {
        Some(t)
    }
}

/// 解析逗号分隔的扩展名列表；`all` 或 `*` 表示全部支持的扩展名
pub fn parse_ext_list(arg: &str, all_supported: &[String]) -> Vec<String> {
    let t = arg.trim();
    if t.eq_ignore_ascii_case("all") || t == "*" {
        return all_supported.to_vec();
    }
    let mut out = Vec::new();
    for part in t.split(|c| c == ',' || c == ';' || c == ' ') {
        if let Some(e) = normalize_ext(part) {
            if !out.contains(&e) {
                out.push(e);
            }
        }
    }
    out
}

fn set_value(hkey: HKEY, name: Option<&str>, reg_type: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
    let name_w = name.map(to_wide);
    let name_ptr = match &name_w {
        Some(v) => PCWSTR(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let status = unsafe { RegSetValueExW(hkey, name_ptr, 0, reg_type, Some(data)) };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("RegSetValueExW({:?}) 失败: {:?}", name, status))
    }
}

fn set_sz(hkey: HKEY, name: Option<&str>, value: &str) -> Result<(), String> {
    let wide = to_wide(value);
    let bytes =
        unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    set_value(hkey, name, REG_SZ, bytes)
}

/// 创建/打开子键（相对 HKCU）
fn create_key(subkey: &str) -> Result<HKEY, String> {
    let wide = to_wide(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_READ,
            None,
            &mut hkey,
            None,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(hkey)
    } else {
        Err(format!("RegCreateKeyExW({}) 失败: {:?}", subkey, status))
    }
}

fn open_key(subkey: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let wide = to_wide(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
            0,
            access,
            &mut hkey,
        )
    };
    if status == ERROR_SUCCESS {
        Some(hkey)
    } else {
        None
    }
}

fn delete_value(subkey: &str, value_name: Option<&str>) {
    let wide_sub = to_wide(subkey);
    let wide_name = value_name.map(to_wide);
    let name_ptr = match &wide_name {
        Some(v) => PCWSTR(v.as_ptr()),
        None => PCWSTR::null(),
    };
    unsafe {
        // RegDeleteKeyValueW 一次完成打开+删除，键不存在时忽略
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(wide_sub.as_ptr()), name_ptr);
    }
}

/// 删除 HKCU 下的整棵子键树（不存在则忽略）
fn delete_tree(subkey: &str) {
    let wide = to_wide(subkey);
    if let Some(hkey) = open_key(subkey, KEY_WRITE | KEY_READ) {
        unsafe {
            let _ = RegDeleteTreeW(hkey, PCWSTR::null());
            let _ = RegCloseKey(hkey);
        }
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(wide.as_ptr()));
    }
}

/// 判断 Pictures 的 ProgID 是否已注册到当前用户（HKCU）
pub fn is_registered() -> bool {
    if let Some(k) = open_key(&format!(r"Software\Classes\{}", PROGID), KEY_READ) {
        unsafe {
            let _ = RegCloseKey(k);
        }
        true
    } else {
        false
    }
}

/// 刷新系统关联缓存
pub fn notify_assoc_changed() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

/// 将 Pictures 注册为指定扩展名的候选默认查看器（仅写 HKCU）
pub fn register_defaults(exts: &[String]) -> Result<(), String> {
    let exe = exe_path();
    let icon = format!("\"{}\",0", exe);
    let command = format!("\"{}\" \"%1\"", exe);

    // 1. ProgId: HKCU\Software\Classes\Pictures.Image
    {
        let k = create_key(&format!(r"Software\Classes\{}", PROGID))?;
        set_sz(k, None, PROGID_DESC)?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    {
        let k = create_key(&format!(r"Software\Classes\{}\DefaultIcon", PROGID))?;
        set_sz(k, None, &icon)?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    {
        let k = create_key(&format!(r"Software\Classes\{}\shell\open\command", PROGID))?;
        set_sz(k, None, &command)?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }

    // 2. Applications\Pictures.exe
    let app_base = format!(r"Software\Classes\Applications\{}", APP_EXE);
    {
        let k = create_key(&app_base)?;
        set_sz(k, Some("FriendlyAppName"), "Pictures")?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    {
        let k = create_key(&format!(r"{}\DefaultIcon", app_base))?;
        set_sz(k, None, &icon)?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    {
        let k = create_key(&format!(r"{}\shell\open\command", app_base))?;
        set_sz(k, None, &command)?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    {
        let k = create_key(&format!(r"{}\Capabilities", app_base))?;
        set_sz(k, Some("ApplicationName"), "Pictures")?;
        set_sz(k, Some("ApplicationDescription"), "Pictures 图片阅读器")?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    for ext in exts {
        let k = create_key(&format!(r"{}\SupportedTypes\{}", app_base, ext))?;
        unsafe {
            let _ = RegCloseKey(k);
        }
        let k = create_key(&format!(r"{}\Capabilities\FileAssociations", app_base))?;
        set_sz(k, Some(&format!(".{}", ext)), PROGID)?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }

    // 3. RegisteredApplications
    {
        let k = create_key(r"Software\RegisteredApplications")?;
        set_sz(
            k,
            Some("Pictures"),
            &format!(r"Software\Classes\Applications\{}\Capabilities", APP_EXE),
        )?;
        unsafe {
            let _ = RegCloseKey(k);
        }
    }

    // 4. 各扩展名的 OpenWithProgids 添加 Pictures.Image（REG_NONE 空值，不覆盖其它值）
    for ext in exts {
        let k = create_key(&format!(r"Software\Classes\.{}\OpenWithProgids", ext))?;
        let res = set_value(k, Some(PROGID), REG_NONE, &[]);
        unsafe {
            let _ = RegCloseKey(k);
        }
        res?;
    }

    notify_assoc_changed();
    Ok(())
}

/// 清理 Pictures 写入的注册表项（只删自己的值）
pub fn unregister_defaults(exts: &[String]) {
    // 各扩展名 OpenWithProgids 下只删 Pictures.Image 值
    for ext in exts {
        delete_value(
            &format!(r"Software\Classes\.{}\OpenWithProgids", ext),
            Some(PROGID),
        );
    }
    delete_value(r"Software\RegisteredApplications", Some("Pictures"));
    delete_tree(&format!(r"Software\Classes\Applications\{}", APP_EXE));
    delete_tree(&format!(r"Software\Classes\{}", PROGID));
    notify_assoc_changed();
}

// ---------------- 应用设置（HKCU\Software\Pictures） ----------------

#[derive(Debug, Clone)]
pub struct Settings {
    /// 自动文字识别
    pub auto_ocr: bool,
    /// 勾选的文件关联扩展名（不含点）
    pub exts: Vec<String>,
    /// 右侧面板宽度（逻辑像素）
    pub panel_width: u32,
    /// 右侧面板当前页签："info" | "ocr"
    pub panel_tab: String,
}

fn query_sz(hkey: HKEY, name: &str) -> Option<String> {
    let wide_name = to_wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    unsafe {
        let st = RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut ty),
            None,
            Some(&mut size),
        );
        if st != ERROR_SUCCESS || ty != REG_SZ || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize / 2) + 1];
        let mut size2 = size;
        let st = RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size2),
        );
        if st != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16(&buf[..len]).ok()
    }
}

fn query_dword(hkey: HKEY, name: &str) -> Option<u32> {
    let wide_name = to_wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut size = 4u32;
    let mut val = 0u32;
    unsafe {
        let st = RegQueryValueExW(
            hkey,
            PCWSTR(wide_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut size),
        );
        if st == ERROR_SUCCESS {
            Some(val)
        } else {
            None
        }
    }
}

pub fn load_settings(default_exts: &[String]) -> Settings {
    let mut s = Settings {
        auto_ocr: true,
        exts: default_exts.to_vec(),
        panel_width: 312,
        panel_tab: "info".to_string(),
    };
    if let Some(k) = open_key(r"Software\Pictures", KEY_READ) {
        if let Some(v) = query_dword(k, "AutoOcr") {
            s.auto_ocr = v != 0;
        }
        if let Some(list) = query_sz(k, "Extensions") {
            let parsed = parse_ext_list(&list, default_exts);
            if !parsed.is_empty() {
                s.exts = parsed;
            }
        }
        if let Some(v) = query_dword(k, "PanelWidth") {
            if v >= 120 {
                s.panel_width = v;
            }
        }
        if let Some(t) = query_sz(k, "PanelTab") {
            if t == "info" || t == "ocr" {
                s.panel_tab = t;
            }
        }
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
    s
}

pub fn save_settings(s: &Settings) {
    if let Ok(k) = create_key(r"Software\Pictures") {
        let dword: u32 = if s.auto_ocr { 1 } else { 0 };
        let bytes = unsafe { std::slice::from_raw_parts(&dword as *const u32 as *const u8, 4) };
        let res = set_value(k, Some("AutoOcr"), REG_DWORD, bytes);
        let _ = res;
        let _ = set_sz(k, Some("Extensions"), &s.exts.join(","));
        let pw = s.panel_width;
        let pw_bytes = unsafe { std::slice::from_raw_parts(&pw as *const u32 as *const u8, 4) };
        let _ = set_value(k, Some("PanelWidth"), REG_DWORD, pw_bytes);
        let _ = set_sz(k, Some("PanelTab"), &s.panel_tab);
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
}
