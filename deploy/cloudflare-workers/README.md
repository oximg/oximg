# oximg on Cloudflare Workers (experimental)

Workers cannot run native code, so this is `oximg::pipeline` compiled
to wasm. Two packagings are here. Route B is the one deployed and
measured; for whether to use Workers at all, see
[docs/deploy-targets.md](../../docs/deploy-targets.md).

| | A: `rust-worker/` | B: `wasm-worker/` |
|---|---|---|
| Shape | workers-rs `#[event(fetch)]`, worker-build + wasm-bindgen | JS Worker + our `.wasm` with a C ABI |
| Target | `wasm32-unknown-unknown` | `wasm32-wasip1` (reactor) |
| C/C++ libc | wasi-libc linked by hand; `src/wasi_stubs.rs` defines the WASI calls | wasi-libc natively; `src/oximg.js` shims WASI in JS |
| Crate patches | mozjpeg, jpegli-sys (`patches/`) | none |
| wasm, gzip -9 | 1.09 MB | 0.91 MB |
| Corrupt JPEG | trap → 500; workers-rs reinitializes | trap → JS drops the instance → 422 |
| Deployed | local `wrangler dev` only | yes, with `cf deploy` |

Verified 2026-10-14 with wasi-sdk 34, Rust 1.96, worker-build 0.8.7,
wrangler 4.95.0 (local dev) and 4.145.0 (`cf deploy`, via cf
1.0.0-beta.14). wrangler 4.95 exits silently under node 24, so use
node 22.

## Results

`smoke.sh` POSTs every fixture to a worker and compares the bytes with
the native `transcode` example. Locally and deployed, every fixture is
byte-identical on both routes except two. `cmyk_icc.jpg` has 8 of 3072
pixels off by 1/255 (moxcms SIMD vs scalar rounding), and
`bogus_huffman.jpg` traps (see Gaps). The fixtures are ≤ 400 px and
never resize. A 3 MP JPEG resized to 800 px differs from x86 native in
~6 of 480 000 pixels, by 1/255. Routes A and B match each other byte
for byte.

Deployed CPU per transform is 129 / 256 / 685 ms for 1 / 3 / 12 MP
sources, 3–6× native; the method is in docs/deploy-targets.md. A
12 MP source peaks at 97 MB of linear memory, under the isolate's
128 MB. `WASM_SIMD=1` (simd128 for Rust and C) moved 3 MP from
177 to 173 ms, median of an interleaved 7-round A/B in node 22
(`bench/platforms/wasm_simd_ab.mjs`). That is noise: no hot loop has a
wasm SIMD path.

### Raw decode and encode, against jpeg-js

Route B also exports these, which `src/oximg.js` wraps as `decode()`,
`encode()` and `probe()`:

- `oximg_decode`: JPEG to packed RGB8 or RGBA8, with EXIF
  orientation applied.
- `oximg_encode`: RGB8 or RGBA8 to JPEG, with jpegli, mozjpeg fast
  or mozjpeg small.
- `oximg_probe`: format and size from the header alone.

That is the API of [jpeg-js](https://www.npmjs.com/package/jpeg-js),
the pure-JS codec, whose last release is 0.4.4 (2022-10-31). The npm
package [`@oximg/oximg`](../../npm/README.md) ships this module with
a jpeg-js-compatible API.

Against native `decode_and_resize` / `encode` on x86-64, at full size
(verified 2026-12-03 on the fixtures plus Kodak, 2000 px and 4000 px
photos):

- Decode output is byte-identical, except `cmyk_icc.jpg` (the moxcms
  rounding above).
- mozjpeg fast and small output is byte-identical.
- jpegli output is byte-identical up to 400 px. On larger images it
  differs in 0.004–0.01% of samples, by at most 3/255. The size
  changes by at most 13 bytes, and the ssimulacra2 score by under
  0.005. This is likely highway's SIMD dispatch (AVX2/AVX-512 native,
  scalar in wasm).
- Decode is also pixel-identical to libjpeg-turbo (ImageMagick). jpeg-js
  is not: its mean difference is 0.5–0.8/255, and its max is 43/255.

Speed in node 26, measured with `bench/platforms/jpegjs_ab.mjs`
(interleaved, summed per-image medians), in MP/s. The decode columns
compare jpeg-js and oximg. The encode columns are at q80 and include
oximg's three encoders. The M2 Max ran with other load (load average
17–23), so its absolute numbers are low, but the ratios stand:

| CPU | set | dec jpeg-js | dec oximg | enc jpeg-js | jpegli | moz fast | moz small |
|---|---|---|---|---|---|---|---|
| Zen 5 desktop (amd64) | Kodak 768×512 | 19.0 | 92.1 | 22.9 | 23.5 | 72.6 | 9.4 |
| | 2000×1334 | 28.9 | 138.6 | 29.9 | 24.7 | 79.5 | 10.6 |
| | 4000×2667 | 23.7 | 108.7 | 36.8 | 27.1 | 92.7 | 12.4 |
| Apple M2 Max (arm64) | Kodak 768×512 | 14.9 | 76.7 | 16.4 | 29.6 | 63.1 | 7.5 |
| | 2000×1334 | 24.3 | 114.8 | 21.4 | 32.0 | 69.2 | 8.7 |
| | 4000×2667 | 21.9 | 94.8 | 23.6 | 32.1 | 73.0 | 9.4 |

