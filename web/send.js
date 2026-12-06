// Browser sender page: encode a file or audio clip with WASM and loop QR frames.
//
// The page is a static ES module (no bundler, no dependencies). The heavy lifting —
// container sealing, fountain coding, QR matrix generation, ADPCM/stream encoding —
// happens in web/pkg/ct_wasm.js (WasmFileSender / WasmAudioSender). This module only:
//
//   * reads the user file (File API) or decodes audio (Web Audio),
//   * feeds the sender, turns `luma()` into an ImageData (reused!) and scales it with CSS,
//   * paces the frame loop with setTimeout + drift correction,
//   * keeps the progress bar / status line / chrome auto-hide in sync.
//
// It deliberately imports the wasm module dynamically so a missing or stale
// `web/pkg/ct_wasm.js` produces a readable Chinese error instead of a blank page.

const FILE_LIMIT = 1024 * 1024; // same limit as WasmFileSender / ct send default
const HIDE_UI_MS = 3000;
const FPS_LADDER = [10, 8, 6];
const FRAME_BUDGET_MULTIPLIER = 1.5;
const AUDIO_ASSUMED_BYTES_PER_SEC = 8 * 1024; // rough optical-link goodput assumption
const MEASURE_WINDOW_MS = 2000;
const HINT_REVERT_MS = 8000;

const DEFAULT_HINTS = {
  file: '文件模式：帧序列轮播 · 空格 播放/暂停 · F 全屏 · ←/→ 后退/前进 5 帧',
  audio: '音频模式：帧率锁定，声音为窄带对讲机音质 · 空格 播放/暂停 · F 全屏 · ←/→ 后退/前进 5 秒',
};

const el = {};
const state = {
  ready: false,
  mode: 'file',
  sender: null,
  info: null,
  playing: false,
  loop: true,
  busy: false,
  // File mode
  seq: 0,
  displayedFileFrame: 0,
  // Audio mode
  audioBaseMs: 0,
  audioFramesSinceSeek: 0,
  audioEnded: false,
  // Loop pacing
  timer: null,
  nextAt: 0,
  targetFps: 10,
  fpsLocked: false,
  renderTimes: [],
  fpsWindow: [],
  measuredFps: 0,
  lastRenderMs: 0,
  slowWarned: false,
  // UI bookkeeping
  lastUiAt: 0,
  hintTimer: null,
  toastTimer: null,
  uiHideTimer: null,
  pointerInside: false,
  seekDragging: false,
  pendingSeek: null,
  lastSeek: null,
};

let canvas = null;
let ctx = null;
const imageDataCache = new Map(); // side -> ImageData, reused across frames

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

async function boot() {
  cacheElements();
  canvas = el.qrCanvas;
  ctx = canvas.getContext('2d', { alpha: false });
  bindEvents();
  resetUi();
  updateStatus(true);

  try {
    // Dynamic import: also lets us show a Chinese error when the bundle is stale.
    const module = await import('./pkg/ct_wasm.js');
    await module.default();
    if (
      typeof module.WasmFileSender !== 'function' ||
      typeof module.WasmAudioSender !== 'function'
    ) {
      throw new Error('pkg/ct_wasm.js 中没有 WasmFileSender / WasmAudioSender 导出');
    }
    state.wasm = module;
    state.ready = true;
    el.wasmState.textContent = 'WASM 就绪';
    el.wasmState.className = 'badge ok';
    el.btnFile.disabled = false;
    el.btnAudioFile.disabled = false;
  } catch (err) {
    console.error('WASM 初始化失败', err);
    el.wasmState.textContent = 'WASM 加载失败';
    el.wasmState.className = 'badge bad';
    showError(
      'WASM 加载失败：' +
        errorText(err) +
        '（请确认 ./pkg/ct_wasm.js 已随页面构建；本地可运行 scripts/build-wasm.ps1）',
    );
    el.btnFile.disabled = true;
    el.btnAudioFile.disabled = true;
  }
  showChrome();
}

function cacheElements() {
  const ids = {
    wasmState: 'wasm-state',
    tabFile: 'tab-file',
    tabAudio: 'tab-audio',
    fileOptions: 'file-options',
    audioOptions: 'audio-options',
    empty: 'empty',
    toast: 'toast',
    toastText: 'toast-text',
    loader: 'loader',
    loaderText: 'loader-text',
    controls: 'controls',
    qrCanvas: 'qr-canvas',
    qrWrap: 'qr-wrap',
    btnPlay: 'btn-play',
    btnRestart: 'btn-restart',
    btnFullscreen: 'btn-fullscreen',
    chkLoop: 'chk-loop',
    inputFile: 'input-file',
    btnFile: 'btn-file',
    selProfile: 'sel-profile',
    inputAudio: 'input-audio',
    btnAudioFile: 'btn-audio-file',
    selPreset: 'sel-preset',
    seek: 'seek',
    timeLabel: 'time-label',
    statMode: 'stat-mode',
    statFrames: 'stat-frames',
    statFps: 'stat-fps',
    statSession: 'stat-session',
    statDetail: 'stat-detail',
    statHint: 'stat-hint',
  };
  for (const [key, id] of Object.entries(ids)) {
    el[key] = document.getElementById(id);
  }
}

