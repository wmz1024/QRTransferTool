// Optical Transfer receiver page: camera (or local video/image) -> wasm QR decoder.
//
// The page has no framework and no build step beyond `scripts/build-wasm.ps1`; the
// wasm module is imported as a plain ES module from ./pkg/ct_wasm.js.
import init, { WasmReceiver, WasmAudioReceiver } from './pkg/ct_wasm.js';
import { createAudioScheduler } from './audio.js';

const TARGET_FPS = 15;
// Decode at up to this edge length. Phones capture 1080p or more; keeping more pixels
// gives the QR detector 2-4x more pixels per module, which matters a lot when the code
// is on a screen a metre away. The wasm side has a fast path plus centred crops, so the
// extra pixels stay affordable.
const MAX_EDGE = 1600;
// After this many frames without decoding anything, show troubleshooting hints.
const NO_CODE_HINT_FRAMES = 40;
const UI_INTERVAL_MS = 200;
const AUDIO_PROBE_EVERY = 6;

const el = {};
const canvas = document.createElement('canvas');

const state = {
  mode: 'file', // "file" | "audio"
  running: false,
  busy: false,
  mirror: false,
  fileReceiver: null,
  audioReceiver: null,
  audio: null,
  audioEnabled: false,
  audioDescriptor: null,
  audioCodes: 0,
  audioDiscarded: 0,
  fileDone: false,
  stream: null,
  // Debug source: {kind:"video", element, name, url} or {kind:"images", images, index, name}
  debug: null,
  frameCount: 0,
  lastFrame: null,
  lastDecodeMs: 0,
  noCodeFrames: 0,
  barcodeDetector: null,
  lastDecodePath: '',
  zxing: null,
  zxingEnabled: true,
  fpsWindow: [],
  loopTimer: null,
};

const ELEMENT_IDS = {
  wasmState: 'wasm-state',
  captureState: 'capture-state',
  tabFile: 'tab-file',
  tabAudio: 'tab-audio',
  video: 'video',
  debugVideo: 'debug-video',
  debugImage: 'debug-image',
  stageHint: 'stage-hint',
  btnStart: 'btn-start',
  btnStop: 'btn-stop',
  chkMirror: 'chk-mirror',
  inputDebug: 'input-debug',
  btnClearDebug: 'btn-clear-debug',
  btnSnapshot: 'btn-snapshot',
  notice: 'notice',
  noticeText: 'notice-text',
  noticeAction: 'notice-action',
  paneFile: 'pane-file',
  paneAudio: 'pane-audio',
  fileBar: 'file-bar',
  fileProgress: 'file-progress',
  fileCodes: 'file-codes',
  fileIgnored: 'file-ignored',
  fileFrames: 'file-frames',
  fileStatus: 'file-status',
  fileDone: 'file-done',
  fileName: 'file-name',
  fileSize: 'file-size',
  fileDownload: 'file-download',
  btnResetFile: 'btn-reset-file',
  btnAudio: 'btn-audio',
  audioState: 'audio-state',
  audioDesc: 'audio-desc',
  audioBuffer: 'audio-buffer',
  audioLatency: 'audio-latency',
  audioDropped: 'audio-dropped',
  audioPlayed: 'audio-played',
  audioChunks: 'audio-chunks',
  audioCodes: 'audio-codes',
  audioStatus: 'audio-status',
};

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

async function boot() {
  cacheElements();
  bindUi();
  renderMode();
  updateFileUi(null);
  updateAudioUi();
  setAudioStatus('等待音频流…', '');

  try {
    await init();
    state.fileReceiver = new WasmReceiver();
    state.audioReceiver = new WasmAudioReceiver();
    state.audio = createAudioScheduler();
    el.wasmState.textContent = 'WASM 就绪';
    el.wasmState.className = 'badge ok';
  } catch (err) {
    console.error('wasm 初始化失败', err);
    el.wasmState.textContent = 'WASM 加载失败';
    el.wasmState.className = 'badge bad';
    showNotice(
      'WASM 加载失败：' + errorText(err) + '（先运行 scripts/build-wasm.ps1 生成 web/pkg）',
      { error: true },
    );
    return;
  }

  setInterval(updateAudioUi, UI_INTERVAL_MS);
  setInterval(updateCaptureBadge, 500);
  window.addEventListener('beforeunload', () => stop());
  await setupBarcodeDetector();
}

