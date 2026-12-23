# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). oximg is an
experimental PoC: until 1.0.0, minor versions may change APIs and the
HTTP interface without notice.

## [Unreleased]

### Added

- **`@oximg/oximg` on npm is a real package** (#208). It was a name
  reservation. It ships the wasm build with jpeg-js's `decode` and
  `encode` (RGBA or RGB; jpegli, mozjpeg fast or mozjpeg small), plus
  `transform` (the server pipeline: resize to JPEG, PNG or WebP) and
  `probe`. A corrupt input throws an `OximgError`, and the next call
  gets a fresh instance. Output is byte-identical in Node 20+ and in
  Chromium, Firefox and WebKit, on the main thread and in Workers.
  Deno and Bun pass a smoke test. The new `npm` workflow checks all of
  this on amd64 and arm64, and a release now builds the module before
  it publishes.

- **Raw JPEG decode and encode in the wasm build** (#207). The Workers
  wasm module exports `oximg_decode` (JPEG to RGB8) and `oximg_encode`
  (RGB8 to JPEG with jpegli or mozjpeg), the jpeg-js shape. In node,
  decode is 4.3–5.1× faster than jpeg-js 0.4.4, and jpegli's files are
  16–25% smaller at equal SSIMULACRA2. The numbers and the bench are in
  `deploy/cloudflare-workers/README.md`.

- **Resize modes that cover the box and never enlarge**:
  `GET /resize/crop/{w}/{h}/{file}` covers the box and crops the
  centre to the box's aspect ratio, and
  `GET /resize/outside/{w}/{h}/{file}` covers the box and keeps the
  whole image, one side matching the box and the other longer. A
  source smaller than the box is not enlarged: `crop` only cuts it to
  the box's shape, and `outside` returns it at its own size. The
  longer side of `outside` stops at 8192 px, so it is never larger
  than the fit `/resize/8192/8192/…` already gives. An animated GIF
  keeps its animation under `crop`: every frame is cut to the same
  rectangle, and the encode budget counts the cut frame. The mode word
  is part of the signed path. A mode needs both axes, and a `0` axis
  is refused with a 400. The same modes are `oximg resize ... --crop`
  and `--outside` (a `0` axis, or both flags, is a usage error),
  `oximg-ctl resize --crop` and `--outside`, and `mode: :crop` or
  `mode: :outside` in the Ruby gems' `Oximg.resize` and
  `Oximg::Server.url_for`.
- **Crop anchors**: `GET /resize/crop:{anchor}/{w}/{h}/{file}` keeps
  another part of the image instead of the centre. The anchor is
  `top`, `bottom`, `left`, `right`, `top-left`, `top-right`,
  `bottom-left` or `bottom-right`. Only the axis that overflows the box
  moves the crop, so on a wide image `crop:top-left` is `crop:left`.
  The anchor is part of the signed path. `%3A` works in place of `:`,
  as `encodeURIComponent` writes it. Any other word, such as
  `crop:center` or `crop:left-top`, is a 400. The CLI takes the same
  names: `oximg resize ... --crop=top-left`, also through
  `oximg-ctl resize`. In the Ruby gems, `anchor: :top_left` (with
  `mode: :crop`) reaches `Oximg.resize` and `Oximg::Server.url_for`.
- `pipeline::ResizeMode`, set with `Params::resize_mode`: `Inside`
  (the default, the fit as before), `Crop(CropAnchor)` and `Outside`.
  It is `#[non_exhaustive]`. `CropAnchor::new(x, y)` takes one
  `pipeline::Align` (`Start`, `Center`, `End`) per axis, and
  `CropAnchor::CENTER` is the middle. `Crop` and `Outside` need both
  `max_width` and `max_height`. Without one of them, `process` and its
  variants return the new `ErrorKind::InvalidParams` before they read
  or fetch the source.

### Changed

- **oximg owns its jpegli binding, built from google/jpegli** (#211).
  The jpegli encoder now comes from `oximg-jpegli-sys`
  (`crates/jpegli-sys`) instead of the unmaintained `jpegli-sys`
  crate. Its source is a google/jpegli git submodule (`c7d342c`,
  2026-11-18), where jpegli lives since it left libjxl; that is 2.5
  years of upstream fixes past the libjxl commit `jpegli-sys` built,
  among them a buffer overflow with chroma refinement and allocations
  the memory manager did not count. Output is byte-identical. A
  checkout needs `scripts/jpegli-src.sh` (or a recursive submodule
  update) before it builds.

- `Params` gained a public field, `resize_mode`. Code that builds
  `Params` with a struct literal and no `..Default::default()` no
  longer compiles; add `..Default::default()`.

### Fixed

- **The wasm build links on Linux hosts.** The old binding chose its
  C++ runtime by the host OS and asked for `stdc++`, which wasi-sdk
  does not ship. The new one chooses by the target, so the wasm builds
  need no shim or crate patch for jpegli.

## [0.23.0] - 2026-11-23

Probe can tell a damaged upload from a whole one (#191): a probe that
reads the whole source reports `complete`, false for a GIF or WebP cut
short, animated or not — including a GIF cut inside its first frame,
which used to read as a healthy still and is then refused by the
server. An animated WebP cut short no longer reads as a still.

Defaults preserve bytes. On an Apple M2 Max, `oximg-ctl parity`
against 0.22.0 finds all 352 fixture cells byte-identical (every
fixture × 100x100, 333x0, 64x64, 10x200 × source, png, webp, jpeg).

### Added

- **Truncated GIF and WebP sources are reported** (#191): a probe that
  reads the whole source gains `complete`, false for a GIF whose block
  walk ends before its trailer and a WebP shorter than its RIFF header
  declares, animated or not, so a truncated upload can be told from a
  whole one. That includes the commonest case, a GIF cut inside its
  first frame, which reads as a healthy still and is then refused by the
  server with a 422. `null` for JPEG, PNG and AVIF, which are not
  checked. Structural only: no pixel is decoded. Reporting only: the
  frames that arrived are counted and priced as before. It is in
  `pipeline::probe_source` (`SourceProbe {animation, complete}`),
  `oximg probe --json` and `oximg-ctl probe` (top-level `complete`), the
  probe line (`, incomplete`), and the gem's `Oximg.probe(source,
  animation: true)` (`complete:`, `nil` when spawned on an oximg 0.22
  executable).

### Changed

- The gem's probe library speaks ABI 4: the whole-source reads write a
  ninth slot. A gem refuses a library of another ABI by name.

### Fixed

- `probe_animation` on an animated WebP cut short reported `None`, as
  though the file were a still; it now reports the frames whose `ANMF`
  header arrived.

## [0.22.0] - 2026-11-23

The Ruby gem's `Oximg.probe` can report what an animation costs the
server, priced the way the server prices it (#187), so an app can tell
before it builds a URL whether a GIF will be served animated or as its
first frame. `oximg probe` gains `--json`, and a dependency update
fixes RUSTSEC-2026-0592.

Defaults preserve bytes. On an Apple M2 Max, `oximg-ctl parity`
against 0.21.0 finds all 352 fixture cells byte-identical (every
fixture × 100x100, 333x0, 64x64, 10x200 × source, png, webp, jpeg).

### Added

- **The animation summary from the Ruby gem's `Oximg.probe`** (#187):
  `Oximg.probe(source, animation: true)` adds `animation:` to the hash,
  `{frames:, duration_ms:, loop_count:, decode_work:}` for an animated
  source and `nil` for a still. `frames` and `decode_work` are the
  figures `OXIMG_MAX_ANIM_FRAMES` and `OXIMG_MAX_ANIM_DECODE_WORK` are
  compared against, so an app can tell before it builds a URL whether
  a GIF will be served animated or as its first frame, without
  re-deriving the server's pricing (`decode_work` is `nil` for an
  animated WebP, which that budget does not price). Opt-in, because it
  reads the whole source where the default probe reads a header; no
  pixel is decoded. It runs in-process through the probe library, and
  otherwise needs an `oximg` executable of this release or later.
- `oximg probe <file> --json`: the probe line's fields as one JSON
  object, plus `animation` (`null` for a still) with `decode_work`. The
  line itself is unchanged.
- `pipeline::Animation` gains `decode_work: Option<u64>`, and
  `oximg-ctl probe` reports it under `probe.animation`.

### Changed

- `oximg probe` refuses an unknown option (`oximg probe --nope`) with
  status 2, as `resize` and `strip` do, instead of reading it as a file
  name.
- The gem's probe library speaks ABI 3 (new entry points for the
  animation summary). A platform gem bundles a matching one; an
  `OXIMG_PROBE_LIB` built from an older checkout is refused by version.

### Fixed

- url 2.5.9 fixes a stack overflow in `Url::origin()` on a URL nesting
  many `blob:` prefixes (RUSTSEC-2026-0592). oximg does not call it
  itself; the crate comes in through reqwest, which the remote-source
  fetches use.

## [0.21.0] - 2026-11-12

Animated GIF sources get an optional budget for the decode half
(#41), and every GIF output decision is observable: as JSON under
`OXIMG_TIMING`, in `oximg-ctl resize`, and as a `/metrics` counter.

Nothing changes by default: the budget is unset until an operator sets
`OXIMG_MAX_ANIM_DECODE_WORK`. On an Apple M2 Max, `oximg-ctl parity`
against 0.20.0 finds all 352 fixture cells byte-identical (every
fixture × 100x100, 333x0, 64x64, 10x200 × source, png, webp, jpeg).

### Added

- Optional `OXIMG_MAX_ANIM_DECODE_WORK` (#41), unset by default: cap the
  sum of max(canvas area, frame rectangle area) over every GIF source
  frame before animation decoding. Oversized rectangles are priced before
  clipping, and neither shrinking output nor frame stepping reduces the
  work. Over-budget animations fall back to their first frame; ordinary
  source pixel and memory limits still apply. Defaults preserve bytes.
- GIF output decisions are observable: `OXIMG_TIMING` adds a dedicated
  JSON diagnostic with a stable outcome code and decode/encode work;
  `oximg-ctl resize` exposes it as `gif_animation`. `/metrics` adds
  `oximg_gif_output_total{outcome}` for successful GIF pipeline calls,
  including still sources and fallbacks, excluding errors and coalesced
  followers. Disabled and non-WebP requests retain their cheap path and
  report null source/work fields instead of scanning the whole animation.

## [0.20.0] - 2026-11-07

`strip --auto-rotate` says why it left a JPEG tagged, as a stable code
callers can branch on ([#176]), and resizes give the same bytes on
amd64 and arm64 ([#172], [#173]).

**Breaking:** the library's `Stripped::not_rotated` and `oximg-ctl
strip`'s `not_rotated` are now `{code, message}`, and the gem's
`Oximg.strip` returns an `Oximg::Stripped` in place of a String, which
still works where a path is expected (Added, first entry).

**Output bytes change on amd64** for JPEG sources, under the [#121]
policy, and on arm64 for some 16-bit RGBA and gray+alpha PNGs, and for
JPEG sources on cores without FHM (Changed). On an Apple M2 Max,
`oximg-ctl parity` against 0.19.0 finds all 352 fixture cells
byte-identical (every fixture × 100x100, 333x0, 64x64, 10x200 ×
source, png, webp, jpeg).

### Added

- **`strip --auto-rotate` tells callers what happened, as data**
  ([#176]). Why a rotated source was left tagged is now a stable code
  beside the human message: `unaligned_edges`, `corrupt`, `over_limit`
  or `not_jpeg` ([docs/features/paths.md](docs/features/paths.md)). A
  caller that falls back to another rotation path can count fallbacks
  by cause without parsing the stderr sentence.
  - `oximg strip … --json` prints one JSON object on stdout: `bytes`,
    `content_type`, `removed`, `orientation`, `rotated` and
    `not_rotated: {code, message}`. The stderr summary is unchanged.
  - **Breaking (library):** `Stripped::not_rotated` is
    `Option<NotRotated>` (`code: NotRotatedCode`, `message: String`),
    no longer `Option<String>`. `NotRotated` displays as the message.
  - **Breaking (`oximg-ctl strip`):** `not_rotated` is `{code,
    message}`. ctl runs the child with `--json` and adds `reported` and
    `reported_matches`: the child's report must be the library's
    answer for the input.
  - The Ruby gem's `Oximg.strip` returns an `Oximg::Stripped`
    (`rotated?`, `upright?`, `orientation`, `not_rotated.code` as a
    Symbol, `not_rotated.message`) in place of the destination String.
    It is still the path where one is expected (`to_s`, `to_path`,
    `to_str`, `==` against a String). With an `oximg` older than 0.20
    it reads that binary's summary line instead, and the code is
    `:unknown`.

### Changed

- **Output bytes change on amd64 and on arm64 cores without FHM: JPEG
  resizes now match across architectures** ([#173]), under the [#121]
  policy. An 8-bit JPEG stream's horizontal
  resize pass rounds its samples and taps to f16 and accumulates in f32
  on every CPU, in one fixed order. arm64 cores with FP16 and FHM
  already did this since [#53]; amd64 and the other arm64 cores did it
  in plain f32, one 8-bit level apart on about 1% of samples. A product
  of two f16 values is exact in f32, so an f32 FMA rounds exactly where
  FMLAL does, and the results are bit-identical.
  - On arm64 cores with FP16 and FHM (Apple M-series, Neoverse N2 and
    V1 and later, Graviton3 and 4), output is unchanged: 0 of 352
    fixture cells on an Apple M2 Max (every fixture × 100x100, 333x0,
    64x64, 10x200 × source, png, webp, jpeg).
  - amd64 output changes in 8 of those 352 cells, all `photo.jpg` at
    100x100 and 64x64. These were the only cells where amd64 and arm64
    differed, and now none do.
  - arm64 cores without FHM, such as Neoverse N1 (Graviton2), ran the
    plain f32 pass like amd64, so their JPEG bytes change the same way.
    No such core was measured here; the scalar-model test below covers
    the NEON f32 pass they now take.
  - A new test, `u8_stream_is_bit_identical_across_architectures`,
    checks committed hashes of the JPEG stream on every CI architecture.
    Every u8 pass is also checked against one scalar model of the
    arithmetic.
  - Speed on amd64: every AVX-512 CPU now runs the pass on 512-bit
    vectors, AMD included. On a Ryzen 7 8745HS (Zen 4) the pass is 1–6%
    faster than before, and end to end there is no measurable change:
    100 DIV2K JPEGs into a 512×512 WebP, 7 interleaved rounds, median
    16.74 → 16.67 ms. CPUs with AVX2 but no AVX-512 pay for the extra
    chains: on an Intel i9-10910 the pass costs 12–29% more, and the
    same end-to-end run moves within its noise (median 21.80 → 21.83
    ms, mean 21.75 → 22.03).

- **arm64 and amd64 give the same bytes for 16-bit resizes, including
  RGBA** ([#172]). The NEON row kernel now runs exactly the AVX2
  kernel's f32 operations. Before, its four-channel horizontal pass
  summed the taps in one chain where AVX2 sums four partial chains,
  and its vertical pass fused a few more right-edge columns than
  AVX2's. Both put a ±1 on about 0.2% of RGBA samples and a few
  edge-column RGB samples in 16-bit, which now and then reached the
  8-bit output.
  - amd64 output is unchanged.
  - arm64 output changes where it differed from amd64. In
    `oximg-ctl parity` against 0.19.0 that is 9 of 84 cells over seven
    PNG layouts, all RGBA or gray+alpha, and none of the 132 fixture
    cells. Across both architectures, 2 of 100 cells still differ:
    JPEG, from the f16 pass ([#173]).
  - A new test, `row_kernel_is_bit_identical_across_architectures`,
    checks committed hashes of the kernel's output on every CI
    architecture.
  - The NEON RGBA pass is faster: its four chains no longer wait on one
    FMA's latency. Apple M2 Max, interleaved: −12% for 2040×1356 into
    512×340, −36% for 4000×3000 into 400×300.

### Fixed

- **`strip` refuses a JPEG with `FF 00` where a marker belongs**, as
  libjpeg does. That pair is a stuffed byte, never a marker. Copied
  through as a segment, it could end up right after a scan once
  the metadata between them was removed. Stripping that output again
  then failed with "truncated JPEG segment". Found by the `strip` fuzz
  target; 0.19.0 has it too.

## [0.19.0] - 2026-11-02

Large PNG thumbnails in a few megabytes on every architecture
([#153], [#154]), upright JPEGs from `strip` and orientation from
`probe` ([#163]).

**Output bytes change on amd64**, under the [#121] policy: opaque
resizes there now run the row kernel arm64 already ran, which is more
accurate and agrees with arm64 (Changed, first entry). On arm64
every output is byte-identical to 0.18.1: `oximg-ctl parity` finds
all 132 fixture cells and 84 cells over seven PNG layouts unchanged.
A cap set with `OXIMG_MAX_DECODED_BYTES` may need retuning: the
estimate now also prices the row kernel's buffers.

### Added

- **`probe` reports the EXIF orientation and the displayed size**
  ([#163]). A photo `strip` left rotated (stored pixels plus a minimal
  EXIF orientation) can now be laid out without decoding it or asking
  libvips: `pipeline::probe_header` (and `probe_header_reader` /
  `probe_header_step`) returns `Header {format, width, height,
  orientation}` with `display_width()` / `display_height()`, the axes
  exchanged for orientations 5–8. The orientation is read by the same
  parser `resize`'s auto-rotate uses (JPEG EXIF, PNG `eXIf`, WebP
  `EXIF`, AVIF `irot`/`imir`), so a missing or invalid tag is 1, and it
  does not depend on `OXIMG_AUTO_ROTATE`. A WebP that flags an `EXIF`
  chunk is read through EOF, since the chunk follows the image data;
  `probe` / `probe_reader` / `probe_step` read what they always have.
  - `oximg probe` adds `, orientation 6 (displayed 2000x3000)` after
    the pixel count for a non-upright source; an upright one prints the
    same line as before.
  - `oximg-ctl probe` (and every `probe` object in its JSON) adds
    `orientation`, `display_width` and `display_height`.
  - `pipeline::probe_header_seek` gives the same answer from a
    seekable source, such as a file, without reading a WebP's image
    data: it walks the RIFF chunk headers to the `EXIF` chunk. The
    gem's path and open-File probes use it (2.6 MB WebP: 123 → 43 µs,
    Apple M2 Max).
  - The Ruby gem's `Oximg.probe` hash adds `orientation:`,
    `display_width:` and `display_height:`, in-process and spawned. The
    probe library's C ABI is version 2 (`dims` holds three values); a
    gem refuses a library of the other version and spawns instead.
- **`strip --auto-rotate` turns a rotated JPEG upright, losslessly**
  ([#163]). The orientation is applied to the DCT blocks, as `jpegtran
  -perfect` does (libjpeg's own `transupp.c`, vendored by mozjpeg-sys),
  so the stored pixels come out upright with no re-encode and no
  orientation tag, and stored and displayed dimensions agree for every
  reader. Only possible when the edges the transform moves are whole
  iMCUs (8 or 16 px by chroma subsampling; a phone's 4032x3024 is):
  otherwise, for a JPEG libjpeg reads only with warnings (truncated,
  corrupt), one whose coefficients would exceed `OXIMG_MAX_SRC_PIXELS`
  or `OXIMG_MAX_DECODED_BYTES`, and for PNG and WebP, the file is stripped exactly as
  without the flag, orientation kept. The entropy data is re-coded
  (optimized Huffman, baseline or progressive as the source was), so it
  costs a full entropy decode and encode: 4032x3024 Q92, 5.3 MB: 168 ms
  and 88 MiB peak RSS, against 11.6 ms / 12 MiB for a plain strip and
  172 ms / 72 MiB for `jpegtran -perfect -rotate 90` (Apple M2 Max,
  interleaved). Output decodes identically to jpegtran's.
  - `oximg strip <in> <out> --auto-rotate`; its summary ends `rotated
    orientation 6 upright`, or `kept orientation 6, not rotated:
    <why>`.
  - `StripParams::auto_rotate` (default off), and `Stripped::rotated` /
    `Stripped::not_rotated`. `StripParams` gained a field: construct it
    with `..Default::default()`.
  - `oximg-ctl strip --auto-rotate` adds `rotated`, `not_rotated` and
    `rotation: {orientation, round_trip_identical,
    max_diff_displayed}`: tagging the output with the inverse
    orientation and rotating back restores the input's pixels exactly,
    and the output is within 8 of the input as displayed (the decoder's
    rounding; 3 measured). `pixels_identical` is null for a rotated
    output.
  - The Ruby gem's `Oximg.strip` takes `auto_rotate: true`.

### Changed

- **Output bytes change on amd64: opaque images resize through the
  AVX2 row kernel instead of pic-scale** ([#154]), under the
  byte-change policy of [#121]. The single-band linear-light resize of
  an opaque PNG, WebP, AVIF, GIF or CMYK JPEG now runs the kernel that
  alpha images and every arm64 resize already ran. Three things follow:
  - A large PNG thumbnail streams on amd64 as it does on arm64.
    `oximg resize` of a 7000×7000 RGB PNG into a 10×200 box peaks at
    9 MiB instead of 287 MiB on a Ryzen 7 8745HS.
  - amd64 and arm64 agree. Of 116 fixture cells, 47 differed between
    the two before and 7 after. Those 7 are JPEG resizes ([#173]) and
    a 1/255 RGBA difference ([#172]), both unrelated to this change.
  - The new pixels are closer to a float Lanczos3 reference. Over the
    40 cells that changed, the mean absolute error is 0.33 instead of
    0.42 (0–255). The largest error is at most 1/255 where it reached
    43 on a hard-edged palette image. The mean SSIMULACRA2 is 97.40
    instead of 97.22, and no cell loses more than 0.1.

  Changed cells differ by 1–3/255 on photos and up to 43/255 at hard
  edges. Server throughput is unchanged: PNG +0.9%, WebP −0.9%,
  interleaved, within noise. An x86-64 CPU without AVX2+FMA keeps
  pic-scale.
- The decoded-bytes estimate now counts the row kernel's own buffers
  (window tables, staging batch, ring) on a full-frame resize that
  runs it: oriented or interlaced PNGs, WebP, AVIF, GIF and CMYK JPEG,
  on arm64 and on amd64 with AVX2. A photo downscale rises by about
  1 MB, a little more on amd64, whose staging batch is wider: 0.74 MB
  on arm64 and 0.90 MB on amd64 for 4032×3024 into 800×600, 1.26 and
  1.58 MB for 8000×6000 into 400×300. A tall source squeezed to a few rows rises the most,
  mostly in its ring (one padded row per source row) and vertical
  window tables: 10 MB for 1×32000 into 1×1. A cap tuned on the old
  figure may now refuse such a source (`OXIMG_MAX_DECODED_BYTES`).
- **Downscaling a large PNG with alpha, or a gray one, holds far less
  memory** ([#153]). Every non-interlaced, upright PNG layout now
  streams its decoded rows into the resize where the in-tree row
  kernel runs it, as opaque RGB already did on arm64 ([#129]):
  alpha (RGBA, gray+alpha, a palette or gray with `tRNS`) on arm64
  and amd64 with AVX2, opaque gray on arm64. `oximg resize` of a
  7000×7000 PNG into a 10×200 box peaks at 4 MiB instead of 565 MiB
  for RGBA (8- or 16-bit) and 424 MiB for gray on an M2 Max, and at
  9 MiB instead of 569 MiB for RGBA on a Ryzen 7 8745HS, where opaque
  gray drops from 427 to 287 MiB. Output is byte-identical. Where a PNG still decodes to a full frame is
  listed in `docs/features/formats.md`. Of those, a gray or alpha
  source on a band-parallel request, or opaque gray on amd64, no
  longer holds an 8-bit copy of the frame beside its 16-bit one.
- `pipeline::ProbeStep` takes a type parameter, defaulting to
  `probe_step`'s answer, so `probe_header_step` can share it. Code that
  names `ProbeStep` without one compiles unchanged.

## [0.18.1] - 2026-10-31

Per-call ICC and orientation, from the CLI and the Ruby gem ([#128]).
Every output is byte-identical to 0.18.0 at the defaults.

### Added

- **`oximg resize --icc keep|strip` and `--no-auto-rotate`** ([#128]).
  The per-call overrides the library already had (`Params::icc`,
  `Params::auto_rotate`) reach the CLI, so one image can keep or drop
  its profile, or keep its stored orientation, without setting
  `OXIMG_ICC` / `OXIMG_AUTO_ROTATE`. The flag wins over the knob;
  `--auto-rotate` forces rotation on under `OXIMG_AUTO_ROTATE=0`. An
  unknown `--icc` value is a usage error (exit 2).
- **The Ruby gem takes per-call settings** ([#128]).
  `Oximg.resize(..., icc: :keep | :strip, auto_rotate: true | false)`
  maps onto those flags, and `env:` on `resize` and `strip` sets any
  other pipeline knob for that call only (`Binary.run(*args, env:)`):
  it reaches the one child process the call spawns, never `ENV`, so it
  is safe across threads. Names are checked against `Oximg::KNOBS`,
  which a test pins to the binary's own inventory.

## [0.18.0] - 2026-10-31

Lossless metadata removal, memory, and the Ruby gem's header reads.

- `oximg strip` removes EXIF, XMP, IPTC and comments from a JPEG, PNG
  or WebP without re-encoding ([#127]); also `pipeline::strip` and
  `Oximg.strip`.
- Large images hold far less ([#129], [#133]): PNG sources decode
  from the file without a heap copy; unscaled requests pass the
  decoded frame to the encoder; JPEG at its own size and JPEG output
  above 16 MP stream; PNG output streams into IDAT chunks. The
  decoded-bytes estimate now prices the path that runs, including
  the encoder ([#130]), so a cap calibrated on 0.17.0's figures may
  admit or refuse differently.
- The Ruby platform gems probe in-process through a bundled library
  ([#134]): microseconds per header read instead of a millisecond
  spawn. They now depend on `ffi`.

Output against 0.17.0, by `oximg-ctl parity` on both architectures
(Apple M2 Max and AMD Ryzen 7 8745HS): 117 of 132 fixture cells are
byte-identical, and the other 15 are PNG outputs whose deflate stream
changed while every decoded pixel matches (see Changed). JPEG outputs
above 16 MP change layout by design (`OXIMG_JPEG_STREAMING_PIXELS`);
no fixture is that large.

### Added

- **`oximg strip`: lossless metadata removal** ([#127]). `oximg strip
  <in> <out> [--icc keep|strip]` (library: `pipeline::strip`, gem:
  `Oximg.strip`) drops EXIF (GPS, camera, timestamps), XMP, IPTC,
  comments and unknown blocks from a JPEG, PNG or WebP without
  re-encoding: the image data is copied byte for byte, so decoded
  pixels are identical and memory is O(file size). A 21 MB 8000x8000
  JPEG strips in 0.02 s at 45 MB peak RSS. The `resize 0 0` workaround
  took 0.96 s and 602 MiB on a similar file (M2 Max). What survives is
  an allowlist of what rendering needs. A rotated photo keeps an EXIF
  block with only its orientation, so it still displays upright.
  `--icc` defaults to `OXIMG_ICC` (keep). Dropping a CMYK JPEG's
  profile is refused, and
  GIF and AVIF are not supported (exit 1). `oximg-ctl strip` proves a
  run: removed blocks, residue, pixel identity, and peak RSS.
- **`oximg-ctl` probes report a JPEG's frame type.** A JPEG body or
  file gets `probe.jpeg.{sof,progressive}` (the SOFn number: 0
  baseline, 1 extended sequential, 2 progressive), so a proof of which
  scan layout the encoder chose needs no second tool.
- **`pipeline::probe_reader` reads a header from a reader** ([#134]),
  taking only what the header needs: 64 KiB, doubled while the probe
  fails short of EOF. A JPEG with 131 KB of APP2 ahead of its frame
  header reads 256 KiB of a 4 MiB file. A failure is reported once the
  whole source is read, so the answer is always `probe`'s on the full
  bytes; an AVIF is read through EOF, since a size-0 box can make a
  prefix parse where the whole file does not. A failing reader is
  `SourceUnreadable` (or `SourceNotFound` / `SourceTooLarge`), never
  `Undecodable`. `pipeline::probe_step` is the same read one step at a
  time, for a caller that does its own I/O: it says how many bytes to
  read next, or gives the answer.
- **The Ruby gem probes in-process** ([#134]). The platform gems
  bundle a small probe library (`rubygem/oximg/ext`, loaded with the
  `ffi` gem, which they now depend on), and `Oximg.probe` calls oximg's
  own probe through it instead of spawning `oximg probe`. Per header
  read on the fixtures and an 8 MB JPEG (`bench/ruby/probe.rb`,
  interleaved, median of 7 rounds):

  | | in-process | spawn | ruby-vips `new_from_file` |
  |---|---|---|---|
  | Apple M2 Max | 3–39 µs | 3.7–7.2 ms | 148–455 µs |
  | AMD Ryzen 7 8745HS | 4.5–24 µs | 1.3–5.6 ms | 115–247 µs |

  The library needs only libc and libgcc_s, which Ruby itself needs: it
  loads on Alpine without libstdc++ and on glibc 2.36 (Debian
  bookworm). `Oximg.probe` also takes an open File (read through its
  descriptor, its position untouched) and any IO (a StringIO, a pipe,
  a socket), so bytes in memory go in as `StringIO.new(bytes)`; a
  String is still a path. The plain-Ruby gem, or a platform gem whose
  library cannot load, spawns as before and answers the same;
  `Oximg.in_process_probe?` says which. `OXIMG_PROBE_LIB` points at
  another library. `resize` still runs in a child process.

### Changed

- **Unscaled PNG, WebP, AVIF and GIF requests hold one decoded frame,
  not two** ([#129]). When the box is at or above the source size,
  the decoded frame now goes to the encoder without a full-frame
  copy. A 7000×7000 PNG served at full size peaks about 140 MiB lower
  (453 → 313 MiB to PNG, 658 → 516 MiB to JPEG, 415 → 274 MiB to WebP;
  `bench/peak-rss.sh` on an M2 Max). Output is byte-identical. The
  decoded-bytes estimate drops by the same frame on these paths, so a
  cap admits correspondingly larger unscaled requests; an oriented
  source still counts a second frame, which its rotation needs.
- **PNG sources decode straight from the file or the caller's buffer**
  ([#129]): the whole compressed PNG is no longer copied onto the heap
  before decoding. Peak RSS for a 7000x7000 source drops by about the
  file size — 337 → 285 MiB for a photo thumbnail, 522 → 285 MiB for
  an unfiltered (246 MB) one, 254 → 202 MiB at full size (M2 Max,
  `bench/peak-rss.sh`, 3 rounds), on every request a server worker
  serves; output is byte-identical. The
  decoded-bytes estimate (`OXIMG_MAX_DECODED_BYTES`, the
  `oximg_decoded_bytes_estimate` histogram) drops by the same amount:
  its `compressed` term is now 0 for a local PNG and the fetched
  buffer's size, counted once, for a remote one. A cap tuned against
  the old figure admits correspondingly larger PNGs.
- **Downscaling a large RGB PNG holds far less memory on arm64**
  ([#129]). The source is no longer staged as a full 16-bit frame
  (294 MB for 7000×7000) before the resize: decoded rows stream into
  the resize, so only a window of rows stays resident. `oximg resize`
  of a 7000×7000 PNG into a 10×10 box peaks at 57 MiB instead of
  337 MiB on an M2 Max (244 instead of 524 MiB for a lightly
  compressed source, whose bytes are still held whole). Output is
  byte-identical. It applies to opaque RGB sources (8- or 16-bit
  truecolor, or a palette without transparency), non-interlaced and
  upright, resized in linear light on one band (`OXIMG_PAR=1`, the
  default, or outputs under two rows per band). amd64 keeps the
  staged frame for now: its resize there has no row-by-row form, and
  switching would change pixels.
- **JPEG outputs above 16 MP stream through the encoder** ([#133]).
  jpegli held the whole image's coefficients (progressive) or tokens
  (optimized Huffman tables) until the end, so an 8000² re-encode
  peaked at 663 MB on a photo and 1048 MB on noise. Outputs above
  `OXIMG_JPEG_STREAMING_PIXELS` (new, default 16,000,000) are now
  written sequential on the standard Huffman tables, which jpegli
  codes row by row: 213 MB and 287 MB, and the decoded-bytes estimate
  prices the encoder at its output size instead of the whole image.
  Same pixels; photos come out ~6% larger than progressive (+5% over
  optimized sequential), noise ~30%. `OXIMG_JPEG_STREAMING_PIXELS`
  set very high restores the previous layouts at every size.
- **A JPEG re-encoded as JPEG at its own size no longer holds the whole
  frame** ([#129]). When the box is at least the source's size (and
  `oximg resize … 0 0`), an upright RGB or grayscale JPEG now streams
  decoded rows into the encoder in 16-row bands instead of buffering a
  3-byte-per-pixel frame. Peak RSS on an M2 Max, before → after, for a
  baseline source: 8000 × 8000 197 → 14 MiB (the default, which streams
  the encode too), 561 → 379 MiB with `--preset fast`; 4000 × 4000
  154 → 108 MiB, 63 → 18 MiB with `OXIMG_JPEG_PROGRESSIVE=0`. A
  progressive source streams only into the streaming layout above
  `OXIMG_JPEG_STREAMING_PIXELS` (563 → 381 MiB at 8000 × 8000): the
  decoder holds its coefficients until the last row, and next to an
  encoder that keeps the whole image too they would cost more than the
  frame, so those requests keep the frame and their old peak. The
  decoded-bytes estimate drops by the frame wherever it streams. Output
  bytes are unchanged. Oriented and CMYK sources still buffer the
  frame, because rotation and the CMYK conversion need all of it.
- **PNG output streams into IDAT chunks** ([#133]). The encoder
  deflated the whole image into one buffer and then copied it into the
  output as a single IDAT, so it held up to 3.6 B per raw byte on
  incompressible content. It now writes 256 KiB IDAT chunks as it
  deflates: peak RSS -22 to -27% on photos and -49 to -50% on noise
  (2000² and 4000² re-encodes, M2 Max), and the decoded-bytes estimate
  prices the PNG encoder at half what it did. The bytes change and the
  pixels do not: on the 15 PNG cells of `oximg-ctl parity` against
  0.17.0 (64–333 px outputs, one IDAT each) every decoded pixel and
  the filtered scanlines match, and the deflate stream comes out 0–38
  B smaller; a larger output adds a 12-byte chunk header per 256 KiB.
  Output that fdeflate would expand still falls back to stored blocks.
- **A PNG probe no longer inflates pixel data** ([#134]). It decoded
  the first row and discarded it, which was 85–98% of its time: 1 µs
  instead of 6–83 µs on the fixtures (Apple M2 Max; 5–66 µs on a Ryzen
  7 8745HS). Results are unchanged.

### Fixed

- **The decoded-bytes estimate follows `OXIMG_WEBP_EFFORT`** ([#133]).
  The WebP encoder was priced at the default method 2 whatever the
  knob said, but from method 3 libwebp holds ~3x as much on RGB and at
  6 twice as much on alpha: 2000² noise held 18.9 B/px against an 8
  B/px price (RGB, method 3) and 80 against 44 (alpha, method 6). The
  price now follows the method, plus the 4 MiB the encoder holds that
  does not scale with the image (32 MiB for method 6 with alpha), which
  small outputs were under-counted by.
- **The decoded-bytes estimate counts the output encoder** ([#130]).
  `OXIMG_MAX_DECODED_BYTES` and `OXIMG_LOG_DECODED_BYTES_ABOVE` left
  the encoder out, and on AVIF output, alpha WebP and quantized PNG the
  real peak was up to 1.8x the estimate (4000² RGBA to AVIF: 406 MB
  estimated, 722 MB measured). The estimate now adds an `encode` term,
  priced per output pixel from the format, the progressive decision,
  the requested quality, `OXIMG_AVIF_SPEED`, PNG quantization, and
  alpha, at the worst case content can reach (noise: a 2048² noise
  re-encode to JPEG held 98 MB against a 71 MB estimate priced from
  photos). Estimates rise, so a cap that was calibrated on the old
  figures may now refuse requests it used to admit.
- **The decoded-bytes estimate prices the path that runs** ([#130]).
  It used to assume every request held a staged frame, a u16 resize
  input and a u16 output, so it over-counted the common paths: 2.4x on
  a sequential full-size JPEG re-encode, 1.5x on large PNG thumbnails,
  2.1x on PNG re-encodes at the source size. The path is now chosen
  from the header first (fused vs staged PNG, exact size vs resize,
  the JPEG row kernel vs its full-frame fallback, sRGB mode), and only
  that path's buffers count. It also stopped under-counting three
  shapes: `OXIMG_RESIZE=srgb` and `OXIMG_RESIZE_BACKEND=fir` on JPEG
  sources (fir's whole-image intermediate; 835 MB measured against a
  272 MB estimate), alpha AVIF sources (dav1d's pictures), and lossless
  WebP (VP8L's ARGB image).
- **Animated GIF estimates count libwebp's animation encoder** ([#130]):
  its canvases, and the frames it retains at 6 B per encoded pixel
  rather than 1 (4.5 measured on noise frames). Six 1024² noise frames
  held 74 MB against a 40 MB estimate. Over `OXIMG_MAX_DECODED_BYTES`
  an animation still degrades to a still rather than answering 413.

[#127]: https://github.com/oximg/oximg/issues/127
[#128]: https://github.com/oximg/oximg/issues/128
[#129]: https://github.com/oximg/oximg/issues/129
[#130]: https://github.com/oximg/oximg/issues/130
[#133]: https://github.com/oximg/oximg/issues/133
[#134]: https://github.com/oximg/oximg/issues/134
[#121]: https://github.com/oximg/oximg/pull/121
[#153]: https://github.com/oximg/oximg/issues/153
[#154]: https://github.com/oximg/oximg/issues/154
[#172]: https://github.com/oximg/oximg/issues/172
[#173]: https://github.com/oximg/oximg/issues/173
[#176]: https://github.com/oximg/oximg/issues/176
[#163]: https://github.com/oximg/oximg/issues/163

## [0.17.0] - 2026-10-26

Private S3 buckets as an image source ([#11], [#86], [#88]):
`OXIMG_SOURCE_BASE_URL=s3://bucket[/prefix]` reads AWS S3, Cloudflare
R2 and MinIO with static keys. Verified against real AWS S3 in
us-east-1 through the compiled server:
- JPEG, PNG and a 4000 px photograph, keys with spaces and Unicode,
  and temporary credentials all return 200.
- A missing object is 404 with `s3:ListBucket`, and 500 without it, as
  documented.
- `..` does not escape the prefix.
- A wrong region, a wrong secret or a missing bucket fails startup.
- A 60 MB object under `OXIMG_UPSTREAM_TIMEOUT=1` answers 504 at
  1.0 s.

Remote fetches of every kind now keep to one deadline (see Fixed).
Every other response is byte-identical to 0.16.0. Checked on
an AMD Zen 4 machine:
- all 330 local fixture cells;
- 42 fixture cells through an HTTP origin, statuses included;
- 120 DIV2K resizes.

### Added

- **`s3://` source mode** ([#11]): `OXIMG_SOURCE_BASE_URL=s3://bucket[/prefix]`
  reads a private S3 or S3-compatible bucket (AWS S3, Cloudflare R2,
  MinIO) with static keys from `AWS_ACCESS_KEY_ID`,
  `AWS_SECRET_ACCESS_KEY` and the optional `AWS_SESSION_TOKEN`.
  `AWS_REGION` is required; `OXIMG_S3_ENDPOINT` and
  `OXIMG_S3_PATH_STYLE` set the endpoint and addressing for R2 and
  MinIO. Store errors map by their error code, so a wrong region or key
  is a 500, never the requester's 400. A signed startup probe rejects
  confirmed configuration and transport faults; ambiguous `AccessDenied`
  only warns and does not establish read permission. An `http://` endpoint
  warns. China regions use `.amazonaws.com.cn`. Throttling and temporary server errors get
  one retry, as in `gs://`. Session tokens are not refreshed, and the
  `~/.aws` profile files are not read. Signed in-tree with `hmac` and
  `sha2`, already dependencies. The library gets `process_s3` and
  friends next to the `gcs` ones. Error-body timeouts and interrupted
  transfers answer 504 and 502. Error bodies over 16 KiB are upstream
  failures. Startup probes fit long prefixes within S3's 1024-byte key
  limit, and a prefix with no room for an object name is rejected at
  startup.
- **S3 test harness**: `cargo run --release --example s3-harness -- check`
  drives the compiled control CLI against a local signature-checking store.
  The same fault catalog runs in CI; `serve` exposes it for manual tests.
  See [the harness guide](tools/s3-harness/README.md).

### Fixed

- **`OXIMG_UPSTREAM_TIMEOUT` bounds the whole remote fetch.** For
  `http(s)://`, `gs://` and `s3://` sources, it now covers credentials,
  retries, backoff and the body download together, so a retry can no
  longer run past it. Cancellation releases the fetch slot.

## [0.16.0] - 2026-10-26

A security and maintenance release.
- **URL signature verification compares in constant time again** after
  a ctutils advisory in the hmac/sha2 stack.
- **Remote-source fetches drop the distrusted emSign roots.**
- **The Ruby gems now require Ruby 3.2** (3.1 is end of life). This is
  the reason for a minor version rather than a patch.

Every response is byte-identical to 0.15.0. Checked on an AMD Zen 4
machine: all 330 fixture cells (every fixture, 5 boxes, bare / `@webp` /
`@jpg`) and 120 DIV2K resizes (40 photographs at fit 1024, 512 and 128).
Library and HTTP APIs are unchanged. No code path that the published
benchmarks run changed, and they were not re-run.

### Changed

- **The `oximg` and `oximg-rails` gems require Ruby 3.2 or later.** Ruby
  3.1 reached end of life in 2025-03, and CI's current Ubuntu image has
  no 3.1 build to test it on.

### Fixed

- **Parallel resize no longer rejects valid dimensions with HTTP 422.**
  Clamp band crops to the remaining source height so floating-point
  rounding at the bottom edge cannot overflow it (for example,
  200×150 → 156×117 with `OXIMG_PAR=4`).

- **Remote-source fetches no longer trust the distrusted emSign
  roots.** webpki-roots 1.0.10 drops emSign ECC Root CA - G3, and
  rustls-webpki 0.103.16 stops accepting certificate paths through
  distrusted intermediates (RUSTSEC-2026-0381, RUSTSEC-2026-0382).

- **Signature verification compares in constant time again.** ctutils
  0.4.6, which hmac and sha2 use for their comparisons, fixes
  non-constant-time mask generation and `u128` comparisons
  (RUSTSEC-2026-0385). tokio 1.54.1 fixes `AsyncFd` constructors that
  violated I/O safety (RUSTSEC-2026-0386).

## [0.15.0] - 2026-10-19

Small JPEG outputs get smaller ([#61]). An output of at most 12,000
pixels (a 128x85 thumbnail) is now written sequential instead of
progressive, and every sequential output carries optimized Huffman
tables. Pixels are identical to 0.14.0. Across the test fixtures at
five sizes, 108 of 330 responses change bytes, all of them JPEGs of
at most 12,000 pixels with identical decoded pixels, and fixture JPEG
bytes drop 3.3% in total. Every other fixture response is
byte-identical to 0.14.0, and larger outputs do not change. Library
and HTTP APIs are unchanged.

On imgproxy's benchmark shape (100 DIV2K photographs, fit 512 q80,
k6, 2 VUs), measured on a Ryzen 7 8745HS (Zen 4) in 3 rotated rounds
per cell, all cells passing every check:

| | one SMT pair | two cores |
|---|---|---|
| 0.14.0 | 155.0 req/s | 194.9 |
| **0.15.0** | **158.2** | **197.6** |
| imgproxy 4.0.17 | 120.9 | 159.6 |

0.15.0 does 1.4-2.0% more req/s than 0.14.0 at 1.8-2.0% less server
CPU per request, from the linear-light shrink's pair table, and
1.24-1.31x imgproxy. Output averages 44,994 bytes per image, the same
as 0.14.0 (imgproxy 42,571). The harness ran on f1c65b4, one commit
before the 12,000-pixel threshold, which does not apply to these
512-pixel outputs.

### Added

- **`oximg-ctl parity --against OTHER/oximg` compares two builds byte
  for byte.** It requests the same cells as `matrix` (every fixture
  that probes as an image, at three boxes, bare and `@webp`) from the
  `--bin` build and then from OTHER, each on its own spawned server,
  and compares the response bodies' sha256. Only a 200 on both sides
  counts as compared; the same error on both is reported as skipped. It
  exits 1 if any cell differs or none compared, and stops with an
  `interrupted` error on Ctrl-C rather than reporting a partial run.
- **Deployment targets: Cloud Run, Cloudflare Containers, Cloudflare
  Workers.** [docs/deploy-targets.md](docs/deploy-targets.md) compares
  them on measured billing per transform and cold start; `deploy/`
  holds a deploy script or config for each. Cloudflare Containers runs
  the released image behind a Worker that hashes URL paths across
  instances, so request coalescing still works. The Workers build
  (experimental) compiles the pipeline to wasm: output matches native
  on the test fixtures at 3–6× the CPU, with no AVIF and no signing.

### Changed

- **4:2:0 and 4:2:2 JPEGs decoded at full scale are read as raw YCbCr**
  on x86 CPUs with AVX-512 VBMI (AMD Zen 4 and later, Intel Ice Lake
  and later). libjpeg no longer upsamples the chroma or converts the
  color. Instead, the resize kernel replicates the chroma, converts to
  RGB and applies the sRGB-to-linear lookup in one pass while staging
  each row. Serial and fused decodes both take this path. Output is
  bit-identical.

  It applies wherever the decode stays at full scale: reductions below
  the linear half-size decode's 4x, every 4:2:2 source, and
  `OXIMG_LINEAR_SHRINK=0`. Measured on DIV2K, Zen 4, q80. Each figure
  is the change in user cycles per request for the h75 and q92 sets:

  | fit | server | cycles |
  |---|---|---|
  | 1024 | one logical CPU | -2.9%, -2.4% |
  | 1024 | fused, on one SMT pair | -4.9%, -3.8% |
  | 512, `OXIMG_LINEAR_SHRINK=0` | one logical CPU | -4.1%, -3.7% |

  At fit 512 with the defaults, DIV2K takes the half-size decode, and
  its cycles do not change.
- **The linear-light half-size decode reads two neighbouring pixels per
  table lookup.** Two horizontal neighbours sum through one 64K-entry
  table instead of two 256-entry ones. Output is bit-identical. Decode
  time per DIV2K image on that path drops 0.23 ms (Intel i7-1360P) and
  0.18 ms (Apple M2), about 4% of the decode.
- **Small JPEG outputs are written sequential** ([#61]). An output of
  at most 12,000 pixels (a 128x85 thumbnail is 10,880) now gets one
  sequential scan instead of the progressive scan script, because at
  that size the scan headers cost more than progressive coding saves.
  Pixels are identical. On a 762-image mixed corpus at q80, fit-128
  photos are 0.7% smaller and the repo's small fixtures 7.2% smaller;
  larger outputs are unchanged. Server CPU at fit 128 drops about
  0.5%. The break-even is near 12,000 pixels: across the corpus,
  sequential output is 2.2% smaller below 8,000 pixels, 0.8% smaller
  at 8,000-12,000 and 0.6% larger at 16,000-20,000, grayscale and text
  most. `OXIMG_JPEG_SEQUENTIAL_PIXELS` moves the threshold, and `0`
  restores progressive everywhere.

### Fixed

- **The pipeline no longer panics on `wasm32-unknown-unknown`.** Every
  request there trapped in the stage timers (`std::time::Instant` has
  no clock on that target). Building for it still takes a C sysroot and
  two crate patches; see `deploy/cloudflare-workers/`. Native output is
  unchanged.
- **Sequential jpegli output (`OXIMG_JPEG_PROGRESSIVE=0`) uses
  optimized Huffman tables.** jpegli's defaults left it on the standard
  tables, which made sequential files 11-58% larger than progressive
  ones at equal quality, most on small and graphic images. With
  optimized tables the gap is 1.5-3.7% on photos and 4.5-11.7% on
  graphics. The knob still saves server CPU: 5.5% at fit 512 and 28%
  on large graphics (Zen 4). Pixels are unchanged. The same defaults
  were behind the size regression in [#79], which was reverted before
  it shipped.
- **Remote-source fetches use rustls 0.23.46.** 0.23.45 cached the
  key-share group a server picked before the handshake was
  authenticated, so an on-path attacker could downgrade later
  connections to that host to classical-only key exchange.

## [0.14.0] - 2026-10-02

Large JPEG reductions get cheaper ([#60], part of [#64]). A 4:2:0 or
grayscale source reduced about 3.8x or more decodes luma at half size,
averaged in linear light. Responses for those requests change bytes;
every other response is byte-identical to 0.13.0, including all the
test fixtures. Library and HTTP APIs are unchanged. The jpegli encoder
change tried for this release ([#61]) was reverted before shipping: it
made small and graphic outputs larger and worse.

On imgproxy's benchmark shape (100 DIV2K photographs, fit 512 q80, k6),
measured against 0.13.0 and imgproxy 4.0.17 in rotated rounds. The
host was an Intel i7-1360P: the server ran on P-cores, and k6 and
nginx on E-cores. Each cell is the mean of 3 rounds at 2 VUs and 2 at
8 VUs, and all 30 cells passed every check:

| | one SMT pair, 2 VUs | one SMT pair, 8 VUs | two cores, 2 VUs | two cores, 8 VUs |
|---|---|---|---|---|
| 0.13.0 | 95.5 req/s | 86.8 | 110.5 | 114.5 |
| **0.14.0** | **119.6** | **113.3** | **146.7** | **140.2** |
| imgproxy 4.0.17 | 97.8 | 91.5 | 119.4 | 109.5 |

0.14.0 does 22-33% more req/s than 0.13.0 at 19-23% less server CPU
per request, and 1.22-1.28x imgproxy. Output averages 45.0 KB per
image, against 45.6 KB for 0.13.0 and 42.6 KB for imgproxy.

Known edge case: a periodic high-contrast pattern loses SSIMULACRA2 at
large reductions. A 32 px checkerboard reduced 5x into 400 px scores
79.1 against 84.5 for a full decode. Other content stayed close:
- text scored better (83.5 against 81.1);
- a gradient banner and a plasma were within 0.3 either way;
- DIV2K photographs averaged 0.34 lower at 3.98x (the worst image
  0.99 lower), and within 0.1 from 5.3x up.

`OXIMG_LINEAR_SHRINK=0` restores the full decode.

### Changed

- **Large reductions of 4:2:0 and grayscale JPEGs decode luma at half
  size, averaged in linear light** ([#60]). This applies only when
  `OXIMG_DCT_MARGIN` is unset and the half-size decode still leaves at
  least 1.9x for the resampler, a reduction of about 3.8x or more, such
  as a 2040-wide photo into 512.
  - **What changes:** luma runs the full 8x8 IDCT a full decode runs,
    and each 2x2 is averaged through the sRGB transfer function.
    libjpeg's own reduced IDCT averages in gamma space. Chroma, which
    4:2:0 stores at half size, decodes at its stored resolution.
    Smaller reductions, 4:2:2 and 4:4:4 sources, CMYK, and anything
    with a margin set decode exactly as before.
  - **Quality:** against a lossless ground truth (100 DIV2K
    photographs, q92 4:2:0, linear-light reference, `dct_sweep.py`),
    the cost is 0.34 SSIMULACRA2 at 3.98x and 0.32 at 4x, with no
    image below -1.0. From 5.3x up it is within ±0.1. libjpeg's own
    1/2 costs 2.7 there, and 24 on its worst image. 4:2:2 and 4:4:4
    are excluded because measured there it cost 0.94 and 0.69, with
    worst images at -6.6 and -4.1.
  - **CPU:** server time per request at fit 512 on DIV2K drops 11-14%
    on Zen 4 and about 12% on Apple M2.
  - Output bytes change for the affected requests.
    `OXIMG_LINEAR_SHRINK=0` restores the full decode.

## [0.13.0] - 2026-10-01

A JPEG CPU release ([#64]). 0.11.0 turned shrink-on-load off for
quality, and since then the JPEG→JPEG cell had run behind imgproxy.
This release keeps the full decode and wins the time back elsewhere.

On imgproxy's benchmark shape (100 DIV2K photographs, fit 512 q80, k6),
measured on a Ryzen 7 8745HS against imgproxy 4.0.17. Servers ran on
one SMT pair (c7i.large analogue) or two physical cores (c7g.large
analogue). Each cell is the mean of 3 rounds at 2 VUs and 2 rounds at
8 VUs:

| | one SMT pair, 2 VUs | one SMT pair, 8 VUs | two cores, 2 VUs | two cores, 8 VUs |
|---|---|---|---|---|
| 0.12.0 | 92.5 req/s | 94.0 | 127.7 | 135.2 |
| **0.13.0** | **124.0** | **127.4** | **170.3** | **184.5** |
| imgproxy 4.0.17 | 115.4 | 117.2 | 153.8 | 163.0 |

That is 33-37% over 0.12.0 and 7-13% ahead of imgproxy. Scored against
a linear-light reference, the output is also better: SSIMULACRA2 76.2
against imgproxy's 64.0. Server CPU per request is 25-27%
below 0.12.0.

JPEG output bytes change, so caches keyed by content hash turn over
once. The scan script below reorders coefficients, and the chroma and
NEON changes alter pixels. Library and HTTP APIs are unchanged.

### Changed

- **Subsampled chroma is replicated instead of triangle-filtered when
  the resize reduces** ([#53]). libjpeg-turbo's merged upsampler takes
  over, and the resampler's own low-pass does the interpolating that
  the triangle pass did ahead of it. Pixels change. Against a
  linear-light ground truth (DIV2K, 4:2:0 and 4:2:2) SSIMULACRA2 rises
  0.2-0.6 from 1.13x to 8x at q92 and up to 0.18 at q75. 1:1 output
  keeps the triangle filter, which is 0.02-0.16 better there. CPU per
  request: -2.8% on Apple M2, -1.0% on Zen 4.
- **The NEON horizontal resize pass runs on f16 for 8-bit sources**
  ([#53]; every JPEG, on CPUs with FP16 and FHM). It accumulates in
  f32, which halves the load-bound pass's loads. Pixels change by at
  most one 8-bit level on at most 1.3% of samples. SSIMULACRA2 against
  a linear-light ground truth moves by under 0.01 on average and under
  0.06 per image. CPU per request on Apple M2: -4.6%. x86 output is
  unchanged.
- **8-bit RGB staging uses AVX-512 VBMI byte tables where available**
  ([#51]), and **the NEON RGB horizontal pass processes two rows per
  coefficient load**. Both are bit-identical. Server CPU per request
  on Zen 4 at fit 512: -8%. The NEON horizontal pass alone: -13% to
  -30% on Apple M2.
- **The RGB horizontal resize pass runs on AVX-512 on Intel CPUs**
  ([#54]). It is bit-identical. Server CPU per request on Granite
  Rapids (c8i) at fit 512: -0.7%. It stays off on AMD Zen 4, which
  splits 512-bit operations and measured 6-10% slower with it.
- **Progressive jpegli output uses oximg's own scan script**: DC, then
  AC split into spectral bands, with no successive-approximation
  refinement scans. Decoded pixels are unchanged — a scan script only
  reorders the same coefficients — but the bytes differ, so anything
  that caches responses by content hash turns over once. On DIV2K (Zen 4) server CPU per
  request drops 15% at fit 1024, 11% at 512 and 3% at 256, for files
  +0.69%, +0.43% and -0.03% larger. The library now links `jpegli-sys`
  directly instead of the `jpegli` crate.
- **The resize's work buffers are cache-line aligned**, so the SIMD
  loads stop straddling two cache lines wherever the allocator happened
  to place a buffer. Output is bit-identical. On DIV2K (Zen 4) server
  cycles per request drop 4% at fit 1024 and 3% at 512; neutral on
  Apple M2.
- **The AVX2 horizontal resize pass for RGB stores four pixels at a
  time** (x86 CPUs without the Intel AVX-512 path, such as AMD Zen):
  results are transposed into one vector store per color plane instead
  of three scalar stores per pixel. The AVX-512 and RGBA paths are
  unchanged. Output is bit-identical. On DIV2K
  (Zen 4) server cycles per request drop 2.5% at fit 1024 and 0.8% at
  512.
- **Remote and in-memory sources reach the decoder without a copy**:
  `pipeline::process` hands the caller's slice to the decoder directly
  instead of copying it through an 8 KiB `BufReader`, so libjpeg's
  Huffman decoder always has the whole remaining source buffered.
  Local files (`process_path`) still stream. Output is bit-identical.
  On DIV2K (Zen 4) at fit 512, server instructions per request drop
  1.9–3.7% and cycles 0.3–0.8% at full decode, 2.7–3.0% with
  `OXIMG_DCT_MARGIN` set.
- **The server pins glibc's allocator so requests reuse heap pages**
  (Linux glibc builds without `mimalloc`). At startup, when no
  `glibc.malloc.*` tunable is set, it pins `mmap_threshold` to 32 MiB,
  `trim_threshold` to 64 MiB and `arena_max` to 2.
  - **Before**: requests faulted their decode, resize and encode
    buffers back in, by an amount that depended on the process's
    allocation history: 8–340 minor faults per DIV2K fit-512 request
    one at a time, and about 200 under concurrent load.
  - **After**: under 1 fault per request one at a time, and about 15
    at 2 concurrent requests on 2 vCPUs.
  - **CPU** (Zen 4): server time per request drops up to 4.1%, most
    where the faults were.
  - **Memory**: peak RSS under 2–24 concurrent requests is unchanged.
    What a burst leaves resident is no longer returned afterwards.
    Setting any `glibc.malloc.*` tunable in `GLIBC_TUNABLES` turns the
    pinning off.
- **JPEG decoding asks libjpeg for up to 16 rows per call** instead of
  one. Asked for a single row, libjpeg's merged upsampler decodes its
  two-row group into a spare buffer and copies a row out; with room
  for the group it writes straight into the destination. Output is
  bit-identical. On DIV2K (Zen 4) at fit 512, server time per request
  drops about 4% at full decode. It is unchanged in two measured
  cases: `OXIMG_DCT_MARGIN=1.7`, which decodes these sources at half
  size where there is no spare row to copy, and a 7360x4912 source.
  The decoder now runs through an
  in-tree wrapper over `mozjpeg-sys` (`src/pipeline/jpeg_dec.rs`); the
  `mozjpeg` crate remains for the `PRESET=fast|small` encoders.
- **An unknown `OXIMG_PNG_EFFORT` no longer refuses to boot** ([#46]).
  Like `OXIMG_LOG` since 0.12.0, it now warns on stderr and encodes as
  if unset, where it used to exit 2: effort trades encode time against
  file size and never changes what is produced, so a typo such as `10`
  should not be a crash loop. The other PNG knobs stay fatal.

### Fixed

- **`bench/quality/dct_sweep.py` measured some cells at the wrong DCT
  scale and against a biased reference.** The data behind 0.11.0's
  shrink-on-load change came from this script, and two things were
  wrong with it:
  - It chose the margin from the width alone. `dct_scale_num` needs
    both dimensions, so a cell labelled k could decode at k+1
    (2000x1334 into 500: "k=4" was a 5/8 decode). The margin now comes
    from both dimensions, and every run asserts the decoded size that
    `OXIMG_TIMING` reports.
  - Its reference was a resize of the served JPEG, which builds one
    decoder's choices into the yardstick. It now encodes the served
    JPEG from a lossless PNG truth and scores against that truth,
    under both a linear-light and an sRGB reference, paired per image
    against the full decode.

  The rerun on 100 DIV2K photographs supports the 0.11.0 default:
  against the linear-light reference, full decode is the best cell at
  every ratio from 2x to 14x. The numbers quoted beside
  `OXIMG_DCT_MARGIN` are replaced with the rerun's: 3/8 at 5.3x costs
  6.4 SSIMULACRA2 points, not 13.4. Against the sRGB reference, the
  1/4 and 1/2 scales score above the full decode, so which reference
  to trust is still open ([#60]).

[#46]: https://github.com/oximg/oximg/issues/46
[#64]: https://github.com/oximg/oximg/issues/64
[#51]: https://github.com/oximg/oximg/pull/51
[#53]: https://github.com/oximg/oximg/pull/53
[#54]: https://github.com/oximg/oximg/pull/54
[#60]: https://github.com/oximg/oximg/issues/60
[#61]: https://github.com/oximg/oximg/issues/61
[#79]: https://github.com/oximg/oximg/pull/79

## [0.12.0] - 2026-09-29

GIF becomes a source format, and the first one that can leave as an
animation. A minor, not a patch: a source that used to be a 422 now
serves bytes, one CLI edge changes its exit code, and an unknown
`OXIMG_LOG` now boots where it used to exit. Upgrade the `oximg` gem
with the binary — the 0.11.0 gem cannot parse this release's `probe`
line on animated sources.

### Added

- **`pipeline::probe_display`** / **`probe_display_with`** — like
  `probe`, but reports displayed dimensions after auto-rotate
  (orientations 5–8 swap axes). `probe_display_with` takes the rotate
  flag explicitly so a spawned child's env can differ from the caller.

- **`OXIMG_BIND`** — listen address, default `0.0.0.0`. Invalid values
  refuse to boot. `oximg-ctl` auto-spawn sets `127.0.0.1`.

- **`OXIMG_PNG_EFFORT` accepts zlib-style levels `0`-`9`** ([#8]), the
  numeric scale the rest of the PNG ecosystem uses, which used to
  refuse to start. `6` is `balanced` and `9` is `high` because those
  are zlib's default and best underneath; `0`-`5` land on the fdeflate
  levels, `fastest` and `fast`. Anything else is still fatal.

- **`oximg-ctl`** — a JSON control plane over the real `oximg` binary:
  spawn the server, `get` a path (auto-spawn unless `--base`), `probe`,
  `resize`, `sign` (the same HMAC scheme `tests/server.rs` pins), and
  `matrix` a fixture × box × format grid. stdout is one JSON object;
  usage errors exit 2. Not copied into the Docker image.

- **GIF is a source format** — the fifth, and the first decode-only
  one. Sniffed by GIF87a/89a, probed for its logical screen, and
  rendered by compositing a frame onto that screen with the frame
  rectangle and the transparent palette index both honored, since a
  first frame is not necessarily the whole image. Frame rectangles that
  hang off the screen are clipped rather than refused, matching browsers
  and imgproxy; opaque sources — most GIFs — drop to 3 channels before
  the resize.

  A GIF has to leave as something else, because no GIF encoder ships:
  with no `@{fmt}` and no negotiation it becomes WebP. That is the
  measured choice, not a shortcut — lossless GIF-to-GIF saved nothing on
  9 of the 15 corpus files, while WebP reached **25.2% of the source
  bytes** at the same visual score (SSIMULACRA2 ~71) against 80.7% for
  the best GIF-to-GIF variant. Asking for GIF *output* is refused rather
  than silently substituted, at every layer that can be reached: `@gif`
  and `format=gif` are 400s, `Params.output = Gif` is a 422 from the
  pipeline entry, and the encoder keeps a `bail!` backstop so a future
  encoder cannot slip in as mislabeled bytes.

  Memory is bounded before the first pixel: `check_src_pixels` on the
  logical screen, a `DecodeCost` that counts the canvas *and* the
  decoder's own staged frame — priced at the frame's own rectangle,
  which a writer may make larger than the screen — plus the `gif`
  crate's per-frame memory limit.

- **Animated GIF becomes animated WebP**, through libwebp's
  `WebPAnimEncoder` (already in `libwebp-sys`, so no new dependency).
  Every frame is composited onto the logical screen — sub-rectangle,
  transparent index, all four disposal methods — resized like any other
  output, then encoded. Loop counts are translated rather than copied
  (GIF counts the repeats *after* the first play, WebP counts total
  plays, so `min(n + 1, 65535)` — what `gif2webp` does by default), and
  the canvas background is declared transparent so the container agrees
  with the pixels the compositor builds.

  One animated request costs roughly 643 still ones, so four knobs bound
  the work: `OXIMG_GIF_ANIMATION` (`1`), `OXIMG_MAX_ANIM_FRAMES`
  (`200`), `OXIMG_MAX_ANIM_WORK` (`8,000,000` — encoded frames x
  post-resize frame area, the product that predicts encode time) and
  `OXIMG_ANIM_FRAME_STEP` (`1`). Exceeding a budget is deliberately not
  an error: the request degrades to the still first frame, the way
  animated WebP and animated AVIF sources already do. So does
  `OXIMG_MAX_DECODED_BYTES`, and so does a play time WebP's i32
  timestamps cannot represent. `OXIMG_GIF_ANIMATION=0` restores 0.11.0
  behavior exactly.

  Resizing before encoding is what makes this affordable (2040ms ->
  517ms into a 512 box on the corpus). Staging is a function of the
  canvas — at most three canvases, whatever arrives — but
  `WebPAnimEncoder` retains every frame it has compressed until
  `Assemble`, so peak memory does grow with the animation, and
  `OXIMG_MAX_ANIM_WORK` is what bounds that term. Verified against
  libwebp's own demuxer rather than only our reader: canvas size, loop
  count, per-frame end timestamps, composited pixels, and the `ANIM`
  chunk's background.

  Measured against the release binary at a 512 box (warm, best of
  three): 10 of the 15 corpus files serve animated, 4 degrade to a still
  — three at 9, 14 and 15 Mpx of post-resize work against
  `OXIMG_MAX_ANIM_WORK`'s 8, one at 265 frames against
  `OXIMG_MAX_ANIM_FRAMES`' 200 — and 1 was a still GIF to begin with.
  Worst animated request 449ms, for 26 frames of 1280x720 into the box.
  On the seven photographic or video-like files the animated WebP is
  **4–30% of the source bytes**. The other three run the other way and
  are worth knowing before enabling this: flat graphics land at 84% and
  104%, and `Animhorse.gif` — a 25 KB 8-frame cartoon at native size —
  comes back **41 KB (162%)**, because a flat palette is what LZW
  compresses best.

- **`pipeline::probe_animation`**, and frame count, duration and loop
  count on `oximg probe`, so an operator can price a source against the
  budgets before serving it. Both report what oximg would emit rather
  than the source's literal numbers.

- **`docs/gif-evaluation.md`**: the measurements behind all of the
  above — four compression strategies over a 15-file corpus, the memory
  and CPU accounting, and an imgproxy comparison.

### Changed

- **`OXIMG_LOG` takes the RUST_LOG level names and no longer refuses to
  boot** ([#8]). `warn` means failures only, like `error`; `info`,
  `debug` and `trace` add the success line, like `request`; all
  case-insensitive. An unknown value now warns on stderr and logs
  failures only, where it used to exit 2: verbosity cannot make output
  wrong or weaken a guarantee, so a typo in a deploy config should not
  be a crash loop. It joins the documented lenient exceptions
  (`OXIMG_AUTO_FORMAT`, `PRESET`); the fail-closed settings stay fatal.

- **`oximg resize` refuses a `.gif` output extension** — exit 2, before
  anything is read or written — instead of ignoring it. It used to fall
  through to the source format, so `oximg resize photo.jpg 100 100
  out.gif` wrote JPEG bytes under a `.gif` name. Nothing here encodes
  GIF, so honoring the name is impossible and ignoring it mislabels the
  file: the same case the server answers 400 for on `@gif`, and worse
  on the CLI, because the file is already on disk by the time the
  summary line could mention it. An explicit `-f` still wins with the
  extension unread, per the documented precedence — `-f webp out.gif`
  is a name the caller chose on purpose.

### Fixed

- **The `oximg` gem reads what `oximg probe` now prints.** Its parser
  stopped at `stored pixels)`, so the animation summary this release
  adds to that line — for animated WebP as much as animated GIF — made
  `Oximg.probe` raise `unparsable probe output`, and `image/gif` was
  missing from its content-type table, so a GIF probed with a `nil`
  format. The gem now pins the three fields it reports and skips the
  rest of the line, so the next field the CLI adds does not break it the
  same way; the summary itself is not exposed yet. GIF stays
  decode-only: `format: :gif` is still refused by `resize`. A 0.11.0
  gem driving this release's binary from PATH hits the raise on every
  animated source, so upgrade the two together.

- **Padded knob values take effect instead of being ignored.** Startup
  validation trims `OXIMG_*` values, but the readers compared them
  raw, so `OXIMG_WEBP_QUALITY=" 30"` passed the check and was then
  served at the default 75, and `OXIMG_METRICS=" 1"` booted without
  `/metrics`. Every reader now sees the value validation saw.

[#8]: https://github.com/oximg/oximg/issues/8

## [0.11.0] - 2026-08-07

A minor, not a patch: the default JPEG output changes. Sources that
were being downscaled score materially higher and take materially
longer, and no re-encode of an existing URL is byte-identical to the
0.10.x one. Also the release where oximg becomes installable from Ruby.

### Changed

- **JPEG shrink-on-load is off by default** — the pipeline decodes at
  full size and hands the whole reduction to the resampler. It had been
  on at a 1.7x margin and described in the README as quality-first
  processing; measurement says the opposite. libjpeg's reduced IDCT is
  erratic per scale rather than graded: on a 5.3x downscale the 1.7
  default selected the 3/8 scale, which measured **13.4 SSIMULACRA2
  points below a full decode for the same output size and the same
  bytes**, while 5/8 on the same image was optimal. ImageMagick
  reproduces the same dips through its own `jpeg:size` hint, so this is
  libjpeg's behaviour and not this pipeline's. No single margin avoids
  the bad scales at every ratio — 3.0 fixes 5.3x and is *worse* than
  1.7 at 4x — so the fix is to stop asking for one. Over the quality
  corpus at six ratios, full decode is the best cell or within 0.04 of
  it every time (`bench/quality/dct_sweep.py`).

  What it costs: **42% of the throughput on the extreme cell** (7360x4912
  into 500x500, 71.4 -> 41.3 req/s). What the old number bought is the
  part worth stating — that 71.4 req/s was a 59.4-point output, 17.5
  points below what the same pipeline produces from a full decode.
  BENCH.md now publishes the frontier instead of one cell, and
  `OXIMG_DCT_MARGIN` buys the throughput back by the rung: at 3.5 oximg
  does 62.7 req/s at 71.5, ahead of imgproxy on both axes at once.

  Published Group B scores (q80, vs the linear-light reference), same
  corpus, measured with and without the change so competitors act as
  the control: Kodak 768px 77.5 -> 77.5, medium 2000px 74.7 -> **77.5**,
  large 4000px 71.4 -> **77.3**. oximg now sits at ~77.4 on all three
  groups instead of falling away as sources grow.

- **The buffered decode paths keep the 1.7 margin**, because there the
  shrink is buying memory rather than costing throughput: decoding full
  size takes CMYK/YCCK JPEG from 23.7 MB to 111.5 MB and WebP from
  21.7 MB to 133.9 MB, against 37.0 -> 37.5 MB (noise) on the streaming
  JPEG arm where nothing full-frame is resident. WebP does score 5.1
  points better full-size, monotonically — libwebp rescales properly
  instead of truncating coefficients — but five points is not worth six
  times the resident set here. `OXIMG_DCT_MARGIN` still overrides
  every path.

- `OXIMG_DCT_MARGIN` is now documented as the speed knob it is, and
  defaults to unset rather than 1.7.

### Added

- **Two Ruby gems.** `oximg` drives the executable from Ruby
  (`Oximg.resize`, `Oximg.probe`) so a Rails app can compress and
  resize with no libvips and no ImageMagick on the box — platform gems
  bundle the binary, so `bundle install` is the installation.
  `oximg-rails` owns the remote half: `Oximg::Server` builds and
  HMAC-signs URLs for a server, against the same vectors the Rust
  integration suite serves 200s for. The ActiveStorage glue is not
  written yet and the README says so.

- **musl builds**, for Alpine — the base image most Ruby containers
  use, and the one platform a glibc binary cannot serve at all. Built
  natively inside an Alpine container rather than cross-compiled (the
  C++ codec stack was the reason this was called future work; it turns
  out not to need cross-compiling), and static-pie linked, so unlike
  the gnu builds they carry no minimum-glibc caveat. Released as
  `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`
  binaries and as `x86_64-linux-musl` / `aarch64-linux-musl` platform
  gems.

- **A quality-per-byte benchmark for the Ruby image-processing gems**
  (`bench/ruby/`), measuring wall time, CPU seconds and peak RSS across
  three CPUs. On 4000x2667 sources oximg peaks at 37-41 MB against
  ruby-vips' 373-424 MB while matching it on wall time to within 6%;
  ImageMagick burns 3.5-4x the CPU. Each pair runs in its own
  subprocess under `/usr/bin/time`, because one Ruby VM that has loaded
  libvips, loaded ImageMagick and spawned oximg reports the high-water
  mark of whichever ran worst.

- **`bench/quality/dct_sweep.py`**, which measures quality as a
  function of the decode scale over the whole corpus at several ratios
  — the evidence the default change rests on.

### Fixed

- The quality harness now walks the `medium` corpus and runs the jpegli
  preset. QUALITY.md published a medium row and a jpegli column that
  `run.py` could not produce, which is how a table drifts from the tool
  that is supposed to defend it.
- `Cargo.toml`'s feature comment listed `ureq` — a dev-dependency,
  never in a normal build — as something `--no-default-features` drops,
  and omitted `reqwest` and `serde_json`, which the `server` feature
  does pull in. Verified against `cargo tree` rather than re-read.

### Corpus

The photograph groups in the quality corpus go from 3 images to 12 (and
their 2000px derivatives with them), so the numbers above are measured
rather than inferred from the 24-image Kodak group.

## [0.10.1] - 2026-08-05

Internal only, and a patch because the output is byte-identical: 3,372
(fixture x box x output format x knob) CLI outputs compared against the
0.10.0 build across both feature sets, all identical. Thanks to
@lipowen, who contributed the refactor in #21.

### Changed

- **One resolved snapshot per request instead of ten resolver
  functions** (#21). The `override > env > default` precedence used to
  be restated in a one-line helper per knob, spread across three files.
  It now exists once, in `Resolved::with_config` — a pure function of
  `(Params, Config)` that touches neither the environment nor a
  `OnceLock`, so the precedence table is finally unit-testable instead
  of being covered only indirectly through full encodes with
  process-global env vars. Two rules also move from call-site
  discipline into construction: AVIF alpha quality defaults to the
  *resolved* color quality (the ordering was previously maintained by
  hand at two call sites, where getting it wrong silently encodes a
  wrong image), and the PNG quantize flag, palette size and 2..=256
  clamp collapse into one pre-validated value. Config-only knobs with
  no per-call tier keep their direct reads — they have no precedence
  to resolve.

### Added

- A source-scan test pinning the resolve-once rule, in the style of
  the config inventory's: every `Option` field of `Params` must be
  read in `resolved.rs` (forget the line and the override is ignored
  at runtime with every other test still green), and the one-line
  resolver idiom must not reappear in a stage. Both nets
  mutation-checked in the failing direction.
- CI compiles and lints the `bench-internals` examples
  (`resize_bench`, `resolve_bench`), which `cargo build --all-targets`
  had been skipping silently: the instruments whose numbers we quote
  could rot while every check stayed green.

## [0.10.0] - 2026-08-05

One HTTP stack instead of two: the client becomes reqwest (already
sharing hyper with the server via axum), chosen and verified by
measurement — the connection-churn cell in bench/permit-lab, plus a
no-regression run of the production-equivalent cell. Minor version
because the remote-source library functions change behavior (buffered,
not streaming) and one error edge moves (422 vs 502 for a
complete-but-truncated body).

### Changed

- **The HTTP client is reqwest (rustls, h2) instead of ureq**. Two
  measured motivations (bench/permit-lab's churn cell): ureq 3.3 keeps
  at most 3 idle connections per host — 5 of every 8-wide fetch burst
  re-established, a ~12ms `srv_fetch` cost at a modeled 20ms
  per-connection setup — and its idle-age check is a no-op in the
  released version (`age()` computes `now - now`), so configuration
  could not fix it. With h2, fetches to one origin multiplex over a
  single connection and the churn class disappears; the hyper stack
  was already in-tree via axum, so the binary now carries one HTTP
  stack, not two. Consequences:
  - The server awaits fetches directly: a download occupies no thread
    while it waits, the blocking pool returns to `permits + 4` (0.9.0
    briefly sized it by the fetch bound), and a client disconnect
    cancels the fetch and frees its slot instead of letting it run to
    completion detached.
  - `process_url`/`process_gcs` are now fetch-then-decode from a
    bounded buffer, like the server since 0.9.0; the streaming decode
    overlap is gone, and a complete-but-truncated body classifies as
    422 (undecodable) rather than 502 from the library as well.
  - The GCS token cache refreshes under an async mutex: concurrent
    fetches yield during the metadata round trip instead of stalling
    behind a held lock.
  - Error classification, the status tables, the timeout-excluded
    single retry, and the size-cap semantics are pinned unchanged by
    tests/remote_api.rs and the server suite.

### Added

- **`pipeline::fetch_url_async` / `pipeline::fetch_gcs_async`**:
  the buffered fetches for callers already inside a runtime — what
  the server itself uses. The sync `fetch_url`/`fetch_gcs` keep their
  signatures over a dedicated fetch runtime and stay safe to call
  from any thread.

## [0.9.0] - 2026-08-05

The permit becomes what its name says (#22): a bound on CPU work, not
on whole requests. Minor version rather than patch because the duration
metric changes meaning and the remote-source sizing guidance inverts.

### Changed

- **The origin fetch no longer holds a CPU permit** ([#22]): remote
  sources (HTTP and `gs://`) are downloaded into a bounded buffer
  first, and the permit is taken only for decode + encode. Production
  measurement (issue #20) put the fetch at 47-51% of every permit's
  hold time — a core idling for half of what it was scheduled for.
  Verified against the falsifiable target in
  [bench/permit-lab](bench/permit-lab/): at a 1-CPU quota against a
  60 ms origin, one permit went from 8.36 to 14.95 rps (+79%, p95
  957 → 533 ms), past the 11.4 rps the issue demanded, and a second
  permit now measures nothing — permits bound CPU work.
  Consequences, deliberate:
  - `phase="fetch"` in the duration histogram now *precedes* the
    permit instead of being a subset of its hold, and covers the whole
    download (fetch-slot wait included) rather than just the response
    head. `fetch/process` no longer names recoverable throughput.
  - The `OXIMG_WORKERS`-above-CPU-count workaround for remote sources
    is obsolete (the guidance now says so, and notes it still applies
    to 0.8.x).
  - Error classification (404 / 413 / 502 / 504 / the 400 key
    rejection) and upstream-outcome accounting are unchanged; a
    complete-but-truncated body that previously surfaced as a
    mid-decode upstream error now decodes from the buffer and answers
    422 (undecodable) instead of 502.
  - Low-load first-byte latency for a large source on a slow origin
    gets strictly worse (decode no longer overlaps the download);
    the ~50% measured contention share is the regime this trades for.

### Added

- **`OXIMG_FETCH_CONCURRENCY`** ([#22]): bounds concurrent origin
  downloads, default `4 x permits` capped at 256, because fetches no
  longer queue on CPU permits — without a bound, N concurrent fetches
  x `OXIMG_MAX_SOURCE_BYTES` would be a new unbounded-memory class
  (the one #17 closed). The blocking pool is sized `permits + fetch
  slots + 4` so bursts of fetches do not serialize behind it.
- **Buffered fetch in the library**: `pipeline::fetch_url` /
  `pipeline::fetch_gcs` download a source whole (same caps, deadlines,
  retry, redirect refusal, and error classification as the streaming
  `process_url`/`process_gcs`, which remain available) so an embedder
  can put the network wait and the CPU work under different bounds.
- **The decoded-bytes estimate counts caller-held buffers**: a source
  processed from memory (`pipeline::process`, and therefore every
  buffered remote fetch) adds its compressed size to the estimate —
  previously only the formats that buffer internally carried a
  `compressed_bytes` term, so the streaming-JPEG path under-counted
  exactly the bytes the server now holds.

### Fixed

- **Corrected a platform assumption in the `OXIMG_WORKERS` guidance**
  ([#20]): "more permits at an unchanged quota" was written as though a
  Kubernetes `limits.cpu` were the reservation. It is on Autopilot and
  Cloud Run; on GKE Standard with a small `requests.cpu` the limit
  reserves nothing, so raising it is free and only throttling changes —
  and at a 49% fetch share two permits need ~1.02 CPU at saturation, so
  a `limits.cpu: 1` ceiling would throttle exactly the change being
  recommended. The docs now carry the arithmetic
  (`permits x (1 - fetch/process)` = CPU at saturation), the independent
  memory ceiling on permits (`(limit - idle) / decoded-bytes p99`), and
  a note to read the fetch share from *warm* traffic, since a fresh
  process reads several points high while it sets up connections.

[#22]: https://github.com/oximg/oximg/issues/22

## [0.8.2] - 2026-08-05

Makes the permit's hold time legible: a deployment can now read what
share of its paid CPU time is spent waiting on the origin, which is the
input for deciding whether to add permits (#20). Released so the
before/after can be compared against a pinned version.

### Added

- **`phase="fetch"` in `oximg_request_duration_seconds`** ([#20]
  follow-up): for remote sources, the part of a held CPU permit spent
  getting the origin's response head — during which no byte can be
  decoded. It is a *subset* of `process`, not a sibling, because the
  permit is held throughout, so `fetch/process` is the share of paid
  CPU time spent waiting on the origin. Validated against injected
  latencies (0/10/30/60 ms measured as 0.7/10.8/30.8/60.8 ms), and the
  share predicts the effect: adding a permit recovered +0/+14/+34/+49%
  throughput at an unchanged 1-CPU quota. Local sources record no fetch
  phase.
- **A startup note when permits come from full host parallelism with no
  cgroup CPU quota** ([#20]): the shape a Kubernetes pod gets when only
  `requests.cpu` is set, where it sizes itself to the *node* — 64
  concurrent decodes on a 64-core node while scheduled for a fraction
  of a core. Peak memory is permits x per-request decode cost, so that
  presents as unexplained memory pressure with nothing in the pod spec
  looking wrong. A deliberately restricted cpuset (static CPU-manager
  policy) is not warned about: that count is correct.

### Changed

- Documented that `OXIMG_WORKERS` above the CPU count is often right
  for **remote-source** deployments, with the measured relationship
  between the fetch share and the throughput it recovers — the
  opposite-looking advice to issue #10's, because the knob is being
  asked to do two different jobs.

[#20]: https://github.com/oximg/oximg/issues/20

### Changed

- Documented what `OXIMG_WORKERS`'s "observed parallelism" actually
  observes ([#20]), measured on cgroup v2 rather than reasoned about:
  the smaller of the cgroup CPU quota and the process's CPU affinity,
  floored at 1. On Kubernetes that is **`limits.cpu`** — `requests.cpu`
  becomes `cpu.weight`, a share with no count in it, so a pod with only
  requests set sizes itself to the *node*. Fractional limits round
  down, so `limits.cpu: 1500m` buys the same single permit as `1000m`
  and the second arrives only at `2`; that last part was not in the
  report and is the one that costs money silently. The README carries
  the measured table and the Kubernetes guide the sizing consequences.

[#20]: https://github.com/oximg/oximg/issues/20

## [0.8.1] - 2026-08-04

The other half of the decoded-bytes work: an expensive request can now
be *named* without being refused, which is what makes a cap settable
from a real corpus (#19).

### Added

- **`OXIMG_LOG_DECODED_BYTES_ABOVE`** ([#19]): report any decode whose
  estimated cost exceeds this — filename plus the same per-term
  breakdown a rejection carries — and serve the request normally.
  Unset by default; behaviour is byte-identical to before when unset.

  The cap from #17 can only ever name what it *rejects*, and the
  histogram counts an expensive request without identifying it. So a
  deployment had no way to learn which images are expensive: a cap high
  enough to be safe names nothing, and one set at the observed tail
  buys names by refusing live traffic (0.187% of production requests in
  the reporter's measurement). Sorting the bucket by file size does not
  substitute, for the reason #17 established — file size is not a proxy
  for decode cost, so the dangerous class (small file, enormous decode)
  is exactly what a size scan cannot see.

  The two knobs are orthogonal and a single request never logs the same
  terms twice: `OXIMG_MAX_DECODED_BYTES` refuses and logs, this logs
  and serves. Also honored by the CLI, for sizing a cap against a
  corpus offline.

[#19]: https://github.com/oximg/oximg/issues/19

## [0.8.0] - 2026-08-04

A memory limit an operator can actually set: `OXIMG_MAX_DECODED_BYTES`
caps what a decode will allocate, in bytes, because source pixels
cannot be mapped to memory in this pipeline (#17 — 16x variance at
equal pixel counts). Field-validated against seven real sources at
1.1-1.8x above measured peaks, never under. Minor rather than patch
for the new knob and the new `ErrorKind` variants this cycle.

### Added

- **`OXIMG_MAX_DECODED_BYTES`** ([#17]): a cap on what a single decode
  is estimated to allocate, in the unit a container limit is actually
  in. Source pixels cannot be mapped to memory in this pipeline —
  field measurement found **16x variance at equal pixel counts**, and
  a cap tuned to admit a 96 MP PNG happily admitted a 1385 MiB
  progressive CMYK source while rejecting a 238 MP baseline JPEG that
  cost 86 MiB. The reason is architectural, not a defect: baseline
  JPEG decodes through DCT shrink-on-load so its cost tracks the
  *output*, while progressive JPEG buffers whole-image coefficients
  and PNG/AVIF decode full frames, so theirs track the *source*.
  - The estimate models the buffers held at once: the decoder's frame
    (at the shrink-on-load size that will actually be applied), the
    linear-light resize input, the output-side buffers, progressive
    JPEG's coefficient arrays — the term `OXIMG_MAX_SRC_PIXELS`
    explicitly could not see — and the compressed source where a
    format needs it whole. Streaming paths (baseline JPEG) pay only
    the output side, which is why they are cheap. Field-validated at
    1.2-1.8x above measured peaks on four real sources; encode-side
    buffers remain excluded, and it rounds up.
  - Over-cap sources answer **413** on the same terms as the existing
    caps. The body stays generic across all three (it would otherwise
    expose the configured limits to clients); the stderr line now names
    which limit was hit and the figure — previously no 413 logged
    anything, so an operator could not tell the three caps apart. `OXIMG_MAX_SRC_PIXELS` is unchanged
    and still useful as a cheap dimension guard.
  - **Unset by default**, and the estimate is computed and exposed
    regardless as the `oximg_decoded_bytes_estimate` histogram — so a
    cap can be read off a real corpus instead of guessed, which is the
    failure the issue actually reported (set three times, wrong three
    times).

[#17]: https://github.com/oximg/oximg/issues/17

## [0.7.8] - 2026-08-04

Cross-origin callers can preflight: `OPTIONS` answers 204 instead of
405 (#15), which no CDN-attached CORS header could work around.

### Fixed

- **`OPTIONS` answers 204 instead of 405** ([#15]), so a browser CORS
  preflight can succeed. A preflight is the browser asking permission
  to send a later `GET`, not an attempt to invoke `OPTIONS`; answering
  "method not allowed" was true about the method and the wrong answer
  to the question. It also could not be worked around at the edge —
  a CDN-attached `Access-Control-Allow-Origin` arrived on a 405, and
  the status alone fails the preflight. All four image routes answer,
  including the signed ones (a preflight performs no work and answers
  identically for every path, so requiring a signature would only stop
  the browser from ever sending the signed `GET`, which is still
  checked). Genuinely unsupported methods keep their 405, and oximg
  still leaves the CORS response headers themselves to whatever fronts
  it.

[#15]: https://github.com/oximg/oximg/issues/15

## [0.7.7] - 2026-08-03

Tall images work in WebP: the format's 16383 px ceiling is now part of
the fit rather than a 500 (#14, the second half of the "error classes
follow fault" pass that 0.7.6 started).

### Fixed

- **Tall WebP output is scaled to fit instead of failing** ([#14]):
  WebP caps a side at 16383 px, and a resize landing past it answered
  **500 `internal image-processing error`** — nothing internal had
  gone wrong, and the shape (tall single-column infographics, long
  product pages) is ordinary CMS content. The output format's ceiling
  is now folded into the same fit box before any decode work, so a
  2000x19708 source asked for `width=1920` as WebP returns
  1663x16383 with the aspect ratio preserved (matching what imgproxy
  does with the same request) rather than 500ing. Other formats are
  untouched — their limits sit past the decoded-pixel caps.
- libwebp's `VP8_ENC_ERROR_BAD_DIMENSION` now classifies as
  `SourceRejected` (**400**) rather than an internal fault: it is a
  statement about the request. Allocation failures and encoder bugs
  keep their 500, so the two are distinguishable on a pager.

[#14]: https://github.com/oximg/oximg/issues/14

## [0.7.6] - 2026-08-03

Error classes follow fault: a source key no store can serve is a
client error, so unservable crawler traffic no longer reads as an
origin outage (#13, found on a production CDN cutover).

### Fixed

- **Impossible source keys are client errors, not upstream failures**
  ([#13]): a key past the object store's length limit, or refused by
  the origin as a malformed request (400/414), answered **502** — the
  same class as a real outage. Found after a production CDN cutover,
  where crawlers fetching whole `srcset` attributes as single ~1300-
  byte URLs moved the origin 5xx rate from 0.012% to 0.4% and looked
  exactly like a migration regression. Now:
  - `gs://` refuses over-length object names **locally** (GCS's
    documented 1024-byte limit), answering 404 without a round trip —
    from the requester's side an impossible name is indistinguishable
    from an absent one.
  - A 400/414 from the store or the HTTP origin maps to the new
    `ErrorKind::SourceRejected` → **400** (non-breaking: the enum is
    `#[non_exhaustive]`). Connect failures, resets and 5xx keep their
    502; slow origins keep their 504.
  - `oximg_upstream_fetch_total` gains `outcome="rejected"`, kept out
    of `error` so that series answers "is the upstream actually
    unwell".

  CDNs retry and fail over on 5xx but pass 4xx to their error cache,
  so the misfiling turned unservable crawler traffic into origin load.

[#13]: https://github.com/oximg/oximg/issues/13

## [0.7.5] - 2026-08-03

A test-hardening release whose first fuzz run paid for itself:
malformed JPEGs panicked (HTTP 500 for client-fault input, and a dead
process under `panic = "abort"`) and now classify as undecodable.

### Fixed

- **Malformed JPEGs no longer panic** (found by the new fuzz harness):
  mozjpeg reports fatal libjpeg errors — bogus Huffman tables, corrupt
  scan data — by unwinding out of its C error handler, so such input
  arrived as a panic rather than an `Err`. Both `probe` and the resize
  path now unwind-guard the whole JPEG operation and classify it as
  `Undecodable` (HTTP 422), keeping the libjpeg reason in the error
  chain. Previously this surfaced as HTTP 500 for input that is the
  client's fault, and would have aborted a `panic = "abort"` build.

### Added

- **Fuzz harness** for the hand-written parser layer (`cargo fuzz`
  targets for `probe` and the options-route grammar), running 90s per
  target on every push and 15 minutes weekly. The JPEG panic above was
  its first finding.
- Coverage floor in CI (`--fail-under-lines 80`; currently ~86%) and
  rustdoc examples on `probe`/`process`/`Params`, so the library's
  entry documentation is compiled and run.

## [0.7.4] - 2026-08-03

The private-sources release (#11), written after a production cutover
rolled back on a single network blip: HTTP source fetches now retry
connection-level transients, and `gs://` reads private GCS buckets
directly with GCP-attached credentials — no world-readable bucket, no
public-endpoint egress. Plus the reversed `OXIMG_WORKERS` guidance
from the #10 follow-up measurement.

### Added

- **`gs://` source mode** ([#11]): `OXIMG_SOURCE_BASE_URL=gs://bucket[/prefix]`
  reads a private GCS bucket directly with GCP-attached credentials
  (metadata server: GKE Workload Identity, Cloud Run, GCE), removing
  the HTTP mode's world-readable-bucket prerequisite and the egress
  through a public endpoint. Tokens are cached and refreshed a minute
  before expiry; boot fails closed with an actionable message when no
  credentials are reachable; 404 stays 404 while 401/403 map to 500
  (a deployment fault, never the requester's); 429/5xx get one
  SDK-style retry on top of the connection-transient retry. In-tree
  on the same blocking ureq stack — streaming decode, size caps,
  deadlines all apply unchanged; the only new direct dependency is
  `serde_json`, which was already in the tree via axum.
  `OXIMG_GCS_ENDPOINT` and `GCE_METADATA_HOST` provide emulator/PSC
  seams. Unknown `OXIMG_SOURCE_BASE_URL` schemes (including the
  planned `s3://`) are now fatal at boot instead of producing broken
  fetch URLs at request time.
- **HTTP source fetches retry connection-level transients once**
  ([#11]): reset/refused/DNS-blip failures at the request phase are
  retried after 100ms — a GET is idempotent and no body bytes have
  been consumed yet — so a single network blip becomes a slightly
  slower response instead of a broken image at the CDN (the failure
  mode behind a production rollback). Timeouts and origin status
  codes are never retried, and neither are mid-body failures (the
  streaming decoder has already consumed part of the stream).
  `oximg_upstream_retries_total` makes the flakiness visible.

### Changed

- The README now states the HTTP source mode's exposure prerequisite
  ([#11]): the origin must be anonymously readable, which for an
  object-store bucket means public objects — a posture change easy to
  miss when migrating from an SDK-based fetcher.
- Reversed the `OXIMG_WORKERS` guidance for Cloud Run ([#10]
  follow-up measurement): the platform's `cpu` setting is a time
  quota, not a core count, so the observed-parallelism default was
  right all along — pinning to the billed number measured 17-36%
  slower with 23x worse queue wait. The knob stays (there are shapes
  that genuinely want it); the docs no longer suggest using it to
  "correct" the observed-vs-billed mismatch.

[#11]: https://github.com/oximg/oximg/issues/11
[#88]: https://github.com/oximg/oximg/pull/88
[#86]: https://github.com/oximg/oximg/pull/86

## [0.7.3] - 2026-08-03

Serverless field findings (#10): pin the CPU budget on platforms that
show more vCPUs than they allocate, and honest documentation of where
request coalescing does and does not apply.

### Added

- **`OXIMG_WORKERS`** ([#10]): pins the CPU permit count explicitly
  (1-512; unset keeps following the parallelism the container
  observes). (Erratum: this entry originally suggested pinning on
  platforms that show more vCPUs than they bill, e.g. Cloud Run
  `cpu=1` showing 2 — follow-up measurement proved the opposite:
  Cloud Run's `cpu` is a time quota, the observed default is correct
  there, and pinning cost 17-36% throughput. See the next release's
  Changed entry.) Verify with the `oximg_cpu_workers` gauge.

### Changed

- Documented that request coalescing is per-process ([#10], measured
  in the field: 681 leaders, 0 followers across 6 Cloud Run
  instances): README, BENCH.md, and the Cloud Run / Kubernetes guides
  now state which deployment shapes realise it, that a fronting CDN
  does the deduplication that matters on scaled-out shapes, and that
  ingress-nginx's `upstream-hash-by` can restore it on Kubernetes.

[#10]: https://github.com/oximg/oximg/issues/10

## [0.7.2] - 2026-08-02

The migration-grammar release: URLs built for Cloudflare Images now
work as-is (#9), which also delivers per-request quality (#3) — the
last two items keeping evaluated deployments behind a URL-rewrite
layer. Plus the quantized-PNG effort default fix from the #5 field
measurements. No library API changes.

### Added

- **Cloudflare Images-style URL options** ([#9]): set
  `OXIMG_OPTIONS_PREFIX` (e.g. `/image`, `/cdn-cgi/image`) to mount a
  second route speaking the option-list grammar —
  `/image/width=750,quality=80/albums/2026/photo.png` — so URLs built
  for Cloudflare Images survive a migration without a rewrite layer.
  Options: `width`/`height` (one suffices; the zero-axis fit semantics
  from #2), `quality` (1-100), `format`
  (`jpeg|png|webp|avif|auto`; `auto` and absent both run the standard
  Accept negotiation). Unknown or duplicate options answer 400 naming
  the key — a deliberate divergence from Cloudflare's silent ignore,
  since a dropped option changes the output. The filename is taken
  literally on this route (no `@{fmt}` token), signing covers the
  decoded path with the existing scheme, and coalescing keys on the
  parsed options, so option order never duplicates work.
- **Per-request quality** ([#3]): the `quality=` option steers the
  encoder of whatever format the output resolves to (JPEG, WebP, and
  AVIF knobs; PNG output is lossless and ignores it), overriding the
  process-wide `QUALITY`/`OXIMG_*_QUALITY` defaults for that request
  only. Distinct qualities never coalesce.

### Changed

- **Quantized PNG output defaults to `balanced` effort** ([#5]
  follow-up): with `OXIMG_PNG_QUANTIZE=1` and no explicit
  `OXIMG_PNG_EFFORT`/`png_effort`, the encoder now runs at `balanced`
  instead of `fast` — field data shows `balanced` nearly doubles the
  quantized reduction (1.7x → 3.0x against lossless, and from ~2x
  larger than imgproxy's quantized output to within 1.03–1.4x) while
  `high` adds only ~1% more. The lossless path's `fast` default and
  any explicitly set effort are unchanged, and alpha sources (which
  skip quantization) keep their exact bytes regardless of the
  quantize knob.

## [0.7.1] - 2026-08-02

The production-readiness batch, closing every adoption blocker named
by the field evaluation in #1: width-only resize (#2), opt-in PNG
palette quantization (#5), upstream fetch deadlines and a metrics
surface (#4), plus a signal-handler race fix. Library API only grows
(new `Params` override fields, a new `#[non_exhaustive]` `ErrorKind`
variant); note the MSRV bump under Changed.

### Added

- **Width-only / height-only resize** ([#2]): `0` on one axis of
  `/resize/{w}/{h}/{file}` leaves it unconstrained —
  `/resize/750/0/photo.jpg` delivers the requested width with the
  height following the aspect ratio, for any source shape. This
  replaces the sentinel-height workaround (`h=8192`), which silently
  narrowed sources taller than the sentinel's aspect ratio and
  corrupted `srcset` width descriptors. Both axes `0` remains 400.
  The CLI accepts the same spelling (`oximg resize in.jpg 750 0 out`),
  where `0 0` additionally means "re-encode at the source's own size".
  No library change: `Params` has always spelled unconstrained as
  `u32::MAX`.
- **Opt-in PNG palette quantization** ([#5]): `OXIMG_PNG_QUANTIZE=1`
  encodes opaque PNG output as an indexed palette (Wu quantization
  with Floyd–Steinberg dithering, via `quantette`;
  `OXIMG_PNG_QUANTIZE_COLORS`, default 256) — typically a ~3x byte
  reduction on photographic PNGs (erratum: as measured at
  `OXIMG_PNG_EFFORT=balanced`; 0.7.1's `fast` default reaches about
  half that — fixed by the effort-default change in the next release),
  near-exact on flat graphics. Off by
  default: quality loss on a lossless format must be a deliberate
  operator choice. Sources with alpha always encode lossless RGBA
  (quantette has no alpha-aware quantizer; approximating one would
  fringe exactly where alpha matters). The `@png` explicit token is
  governed by the same knob — encode settings are keyed by the output
  format. `Params` gains matching `png_quantize` /
  `png_quantize_colors` per-call overrides. ICC profiles pass through
  the indexed encode unchanged.

- **Upstream fetch deadlines** ([#4]): `OXIMG_UPSTREAM_TIMEOUT` (30s,
  whole fetch — the bound on how long a stalled origin can hold one of
  the core-count CPU permits) and `OXIMG_UPSTREAM_CONNECT_TIMEOUT`
  (5s) replace the hardcoded 30s global timeout. Timeouts answer
  **504** via the new `ErrorKind::UpstreamTimeout` (non-breaking: the
  enum is `#[non_exhaustive]`), distinct from other upstream failures'
  502.
- **Metrics surface** ([#4]): `OXIMG_METRICS=1` serves a Prometheus
  text page at `/metrics` — requests by status class and resolved
  output format, upstream fetch outcomes (`ok`/`not_found`/`timeout`/
  `error`), latency histograms split into CPU-permit queue wait vs
  processing, permit and in-flight gauges, and singleflight
  leader/follower counters. In-tree exposition, no new dependencies;
  off by default, and the route sits outside the URL-signing scheme —
  expose it to the scrape network only.

### Fixed

- Signal handlers are installed before the "listening on" line: a
  SIGTERM racing in right after readiness was announced could hit the
  default disposition and kill the process instead of draining.

### Changed

- MSRV 1.89 → 1.90 (required by `quantette`).

[#4]: https://github.com/oximg/oximg/issues/4

[#2]: https://github.com/oximg/oximg/issues/2
[#3]: https://github.com/oximg/oximg/issues/3
[#9]: https://github.com/oximg/oximg/issues/9
[#5]: https://github.com/oximg/oximg/issues/5

## [0.7.0] - 2026-08-02

Nested source paths: the adoption blocker for directory-organized
sources (issue #1) is gone, verified against real production URL
patterns and bucket data before release. No library API changes; the
HTTP interface only widens (previously-400 nested URLs now serve).

### Added

- **Nested source paths** ([#1]): `{file}` in `/resize/{w}/{h}/{file}`
  (and its signed form) now spans path separators, so directory-
  organized sources — `IMAGES_DIR` trees, S3-style prefixes behind
  `OXIMG_SOURCE_BASE_URL` — are addressable without flattening
  (`/resize/640/480/albums/2026/photo.jpg`). Validation is
  component-wise: `.`/`..` components, empty components (absolute
  paths, `//`, trailing slash), `\`, `?`, `#`, and control bytes
  answer 400. The `@{fmt}` token is matched on the last segment only.
  Signed URLs cover the decoded multi-segment path, so one signature
  covers every URL encoding of the same source.

### Changed

- Interior dots in a filename (`my..file.jpg`) are now servable — the
  old flat-namespace guard rejected any name containing `..` as a
  substring; traversal is refused per component instead.
- Local sources now resolve through a symlink-containment check: a
  path under `IMAGES_DIR` that resolves outside it (via a symlink)
  answers 404. Previously an inside-tree symlink could serve any
  readable file on the host.
- Remote source fetches re-encode the path segment-wise (RFC 3986
  pchar) before hitting the origin: names with spaces or non-ASCII now
  form valid upstream URLs, and a percent in a name can no longer be
  double-decoded by the origin into characters validation never saw.

[#1]: https://github.com/oximg/oximg/issues/1

## [0.6.0] - 2026-08-02

The library-vs-server strategy release: the binary grows a real CLI,
deployments get graceful shutdown and per-platform guides, releases
ship prebuilt binaries, and the library API turns embedder-grade —
typed errors and per-call config. **Breaking for library users** (see
Changed); the HTTP interface is unchanged except that over-pixel-cap
sources now answer 413 and SIGTERM drains instead of killing in-flight
requests.

### Added

- **Typed library errors**: every public pipeline entry point returns
  `pipeline::Error`; its `ErrorKind` (SourceNotFound / SourceTooLarge /
  SourceUnreadable / Upstream / Undecodable / Internal) is the
  semver-stable classification the server's HTTP status mapping is now
  built on, replacing anyhow-downcast conventions. `{e}` prints the
  client-safe top-level message, `{e:#}` the full context chain.
- **Per-call `Params` overrides** for knobs that were process-global
  env config: `webp_quality`, `png_effort`, `auto_rotate`, `icc`,
  `flatten_bg`, `linear_light`, and (with the avif feature)
  `avif_quality`. `None` (the default) keeps the `OXIMG_*` behavior
  byte-for-byte; `Some` wins per call, so one process can run
  different settings side by side.

### Changed

- **Breaking (library)**: public pipeline functions now return
  `Result<_, pipeline::Error>` instead of `anyhow::Result`; the
  `ServerFault`/`UpstreamFault` marker types left the public surface.
  Errors still convert into `anyhow::Error` via `?`.
- A source over `OXIMG_MAX_SRC_PIXELS` now answers **413** like the
  byte cap (both classify as SourceTooLarge), not 422 — the request
  was fine, the source is too large.

- **Deployment guides** under `docs/`: Docker/docker-compose,
  Kubernetes (example manifest with probes, resource limits, security
  context, drain behavior), and Cloud Run/serverless containers
  (remote-origin mode, concurrency sizing, shutdown grace), plus a
  Deployment section in the README linking them.

- **Prebuilt release binaries**: tagged releases now attach
  `oximg-<tag>-<target>.tar.gz` (+ `.sha256`) for Linux
  x86_64/aarch64 (glibc, libstdc++ static) and macOS arm64, built on
  native runners and smoke-tested (resize + probe) before upload.
  Default features — server + CLI, no AVIF — matching crates.io and
  Homebrew; Docker images remain the AVIF-included channel.

- **One-shot CLI**: `oximg resize <in> <max_w> <max_h> <out>
  [-q N] [-f fmt] [--preset P]` and `oximg probe <file>` run the
  pipeline without the server; the output format follows `--format`,
  else the output extension, else the source format. `oximg serve` is
  the explicit spelling of the bare-invocation default, so existing
  deployments and the Docker CMD are unchanged.

- **Graceful shutdown**: SIGTERM (what `docker stop`, Kubernetes, and
  Cloud Run send) and SIGINT now stop the accept loop, drain in-flight
  requests, and exit 0 — previously the process died immediately,
  dropping responses mid-encode during rolling updates. Verified at
  three layers: signal-handling integration tests that pin a request
  in flight across SIGTERM, a `docker stop` exit-code/latency check in
  the image CI, and the existing suite (no interface changes).

## [0.5.1] - 2026-07-06

CMYK/YCCK JPEG input, start to finish. No library-API or HTTP-interface
changes: 4-component sources that previously failed (as an unlogged
500) now decode; every other source produces the same bytes as 0.5.0
unless its metadata sits past the old 256KB scan cap (see Changed).

### Added

- **CMYK/YCCK JPEG input** (print-workflow assets): 4-component JPEG
  sources decode to sRGB instead of failing. With an embedded
  CMYK-class ICC profile the conversion is color-managed through
  moxcms (pure Rust) at relative colorimetric — the imgproxy/libvips
  behavior; otherwise (or with `OXIMG_ICC=0`) it uses the naive
  composite browsers render, byte-exact with `djpeg`. The CMYK
  profile is consumed, never passed through to RGB output. Both
  Adobe APP14 conventions (transform 0 and 2), missing-APP14,
  progressive, and subsampled sources are covered by fixtures pinned
  against independent renderers (djpeg, vips/lcms2).
- `qcli decode <in> <out.ppm>` dumps a source's decoded RGB at full
  size for manual diffing against third-party decoders.

### Changed

- The JPEG metadata scan cap rises 256KB → 1MB so real print
  profiles (USWebCoatedSWOP is ~557KB) survive extraction; headers
  past the cap still degrade gracefully (no rotation, no profile,
  naive CMYK). Note for cache operators: a JPEG whose Exif/ICC sits
  between 256KB and 1MB into the header was previously served
  unrotated/profile-less and now isn't — same-URL bytes change
  across this upgrade for such (rare) sources.
- Memory note: CMYK decode stages the full frame at 4 bytes/pixel
  (RGB streams in chunks), and a *progressive* 4-component source
  additionally makes libjpeg buffer whole-image coefficient arrays
  (8 B/px, vs 6 B/px for progressive RGB) that `OXIMG_MAX_SRC_PIXELS`
  does not see — size that cap with progressive CMYK in mind
  (measured worst case at the 64MP default: ~980MB peak for one
  request, ~1.65× the equivalent RGB request).

### Fixed

- A JPEG whose color space has no RGB conversion (CMYK before this
  release, `JCS_UNKNOWN` still) used to escape as an unwinding panic
  from the mozjpeg error manager — surfacing as an unlogged 500 from
  the server and an unwind across the library boundary. It is now a
  clean error the server classifies as 422.

- The 1,100-line `tests/formats.rs` is split by domain into
  `formats.rs` (core same/cross-format matrix), `formats_avif.rs`,
  `formats_orientation.rs`, and `formats_icc.rs`; the shared
  `fixture`/`params`/`dims_of` helpers move into `tests/common`. Same
  tests, same coverage — navigation only.

### Fixed

- `qcli`'s PPM reader no longer panics (out-of-bounds index) on a
  malformed header — an all-whitespace file, a comment with no
  trailing newline, or a truncated header — returning a clean error
  instead. A CI smoke step now also *runs* the examples and tools
  (probe/thumbnail/transcode/qcli) against a fixture, so a broken CLI
  path is caught even though they already compiled.

## [0.5.0] - 2026-07-06

First minor bump: a small, contained set of library-API changes plus
release-process hardening. Breaking only for library consumers who
disabled default features or wrote exhaustive `Params { .. }`
literals; the server, the Docker image, and same-URL output bytes are
unchanged.

### Changed

- Release automation: tag pushes now gate crates.io/npm publishing on a
  test job (plus a tag-vs-Cargo.toml version check) instead of
  publishing unconditionally, and the GitHub Release is created
  automatically from the CHANGELOG section for the tag. The Homebrew
  tap is still bumped by hand (separate repo; the local
  build-from-source check is a useful gate).
- The HTTP server stack (axum, tokio, ureq, hmac, sha2) is now behind a
  `server` cargo feature, on by default so `cargo build`/`cargo
  install` still produce the `oximg` binary. Library users can depend
  with `default-features = false` and get just the `pipeline` API
  (`process`/`process_path`/`probe`/`encode`) without compiling the
  web stack — a much smaller dependency tree. `process_url` (remote
  HTTP sources) requires the `server` feature. **Breaking** for anyone
  who disabled default features and expected the server deps.
- Public-API surface trimmed (0.5.0 cleanup): the pregenerated
  SVT-AV1 bindings (`oximg::svt`, hundreds of raw FFI items) are now
  crate-internal, and the SIMD resize kernels (`resize_neon` /
  `resize_avx2`) are gated behind a new `bench-internals` feature used
  only by the resize benchmarks — so the default public API no longer
  varies by target architecture. No item removed here had an external
  consumer.
- `pipeline::Params` derives `Clone`/`Debug` and implements `Default`
  (re-encode at source size and format, jpegli q80, single-threaded),
  so callers can write `Params { max_width, max_height,
  ..Default::default() }` and only name the fields they care about —
  which keeps their build working if a later version adds a field.
  `Encoder` implements `Default` (`Jpegli`). The examples model the
  `..Default::default()` form.

## [0.4.5] - 2026-07-06

Two error-path bugfixes and the project's outward-facing docs: a
security policy, `--version`, real library examples, and benchmark
tables that finally document the metadata-source cells and their own
provenance.

### Added

- BENCH.md gains a "Metadata sources" section with measured
  oriented/profiled competitive cells (oximg leads imgproxy +21% to
  +51%, the gap widening on metadata sources because imgproxy applies
  and strips ICC profiles where oximg passes them through), and both
  BENCH.md and QUALITY.md now stamp the 0.4.x metadata work's
  measurement provenance (byte-transparent for metadata-free sources;
  quality-neutral by construction).
- Library-usage examples (`examples/thumbnail`, `transcode`, `probe`)
  showing `pipeline::process`/`process_path`/`probe` with `Params`
  outside the HTTP server — the existing examples were all internal
  benchmark tooling — plus a "As a library" README section.
- `oximg --version` / `--help` (and `-V`/`-h`): dependency-free flag
  handling that prints the version — what a bug report should cite —
  and exits without binding a port; an unknown argument is a usage
  error. All real configuration stays in the environment.
- `SECURITY.md`: a disclosure policy for a service whose core surface
  is parsing untrusted images through four C codec stacks — private
  reporting via GitHub, supported-version and scope statements, and
  the "attach the input image that triggers it" ask.

### Fixed

- Local sources that exist but cannot be read (permission denied, or a
  directory where a file was expected) now answer 500, and a remote
  origin whose body dies mid-stream (reset, truncated, timed out)
  answers 502 — both previously fell through to 422, blaming the
  client for a server or upstream fault. Mid-stream kinds are only
  treated as upstream in remote-source mode, so a genuinely truncated
  local upload stays a 422.
- A fused-path worker failure (encode error, session setup) now
  surfaces the worker's real, ServerFault-marked error as a 500
  instead of the decode loop's generic "fuse worker exited early"
  sentinel — which both hid the cause and, lacking the marker, was
  mapped to 422, making the status depend on the overlap gate. A
  genuine decode error still outranks the worker's consequent
  incomplete-image error.

## [0.4.4] - 2026-07-06

Security hardening for untrusted-input deployments: a decompression-
bomb cap, fail-closed configuration, an SSRF-resistant fetcher, and a
non-root container.

### Added

- `OXIMG_MAX_SRC_PIXELS` (default 64MP): a decoded-size cap enforced
  after each format's header parse and — for AVIF — again before the
  RGB allocation, closing the decompression-bomb hole where a ~2MB
  flat-color 50000×50000 PNG (well under the compressed-size cap)
  forced a 7.5GB allocation and an OOM kill.

### Changed

- The Docker runtime image runs as an unprivileged user (uid 10001)
  instead of root — the server decodes attacker-supplied bytes
  through four C codec stacks over FFI and needs no privilege to bind
  its high port or read the (typically read-only) images mount — and
  ships a `HEALTHCHECK` that TCP-probes `/health`.
- The remote-source fetcher no longer follows redirects (an origin
  that can be induced to redirect must not become an SSRF proxy — 3xx
  answers are refused as 502), and filenames reject `?`, `#`, and
  control characters so they cannot smuggle a query string or fragment
  into the origin URL.
- Runtime knobs fail closed at server startup, matching the signing
  config: any set-but-unparseable or out-of-range OXIMG_* value (and
  `PORT`/`QUALITY`/`OXIMG_PAR`) refuses to boot with a fatal error
  instead of silently falling back to a default — a typo'd
  `OXIMG_MAX_SOURCE_BYTES=512k` previously failed *open* to 64MiB, and
  boolean knobs set to `false` read as *enabled* (only `0` disables).
  Library embedders keep lenient defaults; `oximg::config_validate()`
  opts into the strict behavior.

## [0.4.3] - 2026-07-06

Hardening the workshop as much as the product: honest 413s, an
enforced MSRV, scheduled advisory scans, and a repository that now
carries its own verification story — the benchmark methodology and
harness, fixture regeneration recipes, a test that proves request
coalescing actually coalesces, and a SAFETY contract on every unsafe
boundary (8 → 81 comments).

### Changed

- An over-limit remote source now answers 413 (via the origin's
  Content-Length up front, with a capped reader backstopping chunked
  or lying origins) instead of being silently truncated at
  `OXIMG_MAX_SOURCE_BYTES` and surfacing as a baffling decode error.
- The crate declares its MSRV (`rust-version = "1.89"`, bounded by
  pic-scale) and CI
  enforces it, alongside two more CI additions: a daily scheduled
  advisory scan (a quiet repo must still hear about RUSTSEC entries)
  and an informational coverage job (cargo-llvm-cov over the avif
  feature set).
- In-repo verification story: `bench/METHODOLOGY.md` plus
  parameterized harness scripts (byte-identity gate, interleaved A/B,
  same-binary toggle discriminator, metadata competitive cells),
  fixture provenance and regeneration (`tests/fixtures/README.md`,
  `regen.sh`), a singleflight test that counts origin fetches (the old
  coalescing test passed even with coalescing broken), and SAFETY
  contracts on every unsafe fn and FFI cluster.

## [0.4.2] - 2026-07-06

Operability and engineering-health release: honest failure statuses
with server-side logging, a fail-closed signing config, CI that
finally gates both architectures and both feature sets, and a module
reorganization that isolates the attacker-facing container parser —
all byte-identical on the wire for successful requests.

### Changed

- Failure statuses are honest and failures are finally visible
  server-side. Server faults (encode failures, worker infrastructure)
  answer 500 and remote-origin failures answer 502 — both with generic
  bodies, the full error chain going to stderr instead of the client —
  while undecodable input keeps its 422 with a message; a processing
  panic is a 500, not the previous 422. Every failed request logs one
  structured stderr line (request id, status, wall time, path);
  `OXIMG_LOG=request` extends that to successes. Pipeline modules were
  reorganized (`pipeline/`, `avif/` — the attacker-facing ISOBMFF
  walker now isolated in a zero-unsafe module), the fused decode-loop
  scaffolding deduplicated, and every runtime knob unified in one
  once-cached config with a test that pins each knob to its README
  entry (which surfaced four undocumented ones). Byte-for-byte
  identical outputs across the whole series (18/18 URL matrix).

### Fixed

- URL signing now fails closed: a set-but-undecodable `OXIMG_KEY` or
  `OXIMG_SALT` (typo'd hex, half-configured pair) refuses to boot with
  a fatal error instead of silently serving every unsigned URL, which
  is what it previously did — in one combination without so much as a
  warning. Unset or empty values still mean "signing off".
- A request panicking at exactly the wrong moment could poison the
  request-coalescing lock; the cleanup guard then panicked inside its
  `Drop` during unwind, aborting the whole process. Both lock sites
  now treat a poisoned map as what it is — structurally intact — and
  carry on.

### Changed

- CI now runs the full suite in both feature configurations on both
  architectures: an arm64 job exercises the NEON kernels that ship to
  Graviton/Apple silicon, and an `--features avif` matrix leg builds
  the pinned SVT-AV1 revision (cached) so the AVIF pipeline and its
  tests — previously covered only by a Docker smoke — gate every push.

## [0.4.1] - 2026-07-06

Animated sources render instead of failing, and the metadata paths
shipped in 0.4.0 got their performance polish: profiled and oriented
sources now pay little to nothing for correctness.

### Added

- Animated AVIF and WebP sources render their first frame instead of
  being rejected. AVIF: MIAF requires image sequences to carry a valid
  still primary item, so the bounded container walk assembles its
  `iloc` extents and hands them to dav1d directly (avif-parse still
  declines sequences); `probe` falls back to the still item's `ispe`;
  alpha tracks are not decoded. WebP: the demuxer's first frame is
  decoded when it covers the full canvas (virtually every real file —
  partial first frames would need compositing and keep the clean
  animation error). Orientation and ICC metadata apply to the first
  frame like any still source.

### Changed

- The oriented-source penalty shrank on both axes it could shrink
  without risking bytes. The post-resize rotation pass is now
  channel-monomorphized (flips reduce to reversed row copies, the
  transpose family runs cache-blocked) — ~3x faster on both
  architectures, pinned byte-for-byte against the original loop as an
  in-tree oracle. And oriented AVIF targets preheat their SVT session
  on the fused worker during the decode (creation failure downgrades
  to the serial encode, never a failed request). Measured on the Ryzen
  SMT pair at 512px: oriented JPEG→JPEG single-request penalty
  +1.35ms → +0.88ms; oriented JPEG→AVIF +1.25ms → +0.49ms. The
  remaining gap is the serial YUV conversion and the encode overlap,
  closed by measurement as not worth their complexity: streaming
  jpegli only works for the rare flip-h case, and streaming the YUV
  conversion under 90° rotation would pair chroma across resized
  columns.

- Profiled JPEG sources targeting jpegli (the default same-format
  path) ride the fused pipeline again: the fused worker writes the
  APP2 ICC chain ahead of its scanlines — byte-identical to the serial
  encoder, tested — instead of falling back to the one-shot encode.
  Measured on the Ryzen SMT pair: profiled-JPEG single-request p50
  8.8 → 7.6 ms (-13%). This closes the TODO(icc-fuse) gap: no
  metadata forces a fusing penalty anywhere except rotation itself.

## [0.4.0] - 2026-07-05

Theme: correctness metadata. Every source format's orientation is
honored and every color profile survives — rotated phone photos come
out upright and wide-gamut images keep rendering the way the original
did, in any output format.

### Added

- EXIF auto-rotation for JPEG sources (on by default;
  `OXIMG_AUTO_ROTATE=0` disables): the orientation tag steers the
  target box (it fits the *displayed* frame) and the pixels are
  rotated after the resize on the small output frame — Lanczos is
  separable, so resize-then-rotate is exactly rotate-then-resize at a
  fraction of the cost, and every streaming decode/resize path stays
  untouched. Oriented sources take the pixel-fuse path (rotation is
  incompatible with streaming rows into the incremental encoders);
  untagged, profile-less sources are byte-identical to 0.3.0 and pay
  no measurable cost. Applies before cross-format encoding, so a
  rotated phone photo converts upright into any target format. Tag semantics deliberately
  match Chrome and Firefox: the *first* Exif APP1 decides (an
  orientation-less one pins upright) and only strict `SHORT/count==1`
  entries rotate, so oximg output always agrees with how browsers
  render the original. The tag is read by a bounded in-tree scan of
  the leading JPEG segments (hard-capped at 256KB) rather than
  libjpeg marker saving, whose memory would scale with
  attacker-supplied APP1 counts; `qcli resize` honors the same
  rotation.

- Auto-rotation for the remaining source formats: PNG `eXIf`, WebP
  `EXIF` chunks (raw-TIFF or JPEG-style prefixed payloads — writers
  disagree, browsers accept both, so does oximg), and AVIF
  `irot`/`imir` transforms, composed in MIAF's mandated order
  (rotation, then mirror) into the same rotate-after-resize path JPEG
  uses. The AVIF mapping is pinned against libheif's rendering of
  avifenc-authored fixtures (avifdec itself does not apply the
  transforms, libheif — what ImageMagick and most viewers use — does).
  The WebP decode-scaler picks its decode size from the *displayed*
  fit, so axis-swapping orientations under non-square boxes cannot
  under-decode. `OXIMG_AUTO_ROTATE=0` covers all formats.

- ICC profile pass-through (on by default; `OXIMG_ICC=0` strips): the
  source's profile — JPEG APP2 `ICC_PROFILE` chain (reassembled with
  libjpeg's chunk rules by the same bounded header scan that reads the
  orientation), PNG `iCCP`, WebP `ICCP` — is carried byte-for-byte
  into any profile-capable output, across format conversion included.
  Pixels are never color-converted.
  Profiled JPEG sources take the one-shot encode path (the profile
  must precede the incremental encoder's scanlines). The header scan
  now spans every pre-frame segment — the same span libjpeg's marker
  saving covers — so an Exif tag placed after the tables (which
  browsers honor) now rotates too, where 0.3.x-era scanning would
  have missed it.

- AVIF ICC in both directions — neither avif-parse nor avif-serialize
  exposes ICC in any released version, so both run on a bounded
  ISOBMFF walk of our own: extraction resolves the primary item's
  `ipma` associations to its `colr` (`prof`/`ricc`) property, and
  embedding splices a `colr` (`prof`) property into the serialized
  container (sizes and `iloc` offsets re-patched; the property surgery
  is proven by re-extraction before shipping, and anything the patcher
  does not fully recognize is refused whole — the unprofiled bytes are
  served instead). The nclx `colr` stays alongside: matrix
  coefficients still describe the YUV→RGB step, the profile governs
  the resulting RGB. Extraction is pinned against a committed
  avifenc-authored fixture; the splice was verified readable by
  libavif 1.0.4's avifdec and is pinned by decode roundtrips in the
  suite. Profiles ride the fused YUV path (byte-identical to the
  serial path, tested) — no fusing penalty for profiled AVIF targets.

### Changed

- The mozjpeg presets (`PRESET=fast|small`) now fuse the JPEG decode
  with the SIMD resize on a second thread under the same
  `OXIMG_OVERLAP` gate as the other paths, running the one-shot
  mozjpeg encode after — bytes identical to the serial path (and
  gate-independent, tested). Single-request latency on the Ryzen SMT
  pair: `fast` -10% (8.0 → 7.2 ms), `small` -2.6%; saturated
  throughput unchanged.

## [0.3.0] - 2026-07-05

### Added

- Cross-format output: an imgproxy-style `@{fmt}` token on the filename
  (`/resize/300/200/photo.jpg@webp`; `jpg`/`jpeg`, `png`, `webp`,
  `avif` — `jxl` reserved) re-encodes any supported source in the
  requested format. Unknown suffixes stay part of the filename, and
  signed URLs cover the token, so a signature for one format does not
  authorize a heavier one. Alpha sources targeting JPEG are flattened
  in linear light onto `OXIMG_FLATTEN_BG` (hex, default white).
- Opt-in `Accept` negotiation for bare URLs: `OXIMG_AUTO_FORMAT`
  (comma-separated preference list, e.g. `avif,webp`); when enabled,
  every `/resize` response carries a config-static `Vary: Accept`.
  Precedence: explicit `@{fmt}` > negotiated > source format.
- `OXIMG_AVIF_SPEED` (SVT preset, default 8): the AVIF throughput
  knob. Setting 9 trades ~-0.6 SSIMULACRA2 at unchanged bytes for ~28%
  less encode CPU — measured +19% JPEG→AVIF req/s on a real c7i.large,
  +16% over the same-run imgproxy anchor (BENCH.md, QUALITY.md).
- `pipeline::Params` gains `output: Option<ImageFormat>` (`None` keeps
  the sniff-and-match behavior, byte-identical to 0.2.0), and
  `ImageFormat` gains `from_token`; `qcli` gains a `transcode` mode.
  **Breaking** for library users writing exhaustive `Params { ... }`
  literals — hence 0.3.0.
- New reproducible benchmarks: `bench/coldstart.sh` (start → ready →
  first real response, as distributions; oximg native is ready in 6ms
  and serves its first image at 13ms) and `bench/stress.sh` (k6
  connection-capacity ramp with coalescing-proof URL assignment; zero
  failures through 8192 concurrent connections at ~25-30KB each).
  `OXIMG_TIMING` now also reports the SVT init/encode split.

### Changed

- Request coalescing keys on the resolved output format, so mixed
  same-URL traffic (e.g. `photo.jpg` and `photo.jpg@webp`) can never
  share a response. Same-format requests keep the fused JPEG path and
  its byte-identical output.
- Cross-format JPEG requests fuse the decode with the SIMD resize on a
  second thread (same `OXIMG_OVERLAP` gate, byte-identical to the
  serial path). AVIF targets go further: the fused worker converts
  each resized row straight into the 10-bit planes (the resized frame
  never exists as an interleaved RGB copy) and creates the SVT session
  during the decode overlap — ~-10-12% single-request latency on
  JPEG→WebP and JPEG→AVIF, plus +3.5-4% saturated JPEG→AVIF
  throughput from the fused conversion.
- The encode-side RGB→YUV conversion gained bit-identical SIMD rows on
  both architectures (NEON on aarch64, AVX2 on x86-64): the exact
  integer division is replaced by an exhaustively-proven magic
  multiply, and chroma mirrors the scalar f32 arithmetic operation for
  operation, asserted bit-exact in tests.
- Fully opaque RGBA no longer pays for an AVIF alpha item: an
  early-exit scan drops it to the 3-channel output (byte-identical to
  encoding the same pixels as RGB), skipping the second SVT-AV1
  session entirely. Images with any transparency are unaffected.
- BENCH.md was re-measured wholesale on fresh c7i.large/c7g.large
  instances (all four servers per instance, cross-format cells with
  full p95 capture) and gained cells for the newest generations
  (c8i.large "Granite Rapids" and c9g.large), where oximg leads all 40
  cells; plus cold-start and connection-capacity sections. Headline
  movement: Graviton3 JPEG 81.3 → 91.2 req/s (scratch-pool fix);
  JPEG→AVIF reaches imgproxy parity on c7i at the default operating
  point and +2% on c8i, while producing smaller, higher-scoring files.

### Fixed

- Truncated or malformed AVIF containers now return a parse error
  instead of crashing the request: avif-parse 2.1.0 can panic on such
  input (internal parser-state assertion), so the container parse is
  unwind-caught at the library boundary — quietly (no crash-shaped
  stderr trace per malformed input), with the upstream assertion text
  preserved in the error message.
- `OXIMG_RESIZE_BACKEND=fir` now also disables the fused decode overlap
  (both the jpegli and the cross-format variants): the fused workers
  run the in-tree SIMD kernel, so fusing under the fir escape hatch
  made a URL's bytes depend on the instantaneous load gate.
- Fused workers return their kernel scratch to the request thread's
  pool instead of leaking it into the ephemeral worker's TLS, and a
  failed worker-thread spawn (thread limits) now falls back to the
  byte-identical serial path instead of failing the request.

## [0.2.0] - 2026-07-04

### Added

- AVIF input and output behind the `avif` feature (the Docker images
  ship it): dav1d decode — 8/10/12-bit, all subsamplings, alpha,
  premultiplied sources — and SVT-AV1 still-image encode at 10-bit
  4:2:0 with `tune=ssim`, alpha carried as an auxiliary image. Knobs:
  `OXIMG_AVIF_QUALITY` (55), `OXIMG_AVIF_ALPHA_QUALITY`,
  `OXIMG_AVIF_DECODE_THREADS`.
- PNG and WebP support (same-format in/out) with alpha-correct
  premultiplied resampling; `OXIMG_PNG_EFFORT`, `OXIMG_WEBP_QUALITY`.
- jpegli as the default JPEG encoder (progressive); `PRESET=fast|small`
  select mozjpeg profiles.
- In-tree row-streaming SIMD resize kernels for the linear-light u16
  Lanczos3 path: NEON on aarch64 and AVX2+FMA on x86-64, verified
  against an f64 reference, with zero-padded tap blocks (no scalar
  tails) and four-row-batched horizontal convolution.
- Fused JPEG pipeline: decode overlaps resize+encode on a second
  thread (`OXIMG_OVERLAP`, default `auto` with a load gate); the
  serial path streams rows through the same kernel with the
  sRGB→linear transfer fused into staging, so a URL's bytes are
  identical on either side of the gate. Single-request latency drops
  ~20%.
- Speed profile: `OXIMG_JPEG_PROGRESSIVE=0` selects baseline jpegli —
  pixel-identical output at ~10% larger size, taking the entropy pass
  off the latency tail (~-13% latency, ~+9% saturated throughput).
- HTTP(S) remote sources (`OXIMG_SOURCE_BASE_URL`,
  `OXIMG_MAX_SOURCE_BYTES`) with decoding overlapping the download.
- imgproxy-style HMAC-SHA256 URL signing (`OXIMG_KEY`, `OXIMG_SALT`).
- Header probe API, plus unit, format-matrix, and HTTP end-to-end test
  coverage; CI smoke-tests the Docker image on amd64 and arm64.
- Multi-arch Docker publishing (linux/amd64 + linux/arm64) to GHCR and
  Docker Hub on every `main` push and on release tags.
- Benchmark and quality documentation: imgproxy's official harness on
  c7i.large/c7g.large ([BENCH.md](BENCH.md)) and SSIMULACRA2
  comparisons ([bench/quality/QUALITY.md](bench/quality/QUALITY.md)).

### Changed

- x86-64 serial JPEG resizing moved from pic-scale to the in-tree
  streamed AVX2 kernel (byte parity with the fused path); pic-scale
  remains for full-frame formats. U16 alpha resizing moved from
  fast_image_resize to the AVX2 kernel.
- dav1d worker default is architecture-aware: 2 on x86-64 (SMT), 1 on
  aarch64.
- System allocator by default; mimalloc is opt-in.
- The Docker image builds a pinned post-4.1 SVT-AV1 revision carrying
  the aarch64 quantization-matrix kernels.

### Fixed

- fast_image_resize's internal alpha multiply/divide pass is kept off
  (the pipeline premultiplies around the resample), fixing
  double-premultiplied colors on alpha images.
- Scalar YUV row conversion no longer hits a per-pixel bounds-check
  codegen pathology that inflated AVIF decode times on x86-64.

## [0.1.0] - 2026-07-02

### Added

- Initial release: HTTP resize server (`/resize/{w}/{h}/{file}`) for
  JPEG — mozjpeg streaming decode with DCT shrink-on-load,
  linear-light u16 Lanczos3 resize, request coalescing, CPU
  concurrency pinned to the core count — published to crates.io via
  Trusted Publishing.

[unreleased]: https://github.com/oximg/oximg/compare/v0.23.0...HEAD
[0.23.0]: https://github.com/oximg/oximg/compare/v0.22.0...v0.23.0
[0.22.0]: https://github.com/oximg/oximg/compare/v0.21.0...v0.22.0
[0.21.0]: https://github.com/oximg/oximg/compare/v0.20.0...v0.21.0
[0.20.0]: https://github.com/oximg/oximg/compare/v0.19.0...v0.20.0
[0.19.0]: https://github.com/oximg/oximg/compare/v0.18.1...v0.19.0
[0.18.1]: https://github.com/oximg/oximg/compare/v0.18.0...v0.18.1
[0.18.0]: https://github.com/oximg/oximg/compare/v0.17.0...v0.18.0
[0.17.0]: https://github.com/oximg/oximg/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/oximg/oximg/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/oximg/oximg/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/oximg/oximg/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/oximg/oximg/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/oximg/oximg/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/oximg/oximg/compare/v0.10.1...v0.11.0
[0.10.1]: https://github.com/oximg/oximg/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/oximg/oximg/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/oximg/oximg/compare/v0.8.2...v0.9.0
[0.8.2]: https://github.com/oximg/oximg/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/oximg/oximg/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/oximg/oximg/compare/v0.7.8...v0.8.0
[0.7.8]: https://github.com/oximg/oximg/compare/v0.7.7...v0.7.8
[0.7.7]: https://github.com/oximg/oximg/compare/v0.7.6...v0.7.7
[0.7.6]: https://github.com/oximg/oximg/compare/v0.7.5...v0.7.6
[0.7.5]: https://github.com/oximg/oximg/compare/v0.7.4...v0.7.5
[0.7.4]: https://github.com/oximg/oximg/compare/v0.7.3...v0.7.4
[0.7.3]: https://github.com/oximg/oximg/compare/v0.7.2...v0.7.3
[0.7.2]: https://github.com/oximg/oximg/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/oximg/oximg/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/oximg/oximg/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/oximg/oximg/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/oximg/oximg/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/oximg/oximg/compare/v0.4.5...v0.5.0
[0.4.5]: https://github.com/oximg/oximg/compare/v0.4.4...v0.4.5
[0.4.4]: https://github.com/oximg/oximg/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/oximg/oximg/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/oximg/oximg/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/oximg/oximg/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/oximg/oximg/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/oximg/oximg/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/oximg/oximg/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/oximg/oximg/releases/tag/v0.1.0