Bytes at equal ssimulacra2, compared with jpeg-js, from
`bench/platforms/jpegjs_rd.sh`. The encoders are scored on their wasm
output, so the host does not matter:

| set @ score | jpegli | moz fast | moz small |
|---|---|---|---|
| Kodak @70 | −18.4% | −6.3% | −17.9% |
| Kodak @80 | −15.9% | −2.3% | −12.1% |
| 2000 px @70 | −25.3% | −10.1% | −24.2% |
| 2000 px @80 | −23.6% | −4.6% | −18.3% |

Decode is 4.3–5.1× faster than jpeg-js. jpegli encodes at 0.74–1.03×
jpeg-js's speed on amd64, slower as the image grows, and 1.4–1.8×
faster on arm64. At the same
quality, its files are 16–25% smaller. Linear memory reached 208 MB
after the 4000 px set, which is over the Workers isolate's 128 MB.

## What it took

1. **A C sysroot.** `wasm32-unknown-unknown` has no libc, so mozjpeg
   stops at `stdlib.h`. `env.sh` points cc and cmake at wasi-sdk for
   both targets.
2. **`<setjmp.h>` in jpegli's `error.cc`.** It is included but never
   called, and wasi-libc refuses the header unless wasm exception
   handling is on. `shim-include/setjmp.h` is empty.
3. **libc++, libc++abi and compiler-rt link flags** (`env.sh`).
4. **Route A only:** the `libc` crate has no `free`, `fdopen` or `FILE`
   on unknown-unknown. mozjpeg imports the first two unused, and
   jpegli-sys aliases `FILE`. `vendor.sh` copies both crates out of the
   registry and applies `patches/`.
5. **In oximg:** `std::time::Instant::now()` panics on unknown-unknown;
   `src/clock.rs` gives the stage timers a zero-duration stand-in
   there.
6. **A Linux host.** jpegli-sys's build script chooses its C++ runtime
   by the host OS. It links `c++` on macOS and `stdc++` on Linux, and
   wasi-sdk has no libstdc++. `env.sh` puts a `libstdc++.a` symlink to
   wasi-sdk's libc++ on the link path. Route B was verified this way
   on 2026-12-03, with wasi-sdk 34 on x86-64 Linux.

## Gaps

- **Errors trap.** Both targets are panic=abort, and libjpeg's fatal
  errors reach Rust by unwinding (`src/panic_guard.rs`), so a corrupt
  JPEG kills the instance instead of returning `Undecodable`. The fix
  is wasm exception handling (`-C panic=unwind` with
  `+exception-handling` through `-Zbuild-std`, nightly), which V8
  supports. Not tried yet.
- **Memory.** The streaming decode→resize path (`jpeg.rs`, `fuse.rs`)
  is gated to x86_64/aarch64 because `FuseKernel` is AVX2 or NEON, so
  wasm decodes the whole frame to u16 first. That fallback, not the
  codecs, is why 12 MP reaches 97 MB. A scalar or simd128 `RowKernel`
  would put wasm on the streaming path.
- **CPU.** The free plan's 10 ms CPU limit rules out all but tiny
  images. Paid plans (30 s default) fit, and CPU-ms is what they bill.
- **Missing:** URL signing, AVIF (SVT-AV1 and dav1d are not ported),
  the `server` feature's remote fetch. Route B's GET path fetches
  sources over a service binding instead.

## Run it

```sh
# once: an unpacked wasi-sdk, worker-build (route A), the patched crates
export WASI_SDK_PATH=~/wasi-sdk-34.0-x86_64-macos
cargo install worker-build@0.8.7 --locked
deploy/cloudflare-workers/vendor.sh

# local (workerd): route A or B, then POST fixtures at it
cd deploy/cloudflare-workers/rust-worker   # or wasm-worker
npx wrangler@4.95.0 dev --port 8791
cargo build --release --example transcode --no-default-features
deploy/cloudflare-workers/smoke.sh http://127.0.0.1:8791
```

Deploy route B (`cf auth whoami` must show the account):

```sh
cd deploy/cloudflare-workers/wasm-worker
npm install --ignore-scripts   # sharp, a miniflare dependency, does not build on Intel macOS
cf deploy                      # runs ./build.sh, which needs WASI_SDK_PATH
```

`GET /resize/{w}/{h}/{file}[@fmt]` reads sources from the Worker named
by `ORIGIN_WORKER` at deploy time (default `oximg-bench-origin`,
the static origin in `bench/platforms/origin/`). `POST /?w=&h=&fmt=&q=`
takes the image in the body.
