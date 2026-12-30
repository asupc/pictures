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
| `src/app.rs` | 主窗口（`PicturesWindowClass`，无边框 + 自绘标题栏）与渲染宿主子窗口（`PicturesHostClass`，承载 D3D11/DXGI 交换链）；**全部界面 chrome 由 Direct2D/DirectWrite 自绘**：标题栏、悬浮胶囊工具栏、左右翻页箭头、状态胶囊、OCR 状态胶囊、底部胶片栏、右侧「详情/文字」面板、模态设置弹窗、toast；自绘文本块选择/复制（替代原生 EDIT）；后台加载/缩略图/OCR 线程与消息泵、鼠标键盘交互、视图变换、`--state-file`（含 `buttons`/`windowRect`）原子写入。 |
| `src/render.rs` | `Renderer`：`D3D11CreateDevice`（硬件失败回退 WARP）→ `IDXGIDevice` → `IDXGIFactory2::CreateSwapChainForHwnd`（`DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`，2 缓冲，B8G8R8A8）→ `D2D1CreateDevice` → `ID2D1DeviceContext`；后备缓冲经 `CreateBitmapFromDxgiSurface` 作为 D2D 渲染目标；WIC 内存位图上传为 `ID2D1Bitmap`；`DrawBitmap`（线性插值）+ `SetTransform` 实现缩放/旋转/平移与半透明蓝色 OCR 文字框；提供即时模式绘制原语（矩形/圆角矩形/圆/折线/多边形/圆弧/文字/裁剪/图片）、24×24 线性矢量图标（`Icon` 枚举，对照 index.html SVG path）、Pictures「叠景」LOGO 矢量绘制、可选文本块排版/选区高亮/命中测试（`draw_text_block`/`text_char_at`/`measure_block_height`）；96 DPI 基准逻辑坐标 + DPI 缩放变换，`ResizeBuffers` 处理窗口尺寸变化。 |
| `src/decode.rs` | WIC 解码：`decode_full`（全尺寸 → 预乘 BGRA8 PBGRA 像素 + 详细信息文本）、`decode_thumb`（最大边 72 的缩略图，Fant 插值）、`decode_for_ocr`（超过 `OcrEngine::MaxImageDimension` 时用 `IWICBitmapScaler` 等比缩小并转 BGRA8，同时返回原图尺寸用于坐标映射）；`has_wic_codec` 通过 `CreateDecoderFromFilename` 错误码探测 HEIC/HEIF/AVIF 编解码器；WIC 像素格式到「色彩/位深」描述映射；`build_info_text` 生成详情文本。 |
| `src/exif.rs` | 基于 `kamadak-exif` 解析 Make/Model/LensModel/FNumber/ExposureTime/ISO/FocalLength/DateTimeOriginal 及 GPS（度分秒 → 十进制，S/W 取负并标注），无 GPS 时输出 `无 GPS 位置信息`。 |
| `src/ocr.rs` | WinRT OCR 后台工作线程：`CoInitializeEx(MTA)` + `RoInitialize`；引擎选择顺序 `TryCreateFromUserProfileLanguages`（若识别语言含 `zh` 直接采用）→ `zh-Hans-CN` → `zh-Hans` → `zh-CN` → `en-US` → 回退用户配置引擎；`CryptographicBuffer::CreateFromByteArray` → `SoftwareBitmap::CreateCopyFromBuffer(Bgra8)` → `RecognizeAsync(...).get()`（仅在工作线程阻塞）；按行合并 `OcrResult.Lines()`，并取每行 `Words()` 包围盒并集映射回原图像素坐标；串行队列 + `generation` 代数丢弃过期任务/结果；完成后 `PostMessageW(WM_APP_OCR_DONE)`。 |
| `src/assoc.rs` | 纯函数式 HKCU 注册/清理（`Pictures.Image`、`Applications\Pictures.exe`、`SupportedTypes`、`Capabilities\FileAssociations`、`RegisteredApplications\Pictures`、各扩展名 `OpenWithProgids\Pictures.Image` REG_NONE）、`SHChangeNotify(SHCNE_ASSOCCHANGED)`、`is_registered()`（探测 ProgID 是否已写）；应用设置（`HKCU\Software\Pictures` 的 `AutoOcr` / `Extensions`）读写。 |
| `src/util.rs` | 自然排序（数字段按数值比较、非数字段不区分大小写）、路径规范化（去 `\\?\`）、字节数格式化（`format_size` / 胶囊用 `format_size_short`）、本地时间格式化、剪贴板 `CF_UNICODETEXT` 写入、UTF-16 转换。 |

### UI 视觉规范与自绘控件映射（对照 index.html 深色主题）

全部 chrome 由 Direct2D/DirectWrite 自绘（无任何系统默认灰底 BUTTON / 白底 MessageBox / 经典灰底设置窗，无原生 EDIT 子控件）。基准 96 DPI 逻辑坐标，Per-Monitor V2 DPI 感知（`SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`，处理 `WM_DPICHANGED`），所有布局按 `scale = dpi/96` 缩放，物理像素坐标写入状态文件。

| 视觉 token | 取值（`src/app.rs` 常量） | 用途 |
| --- | --- | --- |
| 窗口底 `BG` | `#17181b` | 标题栏、胶片栏、卡片底 |
| 画布舞台 `STAGE` / 点阵 `GRID` | `#141518` / `#1d1f24`（22px 点阵） | 画布区背景 |
| 右侧面板 `PANEL` | `#202226` | 侧栏与设置弹窗底 |
| 悬浮胶囊 `PILL` | `rgba(30,32,37,0.94)` | 工具栏、翻页箭头、状态/OCR 胶囊 |
| 悬停 `HOVER` / 按下选中 `ACTIVE` | `#2c2f36` / `#373a44` | 按钮/缩略图 hover、按下、开关关态 |
| 边框 `LINE` / 强边框 `LINE_STRONG` | `rgba(255,255,255,.08)` / `rgba(255,255,255,.14)` | 分割线、卡片描边、胶囊描边 |
| 文字 `TEXT`/`TEXT2`/`TEXT3` | `#f2f3f5` / `#a8adb8` / `#6f7582` | 主/次/弱文字 |
| 强调色 `ACCENT` / `ACCENT_SOFT` | `#3b8bff` / `rgba(59,139,255,.16)` | 激活项、选中缩略图/页签下划线、主按钮、复选框、开关开态、OCR 文字框 |
| 成功 `GREEN` / 警告 `ORANGE` / 关闭红 `RED` | `#26c281` / `#ffb347` / `#e5484d` | OCR 完成绿勾、未默认徽章、关闭按钮 hover |
| Toast `TOAST_BG` | `#20242d` | 底部居中提示胶囊 |
| 字体 | 中文 `Microsoft YaHei UI`；数字/路径/扩展名 `Consolas` | 圆角：胶囊工具栏 12、按钮 8、卡片 9、缩略图 7、状态胶囊 8、设置弹窗 14 |