function bindEvents() {
  el.tabFile.addEventListener('click', () => switchMode('file'));
  el.tabAudio.addEventListener('click', () => switchMode('audio'));

  el.btnFile.addEventListener('click', () => el.inputFile.click());
  el.btnAudioFile.addEventListener('click', () => el.inputAudio.click());
  el.inputFile.addEventListener('change', () => {
    const file = el.inputFile.files && el.inputFile.files[0];
    prepareFile(file).catch((err) => handlePrepareError('文件', err));
  });
  el.inputAudio.addEventListener('change', () => {
    const file = el.inputAudio.files && el.inputAudio.files[0];
    prepareAudio(file).catch((err) => handlePrepareError('音频', err));
  });

  el.btnPlay.addEventListener('click', togglePlay);
  el.btnRestart.addEventListener('click', restart);
  el.btnFullscreen.addEventListener('click', toggleFullscreen);
  el.chkLoop.addEventListener('change', () => {
    state.loop = el.chkLoop.checked;
    state.audioEnded = false;
    setHint(state.loop ? '已开启循环播放。' : '已关闭循环：播完一轮后暂停。', 4000);
    updateStatus(true);
  });

  el.seek.addEventListener('pointerdown', () => {
    state.seekDragging = true;
  });
  el.seek.addEventListener('input', onSeekInput);
  el.seek.addEventListener('change', () => {
    state.seekDragging = false;
    applySeekFromSlider();
  });
  el.seek.addEventListener('pointerup', () => {
    state.seekDragging = false;
    applySeekFromSlider();
  });
  el.seek.addEventListener('pointercancel', () => {
    state.seekDragging = false;
  });

  el.selProfile.addEventListener('change', () => {
    if (state.mode === 'file' && state.sender) {
      setHint('编码档已修改，重新选择文件后生效。');
    }
  });
  el.selPreset.addEventListener('change', () => {
    if (state.mode === 'audio' && state.sender) {
      setHint('音频预设已修改，重新选择音频后生效。');
    }
  });

  el.toast.addEventListener('click', hideError);
  document.addEventListener('fullscreenchange', () => {
    el.btnFullscreen.textContent = document.fullscreenElement ? '退出全屏' : '全屏';
    showChrome();
  });

  // Chrome auto-hide: any activity brings the bottom bar back.
  const wake = () => showChrome();
  window.addEventListener('mousemove', wake, { passive: true });
  window.addEventListener('pointerdown', wake, { passive: true });
  window.addEventListener('touchstart', wake, { passive: true });
  window.addEventListener('resize', fitCanvas);
  if (typeof ResizeObserver === 'function' && el.qrWrap) {
    new ResizeObserver(fitCanvas).observe(el.qrWrap);
  }
  document.addEventListener('keydown', onKeyDown);
  el.controls.addEventListener('mouseenter', () => {
    state.pointerInside = true;
    showChrome();
  });
  el.controls.addEventListener('mouseleave', () => {
    state.pointerInside = false;
    showChrome();
  });
}

// ---------------------------------------------------------------------------
// Mode switching and reset
// ---------------------------------------------------------------------------

function switchMode(mode) {
  if (mode === state.mode || state.busy) return;
  clearSender();
  state.mode = mode;
  const isAudio = mode === 'audio';
  el.tabFile.classList.toggle('active', !isAudio);
  el.tabAudio.classList.toggle('active', isAudio);
  el.fileOptions.classList.toggle('hidden', isAudio);
  el.audioOptions.classList.toggle('hidden', !isAudio);
  el.empty.querySelector('.send-empty-title').textContent = isAudio
    ? '选择音频文件，开始轮播音频流二维码'
    : '选择文件，开始轮播二维码';
  setHint(DEFAULT_HINTS[mode], 0);
  updateStatus(true);
  showChrome();
}

