//! GPU 渲染与自绘 UI 绘制层：
//! D3D11 设备 + DXGI Flip Sequential 交换链 + Direct2D DeviceContext + DirectWrite。
//!
//! 所有界面 chrome（标题栏、悬浮工具栏、胶片栏、右侧面板、设置弹窗、toast）都在
//! 逻辑坐标系（96 DPI 基准）中由本模块的基础绘制原语完成，再通过 D2D 变换按 DPI 缩放。

use std::collections::HashMap;
use std::mem::ManuallyDrop;

use windows::core::{Interface, Result as WResult, HSTRING};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_POINT_2F, D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED,
    D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
    D2D1_FILL_MODE_WINDING, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateDevice, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_LINE_JOIN_ROUND,
    D2D1_ELLIPSE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, ID2D1Bitmap, ID2D1Bitmap1,
    ID2D1Brush, ID2D1DeviceContext, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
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
    DWriteCreateFactory, IDWriteFactory, IDWriteInlineObject, IDWriteTextFormat,
    IDWriteTextLayout, DWRITE_HIT_TEST_METRICS,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE as DXGI_ALPHA_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    IWICBitmapSource, IWICImagingFactory, GUID_WICPixelFormat32bppPBGRA,
};

// ---------------- 基础类型 ----------------

/// 逻辑坐标系矩形（左上角 + 宽高，单位：96 DPI 逻辑像素）
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn inset(&self, d: f32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2.0 * d).max(0.0), (self.h - 2.0 * d).max(0.0))
    }
    pub fn expand(&self, d: f32) -> Rect {
        self.inset(-d)
    }
}

/// 颜色（sRGB + alpha，0..1）
#[derive(Clone, Copy, Debug)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    /// 从 0xRRGGBB 构造不透明颜色
    pub const fn hex(v: u32) -> Color {
        Color {
            r: ((v >> 16) & 0xFF) as f32 / 255.0,
            g: ((v >> 8) & 0xFF) as f32 / 255.0,
            b: (v & 0xFF) as f32 / 255.0,
            a: 1.0,
        }
    }
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
        Color { r, g, b, a }
    }
    pub const fn with_alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontKind {
    Sans,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// 24×24 线性矢量图标集合（对照 index.html 中的 SVG path）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    ChevronLeft,
    ChevronRight,
    ChevronLeftBig,
    ChevronRightBig,
    ZoomOut,
    ZoomIn,
    Fit,
    Rotate,
    Ocr,
    Info,
    Settings,
    Min,
    Max,
    Restore,
    Close,
    Check,
    File,
    TextT,
    Key,
}

type FmtKey = (u8, i32, u32, u8, u8, u8, u8);

pub struct Renderer {
    _device: ID3D11Device,
    _d3d_ctx: ID3D11DeviceContext,
    swapchain: IDXGISwapChain1,
    d2d: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    dwrite: IDWriteFactory,
    factory: ID2D1Factory,
    brush: ID2D1SolidColorBrush,
    stroke_round: ID2D1StrokeStyle,
    fmt_cache: HashMap<FmtKey, IDWriteTextFormat>,
    ellipsis_sign: IDWriteInlineObject,
    pub image_bitmap: Option<ID2D1Bitmap>,
    pub img_w: u32,
    pub img_h: u32,
    pub thumb_bitmaps: HashMap<usize, ID2D1Bitmap>,
    width: u32,
    height: u32,
    scale: f32,
}

fn color_of(c: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: c.r, g: c.g, b: c.b, a: c.a }
}

fn drect(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() }
}