/**
 * Third fallback: vendored ZXing-C++ compiled to wasm (`web/vendor/zxing`).
 *
 * It is heavier than quirc, so it only runs after the in-house detector keeps missing
 * and at most every other frame. Its results are raw payload bytes, fed straight into the
 * protocol receivers (the string API would corrupt binary frames).
 */
async function tryZxingFallback(frame) {
  if (!state.zxingEnabled) return 0;
  if (state.noCodeFrames < 1) return 0;
  if (state.frameCount % 2 !== 0) return 0;
  try {
    if (!state.zxing) {
      setStageHint('内置识别未命中，正在加载 ZXing 兜底识别…');
      const module = await import('./zxing.js');
      state.zxing = await module.createZxingDecoder();
      console.log('ZXing fallback ready', state.zxing.version);
      setStageHint('');
    }
    const payloads = await state.zxing.decodeQrPayloads(frame);
    if (!payloads || payloads.length === 0) return 0;
    let codes = 0;
    for (const payload of payloads) {
      codes += feedPayload(payload);
      if (codes > 0) break;
    }
    return codes;
  } catch (err) {
    console.warn('ZXing fallback unavailable, disabling it', err);
    state.zxingEnabled = false;
    setStageHint('');
    return 0;
  }
}

/** Route one raw QR payload into whichever receiver the current tab uses. */
function feedPayload(payload) {
  if (state.mode === 'audio') {
    if (!state.audioReceiver) return 0;
    const status = parseJson(state.audioReceiver.feed_payload(payload));
    if (!status) return 0;
    if (status.state === 'descriptor') onAudioDescriptor(status.desc);
    if (status.stats && status.stats.codes !== undefined) {
      state.audioCodes = Number(status.stats.codes) || 0;
    }
    if (status.error) setAudioStatus('当前帧被拒绝：' + status.error, 'bad');
    drainAudio();
    return Number(status.codes) || 0;
  }
  if (!state.fileReceiver) return 0;
  const status = parseJson(state.fileReceiver.feed_payload(payload));
  if (!status) return 0;
  updateFileUi(status);
  if (status.state === 'done') finishFile(status);
  return Number(status.codes) || 0;
}

/**
 * Native barcode detection is available in Chrome on Android (backed by ML Kit) and is
 * far more tolerant of blur / perspective / moiré than a wasm detector. When present we
 * use it only to *locate* the code; the payload is still decoded from the raw pixels by
 * our own binary safe decoder.
 */
async function setupBarcodeDetector() {
  if (typeof window.BarcodeDetector !== 'function') return;
  try {
    const formats =
      typeof window.BarcodeDetector.getSupportedFormats === 'function'
        ? await window.BarcodeDetector.getSupportedFormats()
        : ['qr_code'];
    if (!Array.isArray(formats) || !formats.includes('qr_code')) return;
    state.barcodeDetector = new window.BarcodeDetector({ formats: ['qr_code'] });
    console.log('native BarcodeDetector available: qr_code');
  } catch (err) {
    console.warn('BarcodeDetector unavailable, using wasm detector only', err);
  }
}

function cacheElements() {
  for (const [key, id] of Object.entries(ELEMENT_IDS)) {
    el[key] = document.getElementById(id);
  }
}

function bindUi() {
  el.tabFile.addEventListener('click', () => switchMode('file'));
  el.tabAudio.addEventListener('click', () => switchMode('audio'));
  el.btnStart.addEventListener('click', () => {
    start().catch((err) => {
      console.error('start failed', err);
      showNotice('启动失败：' + errorText(err), { error: true });
    });
  });
  el.btnStop.addEventListener('click', stop);
  el.chkMirror.addEventListener('change', () => {
    state.mirror = el.chkMirror.checked;
    applyMirror();
  });
  el.inputDebug.addEventListener('change', () => {
    loadDebugFiles(el.inputDebug.files).catch((err) => {
      console.error('debug source failed', err);
      showNotice('无法加载调试源：' + errorText(err), { error: true });
    });
  });
  el.btnClearDebug.addEventListener('click', clearDebug);
  el.btnSnapshot.addEventListener('click', saveSnapshot);
  el.btnAudio.addEventListener('click', () => {
    enableAudio().catch((err) => {
      console.error('audio failed', err);
      setAudioStatus('音频初始化失败：' + errorText(err), 'bad');
    });
  });
  el.btnResetFile.addEventListener('click', resetFile);
  el.noticeAction.addEventListener('click', () => {
    switchMode('audio');
    hideNotice();
    if (!state.audioEnabled) {
      setAudioStatus('已切到音频接收，点击「启用声音」开始播放。', '');
    }
  });
}

