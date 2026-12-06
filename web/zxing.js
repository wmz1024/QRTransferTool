// Third-party QR detection fallback: pixels -> raw QR payload bytes (zxing-wasm).
//
// The receiver's own decoder (quirc/rqrr in `web/pkg`) needs fairly clean, sharp frames;
// a handheld phone camera delivers blur, moire and perspective. zxing-wasm wraps
// ZXing-C++ (vendored under `web/vendor/zxing/`, see its README), which is much more
// tolerant on the very same pixels. The transfer protocol does not care who located the
// code, so the two detectors share one path:
//
//   const payloads = await decodeQrPayloads(frame); // {data,width,height}, ImageData, ...
//   for (const payload of payloads) {
//     const status = JSON.parse(state.fileReceiver.feed_payload(payload));
//   }
//
// This module only answers "pixels -> QR payload bytes". It always returns `Uint8Array`s
// (never strings): transfer frames are arbitrary binary and start with the ASCII magic
// "OX" (`crates/ct-proto/src/frame.rs`).
//
// Everything is loaded lazily and relative to this file (`import.meta.url`), so the same
// code works on GitHub Pages under `/QRTransferTool/web/`; there is no npm dependency, no
// bundler and no CDN request at runtime.

/** ES module of the vendored zxing-wasm reader build. Keep in sync with README there. */
const READER_MODULE_URL = new URL('./vendor/zxing/reader/index.js', import.meta.url);
/** Matching wasm binary (hash documented in `vendor/zxing/README.md`). */
const READER_WASM_URL = new URL('./vendor/zxing/zxing_reader.wasm', import.meta.url);

/**
 * Reader options: QR codes only and maximum recall.
 *
 * `formats: ['QRCode']` is the canonical name of the `qr_code` format and matches the
 * whole QR family (including Micro QR). `tryHarder` trades CPU time for detection rate,
 * which is exactly what a fallback path wants.
 */
const READER_OPTIONS = Object.freeze({
  formats: Object.freeze(['QRCode']),
  tryHarder: true,
  tryRotate: true,
  tryInvert: true,
  tryDownscale: true,
  maxNumberOfSymbols: 8,
  returnErrors: false,
});

/** Cached singleton promise; rejected once, it is dropped so a later frame can retry. */
let decoderPromise = null;

/**
 * Lazily import the vendored zxing-wasm bundle and instantiate its wasm binary.
 *
 * A single module instance is shared by every caller (wasm instantiation costs a few
 * hundred milliseconds and a few MiB), so repeated calls resolve to the same decoder.
 * The returned promise rejects when the bundle or the `.wasm` cannot be loaded; callers
 * decide whether to retry, disable the fallback or just log it.
 *
 * @returns {Promise<{
 *   version: string,
 *   wasmSha256: string,
 *   readBarcodes: (input: any, readerOptions?: object) => Promise<any[]>,
 *   decodeQrPayloads: (input: any, readerOptions?: object) => Promise<Uint8Array[]>,
 * }>}
 */
export function createZxingDecoder() {
  if (!decoderPromise) {
    decoderPromise = initDecoder().catch((err) => {
      decoderPromise = null;
      throw err;
    });
  }
  return decoderPromise;
}

async function initDecoder() {
  const zxing = await import(READER_MODULE_URL.href);
  const overrides = {
    // Replace the library default (a jsDelivr CDN URL) with the same-origin vendored
    // file. This is what makes the Pages sub-path deployment work.
    locateFile: (path, prefix) =>
      String(path).endsWith('.wasm') ? READER_WASM_URL.href : prefix + String(path),
  };
  // `fireImmediately` instantiates the wasm module right now, so the first camera frame
  // does not pay for it.
  await zxing.prepareZXingModule({ overrides, fireImmediately: true });
  const readBarcodes = zxing.readBarcodes;
  return {
    version: zxing.ZXING_WASM_VERSION,
    wasmSha256: zxing.ZXING_WASM_SHA256,
    readBarcodes,
    decodeQrPayloads: (input, readerOptions) =>
      readPayloads(readBarcodes, input, readerOptions),
  };
}

