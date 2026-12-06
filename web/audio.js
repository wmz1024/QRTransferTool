// Web Audio scheduling for the optical audio stream.
//
// The wasm receiver hands out decoded PCM chunks together with their chunk index and
// sample count.  Every chunk is scheduled on the AudioContext timeline:
//
//   contentTime  = (index - firstIndex) * chunk_ms / 1000
//   scheduleTime = max(baseTime + contentTime, ctx.currentTime + 0.05)
//
// `baseTime` is locked when the first chunk arrives (`ctx.currentTime + 0.25`) and the
// first chunk index becomes the origin of the content clock, so a receiver that joins
// the endless sender loop late still starts playing immediately instead of waiting
// `index * chunk_ms`.
//
// A chunk with `n == 0` was lost: it is skipped and its `chunk_ms` slot stays silent,
// which keeps the rest of the stream on the same timeline.

const STARTUP_DELAY = 0.25;
const MIN_LEAD = 0.05;

export function createAudioScheduler() {
  const s = {
    ctx: null,
    desc: null,
    rate: 0,
    chunkMs: 0,
    // Content clock: ctx time at which content time 0 would start.
    baseTime: 0,
    firstIndex: 0,
    locked: false,
    // Latest scheduled end on the ctx timeline, used for the buffer depth display.
    scheduledEnd: 0,
    lastSchedule: 0,
    sources: new Set(),
    chunksOk: 0,
    chunksDropped: 0,
    totalSamples: 0,
  };

  // Must be called from a user gesture (click) the first time: browsers only allow
  // AudioContexts to start/resume from a trusted user activation.
  async function ensureContext() {
    if (!s.ctx) {
      const Ctor = window.AudioContext || window.webkitAudioContext;
      if (!Ctor) throw new Error('浏览器不支持 Web Audio');
      s.ctx = new Ctor();
    }
    if (s.ctx.state !== 'running') await s.ctx.resume();
    return s.ctx;
  }

  function setDescriptor(desc) {
    if (!desc) return;
    s.desc = desc;
    s.rate = Number(desc.rate) || s.rate;
    s.chunkMs = Number(desc.chunk_ms) || s.chunkMs;
  }

  function stopSources() {
    for (const source of s.sources) {
      try {
        source.stop();
      } catch (err) {
        // Already stopped by the audio clock; nothing to do.
      }
    }
    s.sources.clear();
  }

  function resetTimeline() {
    stopSources();
    s.baseTime = 0;
    s.firstIndex = 0;
    s.locked = false;
    s.scheduledEnd = 0;
    s.lastSchedule = 0;
  }

  function reset() {
    resetTimeline();
    s.desc = null;
    s.rate = 0;
    s.chunkMs = 0;
    s.chunksOk = 0;
    s.chunksDropped = 0;
    s.totalSamples = 0;
  }

  /**
   * Schedule one batch of chunks.
   *
   * @param {Array<{i:number,n:number}>} chunks chunk indices and sample counts
   * @param {Int16Array} pcm concatenated samples, in the same order as `chunks`
   * @param {{rate:number, chunk_ms:number}} info stream geometry from take_info()
   * @returns {{ok:number, dropped:number, scheduled:boolean}}
   */
  function play(chunks, pcm, info) {
    const result = { ok: 0, dropped: 0, scheduled: false };
    if (!s.ctx || !Array.isArray(chunks) || !pcm) return result;
    if (!s.rate) s.rate = Number(info && info.rate) || 0;
    if (!s.chunkMs) s.chunkMs = Number(info && info.chunk_ms) || 0;
    if (!s.rate || !s.chunkMs) return result;

    let offset = 0;
    for (const chunk of chunks) {
      const index = Number(chunk.i) | 0;
      const count = Math.max(0, Number(chunk.n) | 0);
      const available = Math.max(0, pcm.length - offset);
      const samples = count <= available ? pcm.subarray(offset, offset + count) : null;
      offset += count;

      if (count === 0 || !samples || samples.length === 0) {
        // Lost chunk marker: leave a hole of one chunk_ms on the timeline.
        s.chunksDropped += 1;
        result.dropped += 1;
        continue;
      }

      if (!s.locked) {
        s.baseTime = s.ctx.currentTime + STARTUP_DELAY;
        s.firstIndex = index;
        s.locked = true;
      }

      const contentTime = (index - s.firstIndex) * (s.chunkMs / 1000);
      const scheduleTime = Math.max(
        s.baseTime + contentTime,
        s.ctx.currentTime + MIN_LEAD,
      );

      const buffer = s.ctx.createBuffer(1, samples.length, s.rate);
      const channel = new Float32Array(samples.length);
      for (let i = 0; i < samples.length; i += 1) {
        channel[i] = samples[i] / 32768;
      }
      buffer.copyToChannel(channel, 0);

      const source = s.ctx.createBufferSource();
      source.buffer = buffer;
      source.connect(s.ctx.destination);
      source.start(scheduleTime);
      s.sources.add(source);
      source.onended = () => s.sources.delete(source);

      s.chunksOk += 1;
      s.totalSamples += samples.length;
      s.lastSchedule = scheduleTime;
      s.scheduledEnd = Math.max(
        s.scheduledEnd,
        scheduleTime + samples.length / s.rate,
      );
      result.ok += 1;
      result.scheduled = true;
    }
    return result;
  }

  function stats() {
    const ctx = s.ctx;
    const now = ctx ? ctx.currentTime : 0;
    return {
      active: Boolean(ctx) && ctx.state === 'running',
      bufferSec: s.locked && ctx ? Math.max(0, s.scheduledEnd - now) : 0,
      latencyMs: s.locked && ctx ? Math.max(0, (s.lastSchedule - now) * 1000) : 0,
      playedSec: s.locked && ctx ? Math.max(0, now - s.baseTime) : 0,
      scheduledSec: s.locked && ctx ? Math.max(0, s.scheduledEnd - s.baseTime) : 0,
      chunksOk: s.chunksOk,
      chunksDropped: s.chunksDropped,
      totalSamples: s.totalSamples,
    };
  }

  return {
    ensureContext,
    setDescriptor,
    play,
    stats,
    reset,
    get context() {
      return s.ctx;
    },
    get descriptor() {
      return s.desc;
    },
    get rate() {
      return s.rate;
    },
    get chunkMs() {
      return s.chunkMs;
    },
  };
}