// ---------------------------------------------------------------------------
// Capture loop
// ---------------------------------------------------------------------------

function scheduleNext(delay) {
  if (!state.running) return;
  if (state.loopTimer) clearTimeout(state.loopTimer);
  state.loopTimer = setTimeout(loop, delay);
}

async function loop() {
  state.loopTimer = null;
  if (!state.running) return;
  const started = performance.now();
  if (!state.busy) {
    state.busy = true;
    try {
      await captureTick();
    } catch (err) {
      console.error('capture tick failed', err);
    } finally {
      state.busy = false;
    }
  }
  const spent = performance.now() - started;
  scheduleNext(Math.max(0, 1000 / TARGET_FPS - spent));
}

async function captureTick() {
  const media = currentMedia();
  if (!media) return;
  const frame = grabFrame(media);
  if (!frame) return;
  state.frameCount += 1;
  state.lastFrame = { width: frame.width, height: frame.height };
  state.fpsWindow.push(performance.now());

  const decodeStarted = performance.now();
  let codes = 0;
  // Preferred path: let the platform barcode scanner (ML Kit on Android Chrome) find
  // the code at full camera resolution; we only cut that region out and decode it with
  // our own binary safe decoder. Fall back to the WASM detector when unavailable.
  if (state.barcodeDetector) {
    const crops = await detectBarcodeCrops(media, frame);
    for (const crop of crops) {
      codes += processFrame(crop) || 0;
      if (codes > 0) break;
    }
    if (codes > 0) state.lastDecodePath = 'native';
  }
  if (codes === 0) {
    codes = processFrame(frame) || 0;
    state.lastDecodePath = codes > 0 ? 'wasm' : state.lastDecodePath;
  }
  if (codes === 0) {
    const zxingCodes = await tryZxingFallback(frame);
    if (zxingCodes > 0) {
      codes = zxingCodes;
      state.lastDecodePath = 'zxing';
    }
  }
  state.lastDecodeMs = performance.now() - decodeStarted;

  if (codes > 0) {
    state.noCodeFrames = 0;
  } else {
    state.noCodeFrames += 1;
    if (state.noCodeFrames === NO_CODE_HINT_FRAMES) {
      showNotice(
        '已采集 ' + state.noCodeFrames + ' 帧仍未识别到二维码：' +
          '让二维码在画面里更大（靠近屏幕 / 发送端按 F 全屏）、' +
          '避开反光与摩尔纹（稍微换个角度）、调高屏幕亮度；' +
          '也可以点「保存当前画面」把照片发给开发者分析。',
        { error: true },
      );
    }
  }
  if (state.debug && state.debug.kind === 'images') advanceImageDebug();
}

/**
 * Use the browser's native `BarcodeDetector` (ML Kit on Android Chrome) to locate QR
 * codes at the camera's full resolution and return tight crops of them.
 *
 * We deliberately do not use its payload string: it is a JS string, and our frames are
 * arbitrary binary. The crop is handed to the WASM decoder instead, which reads raw bytes.
 */
async function detectBarcodeCrops(media, frame) {
  if (!state.barcodeDetector) return [];
  let results;
  try {
    results = await state.barcodeDetector.detect(media);
  } catch (err) {
    // Video element not ready / detector unavailable: silently fall back.
    return [];
  }
  if (!Array.isArray(results) || results.length === 0) return [];
  const crops = [];
  for (const result of results) {
    const box = result.boundingBox;
    if (!box || !(box.width > 24) || !(box.height > 24)) continue;
    // Expand a little so the quiet zone is included, then scale up for the decoder.
    const marginX = Math.max(8, box.width * 0.08);
    const marginY = Math.max(8, box.height * 0.08);
    const sourceX = Math.max(0, box.x - marginX);
    const sourceY = Math.max(0, box.y - marginY);
    const sourceW = Math.min(
      (media.videoWidth || media.naturalWidth || frame.width) - sourceX,
      box.width + marginX * 2,
    );
    const sourceH = Math.min(
      (media.videoHeight || media.naturalHeight || frame.height) - sourceY,
      box.height + marginY * 2,
    );
    if (!(sourceW > 24) || !(sourceH > 24)) continue;
    const crop = grabRegion(media, sourceX, sourceY, sourceW, sourceH);
    if (crop) crops.push(crop);
  }
  return crops;
}