function clearSender() {
  pause();
  state.sender = null;
  state.info = null;
  state.seq = 0;
  state.displayedFileFrame = 0;
  state.audioBaseMs = 0;
  state.audioFramesSinceSeek = 0;
  state.audioEnded = false;
  state.renderTimes = [];
  state.fpsWindow = [];
  state.measuredFps = 0;
  state.lastRenderMs = 0;
  state.slowWarned = false;
  state.seekDragging = false;
  state.pendingSeek = null;
  if (canvas) canvas.classList.add('hidden');
  el.empty.classList.remove('hidden');
  updateStatus(true);
}

function resetUi() {
  el.btnFile.disabled = true;
  el.btnAudioFile.disabled = true;
  el.btnPlay.disabled = true;
  el.btnRestart.disabled = true;
  el.seek.disabled = true;
  el.seek.min = '0';
  el.seek.max = '0';
  el.seek.value = '0';
  el.timeLabel.textContent = '0 / 0';
  el.statMode.textContent = '空闲';
  el.statMode.className = 'badge';
  el.statFrames.textContent = '未开始';
  el.statFps.textContent = '— fps';
  el.statSession.textContent = '会话 —';
  el.statDetail.textContent = '';
  el.statHint.textContent = DEFAULT_HINTS.file;
  el.chkLoop.checked = state.loop;
}

// ---------------------------------------------------------------------------
// File mode
// ---------------------------------------------------------------------------

async function prepareFile(file) {
  if (!file || state.busy) return;
  if (!state.ready) {
    showError('WASM 尚未就绪，请稍候再试。');
    return;
  }
  hideError();
  if (file.size > FILE_LIMIT) {
    showError(
      '文件「' + file.name + '」' + formatBytes(file.size) + '，超过 1 MiB 上限，请选择更小的文件。',
    );
    el.inputFile.value = '';
    return;
  }
  if (file.size === 0) {
    showError('文件「' + file.name + '」为空，没有可传输的内容。');
    el.inputFile.value = '';
    return;
  }

  clearSender();
  state.busy = true;
  showLoader('正在读取 ' + file.name + '（' + formatBytes(file.size) + '）…');
  showChrome();
  await nextPaint();

  try {
    const buffer = await file.arrayBuffer();
    setLoaderText('正在编码 ' + file.name + '，请稍候…');
    await nextPaint();
    const sender = new state.wasm.WasmFileSender(
      new Uint8Array(buffer),
      file.name,
      el.selProfile.value,
    );
    const info = JSON.parse(sender.info());
    state.sender = sender;
    state.info = info;
    state.mode = 'file';
    state.baseFps = FPS_LADDER[0];
    state.targetFps = FPS_LADDER[0];
    state.fpsLocked = false;
    state.seq = 0;
    state.displayedFileFrame = 0;
    state.renderTimes = [];
    state.fpsWindow = [];
    state.measuredFps = 0;
    state.slowWarned = false;
    setHint(
      '已就绪：' +
        info.name +
        ' · ' +
        info.frames +
        ' 帧 · 每页 35 帧 ≈ ' +
        Math.ceil(info.frames / 35) +
        ' 页 · 会话 ' +
        formatSession(info.session),
    );
    updateStatus(true);
    hideLoader();
    state.busy = false;
    play();
  } catch (err) {
    console.error('文件编码失败', err);
    hideLoader();
    state.busy = false;
    clearSender();
    showError('文件编码失败：' + errorText(err));
  } finally {
    el.inputFile.value = '';
  }
}

// ---------------------------------------------------------------------------
// Audio mode
// ---------------------------------------------------------------------------

