# How to get there

Three surfaces, one pipeline. Prefer the surface the change actually
ships on; the others are cross-checks.

## HTTP (the server)

```sh
cargo build --release
./target/release/oximg-ctl get /resize/100/100/photo.jpg
./target/release/oximg-ctl get /resize/100/100/photo.jpg@webp --write /tmp/out.webp
./target/release/oximg-ctl --env OXIMG_OPTIONS_PREFIX=/image get /image/width=100/photo.jpg
./target/release/oximg-ctl matrix --source photo.jpg --box 100x100
```

Auto-spawns `oximg` on `PORT=0` with `IMAGES_DIR=tests/fixtures`
unless `--base URL` points at an already-running server. Proof is
`status`, `content_type`, `probe.{width,height}`, `sha256`. A JPEG body
also gets `probe.jpeg.{sof,progressive}`: the SOFn frame number (0
baseline, 1 extended sequential, 2 progressive), which is how a knob
that picks the scan layout is proved.

## CLI (one-shot, no HTTP)

```sh
oximg-ctl probe tests/fixtures/photo.jpg   # probe.{orientation,display_width,display_height}
oximg-ctl resize tests/fixtures/photo.jpg 100 100 --out /tmp/out.jpg
oximg-ctl resize tests/fixtures/anim.gif 100 100 -f webp --out /tmp/out.webp
oximg-ctl resize tests/fixtures/photo.jpg 100 100 --crop      # probe 100x100
oximg-ctl resize tests/fixtures/photo.jpg 100 100 --crop=left # sha256 = /resize/crop:left/100/100/photo.jpg
oximg-ctl strip tests/fixtures/animated.webp --out /tmp/out.webp
oximg-ctl strip rotated.jpg --auto-rotate   # rotated, not_rotated{code,message}, rotation{...}
```

