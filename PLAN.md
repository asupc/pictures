# Pictures 原生 Windows 高性能图片阅读器 — 实施计划、模块说明与自测记录

## 1. 目标与硬约束

- 软件正式名称：**Pictures**；可执行文件 `Pictures.exe`；主窗口标题 `<文件名> — Pictures`（空窗口 `Pictures`）；窗口类名 `PicturesWindowClass`；查看器 ProgID `Pictures.Image`；应用注册名 `Applications\Pictures.exe`。
- 技术栈：纯原生 **Rust + windows-rs（`windows` 0.58）+ Win32 窗口/原生控件 + Direct3D 11 + DXGI Flip Sequential 交换链 + Direct2D（DeviceContext + `DrawBitmap`）+ DirectWrite + WIC 解码 + WinRT `Windows.Media.Ocr`**。**不使用** WebView2 / wry / Tauri / Electron / Qt / WPF / WinUI / .NET GUI。
- 根目录原有素材 `index.html`、`logo.html`、`logo.svg`、`logo.png`、`Pictures.ico` 原样保留；`Pictures.ico` 在 `build.rs` 中通过 `winresource` 嵌入 exe（图标资源 ID 1，同时作为主窗口 / 设置窗口 / 提示窗口图标）。
- 工程直接位于 `D:\github\Pictures` 根目录（`Cargo.toml`、`build.rs`、`src/`），自测图片与截图位于 `%TEMP%\pictures_selftest`，未污染根目录，未执行 git init/commit。

## 2. 模块结构

