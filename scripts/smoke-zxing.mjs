#!/usr/bin/env node
// Headless smoke test for the zxing QR detection fallback (no browser, no npm deps).
//
//   node scripts/smoke-zxing.mjs
//
// It proves the whole "pixels -> raw QR payload bytes" -> transfer protocol path:
//
//   1. render real sender frames with web/pkg (WasmFileSender / WasmAudioSender),
//   2. turn the module-resolution luma bitmap into the RGBA frame a camera would see,
//   3. decode it with web/zxing.js's decodeQrPayloads() (vendored zxing-wasm),
//   4. feed the raw payload bytes into WasmReceiver.feed_payload() /
//      WasmAudioReceiver.feed_payload() and check the transfer still completes.
//
// The payloads are validated independently of the receiver: magic "OX", frame version,
// session and transfer length must match the sender, and the frame header CRC-16/CCITT
// must verify, which means every decoded byte survived the QR round trip. A PNG encoded
// on the fly proves the "encoded image bytes" input path as well (zxing-wasm has its own
// image decoder, no npm dependency needed).
//
// Node detail: `web/zxing.js` and `web/vendor/zxing/**` are browser ES modules (plain
// `.js`, and the repository has no package.json), and zxing-wasm fetches its `.wasm`
// through `fetch()`. The test therefore stages byte-identical copies in a temp directory
// with a `{"type":"module"}` marker and teaches `fetch` to serve `file:` URLs. The files
// in the repository are not modified.

import { createHash } from 'node:crypto';
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { deflateSync } from 'node:zlib';

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, '..');
const pkgDir = join(repoRoot, 'web', 'pkg');
const zxingSource = join(repoRoot, 'web', 'zxing.js');
const vendorDir = join(repoRoot, 'web', 'vendor', 'zxing');

/** Module pixels are blown up like a phone camera would see them. */
const SCALE = 4;

let failures = 0;
function check(name, ok, detail = '') {
  if (ok) {
    console.log(`    [ok] ${name}${detail ? ' · ' + detail : ''}`);
  } else {
    failures += 1;
    console.log(`    [fail] ${name}${detail ? ' · ' + detail : ''}`);
  }
  return ok;
}

function copyTree(from, to) {
  mkdirSync(to, { recursive: true });
  for (const entry of readdirSync(from, { withFileTypes: true })) {
    const src = join(from, entry.name);
    const dst = join(to, entry.name);
    if (entry.isDirectory()) copyTree(src, dst);
    else copyFileSync(src, dst);
  }
}

/** Stage the browser ES modules where Node can import them as ESM. */
function stageBrowserModules() {
  const staging = mkdtempSync(join(tmpdir(), 'ct-zxing-smoke-'));
  copyTree(vendorDir, join(staging, 'vendor', 'zxing'));
  copyFileSync(zxingSource, join(staging, 'zxing.mjs'));
  // In the browser these files are modules unconditionally; Node needs the marker.
  writeFileSync(join(staging, 'package.json'), '{"type":"module","private":true}\n');
  return staging;
}

/** zxing-wasm loads its `.wasm` with `fetch(locateFile(...))`, i.e. a file: URL here. */
function installFileFetch() {
  const realFetch = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    const url =
      typeof input === 'string'
        ? input
        : input instanceof URL
          ? input.href
          : input && input.url;
    if (url && url.startsWith('file:')) {
      return Promise.resolve(
        new Response(readFileSync(fileURLToPath(url)), {
          headers: { 'content-type': 'application/wasm' },
        }),
      );
    }
    return realFetch(input, init);
  };
}

/**
 * Load web/pkg like a browser would, without `wasm-load.mjs`'s deprecated positional
 * argument (that helper is shared with the other smoke tests and stays untouched).
 */
async function loadWasmBundle(pkgDir, staging) {
  const tmpJs = join(staging, `ct_wasm-${process.pid}.mjs`);
  copyFileSync(join(pkgDir, 'ct_wasm.js'), tmpJs);
  const module = new WebAssembly.Module(readFileSync(join(pkgDir, 'ct_wasm_bg.wasm')));
  const mod = await import(pathToFileURL(tmpJs).href);
  await mod.default({ module_or_path: module });
  return mod;
}

/** Expand the sender's `side * side` black/white module bitmap to an RGBA frame. */
function lumaToImageData(luma, side, scale) {
  const wide = side * scale;
  const data = new Uint8ClampedArray(wide * wide * 4);
  for (let y = 0; y < wide; y += 1) {
    const rowBase = ((y / scale) | 0) * side;
    for (let x = 0; x < wide; x += 1) {
      const value = luma[rowBase + ((x / scale) | 0)];
      const offset = (y * wide + x) * 4;
      data[offset] = value;
      data[offset + 1] = value;
      data[offset + 2] = value;
      data[offset + 3] = 255;
    }
  }
  return { data, width: wide, height: wide };
}