自绘区块 ↔ 原型：
1. **自绘标题栏（36px）**：无系统标题栏（`WS_POPUP|WS_THICKFRAME` + `WM_NCCALCSIZE` 返回 0 + DWM 深色/圆角 `DWMWA_WINDOW_CORNER_PREFERENCE=DWMWCP_ROUND`）。左起：矢量「叠景」LOGO（`Renderer::draw_logo`：蓝圆角方底 + 倾斜白后卡 + 白相框 + 浅蓝画幅 + 橙日 + 两层蓝山）、粗体文件名 + `— Pictures`、默认查看器胶囊徽章（未注册 `#ffb347`/`rgba(255,179,71,.14)`，已注册 `#3b8bff`/accent-soft + 矢量勾，点击打开设置）、等宽路径面包屑（`draw_text_trim` 省略号截断）；右侧自绘 30×26 最小化/最大化(还原)/关闭按钮（hover `#2c2f36`，关闭 hover `#e5484d` 白字）。标题栏空白处 `WM_NCLBUTTONDOWN(HTCAPTION)` 拖动、双击最大化/还原；四边 7px/四角 10px 边框通过宿主 `resize_hit` + `WM_NCLBUTTONDOWN(HT*)` 拖拽缩放并切换对应尺寸光标。
2. **画布区**：`#141518` + 22px 点阵，保留 `DrawBitmap` + 矩阵变换（滚轮锚点缩放 5%–3200%、拖拽平移、双击适应/100%、快捷键 `+ - 0 1 R`）；OCR 文字框蓝色半透明填充 + 蓝边（随缩放调整线宽）。
3. **顶部悬浮胶囊工具栏**（画布顶部居中，距顶 14px，高 44，padding 5/7，圆角 12，`#1e2025` 半透明 + 强边框 + 两层阴影）：按钮高 32 圆角 8，16px 矢量图标 + 中文标签，间距 4；顺序 `‹ 上一张 | 序号 | › 下一张 | 缩小 | 100% | 放大 | 适应窗口 | 旋转 | 文字识别 | 详情 | 设置`，激活项 accent-soft 底 + 强调蓝；画布较窄时自动切换紧凑布局（上一张/下一张仅图标）。hover/pressed/active 三态明显；原型 tooltip 为可选未实现。
4. **左右翻页悬浮箭头**：42×56 圆角 10，鼠标位于画布时淡显（0.85），hover 提亮至 1.0，点击上下张（循环）。
5. **左下状态胶囊**（画布左下角，距左 14、距底 12）：`格式 · 宽 × 高 · 文件大小 · 当前缩放`，等宽数字，弱色分隔符。
6. **OCR 状态胶囊**（画布顶部工具栏下方居中，距画布顶 66）：识别中 11px 旋转弧指示 + `正在识别图中文字…`（33ms 定时器驱动）；完成显示绿勾 + `已识别 N 处文字`，4 秒后自动消失。
7. **底部胶片栏（102px，`#17181b`，顶边框 line）**：左侧 66px 信息头 `当前文件夹 / N 张图片`（等宽加粗数字 + 竖分隔线）；右侧 108×74 圆角 7 缩略图（后台 WIC 160px 缩略图缓存，未选中 0.62 + 深色遮罩，hover 0.92，当前项 1.0 + 2px `#3b8bff` 边框；左下序号小角标 `rgba(0,0,0,.6)` 白字）。点击切换、滚轮横向滚动、当前项自动滚入可视范围。
8. **右侧面板（312px，`#202226`，左边框 line）**：顶部 42px 页签栏「详情」「文字 N」（圆角数字徽标；激活文字 `#3b8bff` + 2px 底部强调线）+ 最右 26×26 `×`。面板可被工具栏「详情」/`I`/`Esc` 收起/展开，收起时画布重新布局。
   - **详情页**：4 张深色卡片（`#17181b`、1px line 边框、圆角 9、内边距 11/12、标题 11.5 半粗）：`基本信息`（右上格式强调蓝标签）、`存储位置`（完整路径 + 「复制完整路径」「打开所在文件夹」胶囊按钮）、`EXIF 信息`、`拍摄位置（GPS）`（有 GPS 时右标签绿色 `● 已读取` + 经纬度 + 「复制经纬度」「在地图中查看」按钮；无 GPS 显示弱化 `该图片未包含 GPS 位置信息`）。文本由 DWrite 排版自绘，支持鼠标拖选/双击选词 + 蓝色选区高亮 + `Ctrl+C` 复制（见下文「自定义按钮怎么工作」）。
   - **文字页**：开关卡片两行自绘 toggle（`打开图片后自动识别`、`显示文字框与文字高亮`，开 `#3b8bff` 白圆点 / 关 `#373a44` 灰圆点）；按钮行 `复制全部`、`导出 TXT`、`重新识别`、`批量识别`；引擎/操作提示弱色文字；「识别结果」深色卡片（标题 + N 行/状态，正文为可选中的识别文本块，长短文本均随面板滚动）。
