//! WIC 解码：完整图片、缩略图、OCR 缩放图，以及图片详细信息文本构建。

use std::fs::File;
use std::path::Path;

use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, IWICBitmapScaler, IWICBitmapSource, IWICImagingFactory,
    IWICPalette, WICBitmapInterpolationModeFant,
    WICBitmapInterpolationModeLinear, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use crate::assoc::BASE_EXTS;
use crate::exif::{self, ExifInfo};
use crate::util::{format_local_time, format_size};

pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// 预乘 BGRA8 像素，stride = width * 4
    pub pixels: Vec<u8>,
    pub info_text: String,
    /// 十进制经纬度文本（无 GPS 时为 None），用于“复制坐标”
    pub gps_plain: Option<String>,
}

pub struct ThumbData {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    /// 预乘 BGRA8 像素
    pub pixels: Vec<u8>,
}

pub struct OcrImage {
    pub width: u32,
    pub height: u32,
    /// BGRA8 像素（非预乘）
    pub pixels: Vec<u8>,
    /// 原图尺寸（用于将识别坐标映射回原图）
    pub orig_width: u32,
    pub orig_height: u32,
}

/// 创建 WIC 工厂（需在已初始化 COM 的线程调用）
pub fn create_wic_factory() -> Result<IWICImagingFactory, String> {
    unsafe {
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("创建 WIC 工厂失败: {e}"))
    }
}

/// 根据扩展名判断 WIC 是否有对应解码器（通过尝试创建解码器探测错误码）
pub fn has_wic_codec(factory: &IWICImagingFactory, ext: &str) -> bool {
    let fake = HSTRING::from(format!(r"C:\__pictures_probe_nonexistent__.{ext}"));
    unsafe {
        match factory.CreateDecoderFromFilename(
            &fake,
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnLoad,
        ) {
            Ok(_) => true,
            Err(e) => {
                // WINCODEC_ERR_COMPONENTNOTFOUND = 0x88982F50：没有匹配的编解码器
                e.code().0 != (0x88982F50u32 as i32)
            }
        }
    }
}

fn format_name(path: &Path) -> String {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => "JPG".into(),
        "png" => "PNG".into(),
        "bmp" => "BMP".into(),
        "gif" => "GIF".into(),
        "webp" => "WEBP".into(),
        "tif" | "tiff" => "TIFF".into(),
        "ico" => "ICO".into(),
        "heic" | "heif" => "HEIC".into(),
        "avif" => "AVIF".into(),
        _ => ext.to_uppercase(),
    }
}

