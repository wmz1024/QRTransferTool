# 音频流档（`ct stream`）

目标：**把 WAV 通过光链路流式发送，接收端接近实时地播放**。

结论先说：可以做到，但它是「窄带对讲机」体验——8 kHz ADPCM、1.8–2.5 s 延迟，
光链路采到率掉到 30% 以下就会断音。实现见 `crates/ct-stream`。

## 1. 为什么不能复用文件档的喷泉码

文件档要收齐约 `K` 个符号才解出**整个对象**，出声延迟没有上界。音频必须
「每个块独立可解、解出即播」，所以音频档用**短块 + 系统性 Reed–Solomon**：

- 每块 = 一个 `crc32 + ADPCM` 载荷，补齐到 `K × T`；
- 拆成 K 个数据分片 + R 个校验分片，**任意 K 个分片即可重建**（MDS）；
- RaptorQ 在 K=3 这种小尺寸上要「K+2 个包」才高概率解出，冗余接近 2×，
  且矩阵运算有额外开销，所以音频档不用它。

## 2. 编码链

```
WAV → (CLI) 下混单声道 → 线性重采样到预设采样率
    → 按 chunk_samples = (K*T-4)*2 切片（每块独立编码，ADPCM 状态在块边界重置）
    → IMA ADPCM（4 bit/样本，2 样本/字节）
    → 块载荷 = crc32(adpcm) ++ adpcm，补零到 K*T
    → RS(K+R, K) 生成校验分片
    → 每块 K+R 个帧
```

- 采样率 8 kHz、4 bit → **4 KB/s** 音频码率（6 kHz 预设为 3 KB/s，16 kHz 为 8 KB/s）。
- 默认 `K=3, R=2, T=1696` → 每块容量 `3*1696-4 = 5084` 字节 ≈ **1.27 s** 音频，
  每块 5 帧，10 fps 下 0.5 s 发完 → 实时余量约 2.5×。
- 块内 ADPCM 状态独立，这是「任意块可单独解码」的前提（早期版本在整段上编码再切字节，
  接收端重置状态后幅度永远追不上，SNR 只有 0.9 dB，已被测试覆盖）。

## 3. 帧与播放时间轴

播放页面对的是**无界序号** `seq`：

```
cycle = 1 + total_chunks * (K+R)
pos   = seq % cycle
seq%cycle == 0        -> 流描述帧（JSON，每轮重发，迟到的接收端也能起播）
否则                   -> 第 d 个数据帧
   d          = (seq / cycle) * (cycle-1) + (pos-1)
   chunk      = d / (K+R)          -> 写进帧头 frame_index（跨轮次单调递增）
   shard      = d % (K+R)          -> 写进帧头 idx
```

`frame_index` 单调递增是关键：接收端用它算内容时间 `chunk_index × chunk_ms`，
所以轮播回到开头时声音是**连续**的，而不是重新开始。

## 4. 流描述帧

`flags & STREAM_DESC`，载荷是 JSON：

```json
{"v":1,"codec":"ima-adpcm","rate":8000,"channels":1,"symbol_size":1696,
 "shards":3,"parity":2,"chunk_bytes":5084,"chunk_ms":1271,"total_chunks":24,
 "name":"voice.wav","fps":10}
```

它同时是接收端的「能力协商」：shard 几何、采样率、块时长全部来自这里。

## 5. 接收与播放

1. 摄像头帧 → 二维码识别 → 帧头校验（复用 `ct-proto` 的校验逻辑）。
2. 按 `(chunk_index)` 分桶收集分片，凑够 K 个 → RS 重建 → 校验 crc32 → ADPCM 解码。
3. **抖动缓冲**：按 index 顺序出队；如果后面已经解码出 `index > next+2` 的块，
   就把 `next` 记为缺口（空 PCM，时长 `chunk_ms`）继续前进——时间轴单调、不拉伸、不回退。
4. 浏览器侧：`AudioContext` + `AudioBuffer(sampleRate)`，
   `contentTime = (index − firstIndex) × chunk_ms / 1000`，
   `scheduleTime = max(baseTime + contentTime, ctx.currentTime + 0.05)`，
   首个块到达时锁定 `baseTime = ctx.currentTime + 0.25` 与 `firstIndex`（中途加入的接收端立即起播，
   而不是等 `index × chunk_ms`）。缺口不排任何 buffer，自然变成静音。
   AudioContext 自动把 8 kHz 重采样到设备采样率。
5. CLI 侧：`ct recv --audio <图片/PDF> -o out.wav` 把录到的画面离线还原成 WAV（`ct stream --dump`
   导出的帧序列可直接验证整条链路）。

## 6. 容量与延迟

设有效吞吐 `G = T × fps × 采到率`（字节/秒），每块需要的吞吐为
`音频码率 × (K+R)/K`：

| 预设 | 采样/位宽 | 音频码率 | 需求吞吐 (3+2) | 实时余量 @G=8.5 KB/s |
|---|---|---|---|---|
| voice-low | 6 kHz / 4 bit | 3.0 KB/s | 5.0 KB/s | 1.7× |
| voice | 8 kHz / 4 bit | 4.0 KB/s | 6.7 KB/s | 1.3× |
| wide | 16 kHz / 4 bit | 8.0 KB/s | 13.3 KB/s | 0.6×（不可持续） |

延迟 ≈ `chunk_ms + (K+R)/fps`：

- 默认（3+2，8 kHz）：1271 ms + 500 ms ≈ **1.8 s**
- `--shards 2 --parity 2`：约 **1.3 s**，但冗余 2×，需要更高吞吐
- `--shards 4 --parity 2`：约 2.3 s，冗余 1.5×，更省带宽

`ct inspect --stream <wav>` 会按不同采到率打印实时余量。

## 7. 进度与 seek（浏览器发送端）

网页发送端拖动进度条时**不能**把 `chunk_index` 归零：接收端用 `index × chunk_ms` 推导播放时间，
index 回退会被当成「已经播过的块」丢掉，听起来就是断音。所以发送端把两件事分开：

- `chunk_index`（帧头里的 `frame_index`）只增不减，永远单调；
- 内容按 `(chunk_index + seek_offset) mod total_chunks` 取块。

实现是 `ct_stream::StreamEncoder::frame_at(seq, chunk_offset)`（`frame(seq)` 等价于
`frame_at(seq, 0)`）。拖动进度条只需设置 `seek_offset = (ms / chunk_ms) % total_chunks`
（`WasmAudioSender::seek_ms`），**接收端零改动**：时间轴继续走，只是内容换了位置。
循环播放同理，`seq` 无限增长、`chunk_index` 继续涨、内容自然回绕到开头。

文件档不需要这套：喷泉码任意乱序都能拼，进度条直接换算成帧序号。

## 8. 已知弱点

- 块边界会重置 ADPCM 状态，听感上是极轻微的「台阶」，不是可闻爆音（测试 SNR > 15 dB）。
- 单向链路没有回传，无法重传或自适应码率；只能靠预设与冗余参数先验选择。
- 采到率不足时表现为按块丢音（每块 ≈1.27 s 静音），而不是逐渐变调。
