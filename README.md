# Optical Transfer (ct)

[![CI](https://github.com/wmz1024/QRTransferTool/actions/workflows/ci.yml/badge.svg)](https://github.com/wmz1024/QRTransferTool/actions/workflows/ci.yml)
[![Deploy web receiver](https://github.com/wmz1024/QRTransferTool/actions/workflows/pages.yml/badge.svg)](https://github.com/wmz1024/QRTransferTool/actions/workflows/pages.yml)

把文件或音频编码成二维码序列，通过「**屏幕 / 纸张 → 摄像头**」这条光学链路传输。

- **文件模式**：≤1 MiB 的文件 → 喷泉码（RaptorQ）→ 二维码帧 → 打印成 PDF / 导出 PNG / 网页轮播；
  接收端用手机拍照、录屏或网页摄像头解码，任意顺序、允许丢 20–25% 的帧。
- **音频模式**：WAV/MP3 → 4 bit ADPCM → 分块 + Reed–Solomon → 二维码帧 → 网页轮播；
  浏览器接收端边收边播，延迟约 1.8–2.5 s，容忍每块丢 2 个分片。
- **两种用法**：① 装 CLI（Rust），能力最全（PDF/打印/离线解码）；② **完全网页版**——发送端和接收端都是
  GitHub Pages 上的静态页面，浏览器本地用 WASM 编码/解码，**不需要任何服务端，也不需要安装**。

这个仓库是纯 Rust 实现（CLI + WASM），没有调用任何现成的「光学传输」库。

## 在线页面（GitHub Pages，零安装）

**地址：<https://wmz1024.github.io/QRTransferTool/>**

| 页面 | 作用 |
|---|---|
| `send.html` | **网页发送端**：选文件或 MP3，浏览器内 WASM 现场编码，全屏轮播二维码；可暂停、拖动进度、全屏 |
| `receiver.html` | **网页接收端**：摄像头扫二维码，文件自动下载 / 音频边收边播 |
| `player.html` | CLI 版播放页外观（由 `ct send --play` / `ct stream` 本地提供，Pages 上仅作参考） |

网页版的核心计算全部在浏览器里（[crates/ct-wasm](crates/ct-wasm) 同时导出编码器与解码器）：

- 文件：`WasmFileSender` → 喷泉码帧 → 二维码；接收端 `WasmReceiver`。
- 音频：`WasmAudioSender`（浏览器 `decodeAudioData` 解 MP3 → 重采样 8 kHz → ADPCM + RS）→ 帧；
  接收端 `WasmAudioReceiver` 按块在 `AudioContext` 时间轴上调度播放。
- 实测（Node 里的同一份 wasm，本机）：文件档 **21.6 ms/帧（46 fps）**，音频档首轮 **28.9 ms/帧（35 fps）**、
  缓存后 ≈0.01 ms/帧；10 fps 的发送预算绰绰有余。

### 接收端的三条识别路径（手机拍屏幕的可靠性来源）

| 顺序 | 识别器 | 说明 |
|---|---|---|
| 1 | 浏览器 `BarcodeDetector`（Chrome/Android 上的 ML Kit） | 只用来**定位**二维码，抠出区域放大后仍由我们自己的 wasm 解码，二进制安全；不支持时直接跳过 |
| 2 | 内置 wasm 识别（quirc → 中心裁剪 → rqrr） | 每帧都跑，速度快 |
| 3 | 内置 vendored **ZXing-C++ 3.1.8**（[web/vendor/zxing](web/vendor/zxing)） | 前两条都没解出时才懒加载，最多隔帧跑一次；输出**原始字节**直接喂协议解码器 |

为什么加 ZXing：模拟"手机拍屏幕"（16 组模糊×缩放，1280×720 与 1920×1080 各 16 组）时，
内置 quirc/rqrr **一组都没解出**，ZXing-C++ 解出 **12 组**，且全部通过帧头 CRC 校验。
三条路径共用同一套协议解码，所以文件/音频逻辑没有分叉。

> ⚠️ 部署本身已验证成功（workflow 绿色、产物完整），但这个 GitHub 账号在用户级 Pages 设置里
> 配置了自定义域名 `log.5mz.org`，而该域名当前**没有 DNS 记录**，所以 `github.io` 会
> 301 到 `log.5mz.org`，浏览器打不开。二选一修复：
> 1. GitHub → Settings → Pages（用户级）删除自定义域名 `log.5mz.org`，之后上面的 github.io 地址可用；
> 2. 或在 DNS 里加 `log.5mz.org CNAME wmz1024.github.io`，之后访问 `https://log.5mz.org/QRTransferTool/`。

HTTPS 属于安全上下文，手机上打开 Pages 地址即可直接授权摄像头解码，不必把 wasm 搬到自己电脑的 localhost。

想在本地起同样的页面：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-wasm.ps1
cargo run -p ct-cli -- serve-recv          # http://127.0.0.1:8080（/ 是入口页）
```

## Android 接收器（APK）

手机浏览器扫码识别不稳定时，直接装 APK。两种实现，**扫码优先用原生版**：

| 版本 | 大小 | 说明 |
|---|---|---|
| **原生版（推荐）** | ≈16 MB | CameraX 取景 + **Google ML Kit** 原生扫码（扫码最稳）+ Rust JNI 解协议（文件/音频全支持）+ `AudioTrack` 播放；不依赖 WebView 与网络 |
| WebView 版 | ≈1.4 MB | 内嵌整个接收页（wasm + ZXing 兜底），体积小；扫码能力取决于手机 WebView |

- 原生版下载：<https://github.com/wmz1024/QRTransferTool/releases/download/apk-native-latest/app-debug.apk>
- WebView 版下载：<https://github.com/wmz1024/QRTransferTool/releases/download/apk-latest/app-debug.apk>
- 全部版本页：<https://github.com/wmz1024/QRTransferTool/releases>
- 安装：手机允许「安装未知来源应用」后安装（debug 签名，非上架包）；打开后点「开始」并允许摄像头。
- 原生版源码：[android-native/](android-native/) + JNI 层 [crates/ct-android](crates/ct-android)，
  由 [`.github/workflows/android-native.yml`](.github/workflows/android-native.yml) 构建并发布到 `apk-native-latest`。
- WebView 版源码：[android/](android/README.md) + [`.github/workflows/android.yml`](.github/workflows/android.yml)，发布到 `apk-latest`。

## 手机扫不到二维码？按这个顺序排查

1. **让二维码占满画面**：发送端按 `F` 全屏（网页发送端/CLI 播放页都支持），或让窗口尽量大。
2. **拉近距离**：手机取景框里二维码应至少占 1/3，代码越大越容易识别。
3. **对焦与反光**：轻点手机画面让摄像头重新对焦；避开顶灯/窗户在屏幕上的反光；把屏幕亮度调高。
4. **换角度消摩尔纹**：屏幕上出现彩色条纹（摩尔纹）时稍微前后移动或倾斜手机。
5. **看诊断数字**：接收页状态徽章会显示「采集 fps · 分辨率 · 解码 ms · 识别路径」，
   音频面板有「识别码数」。路径显示 `native`/`zxing`/`wasm` 表示是哪一级识别器出的码。
   如果识别码数一直是 0，说明是**识别**问题（不是解码慢）；如果码数在涨但声音断续，才是解码/带宽问题。
6. **保存画面**：新版接收页有「保存当前画面」按钮，会把摄像头原始画面存成 PNG——真机排查时可以直接看这张图是否清晰。
7. **仍然不行**：改用 [Android APK](#android-接收器apk)。

## 快速开始

```powershell
# 1) 文件 → 可打印 PDF（A4，5×7 个二维码/页）
ct send secret.zip --pdf out.pdf

# 2) 打印后拍照，照片放一起解码
ct recv photos\ -o secret.zip

# 3) 或者不打印：发送端开一个轮播页，手机/平板全屏显示
ct send secret.zip --play --lan          # 终端会打印 URL 和一个终端二维码

# 4) 浏览器摄像头接收（推荐：手机当屏幕，电脑当接收端）
scripts\build-wasm.ps1                   # 首次需要构建 wasm
ct serve-recv                            # http://127.0.0.1:8080

# 5) 音频流：发送端轮播，接收端浏览器实时播放
ct stream voice.wav --lan
```

> 摄像头只在**安全上下文**可用：`localhost` / `127.0.0.1` 可以，手机通过 LAN IP 访问
> `http://192.168.x.x` 不行。所以推荐「手机显示二维码（无需任何权限）+ 电脑开接收页（localhost）」。

## 命令

| 命令 | 作用 |
|---|---|
| `ct send <file> --pdf <out.pdf>` | 导出多页 PDF（打印 100% 缩放） |
| `ct send <file> --png <dir>` | 导出 PNG 帧序列（离线/脚本用） |
| `ct send <file> --play` | 本地 HTTP 播放页 + 终端二维码（`--port/--lan`） |
| `ct stream <file.wav>` | 音频流播放页（`--preset`、`--shards/--parity`、`--dump`） |
| `ct recv <图片/PDF/目录...> [-o out]` | 解码文件；`--audio` 时把录到的音频帧还原成 WAV |
| `ct serve-recv [--dir web]` | 静态服务 WebAssembly 接收页 |
| `ct inspect <file>` / `ct inspect --stream <wav>` | 打印传输计划（符号大小、帧数、页数、时延、吞吐） |

## 传输计划速查

以屏幕档（v30 QR、ECC-L、每帧 1696 B 载荷、10 fps）为例：

| 采到率 | 有效吞吐 | 1 MiB 用时 |
|---|---|---|
| 30% | 5.1 KB/s | ≈ 3.4 min |
| 50% | 8.5 KB/s | ≈ 2.0 min |
| 70% | 11.9 KB/s | ≈ 1.5 min |

打印档（v25、ECC-M、每帧 964 B、5×7/页）：1 MiB 随机文件 → **1537 帧 / 44 页 / 3.83 MB PDF**，
台机（release）生成 48 s、从 PDF 解码 86 s，往返逐字节一致（实测）。

音频档（8 kHz IMA ADPCM = 4 KB/s，3+2 分片 = 67% 冗余）：

| 预设 | 采样 | 音频码率 | 需要有效吞吐 | 实时余量 |
|---|---|---|---|---|
| `voice-low` | 6 kHz | 3 KB/s | 5.0 KB/s | 需要采到率 ≥ 30% |
| `voice`（默认） | 8 kHz | 4 KB/s | 6.5 KB/s | 需要采到率 ≥ 39% |
| `wide` | 16 kHz | 8 KB/s | 13 KB/s | 实验档，基本不可持续 |

延迟 ≈ 一个块时长 + 一组发送时间 ≈ **1.8–2.5 s**；`--shards 2 --parity 2` 可降到 ≈1.3 s（冗余 2×）。

## 性能（本机 release 实测）

| 环节 | 数值 |
|---|---|
| 二维码识别（quirc 快路径，1160×1160 帧） | ≈ 25–30 ms/帧（≈ 39 fps） |
| 二维码识别（rqrr 兜底，模糊照片） | ≈ 150 ms/帧（仅在快路径失败时使用） |
| 二维码生成 + PNG 编码 | ≈ 31 ms/帧 |
| 喷泉码解码（1 MiB，5 个源块） | 与识别速度同阶，无明显额外开销 |
| 音频分块重建（RS 3+2 + ADPCM） | 每块 < 1 ms |

> 音频实时播放要求接收端识别 ≥ 8–10 帧/秒。实测：原生 39 fps，**浏览器 WASM（quirc 快路径）
> 28.8 fps @1160×1160**（34.7 ms/帧，含 RGBA→灰度与流解码），10 fps 发送端的预算占用约 1/3，
> 余量充足。若你的机器偏慢，可把 `ct stream --fps` 调到 8，或改用 `--preset voice-low`（3 KB/s）。


## 工作原理

```
文件 → 容器(元数据+数据, 可选 gzip) → RaptorQ 喷泉编码(K 个源符号/块)
     → 帧(32 B 帧头 + RaptorQ 包) → 二维码
        ├─ PDF：每页把二维码按 1 像素/模块 内嵌为灰度图，打印时由打印机放大
        ├─ PNG：按 8 像素/模块 渲染
        └─ 播放页：浏览器每 1/fps 秒换一帧，无限循环
                    ↓ 摄像头 / 照片 / 录屏
   二维码识别 → 帧头 CRC + 载荷 CRC 校验 → 去重 → RaptorQ 解码
             → 容器 → blake3 校验 → 写文件（先 tmp 后 rename）
```

音频模式把「整对象」换成「每块独立」：

```
WAV → 重采样到 8 kHz → 分块(≈1.27 s/块) → 每块独立 IMA ADPCM 编码
    → crc32 + 填充 → 3 个数据分片 + 2 个 RS 校验分片 → 5 帧二维码
    → 播放页按固定帧率轮播（chunk index 跨轮次单调递增）
    → 收到任意 3 个分片即可重建该块 → ADPCM 解码 → Web Audio 按块时间轴调度播放
```

细节见 [docs/PROTOCOL.md](docs/PROTOCOL.md) 与 [docs/STREAMING.md](docs/STREAMING.md)，
本机实测证据（含 1 MiB PDF 往返、WASM 33.6 fps 解码等）见 [docs/ACCEPTANCE.md](docs/ACCEPTANCE.md)。

## 已知限制

- 文件上限默认 1 MiB（`--max-bytes` 可调），**光链路带宽是 KB/s 量级**，不要期待传大文件。
- 音频是「窄带对讲机」体验：8 kHz ADPCM、1–2 s 延迟，采到率不足会断音；不是音乐流媒体。
- 只支持自己生成的 PDF 解码（不做通用 PDF 栅格化，因此不需要 pdfium）。
- `ct stream` 目前只吃 WAV（其它格式先 `ffmpeg -i in.mp3 -ac 1 -ar 8000 out.wav`）。
- 音频实时播放只在浏览器端提供（CLI 无法「看屏幕」）；CLI 可以用 `ct recv --audio` 离线还原录音。
- 明文传输，无加密/鉴权。

## 开发

```powershell
cargo test --workspace          # 协议 / QR / RS / ADPCM / PDF / CLI e2e
cargo test -p ct-proto          # 喷泉码丢包测试
cargo test -p ct-cli --test e2e # 端到端：编码→图片→解码
scripts\build-wasm.ps1          # 构建浏览器接收端到 web/pkg
```

工作区结构：

| crate | 职责 |
|---|---|
| `ct-proto` | 32 B 帧格式、容器、RaptorQ 喷泉码、接收会话状态机 |
| `ct-qr` | 二维码渲染（字节模式、固定容量）与识别（rqrr） |
| `ct-stream` | IMA ADPCM、GF(256) Reed–Solomon、音频分块、抖动缓冲 |
| `ct-pdf` | 多页 A4 PDF 生成 + 自产 PDF 帧提取（lopdf） |
| `ct-serve` | 播放页/静态页 HTTP 服务 |
| `ct-cli` | `ct` 二进制 |
| `ct-wasm` | 浏览器端 wasm 绑定 |
| `web/` | 播放页（发送端）与接收页（摄像头 + 音频播放） |