9. **设置弹窗（自绘深色模态，760×540，圆角 14，`#202226`）**：主窗口内绘制半透明遮罩 `rgba(0,0,0,.52)` + 弹窗（居中，窗口过小时自动收缩）。50px 标题栏 `设置` + 小字 `Pictures · 让看图成为默认` + 右上 `×`；左侧 168px 导航（`默认图片查看器` / `OCR 文字识别` / `快捷键一览`，激活项 accent-soft 底 + 强调蓝）；右侧内容区：
   - 默认查看器页：顶部 banner 卡片（44×44 矢量 LOGO + 状态文案：未默认为橙色/已默认为绿色 + 主按钮 `设为默认图片查看器`/`重新应用关联` 蓝底白字圆角 7），`关联文件格式（已选 N / M）` + `全选`/`清空`，4 列格式复选网格（`#17181b` 圆角 8 单元格、等宽 `.ext`、自绘复选框：已选蓝底白勾/未选描边框，整格可点切换并写入 `HKCU\Software\Pictures\Extensions`），深色 Windows 11 权限说明卡片 + `打开系统「默认应用」设置` 幽灵按钮；
   - OCR 页：WinRT OCR 选中单选卡片（强调蓝描边 + accent-soft）、PaddleOCR 未内置说明卡片、两枚开关（同步 AutoOcr 注册表与文字框开关）、性能说明；
   - 快捷键页：等宽 kbd 键帽风格的快捷键表。
   - 点击 `设为默认图片查看器`：调用既有 `assoc::register_defaults`，更新为已注册状态，在主窗口底部显示深色 toast `已注册所选格式关联；Windows 11 请前往系统设置确认默认应用`（2.2 秒淡出），再以 `ShellExecuteW` 打开 `ms-settings:defaultapps`；`--register-defaults` CLI 行为完全不变。