async function prepareAudio(file) {
  if (!file || state.busy) return;
  if (!state.ready) {
    showError('WASM 尚未就绪，请稍候再试。');
    return;
  }
  hideError();

  clearSender();
  state.busy = true;
  showLoader('正在解码音频 ' + file.name + '…');
  showChrome();
  await nextPaint();

  try {
    const arrayBuffer = await file.arrayBuffer();
    const AudioCtor = window.AudioContext || window.webkitAudioContext;
    if (!AudioCtor) throw new Error('当前浏览器不支持 Web Audio');
    const decodeCtx = new AudioCtor();
    let decoded;
    try {
      decoded = await decodeAudioData(decodeCtx, arrayBuffer);
    } finally {
      if (decodeCtx.close) {
        decodeCtx.close().catch(() => {});
      }
    }
    if (!decoded || !decoded.length) throw new Error('音频解码结果为空');
    if (decoded.duration > 600) throw new Error('音频太长（上限约 10 分钟）');

    setLoaderText('正在重采样到 8 kHz 单声道…');
    await nextPaint();
    const mono = mixToMono(decoded);
    let pcm = mono;
    let sampleRate = decoded.sampleRate;
    let resampleNote = '';
    try {
      const targetRate = 8000;
      const OfflineCtor = window.OfflineAudioContext || window.webkitOfflineAudioContext;
      if (!OfflineCtor) throw new Error('浏览器不支持 OfflineAudioContext');
      const frameCount = Math.max(1, Math.ceil(decoded.duration * targetRate));
      const offline = new OfflineCtor(1, frameCount, targetRate);
      const sourceBuffer = offline.createBuffer(1, mono.length, decoded.sampleRate);
      sourceBuffer.copyToChannel(mono, 0);
      const source = offline.createBufferSource();
      source.buffer = sourceBuffer;
      source.connect(offline.destination);
      source.start(0);
      const rendered = await offline.startRendering();
      pcm = rendered.getChannelData(0);
      sampleRate = targetRate;
    } catch (resampleErr) {
      console.warn('浏览器离线重采样失败，交给 WASM 内部重采样', resampleErr);
      resampleNote = '浏览器 8 kHz 重采样不可用，已交给 WASM 内部重采样。';
    }

    setLoaderText('正在编码音频二维码…');
    await nextPaint();
    const sender = new state.wasm.WasmAudioSender(
      pcm,
      sampleRate,
      el.selPreset.value,
      file.name,
    );
    const info = JSON.parse(sender.info());
    state.sender = sender;
    state.info = info;
    state.mode = 'audio';
    state.baseFps = Number(info.fps) || 10;
    state.targetFps = state.baseFps;
    state.fpsLocked = true;
    state.seq = 0;
    state.audioBaseMs = 0;
    state.audioFramesSinceSeek = 0;
    state.audioEnded = false;
    state.renderTimes = [];
    state.fpsWindow = [];
    state.measuredFps = 0;
    state.slowWarned = false;
    const margin = realtimeMargin(info);
    setHint(
      (resampleNote ? resampleNote + ' ' : '') +
        '窄带对讲机音质（' +
        info.rate +
        ' Hz · ' +
        info.chunk_ms +
        ' ms/块）· ' +
        margin,
      0,
    );
    updateStatus(true);
    hideLoader();
    state.busy = false;
    play();
  } catch (err) {
    console.error('音频处理失败', err);
    hideLoader();
    state.busy = false;
    clearSender();
    showError('音频处理失败：' + errorText(err));
  } finally {
    el.inputAudio.value = '';
  }
}

function decodeAudioData(ctx, arrayBuffer) {
  return new Promise((resolve, reject) => {
    try {
      const maybe = ctx.decodeAudioData(arrayBuffer.slice(0), resolve, reject);
      if (maybe && typeof maybe.then === 'function') {
        maybe.then(resolve, reject);
      }
    } catch (err) {
      reject(err);
    }
  });
}

function mixToMono(audioBuffer) {
  const channels = Math.max(1, audioBuffer.numberOfChannels || 1);
  if (channels === 1) {
    return audioBuffer.getChannelData(0).slice();
  }
  const length = audioBuffer.length;
  const out = new Float32Array(length);
  for (let channel = 0; channel < channels; channel += 1) {
    const data = audioBuffer.getChannelData(channel);
    for (let i = 0; i < length; i += 1) out[i] += data[i];
  }
  const scale = 1 / channels;
  for (let i = 0; i < length; i += 1) out[i] *= scale;
  return out;
}

// ---------------------------------------------------------------------------
// Playback loop
// ---------------------------------------------------------------------------

function play() {
  if (!state.sender || state.playing || state.busy) return;
  if (state.mode === 'audio' && state.audioEnded) {
    restart();
  }
  state.playing = true;
  state.fpsWindow = [];
  el.btnPlay.textContent = '暂停';
  state.nextAt = performance.now();
  if (state.timer) {
    clearTimeout(state.timer);
    state.timer = null;
  }
  state.timer = setTimeout(tick, 0);
  updateStatus(true);
}

function pause() {
  if (state.timer) {
    clearTimeout(state.timer);
    state.timer = null;
  }
  if (!state.playing) {
    updateStatus(true);
    return;
  }
  state.playing = false;
  el.btnPlay.textContent = '播放';
  updateStatus(true);
  showChrome();
}

function togglePlay() {
  if (!state.sender) return;
  if (state.playing) pause();
  else play();
}

function tick() {
  state.timer = null;
  if (!state.playing || !state.sender) return;
  const now = performance.now();
  if (now + 4 < state.nextAt) {
    state.timer = setTimeout(tick, Math.max(0, state.nextAt - now));
    return;
  }

  let advanced = false;
  try {
    advanced = advanceOneFrame();
  } catch (err) {
    console.error('渲染失败', err);
    showError('二维码渲染失败：' + errorText(err));
    pause();
    return;
  }
  if (!advanced) return;

  maybeAdaptFps();
  updateStatus(false);

  if (!state.playing) return;
  const interval = 1000 / state.targetFps;
  state.nextAt += interval;
  const after = performance.now();
  if (state.nextAt <= after) {
    // We are behind schedule (slow render / throttled tab): resync instead of
    // accumulating a growing queue of overdue frames.
    state.nextAt = after + interval;
  }
  state.timer = setTimeout(tick, Math.max(0, state.nextAt - performance.now()));
}