/** Draw one region of the media into a canvas, upscaled for the WASM decoder. */
function grabRegion(media, sx, sy, sw, sh) {
  const scale = Math.min(6, Math.max(1, 900 / Math.max(sw, sh)));
  const width = Math.max(24, Math.round(sw * scale));
  const height = Math.max(24, Math.round(sh * scale));
  const regionCanvas = document.createElement('canvas');
  regionCanvas.width = width;
  regionCanvas.height = height;
  const ctx = regionCanvas.getContext('2d', { willReadFrequently: true });
  // Nearest-neighbour upscale keeps the module edges hard, which is what the QR
  // detector wants; smoothing would blur them again.
  ctx.imageSmoothingEnabled = false;
  try {
    ctx.drawImage(media, sx, sy, sw, sh, 0, 0, width, height);
  } catch (err) {
    console.warn('region grab failed', err);
    return null;
  }
  const image = ctx.getImageData(0, 0, width, height);
  return { data: new Uint8Array(image.data.buffer), width, height };
}

/** Draw the media into the offscreen canvas, scaled down to MAX_EDGE. */
function grabFrame(media) {
  const sourceWidth = media.videoWidth || media.naturalWidth || 0;
  const sourceHeight = media.videoHeight || media.naturalHeight || 0;
  if (!sourceWidth || !sourceHeight) return null;
  const scale = Math.min(1, MAX_EDGE / Math.max(sourceWidth, sourceHeight));
  const width = Math.max(1, Math.round(sourceWidth * scale));
  const height = Math.max(1, Math.round(sourceHeight * scale));
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  const ctx = canvas.getContext('2d', { willReadFrequently: true });
  ctx.save();
  if (state.mirror) {
    ctx.translate(width, 0);
    ctx.scale(-1, 1);
  }
  ctx.drawImage(media, 0, 0, width, height);
  ctx.restore();
  const image = ctx.getImageData(0, 0, width, height);
  return {
    data: new Uint8Array(image.data.buffer),
    width,
    height,
  };
}

function currentMedia() {
  if (state.debug) {
    if (state.debug.kind === 'video') {
      const video = state.debug.element;
      return video.readyState >= 2 && video.videoWidth > 0 ? video : null;
    }
    if (state.debug.kind === 'images') {
      const item = state.debug.images[state.debug.index];
      return item && item.element.complete && item.element.naturalWidth > 0
        ? item.element
        : null;
    }
  }
  const video = el.video;
  return video.readyState >= 2 && video.videoWidth > 0 ? video : null;
}

function processFrame(frame) {
  if (state.mode === 'audio') {
    return feedAudioFrame(frame);
  }
  return feedFileFrame(frame);
}

/** Download the current camera frame as PNG (remote diagnosis of detection problems). */
function saveSnapshot() {
  const media = currentMedia();
  const width = media ? media.videoWidth || media.naturalWidth || 0 : 0;
  const height = media ? media.videoHeight || media.naturalHeight || 0 : 0;
  if (!media || !width || !height) {
    showNotice('还没有可保存的画面，请先点「开始」。', { error: true });
    return;
  }
  const snapshot = document.createElement('canvas');
  snapshot.width = width;
  snapshot.height = height;
  const sctx = snapshot.getContext('2d');
  sctx.drawImage(media, 0, 0, width, height);
  const name = 'receiver-frame-' + width + 'x' + height + '-' + Date.now() + '.png';
  snapshot.toBlob((blob) => {
    if (!blob) {
      showNotice('保存画面失败（浏览器不支持导出）。', { error: true });
      return;
    }
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement('a');
    anchor.href = url;
    anchor.download = name;
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    showNotice('已保存 ' + width + '×' + height + ' 的原始画面（' + name + '）。', {});
  }, 'image/png');
}

// ---------------------------------------------------------------------------
// File profile
// ---------------------------------------------------------------------------