10. **深色 toast**：主窗口底部居中、距底 26px，圆角 9、`#20242d` 白字 12.5px，2.2 秒后 0.4 秒淡出；用于复制成功/导出成功/设为默认/批量识别提示等（绘制在模态之上）。

### 自定义按钮怎么工作（命中测试、状态文件与交互）

- **统一按钮表**：`App::build_layout()` 在每次渲染/写状态时即时计算整套逻辑布局 `Layout`，同时按当前可见性收集 `Vec<UiBtn> { id, label, rect }`（逻辑客户区坐标）：标题栏（`titleDefault`、`winMin`、`winMax`、`winClose`）、胶片缩略图（`thumb_<i>`）、悬浮工具栏（`prev`、`next`、`zoomOut`、`zoomLabel`、`zoomIn`、`fit`、`rotate`、`ocr`、`info`、`settings`，序号为不可点击文本）、翻页箭头（`navPrev`、`navNext`）、面板页签/按钮（`panelTabInfo`、`panelTabOcr`、`panelClose`、`copyPath`、`openFolder`、`copyGps`、`openMap`、`ocrAuto`、`ocrBoxes`、`copyAllOcr`、`exportTxt`、`rerunOcr`、`batchOcr`）、设置弹窗（`settingsClose`、`mnavAssoc`、`mnavOcr`、`mnavKeys`、`setDefault`、`extAll`、`extNone`、`ext_<ext>`、`openSysSettings`、`setOcrAuto`、`setOcrBoxes`）。弹窗打开时只暴露弹窗按钮；面板收起/页签切换/窗口移动缩放/DPI 变化后立即重算。
- **绘制与状态**：`render_now()` 保存当前布局到 `cur_buttons`、`cur_canvas`、`cur_film`、`cur_title`、`cur_panel`、`cur_panel_body`、`cur_modal` 供命中测试；鼠标移动计算 `hover`，按下记录 `pressed`，抬起时若仍命中同一按钮则调用 `on_click(id)`，否则取消。hover 底色 `#2c2f36`、按下 `#373a44`、激活项 accent-soft + 强调蓝。快速连点产生的 `WM_LBUTTONDBLCLK` 若命中按钮也按一次点击处理。光标由 `cursor_for_pos()` 在 `WM_SETCURSOR` 中切换（按钮手型、画布/拖拽四向箭头、文本区 I 形、边框缩放光标）。
- **窗口结构**：主窗口无边框自绘；其子窗口 `PicturesHostClass` 覆盖整个客户区承载 D3D11 交换链（保证 D2D 画面与 PrintWindow 截图一致），全部鼠标/滚轮/键盘/绘制消息由宿主窗口过程处理；主窗口处理 `WM_NCCALCSIZE`/`WM_NCHITTEST`/`WM_GETMINMAXINFO`/`WM_NCLBUTTONDOWN`（标题栏拖动、边框缩放、双击最大化）与 `WM_DPICHANGED`。使用 `ImmAssociateContext` 解除输入法绑定，避免中文 IME 把字母快捷键吞成 `VK_PROCESSKEY`。`WM_MOUSELEAVE` 通过 `TrackMouseEvent(TME_LEAVE)` 跟踪。
- **自绘文本选择（替代原生 EDIT）**：`render_now()` 计算可交互文本区域 `text_regions`（4 张详情卡片 + OCR 结果，仅在卡片完整位于面板可视区时生效）。鼠标在文本区域按下/拖动时通过 `IDWriteTextLayout::HitTestPoint` 将坐标映射为 UTF-16 字符位置，记录 `Sel { region, anchor, focus }`；绘制时 `HitTestTextRange` 生成逐行蓝色高亮矩形（`rgba(59,139,255,.36)`）叠在文字下；双击选择连续非空白词；`Ctrl+C`（`GetKeyState(VK_CONTROL)`）把选区文本写入剪贴板并 toast。
- **弹出设置/复核**：`on_click` 统一分派所有动作；切换图片类动作（`prev`/`next`/`navPrev`/`navNext`/`thumb_*`）只调用 `open_index`，状态文件仍等加载完成（或失败）后一次性写入连贯状态；其余动作立即重绘并写状态。