/** Render exactly one frame and advance the cursor. Returns false when playback stopped. */
function advanceOneFrame() {
  if (state.mode === 'file') {
    const frames = Math.max(1, state.info.frames | 0);
    if (state.seq >= frames) {
      if (!state.loop) {
        pause();
        setHint('已播完文件，点击「重启」可重新发送。', 0);
        updateStatus(true);
        return false;
      }
      state.seq = 0;
    }
    const shown = state.seq;
    renderFrame(shown);
    state.displayedFileFrame = shown;
    const next = shown + 1;
    state.seq = next >= frames ? (state.loop ? 0 : frames) : next;
    return true;
  }

  // Audio: sequence numbers grow forever; seek only rotates the content offset.
  const info = state.info;
  const perFrameMs = info.chunk_ms / Math.max(1, info.frames_per_chunk | 0);
  const nextContentMs =
    state.audioBaseMs + (state.audioFramesSinceSeek + 1) * perFrameMs;
  if (!state.loop && nextContentMs > info.duration_ms) {
    state.audioEnded = true;
    pause();
    setHint('已播完一轮音频，打开「循环」可继续。', 0);
    updateStatus(true);
    return false;
  }
  renderFrame(state.seq);
  state.seq += 1;
  state.audioFramesSinceSeek += 1;
  return true;
}

function renderFrame(seq) {
  const started = performance.now();
  state.sender.render(seq);
  drawLumaFrame();
  const elapsed = performance.now() - started;
  state.lastRenderMs = elapsed;
  state.renderTimes.push(elapsed);
  if (state.renderTimes.length > 24) state.renderTimes.shift();
  state.fpsWindow.push(performance.now());
  if (state.fpsWindow.length > 240) state.fpsWindow.shift();
  return elapsed;
}

function drawLumaFrame() {
  const side = state.sender.side() >>> 0;
  const luma = state.sender.luma();
  if (!side || luma.length !== side * side) {
    throw new Error('WASM 返回的二维码尺寸异常（side=' + side + ', len=' + luma.length + '）');
  }
  if (canvas.width !== side || canvas.height !== side) {
    canvas.width = side;
    canvas.height = side;
    ctx = canvas.getContext('2d', { alpha: false });
  }
  let imageData = imageDataCache.get(side);
  if (!imageData) {
    imageData = ctx.createImageData(side, side);
    imageDataCache.set(side, imageData);
    if (imageDataCache.size > 4) {
      const oldest = imageDataCache.keys().next().value;
      imageDataCache.delete(oldest);
    }
  }
  const rgba = imageData.data;
  for (let i = 0, j = 0; i < luma.length; i += 1, j += 4) {
    const value = luma[i];
    rgba[j] = value;
    rgba[j + 1] = value;
    rgba[j + 2] = value;
    rgba[j + 3] = 255;
  }
  ctx.putImageData(imageData, 0, 0);
  canvas.classList.remove('hidden');
  el.empty.classList.add('hidden');
  fitCanvas();
}

/**
 * Size the canvas with CSS so the QR fills the available stage without leaving the
 * layout: the internal resolution is one pixel per module, CSS does the upscaling with
 * `image-rendering: pixelated`.
 */
function fitCanvas() {
  if (!canvas || !el.qrWrap || canvas.classList.contains('hidden')) return;
  const rect = el.qrWrap.getBoundingClientRect();
  const available = Math.min(rect.width, rect.height);
  if (!(available > 0)) return;
  const side = canvas.width || 1;
  // Snap to a whole number of screen pixels per module: uneven module widths are much
  // harder for a camera to read than a clean integer scale.
  const modules = Math.max(1, Math.floor(available / side));
  const size = Math.max(side, modules * side);
  canvas.style.width = size + 'px';
  canvas.style.height = size + 'px';
}