function feedFileFrame(frame) {
  if (!state.fileReceiver) return 0;
  const status = parseJson(
    state.fileReceiver.feed_rgba(frame.data, frame.width, frame.height),
  );
  if (!status) return 0;
  updateFileUi(status);
  if (status.state === 'done') {
    finishFile(status);
    return Number(status.codes) || 0;
  }
  // While the file tab is active, sample the audio decoder now and then so a stream
  // sender is detected and offered to the user. Duplicates are ignored by the decoder.
  if (!state.audioDescriptor && state.frameCount % AUDIO_PROBE_EVERY === 0) {
    probeAudioFrame(frame);
  }
  return Number(status.codes) || 0;
}

function probeAudioFrame(frame) {
  if (!state.audioReceiver) return;
  const status = parseJson(
    state.audioReceiver.feed_rgba(frame.data, frame.width, frame.height),
  );
  if (status && status.state === 'descriptor') onAudioDescriptor(status.desc);
}

function updateFileUi(status) {
  if (!status) {
    el.fileBar.style.width = '0%';
    return;
  }
  const needed = Number(status.needed) || 0;
  const received = Number(status.received) || 0;
  const ratio =
    status.state === 'done' ? 1 : needed > 0 ? Math.min(1, received / needed) : 0;
  el.fileBar.style.width = (ratio * 100).toFixed(1) + '%';
  el.fileProgress.textContent =
    received + ' / ' + needed + ' 帧 (' + Math.round(ratio * 100) + '%)';
  el.fileCodes.textContent = String(status.total_codes ?? status.codes ?? 0);
  el.fileIgnored.textContent = String(status.total_ignored ?? status.ignored ?? 0);
  el.fileFrames.textContent = String(status.frames ?? 0);

  if (status.error) {
    el.fileStatus.textContent = '当前帧被拒绝：' + status.error;
    el.fileStatus.className = 'status bad';
  } else if (status.state === 'done') {
    el.fileStatus.textContent = '接收完成，正在校验并下载…';
    el.fileStatus.className = 'status ok';
  } else if (received === 0) {
    el.fileStatus.textContent = '正在寻找二维码…（对准发送端屏幕，保持画面稳定）';
    el.fileStatus.className = 'status';
  } else {
    el.fileStatus.textContent = '接收中… 请让二维码保持在画面内';
    el.fileStatus.className = 'status';
  }
}

function finishFile(status) {
  if (state.fileDone || !state.fileReceiver) return;
  const bytes = state.fileReceiver.take_file();
  if (!bytes) return;
  state.fileDone = true;
  const file = status.file || {};
  const name = file.name || state.fileReceiver.filename() || 'received.bin';
  const size = Number(file.size) || bytes.length;

  el.fileName.textContent = name;
  el.fileSize.textContent = formatBytes(size);
  el.fileDone.classList.remove('hidden');
  el.fileStatus.textContent =
    '接收完成 · ' + name + ' · ' + formatBytes(size) + ' · 已自动下载。';
  el.fileStatus.className = 'status ok';

  const blob = new Blob([bytes], { type: 'application/octet-stream' });
  const url = URL.createObjectURL(blob);
  el.fileDownload.href = url;
  el.fileDownload.download = name;
  triggerDownload(url, name);
  stop();
}

function resetFile() {
  if (!state.fileReceiver) return;
  state.fileReceiver.reset();
  state.fileDone = false;
  el.fileDone.classList.add('hidden');
  const href = el.fileDownload.getAttribute('href');
  if (href) URL.revokeObjectURL(href);
  el.fileDownload.removeAttribute('href');
  updateFileUi(null);
  el.fileStatus.textContent = '等待二维码…';
  el.fileStatus.className = 'status';
  el.fileCodes.textContent = '0';
  el.fileIgnored.textContent = '0';
  el.fileFrames.textContent = '0';
  el.fileProgress.textContent = '0 / 0 帧 (0%)';
}

// ---------------------------------------------------------------------------
// Audio profile
// ---------------------------------------------------------------------------

function feedAudioFrame(frame) {
  if (!state.audioReceiver) return 0;
  const status = parseJson(
    state.audioReceiver.feed_rgba(frame.data, frame.width, frame.height),
  );
  if (!status) return 0;
  if (status.state === 'descriptor') onAudioDescriptor(status.desc);
  if (status.stats && status.stats.codes !== undefined) {
    state.audioCodes = Number(status.stats.codes) || 0;
  }
  if (status.error) setAudioStatus('当前帧被拒绝：' + status.error, 'bad');
  drainAudio();
  return Number(status.codes) || 0;
}

