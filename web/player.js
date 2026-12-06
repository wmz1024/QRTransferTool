// Animated QR player: paces the frame sequence served by the sender.
//
// The page is intentionally dumb about what the frames mean. It only knows:
//   meta.mode       "bulk" (finite loop) or "audio" (unbounded sequence)
//   meta.frames     frames in one pass, including the leading descriptor frame
//   meta.fps        default pacing
//   meta.unlimited  when true the sequence number never wraps
(function () {
  'use strict';

  const state = {
    meta: { mode: 'bulk', frames: 1, fps: 10, unlimited: false, name: '' },
    seq: 0,
    shown: 0,
    playing: true,
    fps: 10,
    front: 0,
    busy: false,
    ticks: 0,
    startedAt: performance.now(),
    fpsLocked: false,
  };

  const el = {
    frames: [document.getElementById('qrA'), document.getElementById('qrB')],
    name: document.getElementById('name'),
    mode: document.getElementById('mode'),
    meta: document.getElementById('meta'),
    status: document.getElementById('status'),
    paused: document.getElementById('paused'),
  };

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  function nextSeq(seq) {
    if (state.meta.unlimited) return seq + 1;
    const total = Math.max(1, state.meta.frames | 0);
    return (seq + 1) % total;
  }

  async function paint(seq) {
    const back = el.frames[1 - state.front];
    const url = '/f/' + seq + '.png';
    back.src = url;
    try {
      if (back.decode) await back.decode();
    } catch (err) {
      return null; // frame missing: keep the current one on screen
    }
    back.classList.add('active');
    el.frames[state.front].classList.remove('active');
    state.front = 1 - state.front;
    return url;
  }

  function updateStatus() {
    const elapsed = (performance.now() - state.startedAt) / 1000;
    const rate = elapsed > 0 ? state.ticks / elapsed : 0;
    const total = state.meta.unlimited ? '∞' : String(state.meta.frames);
    const buffered = state.meta.mode === 'audio' ? ' · 音频流' : '';
    el.status.textContent =
      '帧 ' + state.shown + ' / ' + total +
      ' · ' + state.fps + ' fps' +
      ' · 实际 ' + rate.toFixed(1) + ' fps' + buffered;
  }

  async function loop() {
    if (!state.playing) {
      await sleep(80);
      setTimeout(loop, 0);
      return;
    }
    if (state.busy) {
      await sleep(2);
      setTimeout(loop, 0);
      return;
    }
    state.busy = true;
    const started = performance.now();
    const painted = await paint(state.seq);
    if (painted) {
      state.shown = state.seq;
      state.seq = nextSeq(state.seq);
      state.ticks += 1;
      // Prefetch the following frame so the browser cache is warm.
      const ahead = new Image();
      ahead.src = '/f/' + state.seq + '.png';
    }
    state.busy = false;
    const budget = 1000 / state.fps;
    const spent = performance.now() - started;
    if (state.ticks % 5 === 0) updateStatus();
    setTimeout(loop, Math.max(0, budget - spent));
  }

  async function boot() {
    try {
      const response = await fetch('/api/meta', { cache: 'no-store' });
      state.meta = await response.json();
    } catch (err) {
      el.meta.textContent = '无法读取 /api/meta：' + err;
    }
    state.fps = Number(state.meta.fps) || 10;
    state.fpsLocked = state.meta.mode === 'audio';
    el.name.textContent = state.meta.name || '未命名';
    el.mode.textContent = state.meta.mode === 'audio' ? '音频流' : '文件';
    el.mode.className = 'tag' + (state.meta.mode === 'audio' ? ' audio' : '');
    const bits = [];
    if (state.meta.size) bits.push(Math.round(state.meta.size / 1024) + ' KiB');
    if (state.meta.mode === 'audio' && state.meta.desc) {
      const d = state.meta.desc;
      bits.push(d.rate + ' Hz', d.chunk_ms + ' ms/块', d.shards + '+' + d.parity);
    }
    if (state.meta.frames) bits.push(state.meta.frames + ' 帧/轮');
    el.meta.textContent = bits.join(' · ');
    if (state.fpsLocked) {
      el.meta.textContent += ' · 帧率已锁定（调低会断音）';
    }
    updateStatus();
    loop();
  }

  function togglePause() {
    state.playing = !state.playing;
    el.paused.classList.toggle('show', !state.playing);
  }

  window.addEventListener('keydown', (event) => {
    switch (event.key) {
      case ' ':
        event.preventDefault();
        togglePause();
        break;
      case 'ArrowUp':
        if (!state.fpsLocked) state.fps = Math.min(30, state.fps + 1);
        break;
      case 'ArrowDown':
        if (!state.fpsLocked) state.fps = Math.max(1, state.fps - 1);
        break;
      case 'f':
      case 'F':
        if (document.fullscreenElement) document.exitFullscreen();
        else document.documentElement.requestFullscreen().catch(() => {});
        break;
      case 'r':
      case 'R':
        state.seq = 0;
        state.ticks = 0;
        state.startedAt = performance.now();
        break;
      default:
        break;
    }
    updateStatus();
  });

  boot();
})();
