#!/usr/bin/env node
// Headless smoke test for the audio side of the real wasm bundle.
//
// Loads web/pkg/ct_wasm.js (+ .wasm), decodes the PNG frames rendered by
// `cargo run -p ct-wasm --example make_audio_frames`, feeds them through
// WasmAudioReceiver::feed_rgba and validates:
//   - the STREAM_DESC frame produces {"state":"descriptor"}
//   - take_pcm() returns an Int16Array and take_info() the matching chunk metadata
//   - chunk indices are contiguous and the total sample count matches the encoder
//
// Usage:
//   node scripts/smoke-audio-wasm.mjs --pkg web/pkg \
//        --frames out/smoke-audio/frames --manifest out/smoke-audio/frames/audio-expect.json

import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';

import { decodePng } from './png-decode.mjs';
import { loadWasmModule } from './wasm-load.mjs';

function parseArgs(argv) {
  const args = {
    pkg: 'web/pkg',
    frames: 'out/smoke-audio/frames',
    manifest: 'out/smoke-audio/frames/audio-expect.json',
  };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (key === '--pkg') {
      args.pkg = argv[++i];
    } else if (key === '--frames') {
      args.frames = argv[++i];
    } else if (key === '--manifest') {
      args.manifest = argv[++i];
    } else {
      throw new Error('unknown argument: ' + key);
    }
  }
  return args;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const pkgDir = path.resolve(args.pkg);
  const framesDir = path.resolve(args.frames);
  const manifest = JSON.parse(readFileSync(path.resolve(args.manifest), 'utf8'));

  const { mod, wasmBytes } = await loadWasmModule(
    pkgDir,
    path.join(path.dirname(framesDir), '.smoke'),
  );
  const { WasmAudioReceiver } = mod;
  if (typeof WasmAudioReceiver !== 'function') {
    throw new Error('web/pkg/ct_wasm.js does not export WasmAudioReceiver');
  }
  const proto = WasmAudioReceiver.prototype;
  for (const name of ['feed_rgba', 'take_pcm', 'take_info', 'reset', 'info']) {
    if (typeof proto[name] !== 'function') {
      throw new Error(`WasmAudioReceiver.${name} is missing from the wasm exports`);
    }
  }

  const frameFiles = readdirSync(framesDir)
    .filter((name) => name.toLowerCase().endsWith('.png'))
    .sort();
  if (frameFiles.length === 0) {
    throw new Error(`no PNG frames in ${framesDir}`);
  }

  const receiver = new WasmAudioReceiver();
  const startedAt = Date.now();
  let descriptor = null;
  let totalSamples = 0;
  let chunkCount = 0;
  let droppedChunks = 0;
  let pcmType = null;
  let lastIndex = -1;
  const nValues = new Set();

  for (const file of frameFiles) {
    const png = decodePng(readFileSync(path.join(framesDir, file)), file);
    const status = JSON.parse(receiver.feed_rgba(png.data, png.width, png.height));
    if (status.error) {
      throw new Error(`frame ${file} rejected: ${status.error}`);
    }
    if (status.state === 'descriptor') {
      descriptor = status.desc;
    }

    const pcm = receiver.take_pcm();
    pcmType = pcm && pcm.constructor ? pcm.constructor.name : typeof pcm;
    const info = JSON.parse(receiver.take_info());
    if (info.rate !== manifest.rate || info.chunk_ms !== manifest.chunk_ms) {
      throw new Error(
        `stream geometry mismatch: ${info.rate}/${info.chunk_ms} != ${manifest.rate}/${manifest.chunk_ms}`,
      );
    }
    for (const chunk of info.chunks) {
      if (chunk.i !== lastIndex + 1) {
        throw new Error(`non contiguous chunk index ${chunk.i} after ${lastIndex}`);
      }
      lastIndex = chunk.i;
      chunkCount += 1;
      nValues.add(chunk.n);
      if (chunk.n === 0) {
        droppedChunks += 1;
      }
      totalSamples += chunk.n;
    }
    if (!pcm || pcm.length !== info.chunks.reduce((sum, chunk) => sum + chunk.n, 0)) {
      throw new Error(`take_pcm length ${pcm ? pcm.length : 'null'} does not match take_info`);
    }
    if (pcm && pcm.length > 0) {
      const nonZero = pcm.some((sample) => sample !== 0);
      if (!nonZero) {
        throw new Error(`decoded PCM is silent (${pcm.length} samples)`);
      }
    }
  }

  if (!descriptor) {
    throw new Error('no STREAM_DESC frame was recognized');
  }
  if (descriptor.codec !== 'ima-adpcm' || descriptor.rate !== manifest.rate) {
    throw new Error(`unexpected descriptor: ${JSON.stringify(descriptor)}`);
  }
  if (chunkCount !== manifest.chunks) {
    throw new Error(`decoded ${chunkCount} chunks, expected ${manifest.chunks}`);
  }
  if (totalSamples !== manifest.total_samples) {
    throw new Error(
      `decoded ${totalSamples} samples, expected ${manifest.total_samples}`,
    );
  }
  if (pcmType !== 'Int16Array') {
    throw new Error(`take_pcm() should return Int16Array, got ${pcmType}`);
  }

  const summary = {
    ok: true,
    wasmBytes: wasmBytes.length,
    pngFrames: frameFiles.length,
    name: descriptor.name,
    rate: descriptor.rate,
    chunkMs: descriptor.chunk_ms,
    shards: descriptor.shards,
    parity: descriptor.parity,
    chunks: chunkCount,
    droppedChunks,
    nValues: [...nValues].sort((a, b) => a - b),
    totalSamples,
    pcmType,
    elapsedMs: Date.now() - startedAt,
  };
  console.log(JSON.stringify(summary, null, 2));
}

main().catch((err) => {
  console.error('audio smoke test FAILED:', err && err.stack ? err.stack : err);
  process.exitCode = 1;
});