function drainAudio() {
  if (!state.audioReceiver || !state.audio) return;
  const pcm = state.audioReceiver.take_pcm();
  const info = parseJson(state.audioReceiver.take_info());
  if (!info) return;
  const chunks = Array.isArray(info.chunks) ? info.chunks : [];
  if (chunks.length === 0) return;

  if (!state.audioEnabled) {
    state.audioDiscarded += chunks.length;
    setAudioStatus(
      '已收到 ' + state.audioDiscarded + ' 个音频块，但声音未启用。点击「启用声音」开始播放。',
      '',
    );
    return;
  }

  const result = state.audio.play(chunks, pcm, info);
  if (result.ok > 0) {
    setAudioStatus('正在接收并播放。', 'ok');
  } else if (result.dropped > 0) {
    setAudioStatus('当前批次全部丢块，时间轴继续向前。', 'bad');
  }
}

function onAudioDescriptor(desc) {
  if (!desc) return;
  state.audioDescriptor = desc;
  if (state.audio) state.audio.setDescriptor(desc);
  renderAudioDescriptor(desc);
  if (state.mode === 'file') {
    showNotice(
      '检测到音频流「' +
        (desc.name || '未命名') +
        '」 · ' +
        desc.rate +
        ' Hz / ' +
        desc.chunk_ms +
        ' ms 每块 · 可切换到音频接收。',
      { action: 'audio' },
    );
  } else {
    hideNotice();
    setAudioStatus(
      state.audioEnabled
        ? '正在接收并播放。'
        : '已识别音频流，点击「启用声音」开始播放。',
      '',
    );
  }
}

function renderAudioDescriptor(desc) {
  const parts = [
    desc.name || '未命名',
    desc.rate + ' Hz',
    desc.chunk_ms + ' ms/块',
    desc.shards + '+' + desc.parity + ' 分片',
    desc.total_chunks ? desc.total_chunks + ' 块/轮' : '直播',
  ];
  el.audioDesc.textContent = '流描述：' + parts.join(' · ');
  el.audioDesc.className = 'desc';
}

async function enableAudio() {
  if (!state.audio) return;
  await state.audio.ensureContext();
  state.audioEnabled = true;
  el.btnAudio.disabled = true;
  el.audioState.textContent = '运行中 · ' + state.audio.context.state;
  state.audioDiscarded = 0;
  setAudioStatus(
    state.audioDescriptor ? '正在接收并播放。' : '声音已启用，等待音频流…',
    state.audioDescriptor ? 'ok' : '',
  );
}

function updateAudioUi() {
  if (!state.audio) return;
  const stats = state.audio.stats();
  el.audioBuffer.textContent = stats.bufferSec.toFixed(2) + ' s';
  el.audioLatency.textContent = state.audioEnabled
    ? Math.round(stats.latencyMs) + ' ms'
    : '— ms';
  el.audioDropped.textContent = String(stats.chunksDropped);
  el.audioPlayed.textContent = stats.playedSec.toFixed(1) + ' s';
  el.audioChunks.textContent = String(stats.chunksOk);
  el.audioCodes.textContent = String(state.audioCodes);
  if (state.audioEnabled && state.audio.context) {
    el.audioState.textContent = '运行中 · ' + state.audio.context.state;
  }
}

function setAudioStatus(text, kind) {
  el.audioStatus.textContent = text;
  el.audioStatus.className = 'status' + (kind ? ' ' + kind : '');
}

// ---------------------------------------------------------------------------
// Start / stop / mode switching
// ---------------------------------------------------------------------------

async function start() {
  if (!state.fileReceiver || state.running) return;
  hideNotice();
  // The first AudioContext creation must happen inside the click gesture.
  if (state.mode === 'audio') {
    try {
      await enableAudio();
    } catch (err) {
      setAudioStatus('音频初始化失败：' + errorText(err), 'bad');
    }
  }
  state.running = true;
  state.fpsWindow = [];
  state.noCodeFrames = 0;
  el.btnStart.disabled = true;
  el.btnStop.disabled = false;
  if (el.btnSnapshot) el.btnSnapshot.disabled = false;

  if (state.debug) {
    if (state.debug.kind === 'images') {
      state.debug.index = 0;
      updateDebugPreview();
    } else if (state.debug.kind === 'video') {
      try {
        await state.debug.element.play();
      } catch (err) {
        console.warn('debug video play failed', err);
      }
    }
    setStageHint('');
  } else {
    await startCamera();
    if (!state.running) return;
  }
  scheduleNext(0);
  updateCaptureBadge();
}

