# Pictures

原生 Windows 高性能图片阅读器，纯 Rust + Win32 + Direct3D 11 / Direct2D 实现，深色界面全部由 Direct2D / DirectWrite 自绘，不使用 WebView2 / Electron / Qt 等重量级框架。

## 功能

- **深色自绘界面**：无边框圆角窗口与自绘标题栏（「叠景」矢量 LOGO、文件名、默认查看器徽章、路径面包屑、最小化 / 最大化 / 关闭）；画布顶部悬浮胶囊工具栏、左右翻页箭头、左下状态胶囊、OCR 状态胶囊、底部胶片栏、右侧可拖拽调宽的面板、窗口内模态设置弹窗与底部 toast；按钮均带悬停 / 按下 / 激活三态；已启用 Per-Monitor V2 DPI 感知
- **图片浏览**：打开单张图片时自动扫描所在目录，按自然排序（`pic1 → pic2 → pic10`）切换；底部胶片栏显示前 200 张缩略图
- **格式支持**：JPG / JPEG / PNG / BMP / GIF / WebP / TIF / TIFF / ICO；若系统已安装对应 WIC 编解码器，还支持 HEIC / HEIF / AVIF
- **缩放与变换**：滚轮以光标为锚点缩放（5% ~ 3200%），拖拽平移，双击在适应窗口 / 100% 间切换，顺时针旋转 90°
- **详情面板**：基本信息、存储位置、EXIF（相机、镜头、光圈、快门、ISO、焦距、拍摄时间）、GPS 坐标；支持复制完整路径、打开所在文件夹、复制经纬度、在地图中查看；面板文本可拖选 / 双击选词并 `Ctrl+C` 复制
- **文字识别**：基于 WinRT `Windows.Media.Ocr` 的中英文 OCR（超过引擎尺寸上限的大图自动等比缩小后识别），自动移除中文汉字 / 标点之间多余的空格；支持在图上绘制识别文字框、直接在图片上拖选识别文字（选区随缩放 / 旋转 / 平移变换）、双击选词并 `Ctrl+C` 复制；右侧「文字」页提供自动识别与文字框开关、复制全部、导出 TXT、重新识别
- **设置弹窗**：默认图片查看器（关联扩展名复选框、全选 / 清空、设为默认并打开系统「默认应用」设置）、OCR 文字识别（自动识别、文字框开关）、快捷键一览；面板宽度与页签持久化到 `HKCU\Software\Pictures`
- **设为默认图片查看器**：按扩展名写入 HKCU 文件关联，无需管理员权限（亦可命令行 `--register-defaults` / `--unregister-defaults`）

## 技术栈

- Rust 2021 + [`windows`](https://crates.io/crates/windows) 0.58
- Win32 无边框窗口（自绘标题栏、DWM 深色与圆角、Per-Monitor V2 DPI）
- Direct3D 11 + DXGI Flip Sequential 交换链 + Direct2D + DirectWrite（全部界面 chrome、矢量图标与文本排版自绘）
- WIC 解码、WinRT OCR、`kamadak-exif` 解析 EXIF、`serde_json` 输出状态文件

## 构建

需要 Windows 10/11 与 MSVC 工具链（`rustup default stable-msvc`）：

```powershell
cargo build --release
```

产物位于 `target\release\Pictures.exe`，`build.rs` 会将 `Pictures.ico` 及版本信息嵌入 exe。

### 构建安装包

需额外安装 NSIS 3（`makensis` 在 PATH 中或默认安装目录）：

```powershell
powershell -ExecutionPolicy Bypass -File .\build_installer.ps1
```

脚本编译 release 版本并按 `Cargo.toml` 版本号生成 `dist\Pictures-Setup-<版本>.exe`。安装程序按当前用户安装到 `%LOCALAPPDATA%\Programs\Pictures`，无需管理员权限，可选在安装时注册默认图片查看器关联。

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
| `Ctrl+C` | 复制已选中的文字（面板文本或图片 OCR 文字选区） |
| `Esc` | 关闭设置弹窗 / 收起侧栏 / 关闭窗口 |

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `src/main.rs` | 入口、命令行解析 |
| `src/app.rs` | 主窗口与自绘界面（标题栏、悬浮工具栏、胶片栏、详情 / 文字面板、设置弹窗、toast）、消息循环与交互 |
| `src/render.rs` | D3D11 / D2D 渲染管线、绘制原语与矢量图标、缩放旋转平移与文本排版 / 选区高亮 |
| `src/decode.rs` | WIC 解码（全图、缩略图、OCR 缩放） |
| `src/exif.rs` | EXIF 与 GPS 解析 |
| `src/ocr.rs` | WinRT OCR 后台线程与中文字符间空格清理 |
| `src/assoc.rs` | HKCU 文件关联与应用设置 |
| `src/util.rs` | 自然排序、路径与剪贴板等工具 |
| `build.rs` | 嵌入图标与版本资源 |
| `build_installer.ps1` | 一键构建 release 并调用 NSIS 生成安装包 |
| `installer/Pictures.nsi` | NSIS 安装 / 卸载脚本 |
| `PLAN.md` | 详细设计、模块说明与自测记录 |
| `logo.svg` / `logo.png` / `Pictures.ico` | 图标素材 |

## 已知限制

- 「批量识别」按钮目前仅弹出提示，实际只识别当前图片
- OCR 文字框按行绘制（每行一个包围框，非逐词 / 逐字符）
- GIF / TIFF / ICO 等多帧图像仅显示第 0 帧
- 缩略图仅对前 200 张生成并缓存
- 导出 TXT 固定写入图片同目录同名 `.txt`（会覆盖已有文件）
- 无文件打开对话框，请通过命令行参数或文件关联打开图片
- 工具栏按钮悬停提示（tooltip）尚未实现