/// 将 WIC 像素格式 GUID 映射为“色彩/位深”描述
fn pixel_format_desc(fmt: &GUID) -> String {
    let table: &[(GUID, u32, &str)] = &[
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat1bppIndexed, 1, "1 位索引色"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat2bppIndexed, 2, "2 位索引色"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat4bppIndexed, 4, "4 位索引色"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat8bppIndexed, 8, "8 位索引色"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat8bppGray, 8, "8 位灰度"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat16bppGray, 16, "16 位灰度"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat16bppBGR555, 16, "16 位 RGB (555)"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat16bppBGR565, 16, "16 位 RGB (565)"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat24bppBGR, 24, "24 位 RGB"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat24bppRGB, 24, "24 位 RGB"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGR, 32, "32 位 RGB"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA, 32, "32 位 RGBA"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppPBGRA, 32, "32 位 RGBA（预乘）"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppGrayFloat, 32, "32 位灰度浮点"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat48bppRGB, 48, "48 位 RGB"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat64bppRGBA, 64, "64 位 RGBA"),
        (windows::Win32::Graphics::Imaging::GUID_WICPixelFormat128bppRGBAFloat, 128, "128 位 RGBA 浮点"),
    ];
    for (g, bits, name) in table {
        if g == fmt {
            return format!("{}（{} 位/像素）", name, bits);
        }
    }
    format!(
        "WIC 像素格式 {{{{ {:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X} }}}}",
        fmt.data1, fmt.data2, fmt.data3, fmt.data4[0], fmt.data4[1], fmt.data4[2], fmt.data4[3],
        fmt.data4[4], fmt.data4[5], fmt.data4[6], fmt.data4[7]
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_info_text(
    path: &Path,
    width: u32,
    height: u32,
    dpi_x: f64,
    dpi_y: f64,
    pixel_fmt: &GUID,
    file_size: u64,
    modified: Option<std::time::SystemTime>,
    exif: Option<&ExifInfo>,
) -> String {
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut s = String::new();
    s.push_str(&format!("文件名：{}\r\n", file_name));
    s.push_str(&format!("格式：{}\r\n", format_name(path)));
    s.push_str(&format!("文件大小：{}\r\n", format_size(file_size)));
    s.push_str(&format!("像素尺寸：{} × {}\r\n", width, height));
    let dx = if dpi_x.is_finite() && dpi_x > 0.0 { dpi_x } else { 96.0 };
    let dy = if dpi_y.is_finite() && dpi_y > 0.0 { dpi_y } else { 96.0 };
    s.push_str(&format!("DPI：{:.0} × {:.0}\r\n", dx, dy));
    s.push_str(&format!("色彩/位深：{}\r\n", pixel_format_desc(pixel_fmt)));
    let mtime = modified.map(format_local_time).unwrap_or_else(|| "未知".into());
    s.push_str(&format!("修改时间：{}\r\n", mtime));
    s.push_str(&format!("文件路径：{}\r\n", path.to_string_lossy()));

    s.push_str("\r\n【EXIF 信息】\r\n");
    let has_any = exif.map(|e| e.has_any()).unwrap_or(false);
    if let Some(e) = exif {
        if has_any {
            if let Some(v) = &e.make {
                s.push_str(&format!("相机品牌：{}\r\n", v));
            }
            if let Some(v) = &e.model {
                s.push_str(&format!("相机型号：{}\r\n", v));
            }
            if let Some(v) = &e.lens {
                s.push_str(&format!("镜头：{}\r\n", v));
            }
            if let Some(v) = &e.f_number {
                s.push_str(&format!("光圈：{}\r\n", v));
            }
            if let Some(v) = &e.exposure_time {
                s.push_str(&format!("快门：{}\r\n", v));
            }
            if let Some(v) = &e.iso {
                s.push_str(&format!("ISO：{}\r\n", v));
            }
            if let Some(v) = &e.focal_length {
                s.push_str(&format!("焦距：{}\r\n", v));
            }
            if let Some(v) = &e.datetime_original {
                s.push_str(&format!("拍摄时间：{}\r\n", v));
            }
        } else {
            s.push_str("无 EXIF 信息\r\n");
        }
    } else {
        s.push_str("无 EXIF 信息\r\n");
    }

    s.push_str("\r\n【GPS 位置】\r\n");
    match exif.and_then(|e| e.gps_text()) {
        Some(g) => s.push_str(&g),
        None => s.push_str("无 GPS 位置信息"),
    }
    s
}

/// 解码完整图片为预乘 BGRA8，并构建详细信息文本
pub fn decode_full(factory: &IWICImagingFactory, path: &Path) -> Result<DecodedImage, String> {
    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.to_string_lossy().as_ref()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("无法打开图片: {e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("读取图像帧失败: {e}"))?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).map_err(|e| format!("获取尺寸失败: {e}"))?;
        if w == 0 || h == 0 {
            return Err("图片尺寸无效".into());
        }
        let mut dpi_x = 96.0f64;
        let mut dpi_y = 96.0f64;
        let _ = frame.GetResolution(&mut dpi_x, &mut dpi_y);
        let pixel_fmt = frame.GetPixelFormat().unwrap_or(GUID::zeroed());
        let src: IWICBitmapSource = frame.cast().map_err(|e| format!("转换接口失败: {e}"))?;

        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("创建格式转换器失败: {e}"))?;
        converter
            .Initialize(
                &src,
                &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("格式转换初始化失败: {e}"))?;

        let stride = w * 4;
        let mut pixels = vec![0u8; (stride as usize) * (h as usize)];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .map_err(|e| format!("读取像素失败: {e}"))?;

        let meta = std::fs::metadata(path).ok();
        let file_size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        let exif_info = exif::parse(path);
        let gps_plain = exif_info.as_ref().and_then(|e| e.gps_plain());
        let info_text = build_info_text(
            path,
            w,
            h,
            dpi_x,
            dpi_y,
            &pixel_fmt,
            file_size,
            modified,
            exif_info.as_ref(),
        );
        Ok(DecodedImage {
            width: w,
            height: h,
            pixels,
            info_text,
            gps_plain,
        })
    }
}