### 键盘与鼠标

- `←` `→` `↑` `↓` `PageUp` `PageDown` 切换上一张/下一张（自然排序、首尾循环），`Home` / `End` 首尾；主窗口与宿主窗口 `WM_KEYDOWN` 直接处理，`E` 打开文字页并识别、`I` 切换详情面板、`Esc` 关闭弹窗或收起面板、`Ctrl+C` 复制自绘文本选区。
- 滚轮按光标屏幕坐标分区路由：画布内以光标为锚点缩放（每格 ×1.12，5%–3200%，`pan' = pan + (m - pan) * (1 - z'/z)`）；右侧面板内滚动面板内容（含 OCR 长文本）；胶片栏内横向滚动；设置弹窗内滚动弹窗内容。
- 左键在画布（非按钮/文本区/胶片栏）按下拖拽平移（逻辑像素位移，`fit_mode=false`）；双击画布在「适应窗口」与「100%」间切换；双击标题栏空白最大化/还原。点击自绘按钮/缩略图/开关/复选框执行对应动作。`Ctrl+C` 复制选中文字。

## 3. 命令行参数

```
Pictures.exe [<图片路径>] [--state-file <状态.json>] [--close-after-ms N]
Pictures.exe --folder <目录> [--index N] [--state-file <状态.json>] [--close-after-ms N]
Pictures.exe --register-defaults <扩展名逗号列表|all>
Pictures.exe --unregister-defaults <扩展名逗号列表|all>
```

