// Headless smoke test for the browser SENDER bindings (no camera, no browser).
//
//   node scripts/smoke-sender.mjs
//
// It exercises the exact classes the static sender page uses:
//   WasmFileSender  -> rendered frames -> WasmReceiver      -> byte identical file
//   WasmAudioSender -> rendered frames -> WasmAudioReceiver -> PCM samples
// and measures the per frame render cost, which is what decides whether a phone can
// sustain the 10 fps the audio profile needs.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const pkgDir = join(here, '..', 'web', 'pkg');
const wasmBytes = readFileSync(join(pkgDir, 'ct_wasm_bg.wasm'));
const mod = await import(pathToFileURL(join(pkgDir, 'ct_wasm.js')).href);
const init = mod.default;
await init({ module_or_path: wasmBytes });

const { WasmFileSender, WasmAudioSender, WasmReceiver, WasmAudioReceiver } = mod;

let failures = 0;
function check(name, ok, detail = '') {
  if (ok) {
    console.log(`    [ok] ${name}${detail ? ' · ' + detail : ''}`);
  } else {
    failures += 1;
    console.log(`    [fail] ${name}${detail ? ' · ' + detail : ''}`);
  }
}

/** Expand a module-resolution luma buffer to the RGBA frame a camera would see. */
function lumaToRgba(luma, side, scale) {
  const wide = side * scale;
  const rgba = new Uint8Array(wide * wide * 4);
  for (let y = 0; y < wide; y += 1) {
    const rowBase = ((y / scale) | 0) * side;
    for (let x = 0; x < wide; x += 1) {
      const value = luma[rowBase + ((x / scale) | 0)];
      const offset = (y * wide + x) * 4;
      rgba[offset] = value;
      rgba[offset + 1] = value;
      rgba[offset + 2] = value;
      rgba[offset + 3] = 255;
    }
  }
  return { rgba, width: wide, height: wide };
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

function timeIt(fn, iterations) {
  const started = performance.now();
  for (let i = 0; i < iterations; i += 1) fn(i);
  return (performance.now() - started) / iterations;
}

console.log('==> file sender -> receiver');
{
  const data = deterministicBytes(8192, 0x1234);
  const sender = new WasmFileSender(data, 'smoke.bin', 'screen');
  const info = JSON.parse(sender.info());
  console.log(`    frames=${info.frames} symbol=${info.symbol_size} session=0x${info.session.toString(16)}`);

  const renderMs = timeIt(() => sender.render(0), 25);
  console.log(`    render: ${renderMs.toFixed(1)} ms/frame (${(1000 / renderMs).toFixed(1)} fps)`);

  const receiver = new WasmReceiver();
  let done = false;
  for (let seq = 0; seq < sender.frame_count(); seq += 1) {
    sender.render(seq);
    const { rgba, width, height } = lumaToRgba(sender.luma(), sender.side(), 3);
    const status = JSON.parse(receiver.feed_rgba(rgba, width, height));
    if (status.state === 'done') {
      done = true;
      break;
    }
  }
  check('file roundtrip', done, `state=${done ? 'done' : 'progress'}`);
  if (done) {
    const decoded = receiver.take_file();
    let same = decoded.length === data.length;
    for (let i = 0; same && i < data.length; i += 1) same = decoded[i] === data[i];
    check('file bytes identical', same, `${decoded.length} B`);
  }
}

console.log('==> audio sender -> receiver');
{
  const pcm = sinePcm(8000, 2.0, 523.25);
  const sender = new WasmAudioSender(pcm, 8000, 'voice', 'smoke.wav');
  const info = JSON.parse(sender.info());
  console.log(
    `    duration=${info.duration_ms} ms chunk=${info.chunk_ms} ms chunks=${info.total_chunks} cycle=${info.cycle_len} required=${info.required_goodput.toFixed(0)} B/s`,
  );

  // Cold pass: every frame is a cache miss (first loop of the animation).
  let coldMs = 0;
  for (let seq = 0; seq < info.cycle_len; seq += 1) {
    const started = performance.now();
    sender.render(seq);
    coldMs += performance.now() - started;
  }
  coldMs /= info.cycle_len;
  // Warm pass: the page loops forever, so this is the steady state.
  const warmMs = timeIt((i) => sender.render(i % info.cycle_len), 25);
  console.log(
    `    render: ${coldMs.toFixed(1)} ms/frame cold (${(1000 / coldMs).toFixed(1)} fps), ${warmMs.toFixed(2)} ms/frame warm`,
  );

  const receiver = new WasmAudioReceiver();
  let samples = 0;
  let descriptor = false;
  for (let seq = 0; seq < info.cycle_len; seq += 1) {
    sender.render(seq);
    const { rgba, width, height } = lumaToRgba(sender.luma(), sender.side(), 3);
    const status = JSON.parse(receiver.feed_rgba(rgba, width, height));
    if (status.state === 'descriptor') descriptor = true;
    samples += receiver.take_pcm().length;
  }
  check('audio descriptor decoded', descriptor);
  check('audio PCM samples', samples >= 15000, `${samples} samples (expect ~16000)`);

  sender.seek_ms(1500);
  sender.render(2);
  const after = Array.from(sender.luma()).join(',');
  sender.seek_ms(0);
  sender.render(2);
  const before = Array.from(sender.luma()).join(',');
  check('seek changes content', after !== before);
}

console.log('');
if (failures === 0) {
  console.log('SENDER SMOKE: PASSED');
} else {
  console.log(`SENDER SMOKE: ${failures} FAILURE(S)`);
  process.exit(1);
}
