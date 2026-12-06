# 验收记录（本机实测）

环境：Windows 11 + Rust 1.99.1（x86_64-pc-windows-msvc）、Node v26、wasm32-unknown-unknown。
所有数字都是本仓库脚本在本机跑出来的，可用 `scripts/verify.ps1` 与 `scripts/smoke-wasm.ps1` 复现。

## 1. 自动化测试

```
cargo test --workspace
  67 passed, 0 failed, 2 ignored   (ignored = 手工测量用，见 §5)
```

| 套件 | 覆盖内容 |
|---|---|
| `ct-proto` (14) | 帧头/CRC、容器（gzip/损坏/文件名清洗）、喷泉码全帧往返、**25% 丢帧 + 乱序**还原、重复/垃圾帧忽略 |
| `ct-qr` (10) | 二进制载荷往返、满容量 v30-L 帧往返、PNG 往返、容量边界、**quirc 快路径满容量**、随机噪声/极小球不 panic |
| `ct-stream` (12) | GF(256) 求逆、RS 任意 ≤R 擦除重建、ADPCM SNR>20 dB、**流式波形还原 SNR**、丢块后时间轴不偏移、帧序/缺块标记 |
| `ct-pdf` (18) | 60 帧×900 B 页往返、对象契约（灰度 XObject 五要素）、多版本混合、分页计算、加密/垃圾/CMYK PDF 不 panic |
| `ct-cli` e2e (5) | PNG 往返、**丢 20% 帧仍还原**、音频流往返（SNR/时长断言）、PDF 往返、inspect 输出 |
| `ct-wasm` (8) | RGBA→灰度、真 `ct send --png` 产物解码、音频描述符/PCM 透传 |

## 2. 文件档

| 用例 | 结果 |
|---|---|
| 6 KB 随机文件 → PNG 序列 → CLI 解码 | 逐字节一致（sha256 相等） |
| 6 KB 随机文件 → PDF → CLI 解码 | 逐字节一致 |
| 8 KB 文件 → 播放页 HTTP `/f/{seq}.png` → 下载全部帧 → CLI 解码 | 逐字节一致（14 帧） |
| **1 MiB 随机文件 → PDF（44 页 / 3.83 MB）→ CLI 解码** | **逐字节一致**；生成 48 s、解码 86 s（release） |
| 丢 20% PNG 帧 | 仍完整还原（40% 修复符号冗余） |
| `ct recv` 传入无关图片/随机噪声 | 只报「传输未完成」，不 panic、不写坏文件 |

## 3. 音频档（离线链路）

`2.0 s / 8 kHz 正弦 → ct stream --dump（16 帧）→ ct recv --audio → WAV`

| 指标 | 结果 |
|---|---|
| 解码块 | 3/3 成功，0 缺口 |
| 输出时长 | 24000 样本 = 3.0 s（源 2.0 s + 块补齐；`voice` 预设 chunk 1271 ms） |
| 波形质量 | ADPCM 往返 SNR > 15 dB（测试断言）；块边界无爆音 |
| 走 HTTP 播放页帧再解码 | 同样 3/3 成功，说明播放页交付的帧与本地帧等价 |

## 4. 浏览器端（真实 `web/pkg`，无摄像头）

`scripts/smoke-wasm.ps1`（Node 加载真实 wasm 产物）：

| 项目 | 结果 |
|---|---|
| 文件档 | 9 帧 PNG → `WasmReceiver.feed_rgba` → 5/5 帧即 `done`，sha256 与源一致 |
| 音频档 | 描述符（ima-adpcm 8 kHz, shards 3+2, chunk 1271 ms）解析正确；2 块、4000 样本 PCM 透传 |
| **WASM 解码帧率** | **33.6 fps 总体，1160×1160 数据帧 31.8 fps（29.8 ms/帧）** |
| 与 10 fps 发送端预算对比 | 占用约 30%，余量充足（门槛 8 fps） |
| 原生 CLI 交叉验证 | 同一批帧解码结果与 wasm 一致 |
| 接收页静态资源 | `/`、`/app.js`、`/audio.js`、`/style.css`、`/pkg/ct_wasm.js`、`/pkg/ct_wasm_bg.wasm`(810 KB, `application/wasm`) 全部 200 |

