// Loads the wasm-bindgen `--target web` bundle from Node without a bundler.
//
// The generated glue is an ES module but Node treats `.js` files as CommonJS by
// default, so a temporary `.mjs` copy is imported. The wasm binary is passed in
// explicitly, which avoids any fetch/URL handling.

import { copyFileSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

export async function loadWasmModule(pkgDir, workDir) {
  const jsPath = path.join(pkgDir, 'ct_wasm.js');
  const wasmPath = path.join(pkgDir, 'ct_wasm_bg.wasm');
  const wasmBytes = readFileSync(wasmPath);
  const wasmModule = new WebAssembly.Module(wasmBytes);

  mkdirSync(workDir, { recursive: true });
  const tmpJs = path.join(workDir, `ct_wasm-${process.pid}-${Date.now()}.mjs`);
  copyFileSync(jsPath, tmpJs);
  const mod = await import(pathToFileURL(tmpJs).href);
  await mod.default(wasmModule);
  return { mod, wasmBytes };
}
