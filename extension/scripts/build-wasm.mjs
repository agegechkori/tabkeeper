// Builds tabkeeper's URL rules (the ../filter crate) as WebAssembly into public/filter.wasm, so
// the extension matches the block and allow lists exactly as the server does. With Binaryen's
// wasm-opt installed (`brew install binaryen`), the module is shrunk further; without it, it's
// used as Rust builds it.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const here = (path) => fileURLToPath(new URL(path, import.meta.url));
// Said to cargo, so CARGO_TARGET_DIR can't send the build elsewhere.
const targetDir = here('../../target');
const built = here('../../target/wasm32-unknown-unknown/wasm/tabkeeper_filter.wasm');
const out = here('../public/filter.wasm');

export function buildFilterWasm() {
  execFileSync(
    'cargo',
    ['build', '--profile', 'wasm', '--target', 'wasm32-unknown-unknown', '-p', 'tabkeeper-filter', '--manifest-path', here('../../Cargo.toml'), '--target-dir', targetDir],
    { stdio: 'inherit' },
  );
  mkdirSync(here('../public'), { recursive: true });
  try {
    // The features Rust's wasm32 target uses by default.
    const features = ['bulk-memory', 'bulk-memory-opt', 'sign-ext', 'mutable-globals', 'nontrapping-float-to-int', 'reference-types', 'multivalue'];
    execFileSync('wasm-opt', ['-Oz', '--strip-debug', ...features.map((f) => `--enable-${f}`), built, '-o', out], {
      stdio: ['ignore', 'ignore', 'inherit'],
    });
  } catch (err) {
    // Missing, or too old for these flags: the module works unshrunk.
    console.warn(
      err.code === 'ENOENT'
        ? 'wasm-opt not found: public/filter.wasm is unshrunk (brew install binaryen to shrink it).'
        : 'wasm-opt failed: public/filter.wasm is unshrunk (a newer binaryen may shrink it).',
    );
    copyFileSync(built, out);
  }
  console.log(`public/filter.wasm: ${(statSync(out).size / 1e6).toFixed(2)} MB`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) buildFilterWasm();
