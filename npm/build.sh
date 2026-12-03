#!/usr/bin/env bash
# Builds the package's dist/: the route B wasm module
# (deploy/cloudflare-workers/wasm-worker), its JS shim, and the licenses
# the module's bundled codecs carry. Needs WASI_SDK_PATH, cmake and
# wasm-opt, as that build does.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
worker=$here/../deploy/cloudflare-workers/wasm-worker
"$worker/build.sh"
mkdir -p "$here/dist"
cp "$worker/build/oximg.wasm" "$worker/src/oximg.js" "$here/dist/"
cp "$here/../LICENSE" "$here/../THIRD-PARTY-LICENSES.md" "$here/"
ls -l "$here/dist"