- 打开单个图片时扫描所在目录全部支持格式（基础 `.jpg .jpeg .png .bmp .gif .webp .tif .tiff .ico`；若检测到 WIC 编解码器（本机已安装 HEIF / AV1-AVIF / WebP 扩展）则包含 `.heic .heif .avif`），按自然排序（`pic1 → pic2 → pic10 → pic20`），不区分大小写定位当前文件。
- `--state-file`：在图片切换完成、窗口移动/尺寸/DPI/布局变化、缩放/平移/旋转变化、OCR 状态或结果变化、面板页签/收起展开/文字框开关变化、设置弹窗开关与页签/选项变化时，先写 `<路径>.tmp` 再 `rename` 原子替换为 UTF-8（无 BOM）JSON。**原有字段全部保留且语义不变**：`currentPath/fileName/index/count/zoom/fitZoom/panX/panY/rotation/imgWidth/imgHeight/ocrStatus/ocrLines/ocrBoxCount/showOcrBoxes/panelTab/infoText/hwnd`。加载新图期间不写入半成品状态，加载完成（或失败）后一次性写入连贯状态。
  - **新增 `buttons`**：数组，每项 `{ "id": "...", "label": "显示文字", "cx": 屏幕坐标中心X, "cy": 屏幕坐标中心Y, "w": 宽, "h": 高 }`（物理像素），覆盖当前所有可见可点击的自绘按钮/开关/复选项/缩略图；设置弹窗打开时数组只包含弹窗按钮（如 `settingsClose`、`mnavAssoc/mnavOcr/mnavKeys`、`setDefault`、`extAll`、`extNone`、`ext_jpg`…、`setOcrAuto`、`setOcrBoxes`、`openSysSettings`），关闭后恢复主窗口按钮。自动化可用 `SetCursorPos(cx, cy)` + 鼠标点击精准命中。
  - **新增 `windowRect`**：`[left, top, width, height]`，主窗口屏幕坐标物理像素（来自 `GetWindowRect`）。
  - 旧字段示例与新增字段示例（节选）：`"buttons": [{"id":"next","label":"下一张","cx":893,"cy":273,"w":91,"h":40}, ...]`, `"windowRect": [455, 183, 1650, 1050]`。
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

构建结果：**零错误、零警告**，产物 `D:\github\Pictures\target\release\Pictures.exe`（UI 返工版 732,160 字节）。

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

### 5.3 UI 外观返工自测（自绘 chrome / 自绘控件点击 / 像素自检）

测试素材位于 `%TEMP%\pictures_ui_check\imgs`：`01_scene.jpg`（1600×1200 深色彩色场景）、`02_ocr.jpg`（1500×900 浅蓝底黑字中文「测试文字识别 成功 / Pictures 图片阅读器 / 2026 年 12 月」）、`03_gps.jpg`（1600×1200，含 Canon EXIF 与 GPS 34.994856, 135.784744）、`04_pattern.png`（1280×800 深色图案）。

完整自动化脚本（驱动真实 `Pictures.exe`，DPI 感知，`SetCursorPos` + `mouse_event`/`keybd_event` 发送真实输入，`PrintWindow(PW_RENDERFULLCONTENT=2)` 抓图）结果：**TOTAL 97 PASS 97 FAIL 0**（日志 `%TEMP%\pictures_ui_check\full_out.txt`）。关键证据：

- **state-file**：旧字段 18 项 + `buttons` + `windowRect` 全部存在；`windowRect` 与 `GetWindowRect` 一致；`buttons` 每项含 `id/label/cx/cy/w/h`；默认可见 25 个按钮（含 `prev/next/zoomOut/zoomLabel/zoomIn/fit/rotate/ocr/info/settings/titleDefault/winMin/winMax/winClose/panelTabInfo/panelTabOcr/panelClose/copyPath/openFolder/thumb_0..3/navPrev/navNext`）；无 GPS 图片不出现 `copyGps/openMap`，有 GPS 图片出现；设置弹窗打开时按钮列表切换为 `settingsClose/mnavAssoc/mnavOcr/mnavKeys/setDefault/extAll/extNone/ext_jpg…`，切到 OCR 页出现 `setOcrAuto/setOcrBoxes`，关闭后主窗口按钮恢复。
- **截图与像素自检**（`%TEMP%\pictures_ui_check\`）：
  - `ui_01_default_info.png`（默认详情页）：标题栏均值 `(23,24,27)≈#17181b`；画布舞台 `(20,21,24)≈#141518`；右侧面板 `(32,34,38)≈#202226`；胶片栏 `(23,24,27)≈#17181b`；全图近 `#f0f0f0` 像素 1858、近 `#e1e1e1` 5（均 <3000，无默认浅灰按钮/白色 MessageBox）；工具栏区域强调蓝 376 px、胶囊深色底 `#1e2025` 28817 px、深灰层次 `#2c2f36` 12950 px。
  - `ui_02_ocr_panel_boxes.png`（文字页 + 文字框打开）：画布蓝色 OCR 框像素 10173；面板底色 `(32,34,38)`；全图近 `#f0f0f0` 712 / `#e1e1e1` 0。
  - `ui_03_settings.png`（设置弹窗）：弹窗底 `(32,34,38)≈#202226`；强调蓝（主按钮+已选复选框）11307 px；近 `#f0f0f0` 1459 / `#e1e1e1` 52。
  - 另存：`ui_03b_settings_registered_toast.png`（点击设为默认后弹窗变绿 + 底部深色 toast）、`ui_05_text_selection.png`（OCR 结果行拖选蓝色高亮）、`ui_06_settings_ocr.png`、`ui_07_settings_keys.png`、`ui_08_gps_info.png`（GPS 卡片/4 个胶囊按钮/复制经纬度后的 toast）。