async function startCamera() {
  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
    showNotice(
      '当前环境不支持摄像头（需要 https 或 localhost）。可改用「本地调试源」视频/图片。',
      { error: true },
    );
    stop();
    return;
  }
  try {
    const baseVideo = {
      facingMode: { ideal: 'environment' },
      width: { ideal: 1920 },
      height: { ideal: 1080 },
    };
    let stream;
    try {
      // Continuous autofocus helps a lot when reading a screen; some browsers reject
      // the `advanced` block, hence the fallback below.
      stream = await navigator.mediaDevices.getUserMedia({
        video: { ...baseVideo, advanced: [{ focusMode: 'continuous' }] },
        audio: false,
      });
    } catch (advancedError) {
      console.warn('advanced camera constraints rejected, retrying basic', advancedError);
      stream = await navigator.mediaDevices.getUserMedia({ video: baseVideo, audio: false });
    }
    state.stream = stream;
    el.video.srcObject = stream;
    await el.video.play();
    if (el.btnSnapshot) el.btnSnapshot.disabled = false;
    setStageHint('');
  } catch (err) {
    console.error('getUserMedia failed', err);
    showNotice(
      '无法打开摄像头：' +
        errorText(err) +
        '。可改用「本地调试源」视频/图片走同一条解码链路。',
      { error: true },
    );
    stop();
  }
}

function stop() {
  state.running = false;
  if (state.loopTimer) {
    clearTimeout(state.loopTimer);
    state.loopTimer = null;
  }
  if (state.stream) {
    for (const track of state.stream.getTracks()) track.stop();
    state.stream = null;
  }
  el.video.srcObject = null;
  if (state.debug && state.debug.kind === 'video') {
    try {
      state.debug.element.pause();
    } catch (err) {
      // ignore
    }
  }
  el.btnStart.disabled = false;
  el.btnStop.disabled = true;
  if (el.btnSnapshot) el.btnSnapshot.disabled = true;
  updateCaptureBadge();
  setStageHint(
    state.debug
      ? '已停止 · 再点「开始」继续扫描'
      : '未开始 · 点击「开始」并允许摄像头权限',
  );
}

function switchMode(mode) {
  if (mode === state.mode) return;
  state.mode = mode;
  renderMode();
  if (mode === 'audio') {
    if (state.audioDescriptor) {
      setAudioStatus(
        state.audioEnabled
          ? '正在接收并播放。'
          : '已识别音频流，点击「启用声音」开始播放。',
        '',
      );
    } else {
      setAudioStatus('等待音频流…', '');
    }
  }
}

function renderMode() {
  const audio = state.mode === 'audio';
  el.tabFile.classList.toggle('active', !audio);
  el.tabAudio.classList.toggle('active', audio);
  el.paneFile.classList.toggle('hidden', audio);
  el.paneAudio.classList.toggle('hidden', !audio);
}

function updateCaptureBadge() {
  if (!state.running) {
    el.captureState.textContent = '未采集';
    return;
  }
  const now = performance.now();
  state.fpsWindow = state.fpsWindow.filter((stamp) => now - stamp < 1500);
  const fps = state.fpsWindow.length / 1.5;
  const dims = state.lastFrame
    ? state.lastFrame.width + '×' + state.lastFrame.height
    : '—';
  el.captureState.textContent =
    fps.toFixed(1) +
    ' fps · ' +
    dims +
    (state.lastDecodeMs > 0 ? ' · 解码 ' + Math.round(state.lastDecodeMs) + ' ms' : '') +
    (state.lastDecodePath ? ' · ' + state.lastDecodePath : '');
}

// ---------------------------------------------------------------------------
// Debug source (local video / image) – uses the exact same decoding path.
// ---------------------------------------------------------------------------

