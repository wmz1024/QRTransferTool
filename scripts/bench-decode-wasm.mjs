#!/usr/bin/env node
// Measures real wasm QR-decode throughput for the live audio profile.
//
// Every PNG frame is converted to RGBA once (outside the timing loop), then fed through
// WasmAudioReceiver::feed_rgba exactly like the browser capture loop would. The reported
// fps is `1000 / mean(feed_rgba milliseconds)`; canvas getImageData and PNG decoding are
// intentionally excluded.
//
// It also decodes one clean pass to report the produced PCM sample count and compare the
// decoded duration with the source WAV duration.
//
// Usage:
//   node scripts/bench-decode-wasm.mjs --pkg web/pkg --frames out/smoke/audio-bench \
//        --iterations 100 --wav out/smoke/tone.wav

import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';

import { decodePng } from './png-decode.mjs';
import { loadWasmModule } from './wasm-load.mjs';

function parseArgs(argv) {
  const args = {
    pkg: 'web/pkg',
    frames: 'out/smoke/audio-bench',
    iterations: 100,
    wav: null,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    const value = argv[++i];
    if (key === '--pkg') {
      args.pkg = value;
    } else if (key === '--frames') {
      args.frames = value;
    } else if (key === '--iterations') {
      args.iterations = Number(value) | 0;
    } else if (key === '--wav') {
      args.wav = value;
    } else {
      throw new Error('unknown argument: ' + key);
    }
  }
  return args;
}

/** Duration of a 16 bit PCM WAV file in seconds (chunk walk, no dependencies). */
function wavDurationSeconds(file) {
  const buffer = readFileSync(file);
  if (buffer.toString('ascii', 0, 4) !== 'RIFF' || buffer.toString('ascii', 8, 12) !== 'WAVE') {
    throw new Error(`not a WAV file: ${file}`);
  }
  let pos = 12;
  let channels = 0;
  let rate = 0;
  let bits = 0;
  let dataSize = 0;
  while (pos + 8 <= buffer.length) {
    const id = buffer.toString('ascii', pos, pos + 4);
    const size = buffer.readUInt32LE(pos + 4);
    const body = pos + 8;
    if (id === 'fmt ') {
      channels = buffer.readUInt16LE(body + 2);
      rate = buffer.readUInt32LE(body + 4);
      bits = buffer.readUInt16LE(body + 14);
    } else if (id === 'data') {
      dataSize = size;
      break;
    }
    pos = body + size + (size % 2);
  }
  const bytesPerSample = Math.max(1, (bits / 8) * Math.max(1, channels));
  if (!rate || !bytesPerSample) {
    throw new Error(`cannot parse WAV header: ${file}`);
  }
  return dataSize / (rate * bytesPerSample);
}

