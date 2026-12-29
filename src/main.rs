#![windows_subsystem = "windows"]

mod app;
mod assoc;
mod decode;
mod exif;
mod ocr;
mod render;
mod util;

use windows::core::HSTRING;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

/// 命令行参数
#[derive(Default, Debug)]
pub struct Args {
    pub path: Option<String>,
    pub folder: Option<String>,
    pub index: Option<usize>,
    pub state_file: Option<String>,
    pub close_after_ms: Option<u64>,
    pub register: Option<String>,
    pub unregister: Option<String>,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let mut positional: Vec<String> = Vec::new();
    while i < raw.len() {
        let a = &raw[i];
        let (key, inline_val): (&str, Option<String>) = if let Some(rest) = a.strip_prefix("--") {
            if let Some(eq) = rest.find('=') {
                (&rest[..eq], Some(rest[eq + 1..].to_string()))
            } else {
                (rest, None)
            }
        } else {
            positional.push(a.clone());
            i += 1;
            continue;
        };
        let take_val = |i: &mut usize| -> Option<String> {
            if let Some(v) = &inline_val {
                return Some(v.clone());
            }
            if *i + 1 < raw.len() {
                *i += 1;
                Some(raw[*i].clone())
            } else {
                None
            }
        };
        match key {
            "state-file" => args.state_file = take_val(&mut i),
            "close-after-ms" => {
                args.close_after_ms = take_val(&mut i).and_then(|v| v.parse().ok());
            }
            "folder" => args.folder = take_val(&mut i),
            "index" => args.index = take_val(&mut i).and_then(|v| v.parse().ok()),
            "register-defaults" => args.register = take_val(&mut i),
            "unregister-defaults" => args.unregister = take_val(&mut i),
            _ => {}
        }
        i += 1;
    }
    if let Some(p) = positional.first() {
        if !p.is_empty() {
            args.path = Some(p.clone());
        }
    }
    args
}

fn supported_exts() -> Vec<String> {
    let mut exts = decode::base_ext_list();
    if unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()
    } {
        if let Ok(factory) = decode::create_wic_factory() {
            for e in assoc::EXTRA_EXTS {
                if decode::has_wic_codec(&factory, e) {
                    exts.push((*e).to_string());
                }
            }
        }
    }
    exts
}

fn main() {
    let args = parse_args();

    // 注册/清理默认查看器（仅命令行，不创建窗口）
    if let Some(list) = args.register.clone() {
        let all = supported_exts();
        let exts = assoc::parse_ext_list(&list, &all);
        match assoc::register_defaults(&exts) {
            Ok(()) => {
                exit_with_message(0, &format!("已注册扩展名: {}", exts.join(",")));
            }
            Err(e) => {
                exit_with_message(1, &format!("注册失败: {e}"));
            }
        }
    }
    if let Some(list) = args.unregister.clone() {
        let all = supported_exts();
        let exts = assoc::parse_ext_list(&list, &all);
        assoc::unregister_defaults(&exts);
        exit_with_message(0, &format!("已清理扩展名: {}", exts.join(",")));
    }

    let _ = HSTRING::from("");
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    app::run(args);
}

/// 以无窗口方式输出 DEBUG 级别信息（GUI 子系统下用于诊断），然后退出
fn exit_with_message(code: i32, msg: &str) -> ! {
    #[cfg(debug_assertions)]
    eprintln!("[Pictures] {msg}");
    #[cfg(not(debug_assertions))]
    let _ = msg;
    std::process::exit(code);
}