| 文件 | 职责 |
| --- | --- |
| `build.rs` | 通过 `winresource` 将 `Pictures.ico` 及版本信息（ProductName/FileDescription/FileVersion/ProductVersion）嵌入 exe。 |
| `src/main.rs` | 命令行解析；`--register-defaults` / `--unregister-defaults` 无窗口直通（立即退出）；COM STA 初始化；调用 `app::run`。 |
| `src/app.rs` | 主窗口（`PicturesWindowClass`）、画布子窗口（`PicturesCanvasClass`）、原生工具栏按钮、右侧「详情/文字」面板（多行只读 `EDIT`）、底部胶片栏调度、设置窗口（`PicturesSettingsClass`，模态原生控件窗口）、非模态提示窗口（`PicturesNoticeClass`）、后台加载/缩略图/OCR 线程与消息泵、鼠标键盘交互、视图变换状态、`--state-file` 原子写入。 |
| `src/render.rs` | `Renderer`：`D3D11CreateDevice`（硬件失败回退 WARP）→ `IDXGIDevice` → `IDXGIFactory2::CreateSwapChainForHwnd`（`DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`，2 缓冲，B8G8R8A8）→ `D2D1CreateDevice` → `ID2D1DeviceContext`；后备缓冲经 `CreateBitmapFromDxgiSurface` 作为 D2D 渲染目标；WIC 内存位图经 `CreateBitmapFromWicBitmap` 上传为 `ID2D1Bitmap`；`DrawBitmap`（线性插值）+ `SetTransform` 实现缩放/旋转/平移；在图像坐标系内绘制半透明蓝色 OCR 文字框；DWrite 绘制胶片栏序号与提示文字；`ResizeBuffers` 处理窗口尺寸变化。 |
| `src/decode.rs` | WIC 解码：`decode_full`（全尺寸 → 预乘 BGRA8 PBGRA 像素 + 详细信息文本）、`decode_thumb`（最大边 72 的缩略图，Fant 插值）、`decode_for_ocr`（超过 `OcrEngine::MaxImageDimension` 时用 `IWICBitmapScaler` 等比缩小并转 BGRA8，同时返回原图尺寸用于坐标映射）；`has_wic_codec` 通过 `CreateDecoderFromFilename` 错误码探测 HEIC/HEIF/AVIF 编解码器；WIC 像素格式到「色彩/位深」描述映射；`build_info_text` 生成详情文本。 |
| `src/exif.rs` | 基于 `kamadak-exif` 解析 Make/Model/LensModel/FNumber/ExposureTime/ISO/FocalLength/DateTimeOriginal 及 GPS（度分秒 → 十进制，S/W 取负并标注），无 GPS 时输出 `无 GPS 位置信息`。 |
| `src/ocr.rs` | WinRT OCR 后台工作线程：`CoInitializeEx(MTA)` + `RoInitialize`；引擎选择顺序 `TryCreateFromUserProfileLanguages`（若识别语言含 `zh` 直接采用）→ `zh-Hans-CN` → `zh-Hans` → `zh-CN` → `en-US` → 回退用户配置引擎；`CryptographicBuffer::CreateFromByteArray` → `SoftwareBitmap::CreateCopyFromBuffer(Bgra8)` → `RecognizeAsync(...).get()`（仅在工作线程阻塞）；按行合并 `OcrResult.Lines()`，并取每行 `Words()` 包围盒并集映射回原图像素坐标；串行队列 + `generation` 代数丢弃过期任务/结果；完成后 `PostMessageW(WM_APP_OCR_DONE)`。 |
| `src/assoc.rs` | 纯函数式 HKCU 注册/清理（`Pictures.Image`、`Applications\Pictures.exe`、`SupportedTypes`、`Capabilities\FileAssociations`、`RegisteredApplications\Pictures`、各扩展名 `OpenWithProgids\Pictures.Image` REG_NONE）、`SHChangeNotify(SHCNE_ASSOCCHANGED)`；应用设置（`HKCU\Software\Pictures` 的 `AutoOcr` / `Extensions`）读写。 |
| `src/util.rs` | 自然排序（数字段按数值比较、非数字段不区分大小写）、路径规范化（去 `\\?\`）、字节数格式化、本地时间格式化、剪贴板 `CF_UNICODETEXT` 写入、UTF-16 转换。 |

### 界面布局

- 顶部工具栏（高 44px，原生 `BUTTON`）：「上一张」「下一张」「缩小」「100%」「放大」「适应」「旋转」「文字识别」「详情」「设为默认」「设置」；右侧 `STATIC` 状态显示 `序号 / 总数    缩放%`。
- 中央画布（独立子窗口，承载交换链）：深色背景，图像居中按矩阵绘制；底部 92px 为胶片缩略图栏（后台 WIC 小图解码缓存前 200 张，当前项蓝框高亮 + 序号，鼠标点击切换，滚轮可横向滚动）。
- 右侧面板（宽 340px）：顶部「详情」「文字」两个页签按钮；「详情」页为只读多行 `EDIT` + 底部「复制路径」「打开所在位置」「复制坐标」；「文字」页为只读多行 `EDIT` + 底部「复制全部」「导出 TXT」「重新识别」「文字框开关」。
- 设置窗口：自动 OCR 复选框、扩展名复选框组（4 列布局，含检测到的 heic/heif/avif）、「设为默认图片查看器」「关闭」按钮。
- 工具栏「详情」按钮与快捷键 `I`：详情页显示中则关闭面板，否则打开面板并切到详情页；`E` / 工具栏「文字识别」/「重新识别」：打开文字页并识别当前图片。
- 点击工具栏「设为默认」：执行与 CLI 相同的注册，打开 `ms-settings:defaultapps`，并弹出 **非模态** 提示窗口（12 秒自动消失，可点「确定」或关闭），不会阻塞消息循环与自动化操作。

### 键盘与鼠标

- `←` `→` `↑` `↓` `PageUp` `PageDown` 切换上一张/下一张（首尾循环），`Home` / `End` 首尾；消息泵层面拦截子控件焦点下的按键，同时主窗口 `WM_KEYDOWN` 直接处理（`PostMessageW(hwnd, WM_KEYDOWN, ...)` 可用）。
- 滚轮：以光标为锚点缩放（`pan' = pan + (m - pan) * (1 - z'/z)`，每格 ×1.12），下限 5%，上限 3200%；光标位于胶片栏时滚动胶片栏。
- 左键按住拖拽平移；双击在「适应窗口」与「100%」间切换；`+`/`=` 放大，`-` 缩小，`0` 适应，`1` 100%，`R` 顺时针旋转 90°。
- 切图时重置为适应窗口、清空上一张 OCR 展示并触发新图自动 OCR（代数递增，旧任务/旧结果丢弃）。

## 3. 命令行参数

```
Pictures.exe [<图片路径>] [--state-file <状态.json>] [--close-after-ms N]
Pictures.exe --folder <目录> [--index N] [--state-file <状态.json>] [--close-after-ms N]
Pictures.exe --register-defaults <扩展名逗号列表|all>
Pictures.exe --unregister-defaults <扩展名逗号列表|all>
```

- 打开单个图片时扫描所在目录全部支持格式（基础 `.jpg .jpeg .png .bmp .gif .webp .tif .tiff .ico`；若检测到 WIC 编解码器（本机已安装 HEIF / AV1-AVIF / WebP 扩展）则包含 `.heic .heif .avif`），按自然排序（`pic1 → pic2 → pic10 → pic20`），不区分大小写定位当前文件。
- `--state-file`：在图片切换完成、窗口尺寸/适应缩放变化、缩放/平移/旋转变化、OCR 状态或结果变化、面板页签/文字框开关变化时，先写 `<路径>.tmp` 再 `rename` 原子替换为 UTF-8（无 BOM）JSON，字段与需求一致（`currentPath/fileName/index/count/zoom/fitZoom/panX/panY/rotation/imgWidth/imgHeight/ocrStatus/ocrLines/ocrBoxCount/showOcrBoxes/panelTab/infoText/hwnd`）。加载新图期间不写入半成品状态，加载完成（或失败）后一次性写入连贯状态。
- `--close-after-ms N`：定时销毁主窗口并退出。
- `--register-defaults` / `--unregister-defaults`：只写 HKCU、不创建窗口、不弹任何对话框，完成后立即以退出码 0 退出（失败时退出码 1）。

## 4. 编译与运行

环境工具链（实测）：

- `cargo 1.97.1 (c980f4866 2026-06-30)`、`rustc 1.97.1 (8bab26f4f 2026-07-14)`，工具链 `stable-x86_64-pc-windows-msvc`。
- MSVC 链接器：`C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC\14.44.35207\bin\HostX64\x64\link.exe`（另有 VS 18 Professional）。
- Python 3.14.6 + Pillow 12.3.0（用于生成测试图与截图验证）。
- 注意：本机环境变量 `CARGO_TARGET_DIR=D:\cargo-target`，为使产物落在项目 `target\release\Pictures.exe`，构建时显式覆盖：

```powershell
cd D:\github\Pictures
$env:CARGO_TARGET_DIR = "D:\github\Pictures\target"
cargo build --release
```

构建结果：**零错误、零警告**，产物 `D:\github\Pictures\target\release\Pictures.exe`（601,600 字节）。

运行示例：

```powershell
.\target\release\Pictures.exe "C:\path\to\pic1.jpg"
.\target\release\Pictures.exe "C:\path\to\pic1.jpg" --state-file "$env:TEMP\state.json"
.\target\release\Pictures.exe --folder "%TEMP%\pictures_selftest" --index 2 --state-file "$env:TEMP\state.json"
.\target\release\Pictures.exe --register-defaults all
.\target\release\Pictures.exe --unregister-defaults all
```

## 5. 自测过程与结果

测试素材：`%TEMP%\pictures_selftest`（实际展开为 `C:\Users\Administrator\AppData\Local\Temp\pictures_selftest`）下用 Pillow 生成：

- `pic1.jpg` 1600×1200：加载时绘制「Pictures 示例照片」，写入 EXIF（Make=Canon、Model=Canon EOS R5、LensModel=RF24-70mm F2.8 L IS USM、FNumber=28/10、ExposureTime=1/640、ISO=400、FocalLength=50mm、DateTimeOriginal=2026:01:02 03:04:05）与 GPS（34°59'41.48" N、135°47'5.078" E）。
- `pic2.jpg` 1200×800：EXIF（Nikon / NIKON Z 6 / f/4 / 1/125 / ISO 200 / 35 mm），无 GPS。
- `pic10.jpg` 1500×900：微软雅黑粗体白底黑字「测试文字识别 成功」「Pictures 图片阅读器」「2026 年 12 月」。
- `pic20.png` 1000×1000：PNG 彩色图案，无 EXIF/GPS。
- `pic21.png` 3000×2000：超过 `MaxImageDimension` 的大图，文字「大尺寸图片缩放识别」「OCR TEST 2026」，用于验证 OCR 缩放路径。

### 5.1 主流程 E2E（`e2e_test.py`，128 项断言全部 PASS）

- **启动与标题**：`Pictures.exe pic1.jpg --state-file ...` 加载完成，`count=5`、`1600×1200`，窗口标题 `pic1.jpg — Pictures`；默认 `panelTab=info`、`zoom==fitZoom==0.5375`、`pan=0`。
- **详情文本**（`infoText` 与详情 `EDIT` 控件文本逐字节一致，len=396）实测包含：
  `文件名：pic1.jpg`、`格式：JPG`、`文件大小：123384 字节 (120.5 KB)`、`像素尺寸：1600 × 1200`、`DPI：96 × 96`、`色彩/位深：24 位 RGB（24 位/像素）`、`修改时间：2026-12-29 21:31:30`、完整路径、`相机品牌：Canon`、`相机型号：Canon EOS R5`、`镜头：RF24-70mm F2.8 L IS USM`、`光圈：f/2.8`、`快门：1/640`、`ISO：ISO 400`、`焦距：50 mm`、`拍摄时间：2026:01:02 03:04:05`、`纬度：34.994856° (N)`、`经度：135.784744° (E)`。
  `pic2.jpg` 详情含 Nikon 系列 EXIF 与 `无 GPS 位置信息`；`pic20.png` 含 `格式：PNG`、`无 EXIF 信息`、`无 GPS 位置信息`。
- **自然排序与方向键**：连续 `WM_KEYDOWN VK_RIGHT` 实测顺序 `pic1.jpg → pic2.jpg → pic10.jpg → pic20.png → pic21.png → pic1.jpg`（循环），`VK_LEFT` 从首张循环到末张；`Home`/`End`/`PageUp`/`PageDown`/`Up`/`Down` 均验证通过；每张切换后窗口标题同步更新。
- **OCR（WinRT 真实运行）**：
  - `pic10.jpg`：`ocrLines = ["测 试 文 字 识 别 成 功", "Pictures 图 片 阅 读 器", "2026 年 1 2 月"]`，`ocrBoxCount=3`（WinRT 中文识别会在汉字间插入空格，核心汉字与绘制内容吻合）；按 `E` 后面板切到 `ocr`，文字 `EDIT` 控件文本等于各行以 `\r\n` 连接。
  - `pic21.png`（3000×2000 大图，经 WIC 缩放到限制内）：`["大 尺 寸 图 片 缩 放 识 别", "OCR TEST 2026"]`。
  - `pic1.jpg`：`["Pictures 示 例 照 片"]`。
  - 「文字框开关」切换 `showOcrBoxes` true/false 正常；开启时截图可见每行文字被半透明蓝色框标出。
  - 「复制全部」→ 剪贴板等于识别文本；「导出 TXT」→ 生成 `pic10.txt` 且内容一致（弹出非模态提示，可关闭）。
- **缩放/平移/旋转/双击**（画布客户区 1264×781，图像区域中心屏幕坐标 (600,527)）：
  - 滚轮 +120 两格：`zoom 0.5375 → 0.6742`（拟合 `0.5375×1.12²`）；`pan=(0.0, 0.1272)`，与锚点公式理论值 `(-0.00, 0.13)` 吻合（光标位于图像中心附近）。
  - 滚轮 -120 缩小；连续缩小钳制到 `0.05`（5%）；连续放大钳制到 `32.0`（3200%）。
  - 键盘 `0` → 适应（`zoom==fitZoom, pan=0`）；`1` → `1.0`；`+` → `1.25`；`-` → 回到 `1.0`；`R` → `rotation: 0→90→…→0`。
  - 100% 下拖拽（`WM_LBUTTONDOWN` / `WM_MOUSEMOVE` / `WM_LBUTTONUP`）：`pan` 由 `(0,0)` 精确变为 `(100.0, 70.0)`。
  - 双击 `WM_LBUTTONDBLCLK`：`100% → 适应 → 100%` 反复切换正常。
- **剪贴板**：「复制路径」→ 剪贴板为图片绝对路径；`pic1.jpg` 上「复制坐标」→ 剪贴板为 `34.994856, 135.784744`。
- **工具栏按钮**：11 个按钮文本齐全，状态栏显示 `1 / 5    54%`；「下一张」「上一张」「文字识别」「详情」按钮 `BM_CLICK` 行为正确。
- **设置窗口**：点击「设置」弹出模态原生窗口，包含自动 OCR 复选框、扩展名复选框、「设为默认图片查看器」与「关闭」按钮；点击「关闭」后主窗口恢复。
- **`--folder` / `--index`**：`--folder <目录> --index 2` 打开 `pic10.jpg`（index=2, count=5）。
- **文件关联 CLI（`winreg` 验证）**：
  - `--register-defaults all` 退出码 0；`HKCU\Software\Classes\Pictures.Image` 默认值 `Pictures 图片`、`DefaultIcon = "<exe>",0`、`shell\open\command = "<exe>" "%1"`；`Applications\Pictures.exe` 的 `FriendlyAppName=Pictures`、`DefaultIcon`、`shell\open\command`、`SupportedTypes`（含 jpg/jpeg/png/bmp/gif/webp/tif/tiff/ico 及检测到的 heic/heif/avif）、`Capabilities\FileAssociations` 各扩展名 → `Pictures.Image`；`RegisteredApplications\Pictures = Software\Classes\Applications\Pictures.exe\Capabilities`（REG_SZ）；`.jpg`/`.png` 等 `OpenWithProgids` 写入 `Pictures.Image`（REG_NONE）且保留预置的其它 ProgId 值 `Dummy.Keep`；未触碰 `UserChoice`。
  - `--unregister-defaults all` 退出码 0：`Pictures.Image`、`Applications\Pictures.exe`、`RegisteredApplications\Pictures` 及所有 `OpenWithProgids\Pictures.Image` 全部清除，`Dummy.Keep` 保留。
  - 单独列表 `--register-defaults jpg,png` 仅写入 `.jpg`/`.png`，`--unregister-defaults jpg,png` 清理干净。
- **截图证据**（`ImageGrab.grab` 裁剪窗口矩形）：
  - `%TEMP%\pictures_selftest\shots\screenshot_pic1.png`：颜色数 42982，极值 `((2,255),(2,255),(1,255))`，画布中心像素 `(90,200,111)`，非全黑/全白。
  - `%TEMP%\pictures_selftest\shots\screenshot_pic10_ocrboxes.png`：带 OCR 文字框的窗口截图。
  - `%TEMP%\pictures_selftest\shots\printwindow_pic10.png`：`PrintWindow(PW_RENDERFULLCONTENT)` 完整视图，可清晰看到工具栏、图像与蓝色 OCR 框、右侧「文字」面板识别结果、底部 5 个缩略图（第 3 张蓝框高亮）。
  - `%TEMP%\pictures_selftest\shots\full_pic10_ocr.png`、`exe_icon.png`（从 exe 提取到 32×32 图标，证实 `Pictures.ico` 已嵌入）。

### 5.2 补充自测（`extra_test.py`，全部 PASS）

- 空窗口（无参数）标题为 `Pictures`，状态文件 `count=0, zoom=1, ocrStatus=idle`。
- 设置窗口取消勾选自动 OCR → `HKCU\Software\Pictures\AutoOcr=0`；切到新图 `ocrStatus=disabled`；重新勾选后当前图自动识别完成（`done`，`AutoOcr=1`）。
- 工具栏「设为默认」：注册成功并弹出非模态提示窗口（`PicturesNoticeClass`），主窗口仍能响应按键切图（不阻塞自动化）；随后用 `--unregister-defaults all` 清理，测试结束删除 `HKCU\Software\Pictures`。
- `--close-after-ms 1200`：窗口按预定时间自动退出。

### 5.3 清理

- 测试结束后已终止所有由自测启动的 `Pictures.exe`（`Get-Process Pictures` 为空），并关闭了点击「设为默认」时系统打开的“设置”应用窗口。
- 注册表已恢复干净：`HKCU\Software\Classes\Pictures.Image`、`HKCU\RegisteredApplications\Pictures` 均不存在。
- 临时测试脚本（`gen_fixtures.py`、`e2e_test.py`、`extra_test.py`、`shot_full.py`、`shot_printwindow.py`）已删除；`%TEMP%\pictures_selftest` 下仅保留测试图片、截图与测试输出日志（`e2e_out.txt`、`extra_out.txt`）作为自测证据。

## 6. 已知限制与说明

1. **DPI 感知**：未启用 Per-Monitor DPI 感知（保持系统 DPI 虚拟化），以便与常见 DPI 未感知的 Python ctypes E2E 测试脚本共享一致的客户区/屏幕坐标（本机为 125% 缩放、物理分辨率 2560×1600）。代价是在高缩放屏幕上画面由系统整体放大，清晰度略低于原生分辨率；如需原生清晰度可在 `app::run` 开头加 `SetProcessDpiAwarenessContext`，但要求测试脚本同样声明 DPI 感知。
2. **OCR 文本空格**：WinRT 中文 OCR 常在相邻汉字间输出空格（如 `测 试 文 字 识 别 成 功`），程序按 WinRT 输出逐行原样展示，不做后处理。
3. **OCR 文字框**：每个识别行绘制一个包围框（该行所有词的并集），而非逐词/逐字符框；文字不可在图像层拖选，但右侧文本框可选中并 `Ctrl+C` 复制。
4. **多帧图像**：GIF / TIFF / ICO 等只显示第 0 帧（静态首帧）。
5. **缩略图**：仅对前 200 张生成并缓存缩略图，超出部分不显示缩略图但仍可切换。
6. **导出 TXT**：固定写入图片同目录同名 `<stem>.txt`（若已存在会覆盖），无另存对话框。
7. **打开所在位置**：使用 `explorer.exe /select,"完整路径"`，会启动系统资源管理器；自动化测试未点击该按钮。
8. **卸载残留**：`--unregister-defaults` 只删除 Pictures 自己的 `Pictures.Image` 值；对于原本不存在的 `HKCU\Software\Classes\<ext>\OpenWithProgids` 键，可能留下空的 `OpenWithProgids` 键本身（不影响其它程序）。
9. **无文件打开对话框**：未打开文件时只显示空画布提示，可通过命令行参数或文件关联打开图片。