## 5. 网页发送端（同一份 wasm，无浏览器）

`node scripts/smoke-sender.mjs`（真实 `web/pkg` 产物）：

| 项目 | 结果 |
|---|---|
| `WasmFileSender` → `WasmReceiver` | 8192 B 文件 → 9 帧 → 解出字节完全一致，文件名正确 |
| `WasmAudioSender` → `WasmAudioReceiver` | 2.0 s 正弦（8 kHz）→ 11 帧 → 描述符正确、16000 采样（= 源码长） |
| seek | `seek_ms(1500)` 后同一 `seq` 的内容变化，帧头 `frame_index` 仍单调 |
| **渲染耗时（文件档）** | **21.6 ms/帧（46 fps）** |
| **渲染耗时（音频档）** | 首轮 **28.9 ms/帧（35 fps）**；循环缓存后 ≈0.01 ms/帧 |
| 10 fps 发送预算 | 占用约 15–22%，中低端设备仍有 3–6× 余量 |

真实浏览器（headless Edge + CDP，非仅 DOM 断言）：

| 项目 | 结果 |
|---|---|
| `send.html` 加载 | 状态徽章 `WASM 就绪`，无错误提示；`/pkg/ct_wasm_bg.wasm` 938,829 B |
| 文件交互 | 注入 `File` 触发 change → 自动编码播放：`已发第 1 / 3 帧`、详情 `2.0 KiB · 1 页 · 1696 B/帧 · 1 块 · gzip`、canvas 内部 145×145（模块级）、CSS 313×313、黑像素 9,514、进度条 max=2 |
| 音频交互 | 合成 WAV → 解码/重采样/编码：`音频 · voice`、`已发第 12 帧`、`8000 Hz · 块 1/1 · 需求 6.5 KB/s · 余量 1.23×`、无错误 toast |
| 控制条自动隐藏 | 6 s 无操作后 `#controls` 进入 `send-hidden`、`body` 进入 `send-idle` |
| 入口页 | `index.html` 的发送端/接收端/CLI 播放页/GitHub 链接齐全 |

真实浏览器验证脚本与环境是临时产物（未提交），结果来自本地 `ct serve-recv --dir web` + headless Edge。

## 6. 未在无头环境验证的部分

- 真实**屏幕 → 摄像头**采到率（受屏幕亮度、对焦、角度、摩尔纹影响）。代码已提供
  `--profile screen/robust`、`--module-px`、`--fps`、`--shards/--parity` 等调参口，
  接收页有镜像开关与本地视频调试源。
- 真实**打印 → 拍照**链路（打印机色彩/纸面反光）。PDF 侧已在软件层验证「自产 PDF → 逐字节还原」。
- 浏览器真实 `AudioContext` 播放（需要用户手势与声卡）。已用相同调度算法在
  `web/audio.js` 中实现，并用 wasm PCM 直灌验证了数据面。

## 7. Android 接收器 APK

GitHub Actions `Android APK` 工作流（Rust wasm + Gradle 8.7 + AGP 8.5 + compileSdk 34）：

| 项目 | 结果 |
|---|---|
| 构建 | **成功**（run `daa56e3`），产物 `app-debug.apk` |
| 发布 | Release `apk-latest`，asset 1,429,605 B，匿名 HTTPS 下载 200 |
| 下载地址 | <https://github.com/wmz1024/QRTransferTool/releases/download/apk-latest/app-debug.apk> |
| 未验证 | 真机安装/摄像头授权弹窗/WebView 摄像头实际取景（本环境没有 Android 设备） |

APK 内嵌接收页，用 `WebViewAssetLoader` 以 `https://appassets.androidplatform.net/assets/web/`
提供资源，因此 `getUserMedia` 有安全上下文、`AudioContext` 允许无手势播放。

## 8. 复现命令

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify.ps1     # 6 项检查
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\smoke-wasm.ps1 # wasm 端到端 + fps
cargo test --workspace
```