/// 解码缩略图（等比缩放到 max_dim 以内），输出预乘 BGRA8
pub fn decode_thumb(
    factory: &IWICImagingFactory,
    path: &Path,
    max_dim: u32,
) -> Result<(u32, u32, Vec<u8>), String> {
    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.to_string_lossy().as_ref()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("打开失败: {e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("读取帧失败: {e}"))?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).map_err(|e| format!("获取尺寸失败: {e}"))?;
        if w == 0 || h == 0 {
            return Err("尺寸无效".into());
        }
        let scale = (max_dim as f64 / w.max(h) as f64).min(1.0);
        let tw = ((w as f64 * scale).round() as u32).max(1);
        let th = ((h as f64 * scale).round() as u32).max(1);

        let src: IWICBitmapSource = frame.cast().map_err(|e| format!("{e}"))?;
        let scaler: IWICBitmapScaler = factory.CreateBitmapScaler().map_err(|e| format!("{e}"))?;
        scaler
            .Initialize(&src, tw, th, WICBitmapInterpolationModeFant)
            .map_err(|e| format!("缩放失败: {e}"))?;
        let scaled_src: IWICBitmapSource = scaler.cast().map_err(|e| format!("{e}"))?;
        let converter = factory.CreateFormatConverter().map_err(|e| format!("{e}"))?;
        converter
            .Initialize(
                &scaled_src,
                &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None::<&IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("{e}"))?;
        let stride = tw * 4;
        let mut pixels = vec![0u8; (stride as usize) * (th as usize)];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .map_err(|e| format!("读取像素失败: {e}"))?;
        Ok((tw, th, pixels))
    }
}

/// 解码供 OCR 使用的图片：若任一边超过 max_dim，则用 WIC 等比缩小到限制以内
pub fn decode_for_ocr(
    factory: &IWICImagingFactory,
    path: &Path,
    max_dim: u32,
) -> Result<OcrImage, String> {
    let max_dim = max_dim.max(64);
    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.to_string_lossy().as_ref()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnLoad,
            )
            .map_err(|e| format!("OCR 打开图片失败: {e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("OCR 读取帧失败: {e}"))?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).map_err(|e| format!("OCR 获取尺寸失败: {e}"))?;
        if w == 0 || h == 0 {
            return Err("OCR 图片尺寸无效".into());
        }
        let src: IWICBitmapSource = frame.cast().map_err(|e| format!("{e}"))?;
        let (tw, th) = if w > max_dim || h > max_dim {
            let scale = max_dim as f64 / w.max(h) as f64;
            (
                ((w as f64 * scale).floor() as u32).max(1),
                ((h as f64 * scale).floor() as u32).max(1),
            )
        } else {
            (w, h)
        };

        let converter = factory.CreateFormatConverter().map_err(|e| format!("{e}"))?;
        if (tw, th) != (w, h) {
            let scaler = factory.CreateBitmapScaler().map_err(|e| format!("{e}"))?;
            scaler
                .Initialize(&src, tw, th, WICBitmapInterpolationModeLinear)
                .map_err(|e| format!("OCR 缩放失败: {e}"))?;
            let scaled_src: IWICBitmapSource = scaler.cast().map_err(|e| format!("{e}"))?;
            converter
                .Initialize(
                    &scaled_src,
                    &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None::<&IWICPalette>,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(|e| format!("OCR 格式转换失败: {e}"))?;
        } else {
            converter
                .Initialize(
                    &src,
                    &windows::Win32::Graphics::Imaging::GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None::<&IWICPalette>,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )
                .map_err(|e| format!("OCR 格式转换失败: {e}"))?;
        }
        let stride = tw * 4;
        let mut pixels = vec![0u8; (stride as usize) * (th as usize)];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pixels)
            .map_err(|e| format!("OCR 读取像素失败: {e}"))?;
        Ok(OcrImage {
            width: tw,
            height: th,
            pixels,
            orig_width: w,
            orig_height: h,
        })
    }
}

/// 基础扩展名列表
pub fn base_ext_list() -> Vec<String> {
    BASE_EXTS.iter().map(|s| s.to_string()).collect()
}

#[allow(dead_code)]
fn _keep_imports(_: Option<File>, _: PCWSTR) {}
