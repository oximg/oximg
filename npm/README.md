# @oximg/oximg

[oximg](https://github.com/oximg/oximg)'s image pipeline as one
WebAssembly module, for browsers, Web Workers, Node ≥ 20, Deno, Bun
and Cloudflare Workers. On 2026-12-03 it was tested on Chromium 159,
Firefox 159, WebKit 27.2, Node 20, 22 and 26, Deno 2.9 and Bun 1.4:

- `decode` / `encode`: JPEG to pixels and back, with the API of
  [jpeg-js](https://www.npmjs.com/package/jpeg-js). Encoding uses
  jpegli or mozjpeg.
- `transform`: oximg's server pipeline. It takes JPEG, PNG, WebP or GIF,
  fits it in a box and writes JPEG, PNG or WebP.

Output is byte-identical in Node, Chromium, Firefox and WebKit, on
the main thread and in Workers. CI checks this on every change.

```sh
npm install @oximg/oximg
```

```js
import { init, decode, encode, transform } from "@oximg/oximg";

await init(); // once: loads dist/oximg.wasm

const { width, height, data } = decode(jpegBytes); // RGBA, as jpeg-js
const jpeg = encode({ data, width, height }, 80).data; // jpegli
const thumb = transform(anyImage, { width: 400, height: 400, format: "webp" });
```

## Coming from jpeg-js

Change the import, and call `await init()` once before the first
`decode` or `encode`. After that, both are synchronous, as in jpeg-js.

```diff
-import jpeg from "jpeg-js";
+import jpeg from "@oximg/oximg";
+await jpeg.init();
 const raw = jpeg.decode(buf);
 const out = jpeg.encode(raw, 80);
```

| | jpeg-js 0.4.4 | @oximg/oximg |
|---|---|---|
| `decode` options | `useTArray`, `formatAsRGBA`, `maxResolutionInMP`, `maxMemoryUsageInMB`, `colorTransform`, `tolerantDecoding` | the first four. Decoding follows libjpeg-turbo (pixel-identical), and corrupt input is an error |
| EXIF orientation | ignored | applied: `width` and `height` are as displayed |
| CMYK / YCCK | Adobe-marked only (`cmyk_noadobe.jpg` throws); ICC ignored | all six CMYK fixtures; ICC profile applied |
| `encode` | baseline, RGBA in | jpegli, mozjpeg fast or mozjpeg small; RGBA or RGB in, alpha dropped |
| `quality` | 0 or unset is 50; clamped to 1–100 | the same rules, but on each encoder's own scale: compare files by size at equal quality, not by q |
| Largest source | 100 MP by default, raise with `maxResolutionInMP` | 64 MP, the decoder's ceiling; `maxResolutionInMP` can only lower it |
| Results | `Buffer` under Node | the same: `Buffer` under Node unless `useTArray`, otherwise `Uint8Array` |

## Numbers

These are measured in node 26 against jpeg-js 0.4.4. The method and
the full tables are in
[deploy/cloudflare-workers/README.md](https://github.com/oximg/oximg/blob/main/deploy/cloudflare-workers/README.md#raw-decode-and-encode-against-jpeg-js):

- Decode is 4.3–5.1× faster (amd64 and arm64).
- At equal SSIMULACRA2, jpegli's files are 16–25% smaller.
- jpegli's encode speed is 0.74–1.03× jpeg-js's on amd64, and
  1.4–1.8× faster on arm64.
- mozjpeg fast encodes about 3× faster than jpegli and still makes
  smaller files than jpeg-js.

In browsers the numbers are close to Node's. On a Zen 5 desktop with a
2000×1500 synthetic frame, in MP/s (2026-12-03):

| | decode | jpegli encode | mozjpeg fast encode |
|---|---|---|---|
| Node 26 | 95.4 | 19.7 | 61.8 |
| Chromium 159 | 93.5 | 19.8 | 61.9 |
| Firefox 159 | 90.9 | 20.3 | 54.5 |
| WebKit 27.2 | 96.8 | 19.5 | 60.0 |

The cost is size. The module is 2.4 MB, or about 0.95 MB gzip,
against tens of KB for jpeg-js. If first load matters, load it lazily or
in a Worker.

## Loading

`init()` with no argument fetches `dist/oximg.wasm` relative to the
package. Under Node, Deno and Bun it is read from disk instead. Vite 8
emits the file as an asset and the build runs (verified 2026-12-03).
Other bundlers that understand `new URL(…, import.meta.url)`, such as
webpack 5, should do the same, but have not been tried. You can also
pass your own source:

```js
await init("/assets/oximg.wasm"); // a URL
await init(await fetch(url)); // a Response
await init(bytes); // an ArrayBuffer or Uint8Array
await init(module); // a compiled WebAssembly.Module
initSync(module); // synchronous, from a module or bytes
```

Cloudflare Workers cannot compile WebAssembly at run time. Import the
module and pass it in. This is how the repo's
[route B Worker](https://github.com/oximg/oximg/tree/main/deploy/cloudflare-workers)
loads it; the package itself has not yet been deployed this way:

```js
import wasm from "@oximg/oximg/oximg.wasm";
import { init, transform } from "@oximg/oximg";
await init(wasm);
```

## Errors and memory

- Bad input throws an `OximgError`: a corrupt JPEG, a size that does
  not match the buffer, or an axis over JPEG's 65,500 px. If the input
  traps the module, the instance is dropped and the next call starts a
  fresh one, so one bad file does not break the page.
- Before decoding, `decode` rejects a source that is over
  `maxResolutionInMP` (default 100), over the decoder's 64 MP ceiling,
  or over `maxMemoryUsageInMB` (default 512).
- The memory estimate comes from the JPEG's frame header. It is an
  upper bound on the measured peak:
  - baseline: 7 bytes per pixel for RGB, 11 for RGBA;
  - CMYK: 1 more;
  - progressive: 2 more per component sample, for example 13 / 17 for
    progressive 4:4:4.
- Linear memory grows to the largest image processed and never shrinks.
  `memoryUsage()` reports it, and `dispose()` gives it back. The next
  call creates a new instance.

## License

Apache-2.0. The module bundles mozjpeg, jpegli, libwebp and other
codecs. Their licenses are in `THIRD-PARTY-LICENSES.md`.