function maybeAdaptFps() {
  if (state.fpsLocked || state.busy) return;
  const budget = 1000 / state.targetFps;
  const median = medianRecentRenderMs();
  if (median <= budget * FRAME_BUDGET_MULTIPLIER) return;
  const index = FPS_LADDER.indexOf(state.targetFps);
  if (index >= 0 && index < FPS_LADDER.length - 1) {
    state.targetFps = FPS_LADDER[index + 1];
    state.renderTimes = [];
    state.nextAt = performance.now();
    setHint(
      '单帧渲染约 ' +
        median.toFixed(0) +
        ' ms，超过 ' +
        Math.round(budget * FRAME_BUDGET_MULTIPLIER) +
        ' ms 预算，已自动降到 ' +
        state.targetFps +
        ' fps。',
      0,
    );
    return;
  }
  if (!state.slowWarned) {
    state.slowWarned = true;
    setHint(
      '渲染仍然偏慢（约 ' + median.toFixed(0) + ' ms/帧），建议换更小的文件或 print 编码档。',
      0,
    );
  }
}

function medianRecentRenderMs() {
  if (state.renderTimes.length === 0) return 0;
  const sorted = [...state.renderTimes].sort((a, b) => a - b);
  return sorted[Math.floor(sorted.length / 2)];
}

// ---------------------------------------------------------------------------
// Seek / restart
// ---------------------------------------------------------------------------

function onSeekInput() {
  const value = Number(el.seek.value);
  state.pendingSeek = value;
  if (state.mode === 'audio') {
    el.timeLabel.textContent =
      formatSeconds(value / 1000) + ' / ' + formatSeconds((state.info.duration_ms || 0) / 1000);
  } else if (state.info) {
    el.timeLabel.textContent = '帧 ' + (value + 1) + ' / ' + state.info.frames;
  }
}

function applySeekFromSlider() {
  const value = Number(el.seek.value);
  const now = performance.now();
  // pointerup and change can both fire for one gesture; apply a value only once.
  if (state.lastSeek && state.lastSeek.value === value && now - state.lastSeek.at < 400) {
    return;
  }
  state.lastSeek = { value, at: now };
  state.pendingSeek = null;
  if (!state.sender) return;
  if (state.mode === 'file') seekFileFrame(value);
  else seekAudioMs(value);
}

function seekFileFrame(frame) {
  if (!state.info) return;
  const frames = Math.max(1, state.info.frames | 0);
  const target = clamp(Math.round(frame), 0, frames - 1);
  state.seq = target;
  state.displayedFileFrame = target;
  state.nextAt = performance.now();
  if (!state.playing) {
    try {
      renderFrame(target);
    } catch (err) {
      showError('跳转渲染失败：' + errorText(err));
    }
  }
  updateStatus(true);
}

function seekAudioMs(ms) {
  if (!state.info) return;
  const duration = Number(state.info.duration_ms) || 0;
  const target = clamp(Math.round(ms), 0, duration);
  try {
    state.sender.seek_ms(target);
  } catch (err) {
    showError('音频跳转失败：' + errorText(err));
    return;
  }
  state.audioBaseMs = target;
  state.audioFramesSinceSeek = 0;
  state.audioEnded = false;
  state.nextAt = performance.now();
  if (!state.playing) {
    try {
      state.sender.render(state.seq);
      drawLumaFrame();
    } catch (err) {
      showError('跳转渲染失败：' + errorText(err));
    }
  }
  updateStatus(true);
}

function restart() {
  if (!state.sender) return;
  if (state.mode === 'file') {
    state.seq = 0;
    state.displayedFileFrame = 0;
  } else {
    try {
      state.sender.seek_ms(0);
    } catch (err) {
      showError('重启失败：' + errorText(err));
      return;
    }
    // 只重置内容偏移，seq 继续递增，接收端时间轴不回退。
    state.audioBaseMs = 0;
    state.audioFramesSinceSeek = 0;
    state.audioEnded = false;
  }
  state.targetFps = state.fpsLocked ? state.baseFps : FPS_LADDER[0];
  state.renderTimes = [];
  state.slowWarned = false;
  state.nextAt = performance.now();
  if (!state.playing) {
    try {
      state.sender.render(state.mode === 'file' ? 0 : state.seq);
      drawLumaFrame();
    } catch (err) {
      showError('重启渲染失败：' + errorText(err));
    }
  }
  setHint('已回到起点。', 4000);
  updateStatus(true);
  showChrome();
}

function stepSeek(direction) {
  if (!state.sender || !state.info) return;
  if (state.mode === 'file') {
    const frames = Math.max(1, state.info.frames | 0);
    seekFileFrame(state.displayedFileFrame + direction * 5);
    if (state.displayedFileFrame >= 0 && state.displayedFileFrame < frames) {
      setHint('已跳到第 ' + (state.displayedFileFrame + 1) + ' 帧。', 3000);
    }
  } else {
    seekAudioMs(audioDisplayMs() + direction * 5000);
    setHint('已跳转内容位置。', 3000);
  }
}