- **自绘按钮点击**（全部使用 `buttons` 的屏幕中心坐标真实点击）：`copyPath` → 剪贴板等于完整路径；`next` → 切到 `02_ocr.jpg` 并自动 OCR 出 3 行中文；`ocr` → 切到文字页并识别；`ocrBoxes` → `showOcrBoxes=true`；`copyAllOcr` → 剪贴板为全部行（`\n` 连接）；`exportTxt` → 生成 `02_ocr.txt`（`\r\n` 连接一致）；`copyGps` → `34.994856, 135.784744`；`panelTabInfo/panelTabOcr/panelClose/info` → 页签与收起/重开、`fitZoom` 随画布宽度由 0.672 变为 0.78；`settings` 打开弹窗；`ext_jpg` 两次点击切换并写回 `HKCU\Software\Pictures\Extensions`；`extNone` 清空 / `extAll` 全选；`setOcrAuto` 切换 `AutoOcr` 1→0；`mnavOcr/mnavKeys` 页面切换；`settingsClose` 与 `Esc` 关闭弹窗；`setDefault` 写入 ProgID/Capabilities/RegisteredApplications 并显示 toast 与已注册状态；`thumb_0/thumb_3` 点缩略图切图；`navNext/navPrev` 悬浮箭头循环切图；`winMax` 最大化（`[0,0,2560,1540]`，标签变「还原」）再还原；`winMin` 最小化（`IsIconic`）；窗口缩放为 1400×900 后 `windowRect` 与按钮坐标更新且点击仍命中。
- **键盘/鼠标回归**：`→/←/End/Home/PageDown/PageUp/↓` 切图循环；滚轮 2 格 0.672→0.843（=0.672×1.12²）；`0/1/+/-/R`、双击画布 适应↔100%、100% 拖拽平移 `(80.0, 56.0)`（物理 100×70 ÷ 1.25）；`I`、`E`、`Esc`、拖选 OCR 文本后 `Ctrl+C` 剪贴板等于首行识别文本。
- **CLI 与关闭**：`--register-defaults jpg,png` / `--unregister-defaults jpg,png` / `all` 退出码 0，HKCU ProgID、DefaultIcon、shell open command、SupportedTypes、Capabilities\FileAssociations（`.jpg/.png` 值）、RegisteredApplications、各扩展名 `OpenWithProgids\Pictures.Image` 的写入与清理（保留其它 ProgId 值）均验证通过；空参数启动 + `--close-after-ms 900` 正常退出且 `count=0, zoom=1, ocrStatus=idle`；`--folder imgs --index 2` 定位到 `03_gps.jpg`（count=4）。
- **说明**：在通过后的复跑过程中，Windows 交互会话进入锁屏/输入桌面不可用状态（`OpenInputDesktop` 拒绝访问、光标无法移动），依赖真实鼠标键盘的后续复跑无法继续；锁屏前上述 97/97 完整验证已通过并在锁屏前完成最终编译（零警告）。最终清理：无残留 `Pictures.exe`；注册表 `Pictures.Image`、`HKCU\Software\Pictures` 及 `.jpg/.png` 的 `Pictures.Image` 值均已清除。

### 5.4 清理

