//! GPU 渲染：D3D11 设备 + DXGI Flip Sequential 交换链 + Direct2D DeviceContext + DirectWrite。

use std::collections::HashMap;
use std::mem::ManuallyDrop;

use windows::core::{Interface, Result as WResult};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateDevice, D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR, ID2D1Bitmap,
    ID2D1Bitmap1, ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE as DXGI_ALPHA_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    IWICBitmapSource, IWICImagingFactory, GUID_WICPixelFormat32bppPBGRA,
};

/// 底部胶片栏中一个单元格的绘制描述
pub struct FilmCell {
    pub rect: D2D_RECT_F,
    pub current: bool,
    pub thumb_index: usize,
    pub label: String,
}

pub struct Renderer {
    _device: ID3D11Device,
    _d3d_ctx: ID3D11DeviceContext,
    swapchain: IDXGISwapChain1,
    d2d: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    _dwrite: IDWriteFactory,
    fmt_left: IDWriteTextFormat,
    fmt_center: IDWriteTextFormat,
    brush_film_bg: ID2D1SolidColorBrush,
    brush_cell: ID2D1SolidColorBrush,
    brush_cur_cell: ID2D1SolidColorBrush,
    brush_accent: ID2D1SolidColorBrush,
    brush_text: ID2D1SolidColorBrush,
    brush_dim: ID2D1SolidColorBrush,
    brush_ocr_fill: ID2D1SolidColorBrush,
    brush_ocr_line: ID2D1SolidColorBrush,
    pub image_bitmap: Option<ID2D1Bitmap>,
    pub img_w: u32,
    pub img_h: u32,
    pub thumb_bitmaps: HashMap<usize, ID2D1Bitmap>,
    width: u32,
    height: u32,
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

impl Renderer {
    pub fn new(hwnd: HWND, w: u32, h: u32) -> Result<Self, String> {
        unsafe {
            let w = w.max(1);
            let h = h.max(1);
            let mut device: Option<ID3D11Device> = None;
            let mut d3d_ctx: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL::default();
            let levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let mut res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut d3d_ctx),
            );
            if res.is_err() {
                // 硬件设备创建失败时回退到 WARP 软件光栅
                device = None;
                d3d_ctx = None;
                res = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    Some(&mut level),
                    Some(&mut d3d_ctx),
                );
            }
            res.map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;
            let device = device.ok_or("D3D11 设备为空")?;
            let d3d_ctx = d3d_ctx.ok_or("D3D11 上下文为空")?;

            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|e| format!("获取 IDXGIDevice 失败: {e}"))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter 失败: {e}"))?;
            let factory: IDXGIFactory2 = adapter
                .GetParent()
                .map_err(|e| format!("GetParent 失败: {e}"))?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_IGNORE,
                Flags: 0,
            };
            let swapchain = factory
                .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
                .map_err(|e| format!("创建交换链失败: {e}"))?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let d2d_device = D2D1CreateDevice(&dxgi_device, None)
                .map_err(|e| format!("D2D1CreateDevice 失败: {e}"))?;
            let d2d = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext 失败: {e}"))?;

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory 失败: {e}"))?;
            let font_family = windows::core::HSTRING::from("Microsoft YaHei UI");
            let locale = windows::core::HSTRING::from("zh-CN");
            let fmt_left = dwrite
                .CreateTextFormat(
                    &font_family,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    13.0,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat 失败: {e}"))?;
            let _ = fmt_left.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_left.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let fmt_center = dwrite
                .CreateTextFormat(
                    &font_family,
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat 失败: {e}"))?;
            let _ = fmt_center.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt_center.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);

            let mk_brush = |c: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush, String> {
                d2d.CreateSolidColorBrush(&c, None)
                    .map_err(|e| format!("CreateSolidColorBrush 失败: {e}"))
            };
            let brush_film_bg = mk_brush(color(0.11, 0.115, 0.125, 1.0))?;
            let brush_cell = mk_brush(color(0.16, 0.165, 0.18, 1.0))?;
            let brush_cur_cell = mk_brush(color(0.17, 0.24, 0.36, 1.0))?;
            let brush_accent = mk_brush(color(0.29, 0.60, 1.0, 1.0))?;
            let brush_text = mk_brush(color(0.93, 0.93, 0.94, 1.0))?;
            let brush_dim = mk_brush(color(0.62, 0.64, 0.68, 1.0))?;
            let brush_ocr_fill = mk_brush(color(0.10, 0.50, 1.0, 0.26))?;
            let brush_ocr_line = mk_brush(color(0.25, 0.68, 1.0, 0.95))?;

            let mut r = Renderer {
                _device: device,
                _d3d_ctx: d3d_ctx,
                swapchain,
                d2d,
                target: None,
                _dwrite: dwrite,
                fmt_left,
                fmt_center,
                brush_film_bg,
                brush_cell,
                brush_cur_cell,
                brush_accent,
                brush_text,
                brush_dim,
                brush_ocr_fill,
                brush_ocr_line,
                image_bitmap: None,
                img_w: 0,
                img_h: 0,
                thumb_bitmaps: HashMap::new(),
                width: w,
                height: h,
            };
            r.create_target()
                .map_err(|e| format!("创建渲染目标失败: {e}"))?;
            Ok(r)
        }
    }

    fn create_target(&mut self) -> WResult<()> {
        unsafe {
            let surface: IDXGISurface = self.swapchain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: ManuallyDrop::new(None),
            };
            let target = self
                .d2d
                .CreateBitmapFromDxgiSurface(&surface, Some(&props as *const _))?;
            self.d2d.SetTarget(&target);
            self.target = Some(target);
            Ok(())
        }
    }

    /// 调整后备缓冲尺寸
    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 || (w == self.width && h == self.height) {
            return;
        }
        unsafe {
            if let Some(t) = self.target.take() {
                self.d2d.SetTarget(None);
                let _ = self.d2d.Flush(None, None);
                drop(t);
            }
            let _ = self.swapchain.ResizeBuffers(
                0,
                w,
                h,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(0),
            );
            self.width = w;
            self.height = h;
            let _ = self.create_target();
        }
    }

    pub fn clear_image(&mut self) {
        self.image_bitmap = None;
        self.img_w = 0;
        self.img_h = 0;
    }

    pub fn clear_thumbs(&mut self) {
        self.thumb_bitmaps.clear();
    }

    /// 上传当前图片位图
    pub fn upload_image(
        &mut self,
        wic: &IWICImagingFactory,
        pixels: &[u8],
        w: u32,
        h: u32,
    ) -> Result<(), String> {
        self.clear_image();
        let bmp = self.create_bitmap(wic, pixels, w, h)?;
        self.image_bitmap = Some(bmp);
        self.img_w = w;
        self.img_h = h;
        Ok(())
    }

    /// 上传单张缩略图位图
    pub fn upload_thumb(
        &mut self,
        wic: &IWICImagingFactory,
        index: usize,
        pixels: &[u8],
        w: u32,
        h: u32,
    ) -> Result<(), String> {
        let bmp = self.create_bitmap(wic, pixels, w, h)?;
        self.thumb_bitmaps.insert(index, bmp);
        Ok(())
    }

    fn create_bitmap(
        &self,
        wic: &IWICImagingFactory,
        pixels: &[u8],
        w: u32,
        h: u32,
    ) -> Result<ID2D1Bitmap, String> {
        unsafe {
            let wic_bmp = wic
                .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPBGRA, w * 4, pixels)
                .map_err(|e| format!("CreateBitmapFromMemory 失败: {e}"))?;
            let src: IWICBitmapSource = wic_bmp
                .cast()
                .map_err(|e| format!("接口转换失败: {e}"))?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: ManuallyDrop::new(None),
            };
            let bmp1 = self
                .d2d
                .CreateBitmapFromWicBitmap(&src, Some(&props as *const _))
                .map_err(|e| format!("CreateBitmapFromWicBitmap 失败: {e}"))?;
            let bmp: ID2D1Bitmap = bmp1
                .cast()
                .map_err(|e| format!("位图接口转换失败: {e}"))?;
            Ok(bmp)
        }
    }

    /// 开始一帧：重置 DPI、清屏、BeginDraw
    pub fn begin(&mut self) {
        unsafe {
            let _ = self.d2d.SetDpi(96.0, 96.0);
            self.d2d.BeginDraw();
            let c = color(0.075, 0.078, 0.086, 1.0);
            let _ = self.d2d.Clear(Some(&c as *const _));
        }
    }

    /// 结束一帧并呈现
    pub fn end(&mut self) -> Result<(), String> {
        unsafe {
            self.d2d
                .EndDraw(None, None)
                .map_err(|e| format!("EndDraw 失败: {e}"))?;
            let hr = self.swapchain.Present(0, DXGI_PRESENT(0));
            if hr.is_err() {
                return Err(format!("Present 失败: {:?}", hr));
            }
        }
        Ok(())
    }

    /// 以给定矩阵绘制当前图片及 OCR 文字框
    pub fn draw_image(&mut self, matrix: &Matrix3x2, boxes: &[[f32; 4]], show_boxes: bool, zoom: f32) {
        let Some(bmp) = self.image_bitmap.as_ref() else {
            return;
        };
        let iw = self.img_w as f32;
        let ih = self.img_h as f32;
        let zoom = zoom.max(0.0001);
        unsafe {
            self.d2d.SetTransform(matrix);
            let dst = rect(0.0, 0.0, iw, ih);
            let _ = self.d2d.DrawBitmap(
                bmp,
                Some(&dst as *const _),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
            if show_boxes {
                let stroke = (2.0 / zoom).max(0.05);
                for b in boxes {
                    if b[2] <= b[0] || b[3] <= b[1] {
                        continue;
                    }
                    let r = rect(b[0], b[1], b[2], b[3]);
                    self.d2d.FillRectangle(&r, &self.brush_ocr_fill);
                    let _ = self.d2d.DrawRectangle(&r, &self.brush_ocr_line, stroke, None);
                }
            }
            self.d2d.SetTransform(&Matrix3x2::identity());
        }
    }

    /// 绘制底部胶片缩略图栏
    pub fn draw_filmstrip(&mut self, canvas_w: f32, canvas_h: f32, film_h: f32, cells: &[FilmCell]) {
        unsafe {
            let bg = rect(0.0, canvas_h - film_h, canvas_w, canvas_h);
            self.d2d.FillRectangle(&bg, &self.brush_film_bg);
            let line = rect(0.0, canvas_h - film_h, canvas_w, canvas_h - film_h + 1.0);
            self.d2d.FillRectangle(&line, &self.brush_cell);
            for c in cells {
                let cell_rect = rect(c.rect.left, c.rect.top, c.rect.right, c.rect.bottom);
                let cell_brush = if c.current {
                    &self.brush_cur_cell
                } else {
                    &self.brush_cell
                };
                self.d2d.FillRectangle(&cell_rect, cell_brush);

                // 缩略图区域：单元格上方
                let area = rect(
                    c.rect.left + 6.0,
                    c.rect.top + 5.0,
                    c.rect.right - 6.0,
                    c.rect.top + 61.0,
                );
                if let Some(tb) = self.thumb_bitmaps.get(&c.thumb_index) {
                    let size = tb.GetSize();
                    let (tw, th) = (size.width as f32, size.height as f32);
                    if tw > 0.0 && th > 0.0 {
                        let aw = area.right - area.left;
                        let ah = area.bottom - area.top;
                        let s = (aw / tw).min(ah / th);
                        let dw = tw * s;
                        let dh = th * s;
                        let dl = area.left + (aw - dw) / 2.0;
                        let dt = area.top + (ah - dh) / 2.0;
                        let d = rect(dl, dt, dl + dw, dt + dh);
                        let _ = self.d2d.DrawBitmap(
                            tb,
                            Some(&d as *const _),
                            1.0,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }
                } else {
                    self.d2d.FillRectangle(&area, &self.brush_film_bg);
                }

                // 序号标签
                let label_rect = rect(
                    c.rect.left,
                    c.rect.top + 62.0,
                    c.rect.right,
                    c.rect.bottom - 2.0,
                );
                let wide: Vec<u16> = c.label.encode_utf16().collect();
                let brush = if c.current {
                    &self.brush_text
                } else {
                    &self.brush_dim
                };
                let _ = self.d2d.DrawText(
                    &wide,
                    &self.fmt_center,
                    &label_rect,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );

                if c.current {
                    let _ = self.d2d.DrawRectangle(&cell_rect, &self.brush_accent, 2.0, None);
                }
            }
        }
    }

    /// 在画布上绘制提示文字
    pub fn draw_hint(&mut self, x: f32, y: f32, w: f32, h: f32, text: &str) {
        unsafe {
            let r = rect(x, y, x + w, y + h);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let _ = self.d2d.DrawText(
                &wide,
                &self.fmt_left,
                &r,
                &self.brush_dim,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}