/**
 * Decode the QR payloads found in one image.
 *
 * @param {ImageData
 *   | {data: Uint8Array|Uint8ClampedArray, width: number, height: number}
 *   | HTMLCanvasElement | OffscreenCanvas
 *   | Blob | ArrayBuffer | Uint8Array} input
 *   RGBA pixmap (`data` is `width * height * 4` bytes), a canvas, or encoded image bytes.
 *   The receiver's own `grabFrame()`/`grabRegion()` return `{data,width,height}`, which is
 *   accepted directly.
 * @param {object} [readerOptions] optional zxing `ReaderOptions` overrides (e.g.
 *   `{ tryDenoise: true }`); `formats`/`tryHarder` from this module are the default.
 * @returns {Promise<Uint8Array[]>} raw payload bytes, one entry per detected QR code.
 *   Empty when no code was found. Rejects when the decoder itself is unavailable.
 */
export async function decodeQrPayloads(input, readerOptions) {
  const decoder = await createZxingDecoder();
  return decoder.decodeQrPayloads(input, readerOptions);
}

async function readPayloads(readBarcodes, input, readerOptions) {
  const image = toPixmap(input);
  const results = await readBarcodes(image, {
    ...READER_OPTIONS,
    ...(readerOptions || {}),
  });
  const payloads = [];
  for (const result of Array.isArray(results) ? results : []) {
    if (!result || result.isValid === false) continue;
    if (!isQrFormat(result.format)) continue;
    const raw = result.bytes;
    if (raw && raw.length > 0) {
      // Copy: `bytes` may be a view over the wasm linear memory, which is invalidated
      // when that memory grows during a later decode.
      payloads.push(new Uint8Array(raw));
      continue;
    }
    // zxing-wasm 3.x always fills `bytes`; if a future build only reports `text`, fall
    // back to its UTF-8 encoding. That is lossy for binary frames (and would be caught by
    // the "OX" magic check), so it is strictly a last resort.
    if (typeof result.text === 'string' && result.text.length > 0) {
      payloads.push(new TextEncoder().encode(result.text));
    }
  }
  return payloads;
}

/** `formats: ['QRCode']` already limits detection; this guards against future changes. */
function isQrFormat(format) {
  return (
    typeof format === 'string' &&
    (format === 'QRCode' || format === 'MicroQRCode' || format.startsWith('QRCode'))
  );
}

/**
 * Normalize the accepted inputs into something zxing-wasm understands structurally.
 * `readBarcodes` duck-types `{width, height, data}` as an RGBA pixmap; everything else is
 * treated as encoded image bytes (Blob/ArrayBuffer/Uint8Array) by the library itself.
 */
function toPixmap(input) {
  if (!input || typeof input !== 'object') {
    throw new TypeError(
      'decodeQrPayloads: expected ImageData, {data,width,height}, a canvas or image bytes',
    );
  }
  if (typeof input.getContext === 'function') {
    const width = Number(input.width) || 0;
    const height = Number(input.height) || 0;
    if (!(width > 0) || !(height > 0)) {
      throw new TypeError(`decodeQrPayloads: empty canvas ${width}x${height}`);
    }
    const ctx = input.getContext('2d', { willReadFrequently: true });
    if (!ctx) throw new TypeError('decodeQrPayloads: canvas has no 2d context');
    return ctx.getImageData(0, 0, width, height);
  }
  if ('width' in input && 'height' in input && 'data' in input) {
    const { width, height, data } = input;
    if (!(width > 0) || !(height > 0)) {
      throw new TypeError(`decodeQrPayloads: bad pixmap size ${width}x${height}`);
    }
    if (!ArrayBuffer.isView(data) || data.BYTES_PER_ELEMENT !== 1) {
      throw new TypeError('decodeQrPayloads: pixmap data must be a byte array');
    }
    const expected = width * height * 4;
    if (data.byteLength !== expected) {
      throw new TypeError(
        `decodeQrPayloads: expected RGBA data (${expected} B), got ${data.byteLength} B`,
      );
    }
    return { width, height, data };
  }
  return input;
}