`resize` shells out to `oximg resize` (same argv a user types). Usage
errors exit 2; processing failures exit 1. `0` on an axis is
unconstrained; `0 0` re-encodes at native size (CLI only — the server
refuses `0/0`). Its JSON carries `peak_rss_bytes` (the child's peak
RSS) and, under `--env OXIMG_LOG_DECODED_BYTES_ABOVE=1`,
`decoded_bytes.{format,total,terms}` — the estimate beside what the
process held. Under `--env OXIMG_TIMING=1`, successful GIF resizes also
carry `gif_animation` with the [output decision and work estimates](formats.md#gif-animation-decisions).
`--icc keep|strip`, `--[no-]auto-rotate`, `--crop`, `--crop=ANCHOR`
and `--outside` pass through in the CLI's spelling. The anchors are
the route's (`--crop=top-left` is `/resize/crop:top-left/`), and an
unknown one is a usage error. A mode with a `0` axis is a usage error,
and so are two different modes or anchors together; `icc_bytes` is the output's embedded profile
block (payload plus framing), null when there is none, and
`probe.{width,height}` shows whether the orientation was applied.

`strip` shells out to `oximg strip <in> <out> [--icc keep|strip]
[--auto-rotate] --json`:
lossless metadata removal for JPEG/PNG/WebP (GIF, AVIF: exit 1). Its
JSON proves the result: `removed` (what went, per block kind),
`orientation` (read back from the output, 2-8, else null),
`matches_library` (the output is byte for byte the library's strip of
the input, which pins the kept orientation and ICC profile), `residue` (what a second
strip under the same ICC policy would remove; must be `[]`),
`pixels_identical` (decoded pixels of input and output compared; a
PNG at its native bit depth),
`frames_identical` (animated WebP: every frame's bitstream compared,
else null), `reported` (the child's own `--json`, below),
`reported_matches` (it is the library's answer for the input, field
for field), `peak_rss_bytes` (O(file size)). `ok` is false unless the
residue is empty, both sides decode, pixels and frames match, the
orientation survives, and the output and the child's report match the
library's. The
input is read before the child runs, so `--out` may be the input.
`--env OXIMG_*` knobs reach ctl's own library checks as well as the
child, so a limit decides both sides alike. A CMYK JPEG
with `--icc strip` exits 1 (refused, never written).

With `--auto-rotate`, `rotated` and `not_rotated` are the library's
answer for the input under the same knobs, the reference the output
must match (`matches_library`); `orientation` is what the output
actually carries. `rotated` is the orientation the strip applies to a
JPEG's DCT blocks (2-8, else null), and `not_rotated` why a rotated
source is left tagged, as `{code, message}` (codes below; the
decoded-bytes limit counts the coefficients, twice for every turn but
a horizontal flip, plus the compressed input, copy and output); the
file is then exactly the plain strip. A rotated output cannot match the stored
pixels, so `pixels_identical` is null and `rotation` proves it:
`round_trip_identical` (the output tagged with the inverse orientation
and rotated back decodes to the input's pixels exactly: the
coefficients are untouched) and `max_diff_displayed` (largest sample
difference against the input decoded upright; the decoder's rounding
is not rotation-symmetric, at most 3 measured; `ok` needs ≤ 8, a wrong
turn differs by 150+).

### `oximg strip --json` and the not-rotated codes

`oximg strip … --json` prints one JSON object on stdout once the
output is written; the stderr summary is unchanged, and a failure is
still a non-zero exit with the reason on stderr and nothing on stdout.

```json
{"bytes": 7075, "content_type": "image/jpeg",
 "removed": [],
 "orientation": 6, "rotated": null,
 "not_rotated": {"code": "unaligned_edges",
                 "message": "200x150 does not divide into whole 16x16 blocks on the edge orientation 6 moves"}}
```

`orientation` is the tag the output keeps (2-8, else null), `rotated`
the orientation applied to the pixels (2-8, else null), and
`not_rotated` is null unless `--auto-rotate` was asked for and a
rotated source was left tagged. `code` is the contract (a new class is
a new code, never a rename); `message` is for humans and may change.

| `code` | the source was left tagged because |
|---|---|
| `unaligned_edges` | an edge the rotation moves is not whole 8x8 (or 16x16, by chroma subsampling) blocks |
| `corrupt` | libjpeg cannot read the stream cleanly: truncated, corrupt, or a coding this build does not read |
| `over_limit` | over `OXIMG_MAX_SRC_PIXELS` or `OXIMG_MAX_DECODED_BYTES`; the message names which |
| `not_jpeg` | PNG or WebP: only a JPEG can be rotated without re-encoding |

The library's `NotRotatedCode::as_str` is the spelling; the Ruby gem's
`Oximg::Stripped#not_rotated` gives the code as a Symbol.

### `oximg probe --json`, the animation summary and `complete`

`oximg probe <file> --json` prints one JSON object on stdout instead of
the line; a failure is a non-zero exit with the reason on stderr.

```json
{"content_type": "image/gif", "width": 120, "height": 90, "stored_pixels": 10800,
 "orientation": 1, "display_width": 120, "display_height": 90,
 "animation": {"frames": 3, "duration_ms": 1500, "loop_count": 0, "decode_work": 32400},
 "complete": true}
```

`animation` is null for a source that is not animated (a still, a
one-frame GIF, an AVIF sequence). `frames` is what
`OXIMG_MAX_ANIM_FRAMES` is compared against and `decode_work` what
`OXIMG_MAX_ANIM_DECODE_WORK` is (sum over source frames of max(canvas
area, frame rectangle area)); `decode_work` is null for an animated
WebP, which that budget does not price. `duration_ms` and `loop_count`
(0 = forever) are what oximg would emit. The encode budget
(`OXIMG_MAX_ANIM_WORK`) depends on the output box, so it is not here:
ceil(frames / `OXIMG_ANIM_FRAME_STEP`) × output width × output height.
Counted from block headers, no
LZW decode: a GIF cut off mid-stream reports the frames that arrived.

`complete` (#191) says whether the source arrived whole, and is there
for every image, animated or not: the commonest damaged upload, a GIF
cut inside its first frame, has `animation: null` and otherwise reads
as a healthy still, which the server then answers with a 422.

| format | `complete: false` when | `true` when |
|---|---|---|
| GIF | the block walk ends at a parse error (truncation or garbage alike), or reaches the trailer having seen no frame | it reaches the trailer (`0x3B`) after at least one frame |
| WebP | the file is shorter than its RIFF header declares, or does not parse (libwebp's `WEBP_DEMUX_DONE` not reached) | every declared byte is present and parses |
| JPEG, PNG, AVIF | — (`complete: null`: not checked, never "whole") | — |

Structural only: no pixel is decoded, so `true` does not promise the
LZW or VP8 data decodes. Reporting only: a truncated animation's
`frames` and `decode_work` are what arrived, and the server prices and
serves it by them exactly as before. Bytes after a GIF's trailer or
past a WebP's RIFF size are not read. A GIF whose bytes after the
signature never form a block probes (its "dimensions" are what sat at
offsets 6-9, the same the server's size gate reads) with
`complete: false`. The line appends `, incomplete` last, after the
animation summary if there is one.

`oximg-ctl probe` reports the same under `probe.animation` (absent, not
null, for a still) and `probe.complete` (present, null where not
checked), and so does every `probe` it attaches to an HTTP body. The
gem's `Oximg.probe(source, animation: true)` returns them as
`animation:` and `complete:` — in-process through the probe library,
else from this JSON (an oximg before 0.22 is refused by name; 0.22
prints no `complete`, which the gem reads as `nil`). The gem's default
probe stays a header read and carries neither; these read the whole
source.

```sh
oximg probe tests/fixtures/anim.gif --json        # animation.decode_work == 32400
oximg probe tests/fixtures/animated.webp --json   # animation.decode_work == null
oximg probe tests/fixtures/still.gif --json       # animation == null
oximg-ctl probe tests/fixtures/anim.gif           # probe.animation.decode_work == 32400
oximg probe tests/fixtures/photo.jpg --json       # complete == null
head -c 476 tests/fixtures/anim.gif > /tmp/cut.gif  # drop the trailer byte
oximg probe /tmp/cut.gif --json                   # animation.frames == 3, complete == false
head -c 120 tests/fixtures/anim.gif > /tmp/cut.gif  # cut inside the first frame
oximg probe /tmp/cut.gif --json                   # animation == null, complete == false
oximg-ctl probe /tmp/cut.gif                      # probe.complete == false
```

## Library (`oximg::pipeline`)

```sh
cargo run --release --example thumbnail -- tests/fixtures/photo.jpg 100 100 /tmp/out.jpg
cargo run --release --example probe -- tests/fixtures/photo.webp
```

`process` / `process_path` take `Params` and return `(bytes, ImageFormat)`.
`strip` takes `StripParams` (`icc: Option<bool>`, resolved like
`Params::icc`; `auto_rotate: bool`, default off) and returns `Stripped
{bytes, format, removed, orientation, rotated, not_rotated:
Option<NotRotated {code, message}>}` without
decoding pixels, unless `auto_rotate` turns a JPEG upright: that reads
and rewrites its DCT coefficients (`orientation` is then None and
`rotated` the orientation applied).
`probe` is header-only stored size; `probe_reader` is the same answer
from a reader, read 64 KiB at a time, doubling, until the header
parses (errors only at EOF; AVIF reads through EOF), and
`probe_step` is that loop one step at a time for callers doing their
own reads; `probe_header` / `probe_header_reader` / `probe_header_step`
add the orientation (`Header {format, width, height, orientation}`,
`display_width()`/`display_height()`), reading a WebP that flags an
`EXIF` chunk through EOF; `probe_header_seek` answers the same from a
seekable source but seeks over such a WebP's image data (the gem's
path and descriptor probes); `probe_animation` reports `Animation {frames, duration_ms, loop_count,
decode_work}` for GIF/WebP (`decode_work` is `None` for WebP), and
`probe_source` is the same walk returning `SourceProbe {animation,
complete: Option<bool>}` (`#[non_exhaustive]`; `complete` as above,
`None` where not checked). Embedders set
`default-features = false` to drop the HTTP stack. Failures are
`pipeline::Error`; match `kind()`, wildcard arm required (`ErrorKind`
is `#[non_exhaustive]`).

A library-only change still needs a binary-level cell if the HTTP or
CLI contract can see it (status, content-type, CLI exit code).