- 测试结束后已终止所有由自测启动的 `Pictures.exe`（`Get-Process Pictures` 为空），并关闭了点击「设为默认」时系统打开的“设置”应用窗口。
- 注册表已恢复干净：`HKCU\Software\Classes\Pictures.Image`、`HKCU\RegisteredApplications\Pictures` 均不存在。
- 临时测试脚本（`gen_fixtures.py`、`e2e_test.py`、`extra_test.py`、`shot_full.py`、`shot_printwindow.py` 以及 UI 返工自测的 `full_test.py` 等）已删除；`%TEMP%\pictures_selftest` 与 `%TEMP%\pictures_ui_check` 下仅保留测试图片、截图与测试输出日志（`e2e_out.txt`、`extra_out.txt`、`full_out.txt`）作为自测证据。

## 6. 已知限制与说明

1. **DPI 感知**：已启用 Per-Monitor V2 DPI 感知并按 DPI 缩放全部自绘布局（96 DPI 逻辑坐标为基准，`state-file` 的 `buttons`/`windowRect` 为屏幕物理像素）。在 125% 缩放下，画布拖拽平移量以逻辑像素记录（物理位移 100px → `panX` 80.0）；自动化脚本需自身声明 DPI 感知（如 `SetProcessDpiAwareness(2)`）才能与物理像素坐标一致。
2. **OCR 文本空格**：WinRT 中文 OCR 常在相邻汉字间输出空格（如 `测 试 文 字 识 别 成 功`），程序在识别结果入库前自动移除夹在两个中文字符/中文标点之间的空白（输出 `测试文字识别成功`），中英文、数字之间的空格保留。
3. **OCR 文字框**：每个识别行绘制一个包围框（该行所有词的并集），而非逐词/逐字符框；文字不可在图像层拖选，但右侧文本框可选中并 `Ctrl+C` 复制。
4. **多帧图像**：GIF / TIFF / ICO 等只显示第 0 帧（静态首帧）。
5. **缩略图**：仅对前 200 张生成并缓存缩略图，超出部分不显示缩略图但仍可切换。
6. **导出 TXT**：固定写入图片同目录同名 `<stem>.txt`（若已存在会覆盖），无另存对话框。
7. **打开所在位置**：使用 `explorer.exe /select,"完整路径"`，会启动系统资源管理器；自动化测试未点击该按钮。
8. **卸载残留**：`--unregister-defaults` 只删除 Pictures 自己的 `Pictures.Image` 值；对于原本不存在的 `HKCU\Software\Classes\<ext>\OpenWithProgids` 键，可能留下空的 `OpenWithProgids` 键本身（不影响其它程序）。
9. **无文件打开对话框**：未打开文件时只显示空画布提示，可通过命令行参数或文件关联打开图片。
10. **UI 返工后的已知限制**：
   - 「文字」页的「批量识别」仅显示 toast 说明（`批量识别暂未实现：当前仅识别当前图片（本文件夹共 N 张）`），未实际后台批量识别/生成 TXT；
   - OCR 文本行与画布文字框的双向点击联动高亮未实现；文本仅在面板卡片/结果块内拖选、双击选词与 `Ctrl+C` 复制（选区限制在单个文本块内，不支持跨卡片选择）；
   - 工具栏按钮悬停 ≥400ms 的自绘 tooltip 未实现（hover/按下/激活三态与手型光标已实现）；
   - 「在地图中查看」使用 `ShellExecuteW` 打开必应地图 URL；「打开所在文件夹」仍启动资源管理器，自动化测试未点击这两枚按钮（复制经纬度已验证）；
   - 设置弹窗为窗口内自绘模态（非独立 HWND），打开时 `state-file` 的 `buttons` 只列出弹窗内按钮；右侧面板内容超出高度时通过滚轮滚动，完全滚出可视区的卡片不参与文本选择；
   - 窗口最大化尺寸为显示器工作区（如 2560×1540），无自定义贴靠/多窗口管理；
   - 中文输入法上下文在宿主窗口上被解除（`ImmAssociateContext`），以保证字母快捷键（E/I/R 等）不被 IME 吞掉；本程序无原生文本输入需求。
11. **外部变更说明**：项目根目录的 `.git/`、`.gitignore`、`README.md` 并非本次 UI 返工创建（本次未执行 git init/commit），保持原样未修改。