let crcTable = null;
/** CRC-32 as required by the PNG container (not the transfer protocol CRC-32). */
function crc32Png(bytes) {
  if (!crcTable) {
    crcTable = new Uint32Array(256);
    for (let n = 0; n < 256; n += 1) {
      let value = n;
      for (let bit = 0; bit < 8; bit += 1) {
        value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
      }
      crcTable[n] = value >>> 0;
    }
  }
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i += 1) {
    crc = crcTable[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, 'ascii');
  Buffer.from(data).copy(out, 8);
  out.writeUInt32BE(crc32Png(out.subarray(4, 8 + data.length)), 8 + data.length);
  return out;
}

/** Minimal dependency-free 8-bit grayscale PNG (filter 0) of one frame bitmap. */
function encodeGrayscalePng(gray, width, height) {
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 0; // color type: grayscale
  ihdr[10] = 0; // compression: deflate
  ihdr[11] = 0; // filter method: adaptive
  ihdr[12] = 0; // no interlace
  const raw = Buffer.alloc(height * (width + 1));
  for (let y = 0; y < height; y += 1) {
    raw[y * (width + 1)] = 0; // per-row filter: none
    raw.set(gray.subarray(y * width, (y + 1) * width), y * (width + 1) + 1);
  }
  return Buffer.concat([
    signature,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', deflateSync(raw)),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

/** Upscale the module bitmap by `scale` into a single byte per pixel grayscale image. */
function lumaToGray(luma, side, scale) {
  const wide = side * scale;
  const gray = new Uint8Array(wide * wide);
  for (let y = 0; y < wide; y += 1) {
    const rowBase = ((y / scale) | 0) * side;
    for (let x = 0; x < wide; x += 1) {
      gray[y * wide + x] = luma[rowBase + ((x / scale) | 0)];
    }
  }
  return { gray, width: wide, height: wide };
}

function deterministicBytes(length, seed) {
  const out = new Uint8Array(length);
  let state = seed >>> 0 || 1;
  for (let i = 0; i < length; i += 1) {
    state ^= state << 13;
    state >>>= 0;
    state ^= state >>> 17;
    state ^= state << 5;
    state >>>= 0;
    out[i] = state & 0xff;
  }
  return out;
}

function sinePcm(rate, seconds, freq) {
  const count = Math.floor(rate * seconds);
  const out = new Float32Array(count);
  for (let i = 0; i < count; i += 1) {
    out[i] = 0.4 * Math.sin((2 * Math.PI * freq * i) / rate);
  }
  return out;
}

function u32le(bytes, offset) {
  return (
    (bytes[offset] |
      (bytes[offset + 1] << 8) |
      (bytes[offset + 2] << 16) |
      (bytes[offset + 3] << 24)) >>>
    0
  );
}

function u64le(bytes, offset) {
  return u32le(bytes, offset) + u32le(bytes, offset + 4) * 2 ** 32;
}

/** CRC-16/CCITT-FALSE as used by `crates/ct-proto/src/frame.rs`. */
function crc16Ccitt(bytes) {
  let crc = 0xffff;
  for (let i = 0; i < bytes.length; i += 1) {
    crc ^= bytes[i] << 8;
    for (let bit = 0; bit < 8; bit += 1) {
      crc = crc & 0x8000 ? ((crc << 1) ^ 0x1021) & 0xffff : (crc << 1) & 0xffff;
    }
  }
  return crc;
}

/** Parse the 32 byte transfer frame header that the QR payload must carry. */
function inspectFrame(payload) {
  return {
    magic: payload.length >= 2 ? String.fromCharCode(payload[0], payload[1]) : '',
    version: payload.length >= 3 ? payload[2] : -1,
    flags: payload.length >= 4 ? payload[3] : 0,
    session: payload.length >= 8 ? u32le(payload, 4) : 0,
    frameIndex: payload.length >= 12 ? u32le(payload, 8) : 0,
    transferLen: payload.length >= 24 ? u64le(payload, 16) : -1,
    headerCrcOk:
      payload.length >= 32 &&
      crc16Ccitt(payload.subarray(0, 30)) === (payload[30] | (payload[31] << 8)),
  };
}

function average(values) {
  return values.reduce((sum, value) => sum + value, 0) / (values.length || 1);
}

function broadcast(frame, scale = SCALE) {
  return lumaToImageData(frame.luma(), frame.side(), scale);
}

async function main() {
  const staging = stageBrowserModules();
  const wasmPath = join(staging, 'vendor', 'zxing', 'zxing_reader.wasm');
  const wasmSha256 = createHash('sha256').update(readFileSync(wasmPath)).digest('hex');
  try {
    installFileFetch();
    const zxing = await import(pathToFileURL(join(staging, 'zxing.mjs')).href);
    if (typeof zxing.decodeQrPayloads !== 'function') {
      throw new Error('web/zxing.js does not export decodeQrPayloads');
    }
    if (typeof zxing.createZxingDecoder !== 'function') {
      throw new Error('web/zxing.js does not export createZxingDecoder');
    }

    // --- lazily loaded, vendored decoder -------------------------------------------
    console.log('==> zxing-wasm decoder (web/zxing.js, vendored runtime)');
    const initStarted = performance.now();
    const decoder = await zxing.createZxingDecoder();
    const initMs = performance.now() - initStarted;
    console.log(
      `    version=${decoder.version} wasm=${wasmSha256.slice(0, 16)}… ` +
        `init=${initMs.toFixed(0)} ms (${(readFileSync(wasmPath).length / 1024).toFixed(0)} KiB)`,
    );
    check('vendored zxing-wasm version', decoder.version === '3.1.8', decoder.version);
    check(
      'wasm sha256 matches the glue export',
      decoder.wasmSha256 === wasmSha256,
      decoder.wasmSha256.slice(0, 16) + '…',
    );

    const mod = await loadWasmBundle(pkgDir, staging);
    const { WasmFileSender, WasmAudioSender, WasmReceiver, WasmAudioReceiver } = mod;
    for (const name of [
      'WasmFileSender',
      'WasmAudioSender',
      'WasmReceiver',
      'WasmAudioReceiver',
    ]) {
      if (typeof mod[name] !== 'function') throw new Error(`web/pkg is missing ${name}`);
    }

    // --- binary profile: pixels -> QR bytes -> feed_payload -> file ----------------
    console.log('==> binary frames -> zxing -> feed_payload -> file');
    const data = deterministicBytes(8192, 0x5eed);
    const sender = new WasmFileSender(data, 'zxing-smoke.bin', 'screen');
    const info = JSON.parse(sender.info());
    const session = sender.session();
    sender.render(0);
    const side = sender.side();
    console.log(
      `    frames=${info.frames} symbol=${info.symbol_size} session=0x${session.toString(16)} ` +
        `qr=${side}px scale=${SCALE} -> ${side * SCALE}px`,
    );

    const receiver = new WasmReceiver();
    const decodeTimes = [];
    const payloadsSeen = [];
    let renderedFrames = 0;
    let decodedFrames = 0;
    let done = null;
    let firstFrame = null;
    let allMagicOk = true;
    let allHeaderCrcOk = true;
    let allSessionOk = true;
    let containerLen = -1;
    let containerStable = true;
    for (let seq = 0; seq < sender.frame_count(); seq += 1) {
      sender.render(seq);
      renderedFrames += 1;
      const image = broadcast(sender);
      const started = performance.now();
      const payloads = await zxing.decodeQrPayloads(image);
      decodeTimes.push(performance.now() - started);
      if (payloads.length === 0) {
        console.log(`    [warn] frame ${seq}: zxing found no QR code`);
        continue;
      }
      decodedFrames += 1;
      for (const payload of payloads) {
        const frame = inspectFrame(payload);
        payloadsSeen.push({ seq, length: payload.length, frame });
        if (frame.magic !== 'OX' || frame.version !== 1) allMagicOk = false;
        if (!frame.headerCrcOk) allHeaderCrcOk = false;
        if (frame.session !== session) allSessionOk = false;
        if (containerLen < 0) containerLen = frame.transferLen;
        else if (frame.transferLen !== containerLen) containerStable = false;
        if (!firstFrame) firstFrame = { seq, payload, frame };
        const status = JSON.parse(receiver.feed_payload(payload));
        if (status.state === 'done') done = status;
      }
      if (done) break;
    }
    const decodeMs = average(decodeTimes);
    console.log(
      `    rendered=${renderedFrames} decoded_frames=${decodedFrames} payloads=${payloadsSeen.length} ` +
        `zxing=${decodeMs.toFixed(1)} ms/frame (${(1000 / decodeMs).toFixed(1)} fps)` +
        (firstFrame ? ` first_payload=${payloadsSeen[0].length} B` : ''),
    );

    check(
      'QR payload magic/version ("OX", v1)',
      allMagicOk && payloadsSeen.length > 0,
      firstFrame ? `first=${payloadsSeen[0].length} B` : 'no payload',
    );
    check(
      'frame header CRC-16 validates after the QR round trip',
      allHeaderCrcOk,
      `${payloadsSeen.filter((entry) => entry.frame.headerCrcOk).length}/${payloadsSeen.length}`,
    );
    check(
      'session matches the sender',
      allSessionOk && payloadsSeen.length > 0,
      firstFrame ? `session=0x${firstFrame.frame.session.toString(16)}` : 'no payload',
    );
    check(
      'container transfer length is stable and wraps the file',
      containerStable &&
        containerLen > data.length &&
        containerLen <= data.length + 8192,
      `container=${containerLen} B, file=${data.length} B`,
    );
    check('transfer completed through feed_payload', done !== null,
      done ? `received=${done.received}/${done.needed}` : 'not done');

    if (done) {
      const decoded = receiver.take_file();
      let same = !!decoded && decoded.length === data.length;
      for (let i = 0; same && i < data.length; i += 1) same = decoded[i] === data[i];
      check('decoded file bytes identical', same, `${decoded ? decoded.length : 0} B`);
    }

    // --- input forms and "QR only" behaviour --------------------------------------
    console.log('==> input handling');
    if (firstFrame) {
      sender.render(firstFrame.seq);
      const frameImage = broadcast(sender);
      const canvasLike = {
        width: frameImage.width,
        height: frameImage.height,
        getContext: () => ({ getImageData: () => frameImage }),
      };
      const fromCanvas = await zxing.decodeQrPayloads(canvasLike);
      check(
        'canvas input accepted',
        fromCanvas.length === 1 && fromCanvas[0][0] === 0x4f && fromCanvas[0][1] === 0x58,
        `${fromCanvas.length} payload`,
      );
    }
    const blank = {
      data: new Uint8ClampedArray(256 * 256 * 4).fill(255),
      width: 256,
      height: 256,
    };
    const blankPayloads = await zxing.decodeQrPayloads(blank);
    check('blank frame yields no payload (qr only)', blankPayloads.length === 0);

    // --- encoded image bytes (PNG) -> payload -------------------------------------
    console.log('==> PNG bytes -> zxing (encoded image input)');
    if (firstFrame) {
      sender.render(firstFrame.seq);
      const { gray, width: pngWidth, height: pngHeight } = lumaToGray(
        sender.luma(),
        sender.side(),
        3,
      );
      const png = encodeGrayscalePng(gray, pngWidth, pngHeight);
      const started = performance.now();
      const fromPng = await zxing.decodeQrPayloads(png);
      const pngMs = performance.now() - started;
      check(
        'PNG bytes input accepted',
        fromPng.length === 1 &&
          fromPng[0][0] === 0x4f &&
          fromPng[0][1] === 0x58 &&
          fromPng[0].length === payloadsSeen[0].length,
        `${png.length} B PNG -> ${fromPng.length} payload (${pngMs.toFixed(0)} ms)`,
      );
    }

    // --- audio profile: descriptor frame -> zxing -> WasmAudioReceiver ------------
    console.log('==> audio descriptor -> zxing -> WasmAudioReceiver.feed_payload');
    const audioSender = new WasmAudioSender(sinePcm(8000, 2.0, 523.25), 8000, 'voice', 'zxing-smoke.wav');
    const audioInfo = JSON.parse(audioSender.info());
    const audioReceiver = new WasmAudioReceiver();
    const audioTimes = [];
    let audioDescriptor = null;
    let audioFrames = 0;
    let audioSamples = 0;
    for (let seq = 0; seq < audioInfo.cycle_len; seq += 1) {
      audioSender.render(seq);
      const image = broadcast(audioSender);
      const started = performance.now();
      const payloads = await zxing.decodeQrPayloads(image);
      audioTimes.push(performance.now() - started);
      audioFrames += payloads.length;
      for (const payload of payloads) {
        const status = JSON.parse(audioReceiver.feed_payload(payload));
        if (status.state === 'descriptor') audioDescriptor = status.desc;
      }
      audioSamples += audioReceiver.take_pcm().length;
    }
    console.log(
      `    audio_frames=${audioInfo.cycle_len} payloads=${audioFrames} ` +
        `zxing=${average(audioTimes).toFixed(1)} ms/frame samples=${audioSamples}`,
    );
    check(
      'audio stream descriptor decoded through zxing',
      audioDescriptor !== null,
      audioDescriptor
        ? `${audioDescriptor.codec} @ ${audioDescriptor.rate} Hz, ${audioDescriptor.chunk_ms} ms/chunk`
        : 'not seen',
    );
    check('audio PCM produced through feed_payload', audioSamples > 0, `${audioSamples} samples`);

    console.log('');
    if (failures === 0) {
      console.log('ZXING SMOKE: PASSED');
    } else {
      console.log(`ZXING SMOKE: ${failures} FAILURE(S)`);
      process.exitCode = 1;
    }
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error('zxing smoke test FAILED:', err && err.stack ? err.stack : err);
  process.exitCode = 1;
});
