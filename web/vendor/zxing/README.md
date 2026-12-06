# Vendored zxing-wasm (QR fallback detector)

Third party QR **detector**: pixels in, raw QR payload bytes out. It is used by
[`web/zxing.js`](../../zxing.js) as a fallback for camera frames the built-in
quirc/rqrr decoder (`web/pkg`) cannot read. The transfer protocol itself stays in
Rust (`WasmReceiver.feed_payload` / `WasmAudioReceiver.feed_payload`).

Nothing here is imported from npm at runtime: the files below are committed to the
repository and loaded as plain ESM from the same origin (GitHub Pages sub-path
`/QRTransferTool/web/...` works because the loader resolves them relative to
`import.meta.url`). There is **no** bundler and **no** `package.json` involved.

## Version / source

- Package: [`zxing-wasm`](https://www.npmjs.com/package/zxing-wasm) **3.1.8**
  (the current stable release; 2.x is the legacy branch and 3.x keeps the same
  `readBarcodes` / `prepareZXingModule` API used here).
- Upstream project: <https://github.com/Sec-ant/zxing-wasm>
- Embedded ZXing-C++ commit: `f66b8ab4909e2ce33a1dc68add372e8d2ef99007`
  (exported by the bundle as `ZXING_CPP_COMMIT`).
- Downloaded from jsDelivr (pinned version, no `@latest`):

| Local file             | Source URL                                                          | Size      | SHA-256                                                            |
| ---------------------- | ------------------------------------------------------------------- | --------- | ------------------------------------------------------------------ |
| `reader/index.js`      | `https://cdn.jsdelivr.net/npm/zxing-wasm@3.1.8/dist/es/reader/index.js` | 43192 B   | `3f295856339fca364d8077b6b86ac0b08db2301b786b227129890ca85aac0c46` |
| `share.js`             | `https://cdn.jsdelivr.net/npm/zxing-wasm@3.1.8/dist/es/share.js`        | 11435 B   | `67e75d4751c55d52a4ff1f2a16719cbadd0e19dc6c076089e238702c6fa6bb62` |
| `zxing_reader.wasm`    | `https://cdn.jsdelivr.net/npm/zxing-wasm@3.1.8/dist/reader/zxing_reader.wasm` | 946307 B | `8451d7fe72f3d8e9ced56c7b6805e8bab88a0c218bfcd25c47c0a999e8188f3d` |
| `LICENSE`              | `https://cdn.jsdelivr.net/npm/zxing-wasm@3.1.8/LICENSE`                 | 1068 B    | `fb506e4ade12d7a9efa67c9d76a9a28c8e15d347ca49a69e48e29b40b34ad2ab` |
| `LICENSE.zxing-cpp`    | `https://raw.githubusercontent.com/zxing-cpp/zxing-cpp/f66b8ab4909e2ce33a1dc68add372e8d2ef99007/LICENSE` | 11358 B | `c6596eb7be8581c18be736c846fb9173b69eccf6ef94c5135893ec56bd92ba08` |
| `UPSTREAM-README.md`   | `https://cdn.jsdelivr.net/npm/zxing-wasm@3.1.8/README.md`               | 26191 B   | `b2fff6cab0b4db687f426de61293b3618a5021b893b8389f8625ca7a35ba0d43` |

The `.wasm` hash is the one the library itself exports as
`ZXING_WASM_SHA256` (`8451d7fe...8f3d`), i.e. the binary matches the JavaScript
glue; the two must always be updated together.

`reader/index.js` imports `../share.js`, which is why the original
`dist/es/` directory layout is kept. `UPSTREAM-README.md` is the unmodified
package README, kept for reference (it documents `prepareZXingModule`,
`locateFile`, `readBarcodes`, `ReadResult.bytes`, ...).

## How the app loads it

[`web/zxing.js`](../../zxing.js) does:

```js
const READER_MODULE_URL = new URL('./vendor/zxing/reader/index.js', import.meta.url);
const READER_WASM_URL = new URL('./vendor/zxing/zxing_reader.wasm', import.meta.url);
// ...
await import(READER_MODULE_URL.href);
zxing.prepareZXingModule({
  overrides: {
    locateFile: (path) =>
      String(path).endsWith('.wasm') ? READER_WASM_URL.href : path,
  },
  fireImmediately: true,
});
```

That replaces the library's default jsDelivr `locateFile` with a same-origin
relative URL, so the page never talks to a CDN and works under the Pages
sub-path.

## Deployment

- **GitHub Pages**: `.github/workflows/pages.yml` copies `web/vendor` to
  `site/vendor` and `web/zxing.js` to `site/`, i.e. the URLs are
  `/QRTransferTool/vendor/zxing/...` and `/QRTransferTool/zxing.js`. `Pages`
  serves `.wasm` as `application/wasm`.
- **Android WebView APK**: `android/app/build.gradle`'s `copyWeb` task copies the
  whole `web/` tree into `app/src/main/assets/web/`, so the vendor bundle is
  packaged automatically. `WebViewAssetLoader` may serve `.wasm` with a generic
  MIME type; zxing-wasm then falls back from `WebAssembly.instantiateStreaming`
  to array-buffer instantiation, so this still works.
- **Node smoke test**: `node scripts/smoke-zxing.mjs` (stages these files in a
  temp directory, patches `fetch` for `file:` URLs and renders frames with
  `web/pkg`; no browser or npm install needed).

## Licenses

- zxing-wasm wrapper / JavaScript glue: MIT — see [`LICENSE`](./LICENSE).
- ZXing-C++ core compiled into `zxing_reader.wasm`: Apache-2.0 — see
  [`LICENSE.zxing-cpp`](./LICENSE.zxing-cpp).

## Updating

```powershell
$v = '3.1.8'   # bump me
$base = "https://cdn.jsdelivr.net/npm/zxing-wasm@$v"
Invoke-WebRequest -UseBasicParsing "$base/dist/es/reader/index.js" -OutFile reader/index.js
Invoke-WebRequest -UseBasicParsing "$base/dist/es/share.js" -OutFile share.js
Invoke-WebRequest -UseBasicParsing "$base/dist/reader/zxing_reader.wasm" -OutFile zxing_reader.wasm
Invoke-WebRequest -UseBasicParsing "$base/LICENSE" -OutFile LICENSE
Invoke-WebRequest -UseBasicParsing "$base/README.md" -OutFile UPSTREAM-README.md
# refresh LICENSE.zxing-cpp from the commit reported by ZXING_CPP_COMMIT, then
node scripts/smoke-zxing.mjs
```

After upgrading, verify:

1. `Get-FileHash zxing_reader.wasm -Algorithm SHA256` equals the bundle's
   exported `ZXING_WASM_SHA256` (visible in `web/zxing.js` at runtime as
   `decoder.wasmSha256`);
2. `node scripts/smoke-zxing.mjs` still prints PASS.
