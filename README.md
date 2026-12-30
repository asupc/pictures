# Pictures

原生 Windows 高性能图片阅读器，纯 Rust + Win32 + Direct3D 11 / Direct2D 实现，不使用 WebView2 / Electron / Qt 等重量级框架。

## 功能

- **图片浏览**：打开单张图片时自动扫描所在目录，按自然排序（`pic1 → pic2 → pic10`）切换；底部胶片栏显示前 200 张缩略图
- **格式支持**：JPG / JPEG / PNG / BMP / GIF / WebP / TIF / TIFF / ICO；若系统已安装对应 WIC 编解码器，还支持 HEIC / HEIF / AVIF
- **缩放与变换**：滚轮以光标为锚点缩放（5% ~ 3200%），拖拽平移，双击在适应窗口 / 100% 间切换，顺时针旋转 90°
- **详情面板**：文件名、格式、大小、尺寸、DPI、色彩位深、修改时间及 EXIF（相机、镜头、光圈、快门、ISO、焦距、拍摄时间、GPS 坐标）
- **文字识别**：基于 WinRT `Windows.Media.Ocr` 的中英文 OCR，支持在图上绘制识别文字框、直接在图片上拖选识别文字并 `Ctrl+C` 复制（选区随缩放 / 旋转 / 平移变换）、双击选词、复制文本、导出 TXT
- **设为默认图片查看器**：按扩展名写入 HKCU 文件关联，无需管理员权限

## 技术栈

- Rust 2021 + [`windows`](https://crates.io/crates/windows) 0.58
- Win32 原生窗口与控件
- Direct3D 11 + DXGI Flip Sequential 交换链 + Direct2D + DirectWrite
- WIC 解码、WinRT OCR、`kamadak-exif` 解析 EXIF

## 构建

需要 Windows 10/11 与 MSVC 工具链（`rustup default stable-msvc`）：

```powershell
cargo build --release
```

产物位于 `target\release\Pictures.exe`，`build.rs` 会将 `Pictures.ico` 及版本信息嵌入 exe。

## 运行

```powershell
# 打开图片（自动加载同目录图片列表）
.\target\release\Pictures.exe "C:\path\to\pic1.jpg"

# 打开指定目录并从第 N 张开始
.\target\release\Pictures.exe --folder "C:\path\to\pics" --index 2

# 将界面状态输出为 JSON（便于自动化/调试）
.\target\release\Pictures.exe "C:\path\to\pic1.jpg" --state-file "$env:TEMP\state.json"

# 注册 / 取消默认打开方式（仅写 HKCU）
.\target\release\Pictures.exe --register-defaults all
.\target\release\Pictures.exe --unregister-defaults all
```

### 命令行参数

```
Pictures.exe [<图片路径>] [--state-file <状态.json>] [--close-after-ms N]
Pictures.exe --folder <目录> [--index N] [--state-file <状态.json>] [--close-after-ms N]
Pictures.exe --register-defaults <扩展名逗号列表|all>
Pictures.exe --unregister-defaults <扩展名逗号列表|all>
```

## 快捷键

| 按键 | 作用 |
| --- | --- |
| `←` `→` `↑` `↓` `PageUp` `PageDown` | 上一张 / 下一张 |
| `Home` / `End` | 第一张 / 最后一张 |
| 滚轮 | 以光标为锚点缩放（光标位于胶片栏时横向滚动） |
| 左键拖拽 | 平移图像 |
| 双击 | 在适应窗口与 100% 间切换 |
| `+` / `-` | 放大 / 缩小 |
| `0` / `1` | 适应窗口 / 100% |
| `R` | 顺时针旋转 90° |
| `I` | 打开 / 关闭详情面板 |
| `E` | 打开文字面板并识别当前图片 |
| `Esc` | 关闭弹窗 / 收起面板 / 关闭窗口 |

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `src/main.rs` | 入口、命令行解析 |
| `src/app.rs` | 主窗口、工具栏、面板、设置窗口、消息循环与交互 |
| `src/render.rs` | D3D11 / D2D 渲染管线与缩放旋转平移 |
| `src/decode.rs` | WIC 解码（全图、缩略图、OCR 缩放） |
| `src/exif.rs` | EXIF 与 GPS 解析 |
| `src/ocr.rs` | WinRT OCR 后台线程 |
| `src/assoc.rs` | HKCU 文件关联与应用设置 |
| `src/util.rs` | 自然排序、路径与剪贴板等工具 |
| `build.rs` | 嵌入图标与版本资源 |
| `PLAN.md` | 详细设计、模块说明与自测记录 |
| `logo.svg` / `logo.png` / `Pictures.ico` | 图标素材 |

## 已知限制

- 未启用 Per-Monitor DPI 感知，高缩放屏幕下画面由系统整体放大
- GIF / TIFF / ICO 等多帧图像仅显示第 0 帧
- OCR 文字框按行绘制；WinRT 中文识别可能在汉字间插入空格，文本原样展示
- 导出 TXT 固定写入图片同目录同名 `.txt`（会覆盖已有文件）
- 无文件打开对话框，请通过命令行参数或文件关联打开图片
