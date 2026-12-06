// Diagnostic: how much optical blur (relative to QR module size) and how large the QR
// must be on screen before the receiver can still decode it?
//
//   node scripts/diag-capture.mjs
//
// Chain modelled: module buffer -> integer upscale (simulated screen) -> optical blur
// (box blur, radius given as a fraction of one module) -> camera downsample (what the
// receiver's canvas does) -> receiver WASM decode.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const pkgDir = join(here, '..', 'web', 'pkg');
const wasmBytes = readFileSync(join(pkgDir, 'ct_wasm_bg.wasm'));
const mod = await import(pathToFileURL(join(pkgDir, 'ct_wasm.js')).href);
await mod.default({ module_or_path: wasmBytes });
const { WasmFileSender, WasmReceiver } = mod;

function bytes(length, seed) {
  const out = new Uint8Array(length);
  let state = seed >>> 0 || 1;
  for (let i = 0; i < length; i += 1) {
    state ^= state << 13; state >>>= 0;
    state ^= state >>> 17;
    state ^= state << 5; state >>>= 0;
    out[i] = state & 0xff;
  }
  return out;
}

const sender = new WasmFileSender(bytes(8192, 7), 'diag.bin', 'screen');
sender.render(1);
const SIDE = sender.side();
const LUMA = sender.luma();
console.log(`module buffer ${SIDE}x${SIDE}`);

const SCREEN_W = 1600;
const SCREEN_H = 900;

/** Grayscale simulated screen (0..255) with the QR centred at `moduleScale`. */
function screenGray(moduleScale) {
  const qrPx = SIDE * moduleScale;
  if (qrPx > SCREEN_H) return null;
  const gray = new Uint8Array(SCREEN_W * SCREEN_H).fill(8);
  const left = Math.floor((SCREEN_W - qrPx) / 2);
  const top = Math.floor((SCREEN_H - qrPx) / 2);
  for (let y = 0; y < qrPx; y += 1) {
    const sy = Math.min(SIDE - 1, Math.floor(y / moduleScale));
    for (let x = 0; x < qrPx; x += 1) {
      const sx = Math.min(SIDE - 1, Math.floor(x / moduleScale));
      gray[(top + y) * SCREEN_W + left + x] = LUMA[sy * SIDE + sx];
    }
  }
  return gray;
}

/** Box blur on a grayscale image (two passes ~ gaussian). */
function blurGray(gray, width, height, radius) {
  if (radius <= 0) return gray;
  let src = gray;
  for (let pass = 0; pass < 2; pass += 1) {
    const tmp = new Uint8Array(width * height);
    for (let y = 0; y < height; y += 1) {
      for (let x = 0; x < width; x += 1) {
        let sum = 0, n = 0;
        for (let k = -radius; k <= radius; k += 1) {
          sum += src[y * width + Math.min(width - 1, Math.max(0, x + k))];
          n += 1;
        }
        tmp[y * width + x] = sum / n;
      }
    }
    src = tmp;
    const tmp2 = new Uint8Array(width * height);
    for (let y = 0; y < height; y += 1) {
      for (let x = 0; x < width; x += 1) {
        let sum = 0, n = 0;
        for (let k = -radius; k <= radius; k += 1) {
          sum += src[Math.min(height - 1, Math.max(0, y + k)) * width + x];
          n += 1;
        }
        tmp2[y * width + x] = sum / n;
      }
    }
    src = tmp2;
  }
  return src;
}

/** Area-average downsample to the camera frame, then expand to RGBA. */
function toCameraFrame(gray, cw, ch) {
  const out = new Uint8ClampedArray(cw * ch * 4);
  const xRatio = SCREEN_W / cw;
  const yRatio = SCREEN_H / ch;
  for (let y = 0; y < ch; y += 1) {
    const y0 = Math.floor(y * yRatio);
    const y1 = Math.max(y0 + 1, Math.floor((y + 1) * yRatio));
    for (let x = 0; x < cw; x += 1) {
      const x0 = Math.floor(x * xRatio);
      const x1 = Math.max(x0 + 1, Math.floor((x + 1) * xRatio));
      let sum = 0, n = 0;
      for (let yy = y0; yy < Math.min(SCREEN_H, y1); yy += 1) {
        for (let xx = x0; xx < Math.min(SCREEN_W, x1); xx += 1) {
          sum += gray[yy * SCREEN_W + xx];
          n += 1;
        }
      }
      const value = sum / n;
      const o = (y * cw + x) * 4;
      out[o] = value; out[o + 1] = value; out[o + 2] = value; out[o + 3] = 255;
    }
  }
  return out;
}

function decode(cw, ch, frame) {
  const receiver = new WasmReceiver();
  const status = JSON.parse(receiver.feed_rgba(frame, cw, ch));
  return status.codes || 0;
}

for (const [cw, ch] of [[1280, 720], [1920, 1080]]) {
  console.log(`\ncamera ${cw}x${ch}`);
  console.log('scale  camPx/module   blur=0   blur=0.15   blur=0.3   blur=0.5');
  for (const moduleScale of [3, 4, 5, 6]) {
    const base = screenGray(moduleScale);
    if (!base) continue;
    const camQrPx = ((SIDE * moduleScale) * ch) / SCREEN_H;
    const cells = [];
    for (const fraction of [0, 0.15, 0.3, 0.5]) {
      const radius = Math.round(fraction * moduleScale);
      const blurred = blurGray(base, SCREEN_W, SCREEN_H, radius);
      const frame = toCameraFrame(blurred, cw, ch);
      const codes = decode(cw, ch, frame);
      cells.push(codes > 0 ? 'YES' : 'no ');
    }
    console.log(
      `${String(moduleScale).padStart(5)}  ${(camQrPx / SIDE).toFixed(2).padStart(12)}   ${cells.join('      ')}`,
    );
  }
}
