# 光学传输协议 v1（文件档）

字节序一律 **小端**。实现见 `crates/ct-proto`。

## 1. 帧格式

一帧就是「一个二维码里装的完整字节串」：

```
+--------+----------------+------------------+
| 32 B   | 4 B FEC id     | symbol_size 字节 |
+--------+----------------+------------------+
         \______ RaptorQ EncodingPacket ______/
```

### 1.1 帧头（32 字节）

| 偏移 | 长度 | 字段 | 说明 |
|---|---|---|---|
| 0 | 2 | magic | `"OX"`（0x4F 0x58） |
| 2 | 1 | version | 1 |
| 3 | 1 | flags | bit0 系统符号，bit1 末帧，bit2 流描述，bit3 流数据 |
| 4 | 4 | session | `blake3(container)[0..4]`，确定性，便于复现 |
| 8 | 4 | frame_index | 发射序号（音频档里是 chunk index） |
| 12 | 4 | payload_crc | 载荷 CRC-32（IEEE） |
| 16 | 8 | transfer_len | 容器总长（音频档里是块载荷长） |
| 24 | 2 | symbol_size | 每包符号字节数 T |
| 26 | 1 | k | 喷泉码源块数 B（音频档里是数据分片数 K） |
| 27 | 1 | idx | 源块内子块号，固定 1（音频档里是分片序号） |
| 28 | 1 | r | 保留（音频档里是校验分片数 R） |
| 29 | 1 | reserved | 0 |
| 30 | 2 | header_crc | CRC-16/CCITT-FALSE，覆盖 0..30 |

接收端在把数据交给 RaptorQ 之前会**先做全量校验**（长度、magic、版本、header_crc、
payload_crc、符号长度、块号范围），因为上游 crate 明确说明「损坏的包会导致错误结果或 panic」。

### 1.2 载荷

- 文件档：`raptorq::EncodingPacket::serialize()`，即 4 字节 FEC Payload ID + T 字节数据。
- 音频档：一个 RS 分片的 T 字节原始数据（见 STREAMING.md）。

## 2. 容器

```
0..4    "OXC1"
4..8    meta_len u32
8..      meta JSON: {"name","size","blake3","compression":"none"|"gzip"}
..       负载：原始数据，或 gzip(原始数据)
```

- `meta.blake3` 是**未压缩**原始内容的摘要，接收端解压后比对，作为端到端完整性校验。
- `meta.name` 会被清洗（只保留最后一段、剔除 Windows 非法字符、去掉前导点），防止路径穿越。
- gzip 只在确实变小的时候启用。

## 3. 喷泉编码

- `T = QR 字节模式容量 − 36`（32 字节帧头 + 4 字节 FEC id）。容量用 `ct_qr::payload_capacity`
  二分求得，永远走**单一 byte-mode 段**，所以容量与内容无关（自动分段在全容量时可能略差一点，
  曾导致「刚好装满」的帧渲染失败）。
- 源符号数 `K = ceil(container_len / T)`；源块数 `B = clamp(ceil(K/256), 1, K)`。
- 每个源块额外生成 `max(2, 40% * K_block)` 个修复符号。
- 发射顺序：跨块轮询（第 s 帧取第 `s % B` 块的 `s / B` 个符号），再按会话派生的 seed
  做一次 Fisher–Yates 洗牌，避免相邻两帧总是「同块且相邻」的符号。
- 接收端只需要约 `K` 个**不同**符号即可重建；40% 冗余可容忍约 25% 丢帧。
  去重键是 `(source_block_number, encoding_symbol_id)`，实现见 `session.rs`。

### QR 档位

| 档位 | 最高版本 | ECC | 字节容量 | 每帧载荷 | 用途 |
|---|---|---|---|---|---|
| `print` | 25（117²） | M | 1000 | 964 | PDF/打印，抗模糊 |
| `screen` | 30（137²） | L | 1732 | 1696 | 屏幕轮播，吞吐高 |
| `robust` | 20（97²） | Q | 482 | 446 | 逆光/远距离/手抖 |

## 4. 发射端产物

- **PDF**：A4，边距 10 mm，`cols × rows`（默认 5×7）。每帧按 `module_px = 1` 渲染成灰度图，
  作为 `/DeviceGray`、8 bpc、`FlateDecode`、`/Interpolate false` 的 Image XObject 内嵌，
  由 PDF 阅读器/打印机放大。这样文件小、模块边缘锐利，而且解码端不需要 PDF 光栅化器。
- **PNG 序列**：`module_px = 8`，文件名 `frame-00000.png` …。
- **播放页**：`/api/meta` 返回 JSON，`/f/{seq}.png` 按需渲染（LRU 192 帧）。

## 5. 接收端校验顺序

1. 二维码识别（`rqrr`，`decode_to` 拿原始字节，避免 String 转换损坏二进制）。
2. 帧头校验（见 1.1）；同一会话锁定后，其它 session 的帧一律忽略。
3. 载荷 CRC-32 校验。
4. `source_block_number < B` 检查后再交给 `raptorq::Decoder`。
5. 解出容器后：`open()` 校验 magic、meta、大小、blake3。
6. 全部通过才写文件（tmp → rename），绝不落盘坏数据。

## 6. 失败模式

| 情况 | 行为 |
|---|---|
| 普通网址二维码 | header_crc 失败，静默忽略并计数 |
| 两个发送端同屏 | 锁定第一个会话，其它忽略（`--session` 可强制） |
| 丢帧/乱序/重复 | 去重 + 喷泉码；不足则报「收到 x/y 帧」 |
| 载荷损坏 | CRC 丢弃，不进入 RaptorQ（避免 panic） |
| 最终哈希不符 | 报错，建议换 robust 档/提高分辨率重拍 |
| 非本工具 PDF | 提取不到 8bpc 灰度图，返回 `unsupported pdf` |