fn rounded(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: drect(r),
        radiusX: radius,
        radiusY: radius,
    }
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
            let adapter = dxgi_device.GetAdapter().map_err(|e| format!("GetAdapter 失败: {e}"))?;
            let dxgi_factory: IDXGIFactory2 = adapter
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
            let swapchain = dxgi_factory
                .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
                .map_err(|e| format!("创建交换链失败: {e}"))?;
            let _ = dxgi_factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

            let d2d_device =
                D2D1CreateDevice(&dxgi_device, None).map_err(|e| format!("D2D1CreateDevice 失败: {e}"))?;
            let d2d = d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
                .map_err(|e| format!("CreateDeviceContext 失败: {e}"))?;

            let dwrite: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| format!("DWriteCreateFactory 失败: {e}"))?;
            let factory: ID2D1Factory = d2d.GetFactory().map_err(|e| format!("GetFactory 失败: {e}"))?;

            let brush = d2d
                .CreateSolidColorBrush(&color_of(Color::hex(0xffffff)), None)
                .map_err(|e| format!("CreateSolidColorBrush 失败: {e}"))?;
            let sprops = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            let stroke_round = factory
                .CreateStrokeStyle(&sprops, None)
                .map_err(|e| format!("CreateStrokeStyle 失败: {e}"))?;

            // 省略号裁剪符号（用默认字体格式生成）
            let font_family = HSTRING::from("Microsoft YaHei UI");
            let locale = HSTRING::from("zh-CN");
            let base_fmt = dwrite
                .CreateTextFormat(
                    &font_family,
                    None,
                    DWRITE_FONT_WEIGHT(400),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    12.0,
                    &locale,
                )
                .map_err(|e| format!("CreateTextFormat 失败: {e}"))?;
            let ellipsis_sign = dwrite
                .CreateEllipsisTrimmingSign(&base_fmt)
                .map_err(|e| format!("CreateEllipsisTrimmingSign 失败: {e}"))?;

            let mut r = Renderer {
                _device: device,
                _d3d_ctx: d3d_ctx,
                swapchain,
                d2d,
                target: None,
                dwrite,
                factory,
                brush,
                stroke_round,
                fmt_cache: HashMap::new(),
                ellipsis_sign,
                image_bitmap: None,
                img_w: 0,
                img_h: 0,
                thumb_bitmaps: HashMap::new(),
                width: w,
                height: h,
                scale: 1.0,
            };
            r.create_target().map_err(|e| format!("创建渲染目标失败: {e}"))?;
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
            let target = self.d2d.CreateBitmapFromDxgiSurface(&surface, Some(&props as *const _))?;
            self.d2d.SetTarget(&target);
            self.target = Some(target);
            Ok(())
        }
    }

    /// 调整后备缓冲尺寸（物理像素）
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
            let _ = self
                .swapchain
                .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0));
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
            let src: IWICBitmapSource = wic_bmp.cast().map_err(|e| format!("接口转换失败: {e}"))?;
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
            let bmp: ID2D1Bitmap = bmp1.cast().map_err(|e| format!("位图接口转换失败: {e}"))?;
            Ok(bmp)
        }
    }

    // ---------------- 帧生命周期 ----------------

    /// 开始一帧：设置 96 DPI 基准并叠加 DPI 缩放变换
    pub fn begin(&mut self, scale: f32, clear: Color) {
        self.scale = scale.max(0.5);
        unsafe {
            let _ = self.d2d.SetDpi(96.0, 96.0);
            self.d2d.BeginDraw();
            let c = color_of(clear);
            let _ = self.d2d.Clear(Some(&c as *const _));
            let m = Matrix3x2 {
                M11: self.scale,
                M12: 0.0,
                M21: 0.0,
                M22: self.scale,
                M31: 0.0,
                M32: 0.0,
            };
            let _ = self.d2d.SetTransform(&m);
        }
    }

    pub fn end(&mut self) -> Result<(), String> {
        unsafe {
            let id = Matrix3x2::identity();
            let _ = self.d2d.SetTransform(&id);
            self.d2d.EndDraw(None, None).map_err(|e| format!("EndDraw 失败: {e}"))?;
            let hr = self.swapchain.Present(0, DXGI_PRESENT(0));
            if hr.is_err() {
                return Err(format!("Present 失败: {:?}", hr));
            }
        }
        Ok(())
    }

    pub fn push_clip(&mut self, r: Rect) {
        unsafe {
            let rr = drect(r);
            let _ = self.d2d.PushAxisAlignedClip(&rr, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn pop_clip(&mut self) {
        unsafe {
            let _ = self.d2d.PopAxisAlignedClip();
        }
    }

    fn set_color(&mut self, c: Color) {
        unsafe {
            self.brush.SetColor(&color_of(c));
        }
    }

    // ---------------- 基础绘制原语 ----------------

    pub fn fill_rect(&mut self, r: Rect, c: Color) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set_color(c);
        unsafe {
            let rr = drect(r);
            let _ = self.d2d.FillRectangle(&rr, &self.brush);
        }
    }

    /// 绘制四角可分别指定圆角的矩形（用多边形近似圆弧）
    pub fn fill_rect_corners(&mut self, r: Rect, radii: [f32; 4], c: Color) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        let [tl, tr, br, bl] = radii;
        if tl <= 0.0 && tr <= 0.0 && br <= 0.0 && bl <= 0.0 {
            self.fill_rect(r, c);
            return;
        }
        let mut pts: Vec<(f32, f32)> = Vec::new();
        let mut corner = |cx: f32, cy: f32, rad: f32, a0: f32, a1: f32| {
            if rad <= 0.0 {
                pts.push((cx, cy));
                return;
            }
            let steps = 6;
            for i in 0..=steps {
                let a = (a0 + (a1 - a0) * i as f32 / steps as f32).to_radians();
                pts.push((cx + rad * a.cos(), cy + rad * a.sin()));
            }
        };
        // 屏幕坐标顺时针：TL(180->270) TR(270->360) BR(0->90) BL(90->180)
        corner(r.x + tl, r.y + tl, tl, 180.0, 270.0);
        corner(r.right() - tr, r.y + tr, tr, 270.0, 360.0);
        corner(r.right() - br, r.bottom() - br, br, 0.0, 90.0);
        corner(r.x + bl, r.bottom() - bl, bl, 90.0, 180.0);
        self.fill_polygon(&pts, c);
    }

    pub fn fill_rrect(&mut self, r: Rect, radius: f32, c: Color) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set_color(c);
        unsafe {
            let rr = rounded(r, radius.min(r.w / 2.0).min(r.h / 2.0));
            let _ = self.d2d.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    pub fn stroke_rrect(&mut self, r: Rect, radius: f32, c: Color, width: f32) {
        if r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.set_color(c);
        unsafe {
            let rr = rounded(r, radius.min(r.w / 2.0).min(r.h / 2.0));
            let _ = self.d2d.DrawRoundedRectangle(&rr, &self.brush, width, &self.stroke_round);
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, c: Color) {
        self.set_color(c);
        unsafe {
            let e = D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r };
            let _ = self.d2d.FillEllipse(&e, &self.brush);
        }
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, c: Color, width: f32) {
        self.set_color(c);
        unsafe {
            let e = D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: r, radiusY: r };
            let _ = self.d2d.DrawEllipse(&e, &self.brush, width, &self.stroke_round);
        }
    }

    pub fn draw_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, c: Color, width: f32) {
        self.set_color(c);
        unsafe {
            let _ = self.d2d.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                &self.brush,
                width,
                &self.stroke_round,
            );
        }
    }

    /// 绘制折线（圆头圆角）
    pub fn draw_polyline(&mut self, pts: &[(f32, f32)], c: Color, width: f32) {
        if pts.len() < 2 {
            return;
        }
        unsafe {
            let Ok(geom) = self.factory.CreatePathGeometry() else { return };
            let Ok(sink) = geom.Open() else { return };
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            sink.BeginFigure(D2D_POINT_2F { x: pts[0].0, y: pts[0].1 }, D2D1_FIGURE_BEGIN_FILLED);
            for p in &pts[1..] {
                sink.AddLine(D2D_POINT_2F { x: p.0, y: p.1 });
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            self.set_color(c);
            let _ = self.d2d.DrawGeometry(&geom, &self.brush, width, &self.stroke_round);
        }
    }

    /// 填充多边形
    pub fn fill_polygon(&mut self, pts: &[(f32, f32)], c: Color) {
        if pts.len() < 3 {
            return;
        }
        unsafe {
            let Ok(geom) = self.factory.CreatePathGeometry() else { return };
            let Ok(sink) = geom.Open() else { return };
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            sink.BeginFigure(D2D_POINT_2F { x: pts[0].0, y: pts[0].1 }, D2D1_FIGURE_BEGIN_FILLED);
            for p in &pts[1..] {
                sink.AddLine(D2D_POINT_2F { x: p.0, y: p.1 });
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            self.set_color(c);
            let _ = self.d2d.FillGeometry(&geom, &self.brush, None::<&ID2D1Brush>);
        }
    }

    /// 圆弧（角度为屏幕坐标系，x 向右 y 向下，单位度）
    pub fn draw_arc(&mut self, cx: f32, cy: f32, r: f32, start_deg: f32, end_deg: f32, c: Color, width: f32) {
        let sweep = end_deg - start_deg;
        let steps = ((sweep.abs() / 10.0).ceil() as usize).max(4);
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let a = (start_deg + sweep * i as f32 / steps as f32).to_radians();
            pts.push((cx + r * a.cos(), cy + r * a.sin()));
        }
        self.draw_polyline(&pts, c, width);
    }

    /// 绘制 24×24 线性矢量图标
    pub fn draw_icon(&mut self, icon: Icon, cx: f32, cy: f32, size: f32, c: Color) {
        let s = size / 24.0;
        let ox = cx - size / 2.0;
        let oy = cy - size / 2.0;
        let p = |x: f32, y: f32| -> (f32, f32) { (ox + x * s, oy + y * s) };
        let w = 1.7 * s;
        let line = |r: &mut Renderer, x1: f32, y1: f32, x2: f32, y2: f32| {
            let (a, b) = (p(x1, y1), p(x2, y2));
            r.draw_line(a.0, a.1, b.0, b.1, c, w);
        };
        match icon {
            Icon::ChevronLeft => {
                self.draw_polyline(&[p(15.0, 6.0), p(9.0, 12.0), p(15.0, 18.0)], c, w);
            }
            Icon::ChevronRight => {
                self.draw_polyline(&[p(9.0, 6.0), p(15.0, 12.0), p(9.0, 18.0)], c, w);
            }
            Icon::ChevronLeftBig => {
                self.draw_polyline(&[p(15.0, 5.0), p(8.0, 12.0), p(15.0, 19.0)], c, 2.0 * s);
            }
            Icon::ChevronRightBig => {
                self.draw_polyline(&[p(9.0, 5.0), p(16.0, 12.0), p(9.0, 19.0)], c, 2.0 * s);
            }
            Icon::ZoomOut | Icon::ZoomIn => {
                let cc = p(11.0, 11.0);
                self.stroke_circle(cc.0, cc.1, 7.0 * s, c, w);
                line(self, 21.0, 21.0, 16.7, 16.7);
                line(self, 8.0, 11.0, 14.0, 11.0);
                if icon == Icon::ZoomIn {
                    line(self, 11.0, 8.0, 11.0, 14.0);
                }
            }
            Icon::Fit => {
                self.draw_polyline(&[p(4.0, 9.0), p(4.0, 4.0), p(9.0, 4.0)], c, w);
                self.draw_polyline(&[p(20.0, 9.0), p(20.0, 4.0), p(15.0, 4.0)], c, w);
                self.draw_polyline(&[p(4.0, 15.0), p(4.0, 20.0), p(9.0, 20.0)], c, w);
                self.draw_polyline(&[p(20.0, 15.0), p(20.0, 20.0), p(15.0, 20.0)], c, w);
            }
            Icon::Rotate => {
                // 复刻原型路径 M20 11a8 8 0 1 0-2.3 5.7 M20 4v7h-7
                let mut pts = Vec::new();
                let steps = 40;
                let sx = (20.0f32 - 12.0) / 8.06f32;
                let sy = (11.0f32 - 12.0) / 8.06f32;
                let a0 = sy.atan2(sx);
                let ex = (17.7f32 - 12.0) / 8.06f32;
                let ey = (16.7f32 - 12.0) / 8.06f32;
                let a1 = ey.atan2(ex);
                let mut sweep = a1 - a0;
                // 大弧、逆时针（负方向）
                while sweep < 0.0 {
                    sweep += std::f32::consts::TAU;
                }
                sweep -= std::f32::consts::TAU; // 负向大弧
                for i in 0..=steps {
                    let a = a0 + sweep * i as f32 / steps as f32;
                    pts.push(p(12.0 + 8.06 * a.cos(), 12.0 + 8.06 * a.sin()));
                }
                self.draw_polyline(&pts, c, w);
                self.draw_polyline(&[p(20.0, 4.0), p(20.0, 11.0), p(13.0, 11.0)], c, w);
            }
            Icon::Ocr => {
                self.draw_polyline(&[p(4.0, 8.0), p(4.0, 5.0), p(5.0, 4.0), p(8.0, 4.0)], c, w);
                self.draw_polyline(&[p(16.0, 4.0), p(19.0, 4.0), p(20.0, 5.0), p(20.0, 8.0)], c, w);
                self.draw_polyline(&[p(20.0, 16.0), p(20.0, 19.0), p(19.0, 20.0), p(16.0, 20.0)], c, w);
                self.draw_polyline(&[p(8.0, 20.0), p(5.0, 20.0), p(4.0, 19.0), p(4.0, 16.0)], c, w);
                line(self, 8.0, 9.0, 16.0, 9.0);
                line(self, 8.0, 13.0, 14.0, 13.0);
            }
            Icon::Info => {
                let cc = p(12.0, 12.0);
                self.stroke_circle(cc.0, cc.1, 9.0 * s, c, w);
                line(self, 12.0, 11.0, 12.0, 17.0);
                let dot = p(12.0, 7.6);
                self.fill_circle(dot.0, dot.1, 0.9 * s, c);
            }
            Icon::Settings => {
                let cc = p(12.0, 12.0);
                self.stroke_circle(cc.0, cc.1, 3.0 * s, c, w);
                self.stroke_circle(cc.0, cc.1, 5.6 * s, c, w);
                for k in 0..8 {
                    let a = (k as f32 * 45.0 + 22.5).to_radians();
                    let (co, si) = (a.cos(), a.sin());
                    let (a1, a2) = (p(12.0 + 6.0 * co, 12.0 + 6.0 * si), p(12.0 + 8.4 * co, 12.0 + 8.4 * si));
                    self.draw_line(a1.0, a1.1, a2.0, a2.1, c, 2.0 * s);
                }
            }
            Icon::Min => {
                line(self, 5.0, 12.0, 19.0, 12.0);
            }
            Icon::Max => {
                let r = Rect::new(ox + 6.0 * s, oy + 6.0 * s, 12.0 * s, 12.0 * s);
                self.stroke_rrect(r, 1.2 * s, c, w);
            }
            Icon::Restore => {
                let r1 = Rect::new(ox + 5.0 * s, oy + 9.0 * s, 10.0 * s, 10.0 * s);
                let r2 = Rect::new(ox + 9.0 * s, oy + 5.0 * s, 10.0 * s, 10.0 * s);
                self.stroke_rrect(r1, 1.2 * s, c, w);
                self.stroke_rrect(r2, 1.2 * s, c, w);
            }
            Icon::Close => {
                line(self, 6.0, 6.0, 18.0, 18.0);
                line(self, 18.0, 6.0, 6.0, 18.0);
            }
            Icon::Check => {
                self.draw_polyline(&[p(5.0, 12.5), p(10.0, 17.5), p(19.0, 7.0)], c, 2.0 * s);
            }
            Icon::File => {
                self.draw_polyline(
                    &[p(14.0, 3.0), p(6.0, 3.0), p(6.0, 21.0), p(18.0, 21.0), p(18.0, 8.0), p(14.0, 3.0)],
                    c,
                    w,
                );
                self.draw_polyline(&[p(14.0, 3.0), p(14.0, 8.0), p(18.0, 8.0)], c, w);
            }
            Icon::TextT => {
                line(self, 5.0, 6.0, 19.0, 6.0);
                line(self, 12.0, 6.0, 12.0, 19.0);
                line(self, 9.0, 19.0, 15.0, 19.0);
            }
            Icon::Key => {
                let r = Rect::new(ox + 3.0 * s, oy + 6.0 * s, 18.0 * s, 12.0 * s);
                self.stroke_rrect(r, 2.0 * s, c, w);
                for x in [7.0f32, 11.0, 15.0] {
                    let d = p(x, 10.0);
                    self.fill_circle(d.0, d.1, 1.0 * s, c);
                }
                line(self, 7.0, 14.0, 17.0, 14.0);
            }
        }
    }

    /// 绘制 Pictures「叠景」LOGO（蓝底圆角方 + 白色相框 + 蓝山 + 橙日 + 后卡）
    pub fn draw_logo(&mut self, x: f32, y: f32, size: f32) {
        let s = size / 256.0;
        let r = |px: f32, py: f32, pw: f32, ph: f32| Rect::new(x + px * s, y + py * s, pw * s, ph * s);
        self.fill_rrect(r(0.0, 0.0, 256.0, 256.0), 60.0 * s, Color::hex(0x1E56E8));
        self.fill_rrect(r(12.0, 12.0, 232.0, 232.0), 54.0 * s, Color::hex(0x2F6BFF));
        self.fill_rrect(r(30.0, 24.0, 190.0, 120.0), 40.0 * s, Color::rgba(0.49, 0.83, 0.99, 0.14));
        // 后卡（逆时针倾斜 14°）
        let ang = (-14.0f32).to_radians();
        let (sa, ca) = ang.sin_cos();
        let corners = [(55.0, 60.0), (173.0, 60.0), (173.0, 164.0), (55.0, 164.0)];
        let pts: Vec<(f32, f32)> = corners
            .iter()
            .map(|&(px, py)| {
                let dx = px - 114.0;
                let dy = py - 112.0;
                let rx = 114.0 + dx * ca - dy * sa;
                let ry = 112.0 + dx * sa + dy * ca;
                (x + rx * s, y + ry * s)
            })
            .collect();
        self.fill_polygon(&pts, Color::rgba(1.0, 1.0, 1.0, 0.42));
        // 白色前卡
        self.fill_rrect(r(84.0, 88.0, 128.0, 108.0), 14.0 * s, Color::hex(0xFFFFFF));
        // 照片区域
        self.fill_rrect(r(100.0, 104.0, 96.0, 76.0), 6.0 * s, Color::hex(0xB5D4FF));
        // 太阳
        let sun = r(156.0, 110.0, 20.0, 20.0);
        self.fill_circle(sun.cx(), sun.cy(), 10.0 * s, Color::hex(0xFF7A45));
        // 远山
        let m1: Vec<(f32, f32)> = [(108.0, 179.0), (134.0, 136.0), (160.0, 166.0), (176.0, 150.0), (192.0, 179.0)]
            .iter()
            .map(|&(px, py)| (x + px * s, y + py * s))
            .collect();
        self.fill_polygon(&m1, Color::hex(0x4C86F8));
        // 近山
        let m2: Vec<(f32, f32)> = [(100.0, 180.0), (130.0, 138.0), (166.0, 180.0)]
            .iter()
            .map(|&(px, py)| (x + px * s, y + py * s))
            .collect();
        self.fill_polygon(&m2, Color::hex(0x1E56E8));
    }

    // ---------------- 文本 ----------------

    fn get_format(&mut self, kind: FontKind, size: f32, weight: u32, align: Align, valign_center: bool, wrap: bool, trim: bool) -> IDWriteTextFormat {
        let key: FmtKey = (
            if kind == FontKind::Mono { 1 } else { 0 },
            (size * 10.0).round() as i32,
            weight,
            match align { Align::Left => 0, Align::Center => 1, Align::Right => 2 },
            if valign_center { 1 } else { 0 },
            if wrap { 1 } else { 0 },
            if trim { 1 } else { 0 },
        );
        if let Some(f) = self.fmt_cache.get(&key) {
            return f.clone();
        }
        let family = HSTRING::from(if kind == FontKind::Mono { "Consolas" } else { "Microsoft YaHei UI" });
        let locale = HSTRING::from("zh-CN");
        let fmt = unsafe {
            let Ok(f) = self.dwrite.CreateTextFormat(
                &family,
                None,
                DWRITE_FONT_WEIGHT(weight as i32),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size.max(1.0),
                &locale,
            ) else {
                return self.fmt_cache.values().next().cloned().unwrap_or_else(|| {
                    // 理论上不可达：回退创建
                    self.dwrite
                        .CreateTextFormat(
                            &HSTRING::from("Consolas"),
                            None,
                            DWRITE_FONT_WEIGHT(400),
                            DWRITE_FONT_STYLE_NORMAL,
                            DWRITE_FONT_STRETCH_NORMAL,
                            12.0,
                            &HSTRING::from("zh-CN"),
                        )
                        .expect("CreateTextFormat 回退失败")
                });
            };
            let _ = f.SetParagraphAlignment(if valign_center {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            let _ = f.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = f.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
            if trim {
                let t = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = f.SetTrimming(&t, &self.ellipsis_sign);
            }
            f
        };
        self.fmt_cache.insert(key, fmt.clone());
        fmt
    }

    /// 绘制文本；valign_center=true 时在 rect 内垂直居中
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        r: Rect,
        text: &str,
        kind: FontKind,
        size: f32,
        weight: u32,
        c: Color,
        align: Align,
        valign_center: bool,
        wrap: bool,
    ) {
        if text.is_empty() || r.w <= 0.0 {
            return;
        }
        let fmt = self.get_format(kind, size, weight, align, valign_center, wrap, false);
        let wide: Vec<u16> = text.encode_utf16().collect();
        self.set_color(c);
        unsafe {
            let rr = drect(r);
            let _ = self.d2d.DrawText(
                &wide,
                &fmt,
                &rr,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// 单行省略号截断文本
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_trim(
        &mut self,
        r: Rect,
        text: &str,
        kind: FontKind,
        size: f32,
        weight: u32,
        c: Color,
        align: Align,
    ) {
        if text.is_empty() || r.w <= 0.0 {
            return;
        }
        let fmt = self.get_format(kind, size, weight, align, true, false, true);
        let wide: Vec<u16> = text.encode_utf16().collect();
        self.set_color(c);
        unsafe {
            let rr = drect(r);
            let _ = self.d2d.DrawText(
                &wide,
                &fmt,
                &rr,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    // ---------------- 可选择文本块（自绘 EDIT 替代） ----------------

    fn make_layout(
        &mut self,
        text: &str,
        kind: FontKind,
        size: f32,
        weight: u32,
        width: f32,
        max_height: f32,
    ) -> Option<IDWriteTextLayout> {
        if text.is_empty() {
            return None;
        }
        let fmt = self.get_format(kind, size, weight, Align::Left, false, true, false);
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.dwrite.CreateTextLayout(&wide, &fmt, width.max(10.0), max_height).ok() }
    }

    /// 测量自动换行文本块高度（与绘制使用同一 DWrite 排版）
    pub fn measure_block_height(&mut self, text: &str, width: f32, kind: FontKind, size: f32, weight: u32) -> f32 {
        let Some(layout) = self.make_layout(text, kind, size, weight, width, 100000.0) else {
            return 15.0;
        };
        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = layout.GetMetrics(&mut m);
        }
        m.height.max(15.0)
    }

    /// 绘制自动换行文本块；sel 为 UTF-16 字符区间（起, 止），会叠加蓝色选区
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_block(
        &mut self,
        r: Rect,
        text: &str,
        kind: FontKind,
        size: f32,
        weight: u32,
        c: Color,
        sel: Option<(usize, usize)>,
    ) {
        let Some(layout) = self.make_layout(text, kind, size, weight, r.w, 100000.0) else {
            return;
        };
        if let Some((s, e)) = sel {
            if e > s {
                let mut buf = vec![DWRITE_HIT_TEST_METRICS::default(); ((e - s) + 32).max(64)];
                let mut actual = 0u32;
                loop {
                    unsafe {
                        let _ = layout.HitTestTextRange(
                            s as u32,
                            (e - s) as u32,
                            0.0,
                            0.0,
                            Some(&mut buf),
                            &mut actual,
                        );
                    }
                    if (actual as usize) <= buf.len() {
                        break;
                    }
                    buf.resize(actual as usize, DWRITE_HIT_TEST_METRICS::default());
                }
                let hl = Color::rgba(59.0 / 255.0, 139.0 / 255.0, 1.0, 0.36);
                for m in buf.iter().take(actual as usize) {
                    if m.width > 0.0 && m.height > 0.0 {
                        self.fill_rect(Rect::new(r.x + m.left, r.y + m.top, m.width, m.height), hl);
                    }
                }
            }
        }
        self.set_color(c);
        unsafe {
            let origin = D2D_POINT_2F { x: r.x, y: r.y };
            let _ = self
                .d2d
                .DrawTextLayout(origin, &layout, &self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        }
    }

    /// 命中测试：返回逻辑坐标在文本块中的 UTF-16 字符位置
    #[allow(clippy::too_many_arguments)]
    pub fn text_char_at(
        &mut self,
        r: Rect,
        text: &str,
        kind: FontKind,
        size: f32,
        weight: u32,
        lx: f32,
        ly: f32,
    ) -> usize {
        let len = text.encode_utf16().count();
        let Some(layout) = self.make_layout(text, kind, size, weight, r.w, 100000.0) else {
            return 0;
        };
        let mut trailing = windows::Win32::Foundation::BOOL(0);
        let mut inside = windows::Win32::Foundation::BOOL(0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = layout.HitTestPoint(lx - r.x, ly - r.y, &mut trailing, &mut inside, &mut m);
        }
        let mut pos = m.textPosition as usize;
        if trailing.as_bool() && m.length > 0 {
            pos += m.length as usize;
        }
        pos.min(len)
    }

    // ---------------- 图片 OCR 透明文本层（按识别行包围盒拉伸贴合） ----------------

    fn make_ocr_line_layout(&mut self, text: &str, box_rect: [f32; 4]) -> Option<(IDWriteTextLayout, f32, f32)> {
        let bw = box_rect[2] - box_rect[0];
        let bh = box_rect[3] - box_rect[1];
        if text.is_empty() || bw <= 0.0 || bh <= 0.0 {
            return None;
        }
        let fmt = self.get_format(FontKind::Sans, 12.0, 400, Align::Left, false, false, false);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout: IDWriteTextLayout = unsafe {
            self.dwrite
                .CreateTextLayout(&wide, &fmt, 100000.0, 100000.0)
                .ok()?
        };
        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
        unsafe {
            let _ = layout.GetMetrics(&mut m);
        }
        if m.width <= 0.01 || m.height <= 0.01 {
            return None;
        }
        Some((layout, bw / m.width, bh / m.height))
    }

    /// 图片 OCR 行：图像像素坐标 → 该行文本 UTF-16 字符位置
    pub fn ocr_line_char_at(&mut self, text: &str, box_rect: [f32; 4], ix: f32, iy: f32) -> usize {
        let len = text.encode_utf16().count();
        let Some((layout, sx, sy)) = self.make_ocr_line_layout(text, box_rect) else {
            return 0;
        };
        let nat_w = (box_rect[2] - box_rect[0]) / sx;
        let nat_h = (box_rect[3] - box_rect[1]) / sy;
        let lx = ((ix - box_rect[0]) / sx).clamp(0.0, nat_w);
        let ly = ((iy - box_rect[1]) / sy).clamp(0.0, nat_h);
        let mut trailing = windows::Win32::Foundation::BOOL(0);
        let mut inside = windows::Win32::Foundation::BOOL(0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = layout.HitTestPoint(lx, ly, &mut trailing, &mut inside, &mut m);
        }
        let mut pos = m.textPosition as usize;
        if trailing.as_bool() && m.length > 0 {
            pos += m.length as usize;
        }
        pos.min(len)
    }

    /// 图片 OCR 行：按图像矩阵绘制选区高亮（随缩放 / 旋转 / 平移变换）
    pub fn draw_ocr_line_highlight(
        &mut self,
        image_matrix: &Matrix3x2,
        box_rect: [f32; 4],
        text: &str,
        sel: (usize, usize),
    ) {
        let (s, e) = sel;
        if e <= s {
            return;
        }
        let Some((layout, sx, sy)) = self.make_ocr_line_layout(text, box_rect) else {
            return;
        };
        let mut buf = vec![DWRITE_HIT_TEST_METRICS::default(); ((e - s) + 32).max(64)];
        let mut actual = 0u32;
        loop {
            unsafe {
                let _ = layout.HitTestTextRange(
                    s as u32,
                    (e - s) as u32,
                    0.0,
                    0.0,
                    Some(&mut buf),
                    &mut actual,
                );
            }
            if (actual as usize) <= buf.len() {
                break;
            }
            buf.resize(actual as usize, DWRITE_HIT_TEST_METRICS::default());
        }
        let ps = self.scale;
        let bx = box_rect[0];
        let by = box_rect[1];
        let m = Matrix3x2 {
            M11: image_matrix.M11 * sx * ps,
            M12: image_matrix.M12 * sx * ps,
            M21: image_matrix.M21 * sy * ps,
            M22: image_matrix.M22 * sy * ps,
            M31: (bx * image_matrix.M11 + by * image_matrix.M21 + image_matrix.M31) * ps,
            M32: (bx * image_matrix.M12 + by * image_matrix.M22 + image_matrix.M32) * ps,
        };
        unsafe {
            let _ = self.d2d.SetTransform(&m);
            self.set_color(Color::rgba(59.0 / 255.0, 139.0 / 255.0, 1.0, 0.36));
            for hm in buf.iter().take(actual as usize) {
                if hm.width > 0.0 && hm.height > 0.0 {
                    let r = D2D_RECT_F {
                        left: hm.left,
                        top: hm.top,
                        right: hm.left + hm.width,
                        bottom: hm.top + hm.height,
                    };
                    let _ = self.d2d.FillRectangle(&r, &self.brush);
                }
            }
            let id = Matrix3x2 {
                M11: ps,
                M12: 0.0,
                M21: 0.0,
                M22: ps,
                M31: 0.0,
                M32: 0.0,
            };
            let _ = self.d2d.SetTransform(&id);
        }
    }

    // ---------------- 图像 ----------------

    /// 以给定矩阵（图像坐标 → 逻辑画布坐标）绘制当前图片及 OCR 文字框
    pub fn draw_image(&mut self, matrix: &Matrix3x2, boxes: &[[f32; 4]], show_boxes: bool, zoom: f32) {
        let Some(bmp) = self.image_bitmap.as_ref().cloned() else { return };
        let iw = self.img_w as f32;
        let ih = self.img_h as f32;
        let zoom = zoom.max(0.0001);
        let s = self.scale;
        unsafe {
            let m = Matrix3x2 {
                M11: matrix.M11 * s,
                M12: matrix.M12 * s,
                M21: matrix.M21 * s,
                M22: matrix.M22 * s,
                M31: matrix.M31 * s,
                M32: matrix.M32 * s,
            };
            let _ = self.d2d.SetTransform(&m);
            let dst = D2D_RECT_F { left: 0.0, top: 0.0, right: iw, bottom: ih };
            let _ = self.d2d.DrawBitmap(
                &bmp,
                Some(&dst as *const _),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
            if show_boxes {
                let stroke = (2.0 / zoom).max(0.05);
                let fill_c = Color::rgba(59.0 / 255.0, 139.0 / 255.0, 1.0, 0.13);
                let line_c = Color::rgba(59.0 / 255.0, 139.0 / 255.0, 1.0, 0.75);
                for b in boxes {
                    if b[2] <= b[0] || b[3] <= b[1] {
                        continue;
                    }
                    let r = D2D_RECT_F { left: b[0], top: b[1], right: b[2], bottom: b[3] };
                    self.set_color(fill_c);
                    let _ = self.d2d.FillRectangle(&r, &self.brush);
                    self.set_color(line_c);
                    let _ = self.d2d.DrawRectangle(&r, &self.brush, stroke, None);
                }
            }
            let id = Matrix3x2 {
                M11: s,
                M12: 0.0,
                M21: 0.0,
                M22: s,
                M31: 0.0,
                M32: 0.0,
            };
            let _ = self.d2d.SetTransform(&id);
        }
    }

    /// 在逻辑矩形中绘制预乘位图（可指定不透明度）
    pub fn draw_bitmap_in(&mut self, bitmap: &ID2D1Bitmap, dst: Rect, opacity: f32) {
        if dst.w <= 0.0 || dst.h <= 0.0 {
            return;
        }
        unsafe {
            let d = D2D_RECT_F { left: dst.x, top: dst.y, right: dst.right(), bottom: dst.bottom() };
            let _ = self.d2d.DrawBitmap(
                bitmap,
                Some(&d as *const _),
                opacity.clamp(0.0, 1.0),
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        }
    }
}