async function loadDebugFiles(fileList) {
  const files = Array.from(fileList || []);
  if (files.length === 0) return;
  stop();
  discardDebug();
  const first = files[0];
  const isVideo =
    String(first.type || '').startsWith('video/') ||
    /\.(mp4|m4v|webm|mov|mkv|ogv|avi)$/i.test(first.name);

  if (isVideo) {
    const video = el.debugVideo;
    const url = URL.createObjectURL(first);
    video.src = url;
    video.loop = true;
    video.muted = true;
    el.debugVideo.classList.remove('hidden');
    el.debugImage.classList.add('hidden');
    el.video.classList.add('hidden');
    state.debug = { kind: 'video', element: video, name: first.name, url };
    el.btnClearDebug.disabled = false;
    try {
      await video.play();
    } catch (err) {
      console.warn('debug video autoplay failed', err);
    }
    setStageHint('调试视频：' + first.name + '\n点击「开始」开始解码');
  } else {
    const images = [];
    for (const file of files) {
      const url = URL.createObjectURL(file);
      const image = new Image();
      image.src = url;
      try {
        await image.decode();
      } catch (err) {
        console.warn('debug image decode failed', file.name, err);
      }
      images.push({ element: image, name: file.name, url });
    }
    if (images.length === 0) return;
    el.debugVideo.classList.add('hidden');
    el.debugImage.classList.remove('hidden');
    el.video.classList.add('hidden');
    state.debug = { kind: 'images', images, index: 0, name: files.map((f) => f.name).join(', ') };
    el.btnClearDebug.disabled = false;
    updateDebugPreview();
    setStageHint('调试图片 ×' + images.length + '\n点击「开始」逐张扫描');
  }
  applyMirror();
  updateCaptureBadge();
}

function advanceImageDebug() {
  const debug = state.debug;
  if (!debug || debug.kind !== 'images') return;
  debug.index += 1;
  if (debug.index >= debug.images.length) {
    debug.index = debug.images.length - 1;
    const frames = state.frameCount;
    stop();
    setStageHint(
      '已扫描 ' + debug.images.length + ' 张图片（共采集 ' + frames + ' 帧）\n可选择其他图片或改用摄像头',
    );
    return;
  }
  updateDebugPreview();
  setStageHint(
    '扫描 ' + (debug.index + 1) + ' / ' + debug.images.length + '：' +
      debug.images[debug.index].name,
  );
}

function updateDebugPreview() {
  if (!state.debug) return;
  if (state.debug.kind === 'images') {
    const item = state.debug.images[state.debug.index];
    if (item) el.debugImage.src = item.url;
  }
}

function discardDebug() {
  const debug = state.debug;
  if (!debug) return;
  if (debug.kind === 'video') {
    try {
      debug.element.pause();
    } catch (err) {
      // ignore
    }
    debug.element.removeAttribute('src');
    try {
      debug.element.load();
    } catch (err) {
      // ignore
    }
    URL.revokeObjectURL(debug.url);
  } else if (debug.kind === 'images') {
    for (const item of debug.images) URL.revokeObjectURL(item.url);
  }
  state.debug = null;
}

function clearDebug() {
  stop();
  discardDebug();
  el.debugVideo.classList.add('hidden');
  el.debugImage.classList.add('hidden');
  el.video.classList.remove('hidden');
  el.inputDebug.value = '';
  el.btnClearDebug.disabled = true;
  setStageHint('未开始 · 点击「开始」并允许摄像头权限');
  updateCaptureBadge();
}

function applyMirror() {
  el.video.classList.toggle('mirrored', state.mirror);
  el.debugVideo.classList.toggle('mirrored', state.mirror);
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

function setStageHint(text) {
  if (!text) {
    el.stageHint.classList.add('hidden');
    return;
  }
  el.stageHint.textContent = text;
  el.stageHint.classList.remove('hidden');
}

function showNotice(text, options = {}) {
  el.noticeText.textContent = text;
  el.notice.className = 'notice' + (options.error ? ' bad' : '');
  el.notice.classList.remove('hidden');
  if (options.action === 'audio') {
    el.noticeAction.classList.remove('hidden');
  } else {
    el.noticeAction.classList.add('hidden');
  }
}

function hideNotice() {
  el.notice.classList.add('hidden');
}

function parseJson(text) {
  try {
    return JSON.parse(text);
  } catch (err) {
    console.error('wasm returned invalid JSON', err, text);
    return null;
  }
}

function triggerDownload(url, name) {
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = name;
  anchor.style.display = 'none';
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
}

function formatBytes(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return value + ' B';
  if (value < 1024 * 1024) return (value / 1024).toFixed(1) + ' KiB';
  return (value / 1024 / 1024).toFixed(2) + ' MiB';
}

function errorText(err) {
  if (!err) return '未知错误';
  return err.message || String(err);
}

boot();