function percentile(sorted, fraction) {
  if (sorted.length === 0) return 0;
  const index = Math.min(sorted.length - 1, Math.floor(sorted.length * fraction));
  return sorted[index];
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const pkgDir = path.resolve(args.pkg);
  const framesDir = path.resolve(args.frames);
  const iterations = Math.max(1, args.iterations);

  const { mod, wasmBytes } = await loadWasmModule(
    pkgDir,
    path.join(path.dirname(framesDir), '.smoke'),
  );
  const { WasmAudioReceiver } = mod;
  if (typeof WasmAudioReceiver !== 'function') {
    throw new Error('web/pkg/ct_wasm.js does not export WasmAudioReceiver');
  }

  const frameFiles = readdirSync(framesDir)
    .filter((name) => name.toLowerCase().endsWith('.png'))
    .sort();
  if (frameFiles.length === 0) {
    throw new Error(`no PNG frames in ${framesDir}`);
  }

  // Pre-decode all PNGs so timing measures only the wasm call.
  const images = frameFiles.map((file) =>
    decodePng(readFileSync(path.join(framesDir, file)), file),
  );

  // --- one clean pass: PCM accounting -------------------------------------------------
  const receiver = new WasmAudioReceiver();
  let descriptor = null;
  let totalSamples = 0;
  let chunkCount = 0;
  let rate = 0;
  let chunkMs = 0;
  for (const image of images) {
    const status = JSON.parse(receiver.feed_rgba(image.data, image.width, image.height));
    if (status.state === 'descriptor') descriptor = status.desc;
    const pcm = receiver.take_pcm();
    const info = JSON.parse(receiver.take_info());
    if (info.rate) rate = info.rate;
    if (info.chunk_ms) chunkMs = info.chunk_ms;
    for (const chunk of info.chunks) {
      chunkCount += 1;
      totalSamples += chunk.n;
      if (chunk.n !== pcm.subarray(0, chunk.n).length) {
        throw new Error('take_pcm / take_info length mismatch');
      }
    }
  }
  if (!descriptor) {
    throw new Error('no stream descriptor decoded from the benchmark frames');
  }

  const decodedSeconds = rate ? totalSamples / rate : 0;
  const sourceSeconds = args.wav ? wavDurationSeconds(path.resolve(args.wav)) : null;

  // --- timing loop: cycle the frames so every call decodes a fresh screen -------------
  const bench = new WasmAudioReceiver();
  let cursor = 0;
  const times = [];
  const sizeTimes = new Map();
  for (let i = 0; i < iterations; i += 1) {
    if (cursor === 0) {
      bench.reset();
    }
    const image = images[cursor];
    const sizeKey = `${image.width}x${image.height}`;
    const started = process.hrtime.bigint();
    const status = bench.feed_rgba(image.data, image.width, image.height);
    const elapsedMs = Number(process.hrtime.bigint() - started) / 1e6;
    if (status.includes('"error"')) {
      throw new Error(`feed_rgba reported an error: ${status}`);
    }
    times.push(elapsedMs);
    sizeTimes.set(sizeKey, [...(sizeTimes.get(sizeKey) || []), elapsedMs]);
    // Draining is not part of the QR decode cost, but keeps memory bounded.
    bench.take_pcm();
    bench.take_info();
    cursor = (cursor + 1) % images.length;
  }
  times.sort((a, b) => a - b);
  const totalMs = times.reduce((sum, value) => sum + value, 0);
  const meanMs = totalMs / times.length;
  const fps = meanMs > 0 ? 1000 / meanMs : 0;
  const frameW = images[0].width;
  const frameH = images[0].height;
  const senderBudgetMs = 1000 / (descriptor.fps || 10);
  const frameStats = [...sizeTimes.entries()].map(([size, values]) => {
    const mean = values.reduce((sum, value) => sum + value, 0) / values.length;
    return {
      size,
      calls: values.length,
      frameMeanMs: Number(mean.toFixed(2)),
      frameFps: Number((1000 / mean).toFixed(1)),
    };
  });

  const summary = {
    ok: true,
    wasmBytes: wasmBytes.length,
    pngFrames: images.length,
    frameSize: `${frameW}x${frameH}`,
    frameStats,
    iterations,
    meanMs: Number(meanMs.toFixed(2)),
    p50Ms: Number(percentile(times, 0.5).toFixed(2)),
    p95Ms: Number(percentile(times, 0.95).toFixed(2)),
    maxMs: Number(times[times.length - 1].toFixed(2)),
    fps: Number(fps.toFixed(1)),
    meets8fps: fps >= 8,
    senderFps: descriptor.fps,
    senderBudgetMs,
    decodeBudgetUsedPercent: Number(((meanMs / senderBudgetMs) * 100).toFixed(1)),
    pcmSamples: totalSamples,
    decodedSeconds: Number(decodedSeconds.toFixed(3)),
    sourceSeconds: sourceSeconds === null ? null : Number(sourceSeconds.toFixed(3)),
    durationMatches:
      sourceSeconds === null ? null : Math.abs(decodedSeconds - sourceSeconds) < 0.05,
    rate,
    chunkMs,
    chunks: chunkCount,
  };
  console.log(JSON.stringify(summary, null, 2));
  if (!summary.meets8fps) {
    console.error(
      `WARNING: wasm audio decode ${summary.fps} fps < 8 fps target (mean ${summary.meanMs} ms/frame)`,
    );
  }
}

main().catch((err) => {
  console.error('decode benchmark FAILED:', err && err.stack ? err.stack : err);
  process.exitCode = 1;
});