// ---------------------------------------------------------------------------
// Status / progress / UI chrome
// ---------------------------------------------------------------------------

function audioDisplayMs() {
  const info = state.info;
  if (!info) return 0;
  const duration = Number(info.duration_ms) || 0;
  if (state.audioEnded) return duration;
  const perFrameMs = info.chunk_ms / Math.max(1, info.frames_per_chunk | 0);
  let value = state.audioBaseMs + state.audioFramesSinceSeek * perFrameMs;
  if (duration > 0) value %= duration;
  return Math.max(0, value);
}

function updateStatus(force) {
  const now = performance.now();
  if (!force && now - state.lastUiAt < 120) return;
  state.lastUiAt = now;
  refreshMeasuredFps();
  const info = state.info;

  if (!info || !state.sender) {
    el.statMode.textContent = '空闲';
    el.statMode.className = 'badge';
    el.statFrames.textContent = '未开始';
    el.statFps.textContent = '— fps';
    el.statSession.textContent = '会话 —';
    el.statDetail.textContent = '';
    el.timeLabel.textContent = state.mode === 'file' ? '0 / 0 帧' : '0.0 s / 0.0 s';
    el.btnPlay.disabled = true;
    el.btnRestart.disabled = true;
    el.seek.disabled = true;
    el.seek.max = '0';
    el.seek.value = '0';
    return;
  }

  el.btnPlay.disabled = false;
  el.btnRestart.disabled = false;
  el.seek.disabled = false;
  const fpsText =
    (state.measuredFps > 0 ? state.measuredFps.toFixed(1) : '—') +
    ' fps' +
    (state.fpsLocked ? '（锁定 ' + state.targetFps + '）' : '（目标 ' + state.targetFps + '）');
  el.statFps.textContent = fpsText;

  if (state.mode === 'file') {
    const frames = Math.max(1, info.frames | 0);
    const pages = Math.max(1, Math.ceil(frames / 35));
    const shown = clamp(state.displayedFileFrame | 0, 0, frames - 1);
    el.statMode.textContent = '文件 · ' + (info.profile || 'screen');
    el.statMode.className = 'badge ok';
    el.statFrames.textContent = '已发第 ' + (shown + 1) + ' / ' + frames + ' 帧';
    el.statSession.textContent = '会话 ' + formatSession(info.session);
    el.statDetail.textContent =
      info.name +
      ' · ' +
      formatBytes(info.size) +
      ' · ' +
      pages +
      ' 页 · ' +
      info.symbol_size +
      ' B/帧 · ' +
      info.blocks +
      ' 块' +
      (info.compressed ? ' · gzip' : '');
    if (!state.seekDragging) {
      el.seek.max = String(Math.max(0, frames - 1));
      el.seek.value = String(shown);
    }
    el.timeLabel.textContent = '帧 ' + (shown + 1) + ' / ' + frames;
  } else {
    const duration = Number(info.duration_ms) || 0;
    const current = audioDisplayMs();
    const chunkMs = Math.max(1, info.chunk_ms | 0);
    const totalChunks = Math.max(1, info.total_chunks | 0);
    const block = Math.min(totalChunks, Math.floor(current / chunkMs) + 1);
    el.statMode.textContent = '音频 · ' + (info.preset || 'voice');
    el.statMode.className = 'badge ok';
    el.statFrames.textContent = '已发第 ' + state.seq + ' 帧';
    el.statSession.textContent = '会话 —（无状态音频流）';
    el.statDetail.textContent =
      info.name +
      ' · ' +
      (rateText(info.rate) || '') +
      ' · 块 ' +
      block +
      ' / ' +
      totalChunks +
      ' · ' +
      realtimeMargin(info);
    if (!state.seekDragging) {
      el.seek.max = String(Math.max(1, duration));
      el.seek.value = String(Math.round(current));
    }
    el.timeLabel.textContent =
      formatSeconds(current / 1000) + ' / ' + formatSeconds(duration / 1000);
  }
}

function refreshMeasuredFps() {
  const now = performance.now();
  state.fpsWindow = state.fpsWindow.filter((stamp) => now - stamp <= MEASURE_WINDOW_MS);
  if (state.playing && state.fpsWindow.length >= 2) {
    const first = state.fpsWindow[0];
    const last = state.fpsWindow[state.fpsWindow.length - 1];
    if (last > first) {
      state.measuredFps = ((state.fpsWindow.length - 1) * 1000) / (last - first);
    }
  } else if (!state.playing && state.fpsWindow.length === 0) {
    state.measuredFps = 0;
  }
}

