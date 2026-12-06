#!/usr/bin/env node
// Headless smoke test for the real wasm receiver bundle.
//
// It loads web/pkg/ct_wasm.js (+ .wasm) the same way a browser would, decodes the PNG
// frames produced by `ct send --png` (built-in zlib only, no npm dependencies), feeds
// them through WasmReceiver::feed_rgba and checks that the original file comes back.
//
// Usage:
//   node scripts/smoke-wasm.mjs --pkg web/pkg --frames out/smoke/frames \
//        --expect out/smoke/input.txt --out out/smoke/decoded.txt

import { readFileSync, readdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';

import { decodePng } from './png-decode.mjs';
import { loadWasmModule } from './wasm-load.mjs';

function parseArgs(argv) {
  const args = {
    pkg: 'web/pkg',
    frames: 'out/smoke/frames',
    expect: 'out/smoke/input.txt',
    out: 'out/smoke/decoded.txt',
  };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (key === '--pkg') {
      args.pkg = argv[++i];
    } else if (key === '--frames') {
      args.frames = argv[++i];
    } else if (key === '--expect') {
      args.expect = argv[++i];
    } else if (key === '--out') {
      args.out = argv[++i];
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
  const expectPath = path.resolve(args.expect);
  const outPath = path.resolve(args.out);

  const { mod, wasmBytes } = await loadWasmModule(
    pkgDir,
    path.join(path.dirname(outPath), '.smoke'),
  );

  const { WasmReceiver } = mod;
  if (typeof WasmReceiver !== 'function') {
    throw new Error('web/pkg/ct_wasm.js does not export WasmReceiver');
  }
  const proto = WasmReceiver.prototype;
  for (const name of ['feed_rgba', 'progress', 'filename', 'take_file', 'reset']) {
    if (typeof proto[name] !== 'function') {
      throw new Error(`WasmReceiver.${name} is missing from the wasm exports`);
    }
  }

  const frameFiles = readdirSync(framesDir)
    .filter((name) => name.toLowerCase().endsWith('.png'))
    .sort();
  if (frameFiles.length === 0) {
    throw new Error(`no PNG frames in ${framesDir}`);
  }

  const receiver = new WasmReceiver();
  const startedAt = Date.now();
  let done = null;
  let last = null;
  let decodedFrames = 0;
  for (const file of frameFiles) {
    const png = decodePng(readFileSync(path.join(framesDir, file)), file);
    const status = JSON.parse(receiver.feed_rgba(png.data, png.width, png.height));
    last = status;
    decodedFrames += 1;
    if (status.error) {
      throw new Error(`frame ${file} rejected: ${status.error}`);
    }
    if (status.state === 'done') {
      done = status;
      break;
    }
  }
  if (!done) {
    throw new Error(
      `transfer not complete after ${decodedFrames} frames: ${JSON.stringify(last)}`,
    );
  }
  const bytes = receiver.take_file();
  if (!bytes) {
    throw new Error('take_file() returned nothing after state=done');
  }
  const expected = readFileSync(expectPath);
  const actual = Buffer.from(bytes);
  if (!actual.equals(expected)) {
    throw new Error(
      `decoded payload mismatch: ${actual.length} bytes vs expected ${expected.length}`,
    );
  }
  writeFileSync(outPath, actual);

  const filename = receiver.filename();
  const summary = {
    ok: true,
    wasmBytes: wasmBytes.length,
    pngFrames: frameFiles.length,
    framesFed: decodedFrames,
    state: done.state,
    received: done.received,
    needed: done.needed,
    codes: done.total_codes,
    filename,
    decodedBytes: actual.length,
    elapsedMs: Date.now() - startedAt,
  };
  console.log(JSON.stringify(summary, null, 2));
}

main().catch((err) => {
  console.error('smoke test FAILED:', err && err.stack ? err.stack : err);
  process.exitCode = 1;
});