function realtimeMargin(info) {
  const required = Number(info.required_goodput) || 0;
  if (required <= 0) return '实时余量未知';
  const ratio = AUDIO_ASSUMED_BYTES_PER_SEC / required;
  const need = (required / 1024).toFixed(1);
  const hint =
    ratio >= 1
      ? '按 8 KB/s 屏幕链路估算余量 ' + ratio.toFixed(2) + '×'
      : '按 8 KB/s 估算不足（' + ratio.toFixed(2) + '×），可能断音';
  return '需求 ' + need + ' KB/s · ' + hint;
}

function onKeyDown(event) {
  const tag = (event.target && event.target.tagName ? event.target.tagName : '').toUpperCase();
  if (tag === 'SELECT' || tag === 'INPUT' || tag === 'TEXTAREA') return;
  switch (event.key) {
    case ' ':
      event.preventDefault();
      togglePlay();
      break;
    case 'f':
    case 'F':
      event.preventDefault();
      toggleFullscreen();
      break;
    case 'ArrowLeft':
      event.preventDefault();
      stepSeek(-1);
      break;
    case 'ArrowRight':
      event.preventDefault();
      stepSeek(1);
      break;
    default:
      break;
  }
  showChrome();
}

function showChrome() {
  document.body.classList.remove('send-idle');
  el.controls.classList.remove('send-hidden');
  if (state.uiHideTimer) clearTimeout(state.uiHideTimer);
  state.uiHideTimer = setTimeout(hideChrome, HIDE_UI_MS);
}

function hideChrome() {
  if (state.pointerInside) {
    showChrome();
    return;
  }
  document.body.classList.add('send-idle');
  el.controls.classList.add('send-hidden');
}

async function toggleFullscreen() {
  try {
    if (document.fullscreenElement) {
      await document.exitFullscreen();
    } else if (document.documentElement.requestFullscreen) {
      await document.documentElement.requestFullscreen();
    } else {
      throw new Error('当前浏览器不支持全屏 API');
    }
  } catch (err) {
    showError('无法切换全屏：' + errorText(err));
  }
  showChrome();
}

// ---------------------------------------------------------------------------
// Loader / toast / small helpers
// ---------------------------------------------------------------------------

function showLoader(text) {
  el.loaderText.textContent = text;
  el.loader.classList.remove('hidden');
}

function setLoaderText(text) {
  el.loaderText.textContent = text;
}

function hideLoader() {
  el.loader.classList.add('hidden');
}

function showError(message) {
  console.error(message);
  el.toastText.textContent = message;
  el.toast.classList.remove('hidden');
  if (state.toastTimer) clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(hideError, 12000);
  showChrome();
}

function hideError() {
  el.toast.classList.add('hidden');
  if (state.toastTimer) {
    clearTimeout(state.toastTimer);
    state.toastTimer = null;
  }
}

function handlePrepareError(kind, err) {
  console.error(kind + '准备失败', err);
  hideLoader();
  state.busy = false;
  showError(kind + '准备失败：' + errorText(err));
}

function setHint(text, revertMs = HINT_REVERT_MS) {
  el.statHint.textContent = text || defaultHint();
  if (state.hintTimer) {
    clearTimeout(state.hintTimer);
    state.hintTimer = null;
  }
  if (revertMs > 0) {
    state.hintTimer = setTimeout(() => {
      state.hintTimer = null;
      el.statHint.textContent = defaultHint();
    }, revertMs);
  }
}

function defaultHint() {
  return DEFAULT_HINTS[state.mode] || DEFAULT_HINTS.file;
}

function nextPaint() {
  return new Promise((resolve) => {
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        setTimeout(resolve, 0);
      });
    });
  });
}

function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

function formatBytes(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return value + ' B';
  if (value < 1024 * 1024) return (value / 1024).toFixed(1) + ' KiB';
  return (value / 1024 / 1024).toFixed(2) + ' MiB';
}

function formatSeconds(seconds) {
  const value = Number(seconds) || 0;
  if (value < 60) return value.toFixed(1) + ' s';
  const minutes = Math.floor(value / 60);
  const rest = Math.floor(value % 60);
  return minutes + ':' + String(rest).padStart(2, '0');
}

function formatSession(session) {
  const value = Number(session);
  if (!Number.isFinite(value)) return '—';
  return '0x' + (value >>> 0).toString(16).toUpperCase().padStart(8, '0');
}

function rateText(rate) {
  const value = Number(rate) || 0;
  return value ? value + ' Hz' : '';
}

function errorText(err) {
  if (err === null || err === undefined) return '未知错误';
  if (typeof err === 'string') return err;
  if (err.message) return String(err.message);
  try {
    return String(err);
  } catch (_) {
    return '未知错误';
  }
}

boot();
