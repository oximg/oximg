# oximg

[![Crates.io](https://img.shields.io/crates/v/oximg.svg)](https://crates.io/crates/oximg)
[![Docs.rs](https://docs.rs/oximg/badge.svg)](https://docs.rs/oximg)
[![CI](https://github.com/oximg/oximg/actions/workflows/ci.yml/badge.svg)](https://github.com/oximg/oximg/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)

High-performance image compression in Rust: a library, a CLI, and a
self-hostable HTTP server (PoC). JPEG, PNG, WebP — and AVIF with the
`avif` feature — in and out, plus GIF in (animated GIF included, as
animated WebP); sources are format-sniffed by magic bytes and re-encoded
in their own format (GIF, having no encoder here, becomes WebP). On
imgproxy's official benchmark harness, run on
the same AWS instance types as their published results (2026-10),
0.15.0 does 1.24-1.33x imgproxy 4.0.17's JPEG req/s on c7i.large
(across two instances) and 1.51-1.53x on c7g.large, while resizing in linear
light at measurably higher output quality. Single runs of the other
formats put it ahead on PNG and WebP on both and on AVIF on Graviton,
and level on AVIF on x86-64 (see [Benchmarks](#benchmarks)).

## Features

- **HTTP resize service**: `GET /resize/{w}/{h}/{file}` fits the source
  within `w x h` (never enlarges) and re-encodes it in its own format.
  `0` leaves an axis unconstrained (`/resize/750/0/…` is width-only —
  what `srcset` `w` descriptors and Next.js loaders emit), and
  `{file}` may span directories, so S3-style prefixes and nested trees
  are addressable as-is. Optional imgproxy-style HMAC URL signing.
- **Cloudflare Images URL compatibility**: mount a second route
  (`OXIMG_OPTIONS_PREFIX`) speaking the option-list grammar —
  `/image/width=750,quality=80/path/to/photo.png` — so URLs built for
  Cloudflare Images survive a migration without a rewrite layer,
  per-request quality included.
- **Sources**: a local directory, any HTTP(S) origin, a **private
  GCS bucket** (`gs://` with GCP-attached credentials — no public
  bucket, no public-endpoint egress), or a **private S3 or
  S3-compatible bucket** (`s3://` with static keys: AWS S3, R2,
  MinIO). The origin round trip never
  holds a CPU slot (fetches are buffered and separately bounded), and
  transient fetch failures are retried, so a network blip is a slower
  response, not a broken image.
- **Production operability**: graceful SIGTERM drain, upstream fetch
  deadlines (slow-origin 504s distinct from broken-origin 502s), and
  an opt-in Prometheus `/metrics` page whose queue-wait/processing
  split tells "needs more CPU" apart from "sources got bigger".
- **Quality-first processing**: resizing happens in linear light on
  16-bit samples with Lanczos3, JPEG sources are decoded at full size
  so the whole reduction is the resampler's, and alpha is premultiplied
  across the resample — the properties behind the SSIMULACRA2 scores in
  [Benchmarks](#benchmarks). The one exception is a reduction large
  enough that a half-size decode of a 4:2:0 source still leaves 1.9x
  for the resampler.
  There luma decodes at 1/2 through a linear-light 2x2 average of the
  full IDCT (`OXIMG_LINEAR_SHRINK`). That costs 0.3 SSIMULACRA2 at
  4x and nothing measurable from 5.3x up, where libjpeg's own 1/2
  costs 2.7. libjpeg's shrink-on-load (`OXIMG_DCT_MARGIN`) is
  available and off by default: it buys decode time with quality.
  Against a lossless ground truth (100 DIV2K photographs, linear-light
  reference), full decode scores best at every ratio from 2x to 14x,
  and the 3/8 scale the old default picked at 5.3x costs 6.4
  SSIMULACRA2 points on average, for the same output size and the
  same bytes.
- **Performance as architecture, not flags**: per-arch row-streaming
  SIMD resize kernels (AVX2 on x86-64, NEON on aarch64, both verified
  against an f64 reference), JPEG decode fused with resize+encode on a
  second thread under low load, request coalescing for concurrent
  identical URLs (per-process — a horizontally scaled deployment gets
  its dedup from the CDN in front, not from here), and CPU concurrency
  pinned to the core count. Peak
  memory stays at a fraction of imgproxy's under identical load
  ([BENCH.md](BENCH.md)).
- **Tunable profiles**: the default maximizes quality per byte
  (progressive jpegli, sequential for thumbnails up to 12k pixels);
  one env flip (`OXIMG_JPEG_PROGRESSIVE=0`) trades 2-3% output size on
  photos (up to ~11% on graphics) for 5-28% less server CPU, at
  unchanged pixels.
  `PRESET=fast|small` selects mozjpeg profiles instead.
- **Self-contained deploys**: multi-arch Docker images
  (linux/amd64 + linux/arm64) on Docker Hub (`oximg/oximg`) and GHCR
  (`ghcr.io/oximg/oximg`); a single static-leaning binary otherwise.

### Supported formats

Sources are identified by magic bytes (extensions are never trusted).
By default the output format is the source's own; any decode column
combines with any encode column:

| Format | Decode | Encode |
|---|---|---|
| JPEG | baseline, extended sequential (SOF1) & progressive, grayscale; streaming, full-size decode (4:2:0 luma at 1/2 in linear light from ~3.8x; libjpeg shrink-on-load opt-in) | jpegli progressive (default; sequential up to 12k output pixels) or sequential (SOF1, `OXIMG_JPEG_PROGRESSIVE=0`); above 16 MP output sequential on the standard Huffman tables, encoded row by row (`OXIMG_JPEG_STREAMING_PIXELS`); mozjpeg profiles via `PRESET` |
| PNG | palette / grayscale / 16-bit, normalized to RGB(A)8 | lossless RGB(A); opt-in palette quantization (`OXIMG_PNG_QUANTIZE`) |
| WebP | lossy & lossless, alpha | lossy (`OXIMG_WEBP_QUALITY`, 75), alpha; output is scaled to fit WebP's 16383 px limit |
| AVIF (`--features avif`) | dav1d: 8/10/12-bit, all subsamplings, alpha | SVT-AV1: 10-bit 4:2:0, tune=ssim, alpha as auxiliary image |
| GIF | GIF87a/89a, every frame composited onto the logical screen (frame sub-rectangle, transparent index, all four disposal methods) | none — see below |

GIF is the one decode-only format, so it is also the one source whose
output format is not its own: with no `@{fmt}` and no negotiation, a GIF
becomes **WebP**, and an *animated* GIF becomes an **animated WebP**
(see [Animation](#animation) for the budgets that decide whether the
animation is kept). That
is a deliberate choice, not a missing encoder —
on a 15-file real-world corpus, lossless GIF→GIF saved *nothing* on 9 of
them (median 100% of the source bytes, which is also what imgproxy's
GIF→GIF measured), and at native size the smallest GIF variant measured
still landed at 80.7% where WebP reached 25.2% at the same visual score.
`@gif` and `format=gif` are rejected with a 400 instead of quietly
answering with different bytes under the name the client asked for. See
[`docs/gif-evaluation.md`](docs/gif-evaluation.md) for the measurements.

**Cross-format output**: append an imgproxy-style `@{fmt}` token to the
filename — `/resize/300/200/photo.jpg@webp` (`jpg`/`jpeg`, `png`,
`webp`, `avif`; `jxl` is reserved, `gif` permanently so). Only exact
tokens count, so `photo@2x.jpg` is still a filename. Precedence:
explicit `@{fmt}` > `Accept` negotiation > source format. Negotiation is
opt-in: set `OXIMG_AUTO_FORMAT` to a preference list (e.g. `avif,webp`) and
bare-URL responses follow the request's `Accept` header; every response
then carries `Vary: Accept` (make sure your CDN honors it or normalizes
`Accept` into the cache key — explicit `@{fmt}` URLs avoid the issue
entirely, which is what signed deployments should prefer since headers
are outside the signature). Alpha sources encoded to JPEG are flattened
in linear light onto `OXIMG_FLATTEN_BG` (hex `RRGGBB`, default white).
Encode settings are keyed by the *output* format, using the same knobs
as same-format requests.

Choose the preference order by your goal: the AVIF defaults target
fidelity, not minimum bytes — at default quality settings AVIF output
measures 10–28% *larger* than WebP on photographic sources, and costs
the more expensive encode. If the deployment's goal is byte reduction,
prefer `webp,avif` (or `webp` alone), or lower `OXIMG_AVIF_QUALITY`
until AVIF earns its slot; put `avif` first only after comparing sizes
on your own corpus at your own settings. Also note what negotiation
does *not* cover: when it doesn't fire (client sends `Accept: */*` —
link-preview scrapers, social-card fetchers, curl integrations), the
source format is kept, and PNG output defaults to lossless RGB(A) — a
large photographic PNG stays large unless `OXIMG_PNG_QUANTIZE=1` is
set. Deployments that care about those clients should enable
quantization or prefer explicit `@{fmt}` URLs over relying on
negotiation. On flat graphics (charts, screenshots, text-heavy
panels), a quantized PNG is often both smaller *and* truer to the
source than any WebP quality setting — worth remembering when tuning
`OXIMG_AUTO_FORMAT` for mixed content.

**Orientation**: every source format auto-rotates — JPEG EXIF, PNG
`eXIf`, WebP `EXIF` chunks, and AVIF `irot`/`imir` transforms. The
target box applies to the displayed frame and the pixels come out
upright in every output format (the metadata itself is not forwarded,
so nothing double-rotates). `OXIMG_AUTO_ROTATE=0` restores the raw
stored orientation.

**ICC profiles**: a source's color profile (JPEG APP2 chain, PNG
`iCCP`, WebP `ICCP`, AVIF `colr`) passes through byte-for-byte into
any output format, across format conversion included. RGB pixels are
never color-converted. This matters for wide-gamut sources: the
common proxy default is to normalize pixels to sRGB and strip the
profile, which permanently clips every color outside the sRGB gamut —
a Display P3 phone photo loses exactly the saturated reds and greens
that made it worth shooting in P3. oximg keeps the pixels and the
profile as they were, so wide-gamut images render on a wide-gamut
display the way the original did (and identically everywhere else).
`OXIMG_ICC=0` opts into stripping instead.

**CMYK/YCCK JPEG sources** (print-workflow assets) are the one
exception, since no browser renders CMYK pixels: they are converted
to sRGB — through the embedded CMYK profile (moxcms, relative
colorimetric, like imgproxy/libvips) when one is present, with the
naive composite browsers use otherwise — and the CMYK profile is
consumed, never passed through. `OXIMG_ICC=0` skips profile
extraction entirely, so it also selects the naive conversion.

## Pipeline

```
source bytes (local file or HTTP origin)
  → format sniff → decode
      JPEG: libjpeg-turbo streaming decode at full size; luma at 1/2
            via a linear-light 2x2 average when that still leaves 1.9x
            for the resampler (OXIMG_LINEAR_SHRINK). libjpeg's own
            shrink-on-load is opt-in via OXIMG_DCT_MARGIN; CMYK/YCCK
            keep it at 1.7x, where it caps a staged frame instead of
            costing quality
      PNG:  png crate (palette/gray/16-bit normalized to RGB(A)8)
      WebP: libwebp
      AVIF: dav1d (8/10/12-bit, all subsamplings, alpha, bilinear chroma upsampling)
      GIF:  gif crate, frames composited onto the logical screen (every
            frame for an animated GIF into a WebP target, else the first)
  → linear-light resize: sRGB u8 → linear u16 → Lanczos3 → sRGB u8
      (alpha is premultiplied before resampling, unpremultiplied after;
       JPEG rows stream through in-tree ring-scheduled f32 row kernels —
       AVX2 on x86-64, NEON on aarch64, both verified against an f64
       reference — optionally fused with the decode on a second thread;
       non-interlaced PNG rows stream through the same kernel; other
       formats resize full-frame through it; band-parallel requests
       use fast_image_resize, as x86-64 CPUs without AVX2+FMA do for
       alpha; they resize opaque pixels with pic-scale)
  → encode in the source format (GIF sources: WebP, the default target)
      JPEG: jpegli, progressive above 12k output pixels (PRESET=fast / PRESET=small select mozjpeg profiles)
      PNG:  png crate | WebP: libwebp | AVIF: SVT-AV1 (10-bit 4:2:0, tune=ssim)
      animated GIF: each frame composited, resized and streamed into
            libwebp's animation encoder (one canvas in memory, not N)
```

Concurrent identical requests are coalesced and share one result.
CPU concurrency is pinned to the core count with a semaphore; the HTTP
layer (axum/tokio) only does queueing and IO.

## Benchmarks

imgproxy's official harness (DIV2K corpus over nginx, fit into 512x512,
k6, all defaults) on the AWS instance types behind imgproxy's published
numbers — req/s, higher is better, p95 in parentheses. Measured
2026-10-21 on the released 0.15.0 image against imgproxy 4.0.17,
imagor 1.9.13 and thumbor 7.8.0, all checks 100%
([BENCH.md](BENCH.md#official-harness-on-real-aws-hardware-c7ilarge-and-c7glarge)).
The table cells are single 5-minute runs. On JPEG, three rotated rounds
put 0.15.0 at 1.24-1.26x imgproxy on this c7i.large and 1.51-1.53x on
c7g.large. A second c7i.large measured 1.33x, so read c7i as
1.24-1.33x across instances. AVIF on c7i, 16.5 against 16.2, is a tie within instance
variance.

| c7i.large (x86-64) | JPEG | PNG | WebP | AVIF |
|---|---|---|---|---|
| oximg | **88.5** (29 ms) | **34.6** (75 ms) | **32.5** (88 ms) | **16.5** (174 ms) |
| best of imgproxy/imagor/thumbor | 71.9 | 16.3 | 21.5 | 16.2 |

| c7g.large (Graviton3) | JPEG | PNG | WebP | AVIF |
|---|---|---|---|---|
| oximg | **101.0** (25 ms) | **40.8** (63 ms) | **42.5** (68 ms) | **24.8** (119 ms) |
| best of imgproxy/imagor/thumbor | 65.7 | 21.9 | 25.4 | 19.9 |

Cross-format cells (our harness extension; JPEG sources, oximg vs
imgproxy). These are from 2026-07 on a pre-0.11 build, which decoded
JPEG sources at a reduced DCT scale, and were not re-run in 2026-10:

| JPEG→ | c7i oximg | c7i imgproxy | c7g oximg | c7g imgproxy |
|---|---|---|---|---|
| WebP | **65.3** (41 ms) | 35.3 | **79.3** (33 ms) | 37.0 |
| AVIF | 44.6 (57 ms) | 44.9 | **56.5** (46 ms) | 52.7 |

At the same time, output quality is higher, not traded away:
end-to-end JPEG at the same q80 scores +6 to +20 SSIMULACRA2 over
imgproxy (77.5 vs 71.2 on the Kodak corpus, the gap widening with
source size; imgproxy passes it only at q90, with 1.8x the bytes),
pure resize quality (lossless PNG path) scores 97.6 vs 81.9,
and the AVIF default produces smaller files than imgproxy's default
at +6.7 SSIMULACRA2.

- [BENCH.md](BENCH.md) — full methodology and tables: official harness
  (local and AWS), sustained-load and memory measurements, presets.
- [bench/quality/QUALITY.md](bench/quality/QUALITY.md) — output quality
  (SSIMULACRA2) at matched settings vs imgproxy and sharp.

## Install

**Docker** (recommended — multi-arch linux/amd64 + linux/arm64, AVIF
included; both registries rebuild on every `main` push, so pin a
version tag in production):

```sh
docker run -p 8081:8081 -v $PWD/images:/images:ro ghcr.io/oximg/oximg:latest
# or: docker.io/oximg/oximg:latest
curl "localhost:8081/resize/500/500/photo.jpg" -o out.jpg
```

**Prebuilt binaries** ([GitHub Releases](https://github.com/oximg/oximg/releases),
v0.6.0+; Linux x86_64/aarch64 and macOS arm64; JPEG/PNG/WebP, no
AVIF) — suited to CI asset pipelines where a Docker pull or a source
build is too slow. Assets are `oximg-<tag>-<target>.tar.gz` with a
`.sha256` alongside; each is smoke-tested before upload. Linux builds
link glibc >= 2.39 with libstdc++ static.

**Homebrew** (builds the latest release from source; JPEG/PNG/WebP):

```sh
brew install oximg/tap/oximg
```

**Cargo** (crates.io; needs `cmake` and `nasm` on the build machine —
see [Development](#development); add `--features avif` if `pkg-config`
is installed and can see SVT-AV1 >= 4.1 and dav1d):

```sh
cargo install oximg
```

**From source** (build prerequisites under
[Development](#development); the Docker build is self-contained — it
compiles a pinned SVT-AV1 itself):

```sh
cargo build --release                    # JPEG, PNG, WebP
cargo build --release --features avif    # + AVIF (needs SVT-AV1 >= 4.1, dav1d)
IMAGES_DIR=./images PORT=8081 ./target/release/oximg   # = oximg serve
```

Release channels lag `main`: crates.io and the brew formula ship the
last tagged release, while the Docker images rebuild on every `main`
push. The npm package
[`@oximg/oximg`](https://www.npmjs.com/package/@oximg/oximg) is a name
reservation that points here.

## Development

Building a checkout needs a C/C++ toolchain plus **cmake** and
**nasm** with the *default* features — `crates/jpegli-sys` compiles
the jpegli C++ encoder from source and `mozjpeg-sys` assembles its
SIMD — not just for AVIF (which additionally wants `pkg-config`
itself, plus SVT-AV1 >= 4.1 and dav1d visible to it). jpegli's
sources are a git submodule:

```sh
sudo apt-get install cmake nasm     # or: brew install cmake nasm
scripts/jpegli-src.sh               # the google/jpegli submodule, without its test data
cargo build --release
cargo test --release                # hermetic: no network, fixtures committed
```

`oximg-ctl` is the JSON control plane for that binary: it spawns the
real server (`PORT=0`), drives HTTP/CLI/probe/sign, and prints one
JSON object per command so an agent can close the loop without
hand-rolling curl. Docker images still ship only `oximg`.

```sh
cargo build --release                 # both oximg and oximg-ctl
./target/release/oximg-ctl get /resize/100/100/photo.jpg
./target/release/oximg-ctl matrix --box 100x100 --source photo.jpg
```

`cargo run --bin oximg-ctl` only builds the control binary, so a
fresh checkout has no sibling `oximg` to spawn. `cargo build --release`
builds both.

The feature map — routes, format matrix, invariants, knobs, error
classes, and the three caller paths — is in
[`docs/features/`](docs/features/).

CI merges nothing that fails `cargo fmt --check`, clippy with
`-D warnings`, or the test suite with and without `--features avif`.
The full pre-merge checklist — the feature matrix, MSRV, the coverage
gate, the Ruby gems, license compliance, fuzzing — is in
[CONTRIBUTING.md](CONTRIBUTING.md).

## Serving

**URL grammars.** The positional route is
`/resize/{w}/{h}/{file}[@fmt]`; `0` leaves an axis unconstrained, and
`{file}` may span directories. Setting `OXIMG_OPTIONS_PREFIX` mounts a
second route speaking the Cloudflare Images option grammar at that
prefix:

```
/image/width=750,quality=80/albums/2026/photo.png
```

with `width`/`height` (1-8192; one suffices, the other axis follows
the aspect ratio), `quality` (1-100, applied to whichever format the
output resolves to; PNG output is lossless and ignores it), and
`format` (`jpeg|png|webp|avif`, or `auto` = the same Accept
negotiation as a bare positional URL, which also runs when `format`
is absent). Unknown or duplicate options answer 400 naming the key —
Cloudflare silently ignores unknown options, but a silently dropped
`fit=cover` changes the output, so the divergence is deliberate. The
filename is taken literally on this route (no `@fmt` token).

**Sources.** With `OXIMG_SOURCE_BASE_URL` unset, sources come from
`IMAGES_DIR`. Set it and the scheme selects the transport:

- `https://host/prefix` — anonymous HTTP. **Exposure prerequisite**:
  no credentials are sent, so the origin must be anonymously readable;
  for an object-store bucket that means public objects, and anyone who
  can guess a path can fetch the original at full resolution,
  bypassing every resize/signing/CDN control in front.
- `gs://bucket[/prefix]` — a **private GCS bucket**, read directly
  with GCP-attached credentials (GKE Workload Identity, Cloud Run, and
  GCE metadata credentials; tokens cached and refreshed; boot fails
  closed with a clear message when no credentials are reachable).
  `service_account` JSON keys are not supported — on GCP use Workload
  Identity, off GCP use the HTTP mode.
- `s3://bucket[/prefix]` — a **private S3 or S3-compatible bucket**
  (AWS S3, Cloudflare R2, MinIO). Keys come from the first of these that
  is set, as in the AWS SDKs: static keys (`AWS_ACCESS_KEY_ID` and
  `AWS_SECRET_ACCESS_KEY`, plus `AWS_SESSION_TOKEN` for temporary keys);
  web identity (EKS IRSA); the container endpoint (ECS task roles, EKS
  Pod Identity); EC2 instance metadata (IMDSv2). `AWS_REGION` is
  required. As in the AWS SDKs, it is the default region, and ECS and
  EKS set it to the region they run in. STS uses it, and so does the
  first request to S3. If S3 answers that the bucket is in another
  region, oximg sends that bucket's requests there and logs it once.
  AWS China regions use the `.amazonaws.com.cn` endpoint automatically.
  For R2 and MinIO, set `OXIMG_S3_ENDPOINT` too. An `http://` endpoint
  logs a warning at boot, because session tokens and images then
  travel unencrypted. At boot, oximg probes a key under the configured
  prefix, shortening the probe name if necessary to fit S3's 1024-byte
  key limit. Explicit endpoint, region and credential errors stop startup.
  A 403 `AccessDenied` only warns:
  AWS sends it when the key lacks `s3:ListBucket`, and R2 when the
  bucket does not exist. The probe therefore does not prove that objects
  are readable; missing `s3:GetObject` can still fail at request time.
  Keys from web identity, the container endpoint and IMDS are cached and
  fetched again five minutes before they expire. When S3 says they have
  expired, oximg fetches new keys once and tries again. A failed refresh
  keeps the cached keys until they expire and does not ask again for a
  minute. A credential source that does not answer in time is a 504, one
  that is down or throttled a 502, and one that rejects the settings a
  500. Requests to IMDS and the ECS and EKS agents skip the proxy; STS
  and an `https://` container endpoint on another host honor
  `HTTPS_PROXY`. With nothing else set, boot asks IMDS on any host, so a
  host off EC2 can wait up to two seconds before it fails;
  `AWS_EC2_METADATA_DISABLED=true` skips that. Static keys are not
  refreshed: when `AWS_SESSION_TOKEN` expires, every fetch answers 500
  until the process restarts with new keys. The `~/.aws` profile files,
  SSO, `credential_process` and role chaining are not supported. To use
  a profile, export it with
  `aws configure export-credentials --format env`.

For `s3://` on AWS, give the key `s3:GetObject` on the objects and
`s3:ListBucket` on the bucket. Without `s3:ListBucket`, AWS answers 403
for a missing object, and oximg can only report that as a 500. Note
that `s3:ListBucket` also lets the key list the object names:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": "s3:GetObject",
      "Resource": "arn:aws:s3:::my-bucket/originals/*"
    },
    {
      "Effect": "Allow",
      "Action": "s3:ListBucket",
      "Resource": "arn:aws:s3:::my-bucket"
    }
  ]
}
```

Remote sources are downloaded into a bounded buffer (`OXIMG_MAX_SOURCE_BYTES`)
*before* the request takes a CPU slot, so the origin round trip never
holds one — measured at ~50% of a permit's hold time on a production
corpus before the split (issue #20/#22). Download concurrency has its
own bound, `OXIMG_FETCH_CONCURRENCY`, and local sources keep the
streaming decode (no buffering, the page cache serves the read).
Connection-level transients (reset, refused, DNS blips) are retried
once before any body bytes are consumed, and the `gs://` and `s3://`
modes also retry 429/5xx SDK-style; `oximg_upstream_retries_total`
counts both.

**Format ceilings are part of the fit**: WebP cannot express a side
past 16383 px, so a request whose output would exceed that is scaled
down until it fits, aspect ratio preserved — a 2000x19708 source asked
for `width=1920` as WebP comes back 1663x16383. Tall single-column
images (infographics, long product pages) hit this routinely, and the
alternative is failing a request the format simply cannot serve at the
asked-for size. The returned image reports its own dimensions; other
output formats have no ceiling worth enforcing here (their limits sit
past `OXIMG_MAX_SRC_PIXELS`).

**Error classes follow fault, not convenience**: a source key that no
store can serve — past an object store's key-length limit, or refused
by the origin as a malformed request (400/414) — answers **400**, and
an absent object **404**. Only a genuinely unwell upstream (connect
failure, reset, 5xx) answers **502**, with slow origins split off as
**504**. This matters downstream: CDNs retry and fail over on 5xx but
pass 4xx through to their error cache, so misfiling a client error as
an upstream failure both inflates the 5xx rate an operator watches and
turns a crawler into origin load. `oximg_upstream_fetch_total` splits
the same way (`rejected` and `not_found` apart from `error`), so that
series stays a signal of upstream health. Over-length keys are refused
locally, without a round trip.

**Source paths** are validated component-wise — `.`/`..` components,
empty components, `\`, `?`, `#`, and control bytes answer 400. Local
sources also pass a symlink-containment check (a path resolving
outside `IMAGES_DIR` answers 404), and remote paths are re-encoded
segment-wise so a percent in a name is never double-decoded upstream.

**URL signing** (optional): set `OXIMG_KEY` and `OXIMG_SALT` (hex) to
require imgproxy-style signed URLs —
`/{base64url(HMAC-SHA256(key, salt || path))}/resize/{w}/{h}/{file}`,
and the same scheme over `{prefix}/{options}/{file}` on the options
route. The signed `path` is the percent-decoded form, so one signature
covers every URL encoding of the same source.

**CORS preflight**: `OPTIONS` on an image route answers **204** with
`Allow: GET, HEAD, OPTIONS`, because a browser preflight requires a
2xx — a 405 fails it no matter what CORS headers a CDN attaches, since
the status itself is the blocker. Preflights are not signature-checked
(they perform no work and answer identically for every path; the GET
that follows still is). oximg does not emit the CORS response headers
themselves — `Access-Control-Allow-Origin` and friends come from
whatever fronts it. Other methods still answer 405.

**Graceful shutdown**: on SIGTERM (what `docker stop`, Kubernetes, and
Cloud Run send) or SIGINT the server stops accepting connections,
finishes in-flight requests, and exits 0. There is no drain timeout of
its own — the orchestrator's grace period backstops a response that
never finishes, so allow a few seconds more than your slowest expected
encode.

## CLI

One-shot commands over the same pipeline, no server:

```sh
oximg resize photo.jpg 1600 1600 out.webp     # fit within 1600x1600; format from the extension
oximg resize photo.jpg 800 800 out.jpg -q 70  # JPEG quality 70 (--preset fast|small for mozjpeg)
oximg resize photo.jpg 750 0 out.jpg          # width-only: height follows the aspect ratio
oximg resize photo.jpg 0 0 out.webp           # 0 0 = re-encode at the source's own size
oximg probe photo.webp                        # format + stored dimensions, header-only
oximg probe loop.gif                           # animated sources also print frames, duration and loop count
oximg probe loop.gif --json                    # one JSON object, with the decode work OXIMG_MAX_ANIM_DECODE_WORK is spent against
oximg probe portrait.jpg                       # a rotated source also prints its orientation and displayed size
oximg strip upload.jpg clean.jpg              # drop EXIF/GPS, XMP, IPTC, comments; no re-encode
oximg strip upload.png clean.png --icc strip  # ...and the colour profile too
oximg strip portrait.jpg clean.jpg --auto-rotate  # ...and turn a rotated JPEG upright, losslessly
oximg strip portrait.jpg clean.jpg --auto-rotate --json  # ...and print the outcome as JSON on stdout
```

`oximg strip` removes metadata from a JPEG, PNG or WebP without
decoding a pixel: the compressed image data is copied byte for byte,
so it costs O(file size) in memory and nothing in quality, where a
`0 0` re-encode costs a generation and the pipeline's largest buffers
(a 21 MB 8000x8000 JPEG: 45 MB peak RSS and 0.02 s, against 602 MiB
and 0.96 s for `resize 0 0` on a similar file, M2 Max). It keeps what
rendering needs and drops everything else, unknown blocks included: JPEG keeps JFIF (minus any thumbnail), the
ICC profile and Adobe APP14 (CMYK decoding needs its transform flag)
and drops bytes after EOI, such as MPF secondary images; PNG keeps
critical and colour/transparency/animation chunks; WebP keeps the
image and animation chunks and fixes the VP8X flags. A rotated photo
keeps an EXIF block holding only its orientation, so it still displays
upright. `--icc keep|strip` defaults to `OXIMG_ICC` (keep); dropping a
CMYK JPEG's profile is refused, since browsers would show wrong
colours (`resize` converts it to sRGB instead). GIF and AVIF are not
supported.

`--auto-rotate` turns a rotated JPEG upright instead of keeping its
orientation tag, still without re-encoding: the compressed 8x8 blocks
are moved and transposed, as `jpegtran -perfect` does, so stored and
displayed dimensions agree for every reader. It re-codes the entropy
data (optimized Huffman, the source's baseline or progressive), so it
costs what jpegtran does: 168 ms and 88 MiB for a 12 MP phone photo,
against 12 ms for a plain strip (M2 Max). It is only exact when the
edges the rotation moves are whole 8 or 16 px blocks; otherwise, for a
truncated or corrupt JPEG, and for PNG and WebP, the file is stripped
as without the flag, orientation kept, and the summary says why.
`--json` prints the outcome on stdout for scripts: `orientation`,
`rotated`, and `not_rotated: {code, message}`, where `code` is one of
`unaligned_edges`, `corrupt`, `over_limit` or `not_jpeg`
([docs/features/paths.md](docs/features/paths.md)) and stays stable
while the message may change.

The output format is `-f/--format`, else the `<out>` extension, else
the source's own format — the same precedence idea as the server's
`@fmt` grammar. The `OXIMG_*` encode knobs below apply to CLI encodes
the same way. Usage errors exit 2; processing failures exit 1.

Two of those knobs also have per-call flags on `resize`, which win over
the environment: `--icc keep|strip` (`OXIMG_ICC`) and
`--no-auto-rotate` (`OXIMG_AUTO_ROTATE=0`; `--auto-rotate` forces it
back on). A caller that treats one image differently passes a flag
rather than changing the process environment.

## Library

The `oximg::pipeline` module is usable without the HTTP server —
`process`/`process_path` take a `Params` and return the re-encoded
bytes plus their format, `probe` reads just the header (`probe_header`
adds the EXIF orientation and the displayed size), and
`probe_animation` reports frame count, play time, loop count and (for a
GIF) the decode work `OXIMG_MAX_ANIM_DECODE_WORK` is compared against,
for an animated source (GIF and WebP) without decoding pixels. Depend on it
with `default-features = false` to drop the entire HTTP stack (axum,
tokio, reqwest, hmac, sha2, serde_json); add `features = ["avif"]`
for AVIF. The remote-source functions need the `server` feature:
`fetch_url`/`fetch_gcs`/`fetch_s3` download a bounded buffer (with
`_async` variants for callers already inside a runtime), and
`process_url`/`process_gcs`/`process_s3` are fetch-then-decode in one
call.

Failures are typed: every entry point returns `pipeline::Error`, whose
`kind()` (`ErrorKind`: SourceNotFound / SourceTooLarge /
SourceUnreadable / Upstream / UpstreamTimeout / Undecodable /
Internal) is the stable classification the server's own status mapping
is built on — match on it instead of parsing messages, with a wildcard
arm for kinds added later. `Params` also carries per-call overrides
(`webp_quality`, `png_effort`, `png_quantize`, `auto_rotate`, `icc`,
`flatten_bg`, `linear_light`, `avif_quality`, …) for the knobs that
are otherwise process-global environment variables: `None` keeps the
env-configured behavior, `Some` wins per call — so one process can run
different settings side by side. Rustdoc examples on `probe`,
`process`, and `Params` are compiled and run in CI; see also
[`examples/`](examples/):

```sh
cargo run --release --example thumbnail -- photo.jpg 300 200 out.jpg
cargo run --release --example transcode -- photo.jpg 800 800 webp out.webp
cargo run --release --example probe     -- photo.webp
```

## Configuration

Everything is environment variables, read once at startup. The shared
rule is **fail-closed**: any variable that is set but unparseable or
out of range refuses to boot with a message naming it — a typo'd limit
never silently falls back to a default.

### Server

| Variable | Default | Meaning |
|---|---|---|
| `PORT` | `8081` | Listen port (`0` = OS-assigned, printed on stderr) |
| `OXIMG_BIND` | `0.0.0.0` | Listen address. `oximg-ctl` auto-spawn sets `127.0.0.1` so a local proof does not publish `IMAGES_DIR` on every interface |
| `IMAGES_DIR` | `./images` | Local source directory (when no source URL is set) |
| `OXIMG_OPTIONS_PREFIX` | unset | Mounts the Cloudflare-style options route at this prefix (e.g. `/image`, `/cdn-cgi/image`) |
| `OXIMG_KEY` / `OXIMG_SALT` | unset | Hex HMAC key/salt; setting both requires signed URLs |
| `OXIMG_WORKERS` | observed parallelism | Pins the CPU permit count (1-512). The default is right almost everywhere — on quota-scheduled platforms like Cloud Run, "pinning to the billed number" measured 17-36% slower (issue #10). The knob exists for noisy-neighbor hosts, tail-latency-over-throughput shapes, and platforms where observed parallelism is unrelated to what is available. **The remote-source reason to raise it is gone** (issue #22): permits are no longer held across the origin fetch, so `fetch/process` no longer names throughput that extra permits would recover — the earlier guidance ("above the CPU count is often right for remote sources", with its `permits x (1 - fetch/process)` saturation arithmetic) applied to 0.8.x and earlier. Permits are still bounded by memory, not just CPU: `(memory limit - idle RSS) / decoded-bytes p99` (see `OXIMG_MAX_DECODED_BYTES`) is the other ceiling, and it is the binding one on small pods with a heavy decode tail. **Verify with the `oximg_cpu_workers` gauge**, which is the only way to know what a given deployment actually got. What "observed" observes is worth knowing — see below |
| `OXIMG_FETCH_CONCURRENCY` | `4 x permits`, max 256 | Bounds concurrent origin downloads (1-1024). Fetches hold no CPU permit (issue #22), so they need their own bound: the buffered-source memory hazard is this knob times `OXIMG_MAX_SOURCE_BYTES` at worst case. The default absorbs an 8-wide `srcset` burst per permit at production-like fetch shares; raise it when the origin RTT is large relative to per-request CPU work (many fetches must overlap to keep one core fed) and the sources are known-small |
| `GLIBC_TUNABLES` | unset | glibc's own allocator settings (Linux glibc builds; not musl, not `--features mimalloc`). When no `glibc.malloc.*` tunable is set, the server pins `mmap_threshold` to 32 MiB, `trim_threshold` to 64 MiB and `arena_max` to 2. A request then reuses the heap pages the previous one freed, where glibc's defaults made it fault them back in: about 350 minor faults per DIV2K fit-512 request. Peak RSS is unchanged. What a burst leaves resident stays resident, up to that peak. Setting any `glibc.malloc.*` tunable hands all of it back to glibc and to you |
| `OXIMG_LOG` | `error` | `error` = one stderr line per failure; `request` also logs successes. The RUST_LOG names work too, case-insensitively: `warn` = `error`; `info`/`debug`/`trace` = `request`. Like `OXIMG_AUTO_FORMAT`'s unknown tokens, an unknown value warns rather than refusing to boot, and logs failures only, since verbosity cannot make output wrong |
| `OXIMG_METRICS` | `0` | `1` serves Prometheus text at `/metrics`: requests by status class and resolved format, upstream outcomes (timeout distinct from fault — and note that `rejected` reading zero is itself the signal in `gs://` and `s3://` modes: an over-length key is refused locally, so the store is never asked and the request lands in `not_found`. If `rejected` ever moves there, the store refused something, which is a different event), duration histograms split into remote-source `fetch` (everything between "ready to fetch" and "source in hand" — fetch-slot wait plus the whole download — none of it holding a CPU permit since issue #22), CPU-permit queue wait, and processing (the permit's actual hold). `fetch/process` therefore no longer names recoverable throughput; it names the wait the permit no longer pays for. Read fetch numbers from *warm* traffic, since a fresh process pays connection and TLS setup and reads high for its first requests. Permit/coalescing gauges included. Outside the signing scheme — expose it to your scrape network only |

### Sources

| Variable | Default | Meaning |
|---|---|---|
| `OXIMG_SOURCE_BASE_URL` | unset | `https://…`, `gs://bucket[/prefix]` or `s3://bucket[/prefix]` (see [Serving](#serving)) |
| `OXIMG_GCS_ENDPOINT` | `https://storage.googleapis.com` | Override for Private Service Connect or emulators; `GCE_METADATA_HOST` is honored the same way for the token source |
| `OXIMG_S3_ENDPOINT` | AWS regional endpoint (`.amazonaws.com.cn` for `cn-*`) | `s3://` endpoint as `scheme://host[:port]`, for R2 (`https://<account-id>.r2.cloudflarestorage.com`), MinIO, or another S3-compatible store |
| `OXIMG_S3_PATH_STYLE` | `1` with `OXIMG_S3_ENDPOINT` or for a bucket name with a `.`, else `0` | `1` puts the bucket in the path (`host/bucket/key`), `0` in the host name (`bucket.host/key`). MinIO only accepts path style by default |
| `AWS_REGION` | unset | Required for `s3://`: the bucket's region, which the signature includes. R2 accepts `auto`. ECS sets it for you |
| `AWS_ACCESS_KEY_ID` | unset | `s3://` access key |
| `AWS_SECRET_ACCESS_KEY` | unset | `s3://` secret key |
| `AWS_SESSION_TOKEN` | unset | `s3://` session token, for temporary keys only |
| `AWS_WEB_IDENTITY_TOKEN_FILE` | unset | `s3://` keys from EKS IAM roles for service accounts (IRSA, which sets it): an OIDC token that STS exchanges for keys. Read again on every fetch, since EKS rotates it. Needs `AWS_ROLE_ARN` |
| `AWS_ROLE_ARN` | unset | The role to assume with the web identity token |
| `AWS_ROLE_SESSION_NAME` | `oximg-<unix time>` | Session name for that role, shown in CloudTrail |
| `AWS_ENDPOINT_URL_STS` | `https://sts.<AWS_REGION>.amazonaws.com` (`.amazonaws.com.cn` for `cn-*`) | STS endpoint for web identity, e.g. a VPC endpoint |
| `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` | unset | `s3://` keys from the ECS task role, used when neither static keys nor web identity are set. ECS sets it |
| `AWS_CONTAINER_CREDENTIALS_FULL_URI` | unset | `s3://` keys from EKS Pod Identity (which sets it) or another credential agent. Over `http://` only loopback, `169.254.170.2`, `169.254.170.23` and `fd00:ec2::23` are allowed |
| `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` | unset | `Authorization` value for the container endpoint, read from this file on every fetch (EKS rotates it). Wins over the next row |
| `AWS_CONTAINER_AUTHORIZATION_TOKEN` | unset | `Authorization` value for the container endpoint |
| `AWS_EC2_METADATA_DISABLED` | `false` | `true` stops `s3://` from asking EC2 instance metadata (IMDSv2) for keys. IMDS is the last source and is tried when nothing else is set; off EC2 that can cost up to two seconds at boot before it fails |
| `AWS_EC2_METADATA_SERVICE_ENDPOINT` | `http://169.254.169.254` | IMDS address, `scheme://host[:port]`. Use `http://[fd00:ec2::254]` on IPv6-only subnets |
| `OXIMG_UPSTREAM_TIMEOUT` | `30` | Seconds for the whole origin fetch, including credentials, retries/backoff and body download (fetch-slot queueing is excluded) — bounds how long a stalled upstream can hold a fetch slot (and its buffer); timeouts answer 504, distinct from other upstream failures' 502 |
| `OXIMG_UPSTREAM_CONNECT_TIMEOUT` | `5` | Seconds to establish the origin connection |
| `OXIMG_MAX_SOURCE_BYTES` | 64 MiB | Compressed-size cap; over-limit remote sources answer 413 |
| `OXIMG_MAX_SRC_PIXELS` | 64,000,000 | Cheap sanity guard on source dimensions, enforced after each format's header parse; over-cap sources answer 413. Not a memory budget — see the next row |
| `OXIMG_MAX_DECODED_BYTES` | unset | Cap on what a single decode is *estimated* to allocate, in bytes — the unit a container limit is in. Source pixels cannot be mapped to memory here: cost per pixel varies ~16x with the encoding, because baseline JPEG decodes through DCT shrink-on-load (cost tracks the **output**) while progressive JPEG buffers whole-image coefficients and PNG/AVIF decode full frames (cost tracks the **source**), and CMYK stages four channels. The estimate prices the buffers of the path that will actually run, decided from the header before anything is allocated: the decoder's frame (none on the streaming JPEG and fused PNG paths; plus dav1d's pictures for AVIF and VP8L's ARGB image for lossless or alpha WebP), the linear-light resize input (`src16`, plus fast_image_resize's intermediate where it runs), the output frame (`out8`, plus `dst16` after a full-frame resize; exact-size requests that stage a whole frame hand it over instead, holding none of their own), progressive JPEG's coefficient arrays, the output encoder (`encode`: progressive JPEG's coefficients, every lossy encoder's working set at the requested quality — above `OXIMG_JPEG_STREAMING_PIXELS` only the JPEG output itself — SVT-AV1's frames — more at slower `OXIMG_AVIF_SPEED` — libwebp's working set — by quality and `OXIMG_WEBP_EFFORT`, alpha above all — PNG's output and quantization; priced at noise, the worst case content can reach), and the compressed source where a format needs it whole. Validated against peak RSS on 84 shapes across every source format, target and arm (issue #130, M2 Max; the `tests/decoded_bytes.rs` cells also on Linux amd64): median 1.5x, 90th percentile 2.8x, the high end being content the header cannot show (a photo encodes far cheaper than the noise that sets each encoder's price) and cheap AVIF and lossy WebP sources priced at their formats' worst case — deliberately conservative, since under-estimating is what gets a container OOM-killed while the cap reports itself satisfied. Not counted: ~2 MB of state that does not scale with the image (coefficient tables, decoder state, code pages), which belongs with idle RSS; the fused PNG path, whose one dominant buffer the estimate prices exactly, peaks that much above it. Over-cap sources answer 413. The response body is deliberately generic across all three source caps (it would otherwise hand clients the configured limits); the stderr line names which limit was hit and the estimated figure, so that is where to look when calibrating. Unset (the default) still computes and exposes the estimate as the `oximg_decoded_bytes_estimate` histogram, so a cap can be read off a real corpus before being enforced |
| `OXIMG_LOG_DECODED_BYTES_ABOVE` | unset | Report any decode whose estimate exceeds this — filename and per-term breakdown to stderr — and **serve it normally**. Orthogonal to the cap: the cap refuses and names what it refused, this names without refusing. That distinction is what makes a cap settable: a cap high enough to be safe names nothing, and one set at the tail buys names by refusing live traffic. The histogram tells you *that* a request cost 512 MiB; this tells you *which image*. Setting only this is the natural first step for a new deployment — learn the corpus, then choose the cap. Applies to the CLI too |

### Encoding

| Variable | Default | Meaning |
|---|---|---|
| `QUALITY` | `80` | JPEG quality |
| `PRESET` | `jpegli` | `fast` = mozjpeg baseline, `small` = mozjpeg trellis+progressive |
| `OXIMG_JPEG_PROGRESSIVE` | `1` | `0` = sequential jpegli (SOF1, extended sequential; not baseline SOF0) with optimized Huffman tables, at every size up to `OXIMG_JPEG_STREAMING_PIXELS` (above it, the standard tables): the speed profile. Same pixels; output +2.2% at fit 512 (up to +10.7% on graphics) for -5.5% server CPU at fit 512 and -28% on large graphics (Zen 4, single client) |
| `OXIMG_JPEG_SEQUENTIAL_PIXELS` | `12000` | With progressive on, outputs of at most this many pixels are written sequential: on thumbnails that is both smaller and cheaper. `0` = progressive at every size |
| `OXIMG_JPEG_STREAMING_PIXELS` | `16000000` | Outputs of more than this many pixels are written sequential on the standard Huffman tables, whatever the two knobs above say: the one layout jpegli encodes row by row instead of holding the whole image. An 8000² re-encode peaks at 213 MB instead of 663 MB on a photo (287 MB instead of 1048 MB on noise; M2 Max), for photos ~6% larger than progressive. `0` = every output |
| `OXIMG_WEBP_QUALITY` | `75` | WebP quality |
| `OXIMG_WEBP_EFFORT` | `2` | libwebp `method`. Memory as well as CPU: from `3` the encoder holds ~3x as much on RGB noise (18.9 B/px against 5.8 at q75), and `6` doubles lossless alpha's working set (80 B/px against 36); the decoded-bytes estimate prices both |
| `OXIMG_AVIF_QUALITY` | `55` | AVIF quality (libavif semantics; chosen by operating point, see [bench/quality/QUALITY.md](bench/quality/QUALITY.md)) |
| `OXIMG_AVIF_ALPHA_QUALITY` | color quality | Alpha-plane quality |
| `OXIMG_AVIF_SPEED` | `8` | SVT preset; `9` trades ~-0.6 SSIMULACRA2 at unchanged bytes for ~28% less encode CPU |
| `OXIMG_PNG_EFFORT` | path-dependent | `fastest`/`fast`/`balanced`/`high`, or a zlib-style `0`-`9`: `0`-`1` = `fastest`, `2`-`5` = `fast`, `6`-`8` = `balanced` (zlib's default 6), `9` = `high` (zlib's best). Unset resolves to `fast` for lossless output and `balanced` for quantized output, where effort matters ~2x more; setting it pins one level for both. Like `OXIMG_LOG`, an unknown value warns rather than refusing to boot, and encodes as if unset, since effort changes size and speed, never what is produced |
| `OXIMG_PNG_QUANTIZE` | `0` | `1` palette-quantizes opaque PNG output (Wu + Floyd–Steinberg): typically ~3x smaller photographic PNGs at the quantized `balanced` default (about half that if effort is forced `fast`), near-exact on flat graphics. Opt-in because quality loss on a lossless format must be deliberate; alpha sources always encode lossless RGBA and ignore this knob |
| `OXIMG_PNG_QUANTIZE_COLORS` | `256` | Palette size, 2-256; 64 trades visible-on-inspection banding for another ~15% |
| `OXIMG_AUTO_FORMAT` | unset | Comma-separated `Accept`-negotiation preference list (e.g. `avif,webp`); see the ordering guidance under [Supported formats](#supported-formats) |
| `OXIMG_FLATTEN_BG` | `ffffff` | Background for alpha → JPEG flattening |

#### What "observed parallelism" observes

On a Linux container the count comes from the cgroup CPU quota and the
process's CPU affinity, whichever is smaller, floored at 1 — measured
on cgroup v2 (`workers` is the `oximg_cpu_workers` gauge):

| container CPU config | cgroup | workers |
|---|---|---|
| no limit | `cpu.max: max` | host CPU count |
| 1 CPU | quota 1.0 | 1 |
| 1.5 CPU (`1500m`) | quota 1.5 | **1** |
| 1.9 CPU (`1900m`) | quota 1.9 | **1** |
| 2 CPU | quota 2.0 | 2 |
| 2.5 CPU (`2500m`) | quota 2.5 | 2 |
| 0.5 CPU (`500m`) | quota 0.5 | 1 (the floor) |
| CPU shares only, no quota | `cpu.weight` set, `cpu.max: max` | host CPU count |
| pinned to 2 cores | affinity `0-1`, no quota | 2 |
| pinned to 3 cores + quota 1 | both | 1 (the smaller) |

Three consequences that catch people out:

- **On Kubernetes this is `limits.cpu`.** `requests.cpu` has no effect:
  it becomes `cpu.weight`, a scheduling share with no count in it, so
  there is nothing there to observe. A `limits.cpu` set as a
  blast-radius guard silently becomes a concurrency decision.
- **Fractional limits round down.** `limits.cpu: 1500m` yields the same
  single permit as `1000m` while costing 50% more, and `1900m` is still
  1. Whole numbers are the only way to buy concurrency — the second
  permit arrives at `2`, not at `1001m`.
- **A pod with only `requests.cpu` and no limit is the dangerous
  shape**: it sizes itself to the *node*, so on a 64-core node it will
  admit 64 concurrent decodes while being scheduled for a fraction of
  one core — and since peak memory is permits x per-request decode cost
  (`OXIMG_MAX_DECODED_BYTES`), that presents as unexplained memory
  pressure rather than as queue latency, with nothing in the pod spec
  looking wrong. oximg prints a startup note when it takes its permit
  count from full host parallelism with no CPU quota visible; a
  deliberately restricted cpuset (Kubernetes' static CPU-manager
  policy) is not warned about, because that count is correct.
- **Platforms without a hard quota fall back to host parallelism**,
  which is why an equivalently-sized container reports a different
  number on Cloud Run (`cpu: "1"` there observes 2 — see
  [the Cloud Run guide](docs/deploy-cloud-run.md), where pinning it
  down measured *slower*).

### Animation

An animated GIF into a WebP target is served as an animated WebP; every
other target renders its first frame. The knobs below bound what one
such request may cost — and unlike the source caps above, **exceeding
one is not an error**: the request degrades to the still first frame and
still answers 200. That is the point. An animation is not one image but
N, so a single request can cost hundreds of still requests' CPU
(measured: 3.2 s for the worst file in a 15-file corpus, against 5 ms
for a still — [docs/gif-evaluation.md](docs/gif-evaluation.md) §5), and
a service that answers a *smaller* thing beats one that answers 413 to
an image a browser will happily display.

| Variable | Default | Meaning |
|---|---|---|
| `OXIMG_GIF_ANIMATION` | `1` | `0` renders every animated GIF as its still first frame, i.e. 0.11.0 behaviour |
| `OXIMG_MAX_ANIM_FRAMES` | `200` | Source frames an animation may carry before it degrades to a still. Bounds frame count; use the decode-work cap below to also price frame area |
| `OXIMG_MAX_ANIM_WORK` | `8,000,000` | Encoded frames x **post-resize** frame area, in pixels — the product that predicts encode time, which is what dominates an animation (3018 ms of a 3213 ms worst case). The default admits the measured corpus' worst in-budget file (26 frames of 1280x720 into a 512 box, ~6.8 Mpx, 517 ms) and refuses its worst overall (~34 Mpx, 3.2 s). Because it is measured *after* the resize, a small output box is what buys an expensive source back: the same source that is refused at native size fits into a thumbnail |
| `OXIMG_MAX_ANIM_DECODE_WORK` | unset | Optional source-side work cap: sum of `max(canvas area, frame rectangle area)` over **all** source frames, in pixels. Checked before animation decode; over it, serve the first frame. Positive integer; unset preserves existing behavior. Neither a smaller output nor frame stepping reduces it |
| `OXIMG_ANIM_FRAME_STEP` | `1` | Encode every Nth frame. Total play time is preserved (a skipped frame extends the previous frame's duration), so this costs smoothness, not fidelity — which is why it is off by default. `2` roughly halves encode cost |

The decode-work figure is a CPU-work proxy, not milliseconds or an
allocation limit. GIF rectangles can be larger than the logical screen:
the decoder expands the entire rectangle before the compositor clips it.
A 4320×4320 source with 12 full-screen frames therefore costs 223,948,800
pixels of decode work even when the output is 512×512. The first-frame
fallback still decodes one frame and must pass the ordinary pixel and
memory caps; a failure there remains an error, not a promised 200.

With `OXIMG_TIMING=1`, successful GIF calls emit a dedicated
`oximg: gif-animation {JSON}` stderr line containing `outcome`,
`source_frames`, `decode_work`, `encode_work`, and `submitted_frames`.
`encode_work` is the pre-encode upper bound, and `submitted_frames` counts
frames handed to the encoder, which may merge them further. Work fields
are null when animation is disabled or the output target is not WebP:
those policies do not scan the source. `oximg-ctl resize` exposes this
line as `gif_animation` in its JSON. See [the outcome codes](docs/features/formats.md#gif-animation-decisions).

`OXIMG_METRICS=1` exposes `oximg_gif_output_total{outcome}` for the same
decisions, including budget fallbacks. It counts successful pipeline
calls (still GIFs included), not coalesced followers or errors. Collect
work reports on your corpus before choosing a decode-work cap; no
universal threshold is inferred from the small benchmark corpus.

One caveat on bytes: animated WebP wins hugely on photographic and
video-like GIFs (4–30% of the source across the corpus) but can *lose*
on small flat-graphics ones, where GIF's tiny palette is exactly what
LZW compresses best — a measured 25 KB, 8-frame cartoon comes back at
41 KB. oximg re-encodes whatever it is asked to, in every format; if
a caller has such sources, serving them at their own size gains nothing
and `OXIMG_GIF_ANIMATION=0` is the cheaper answer.

The estimated-memory cap (`OXIMG_MAX_DECODED_BYTES`) applies here too,
and degrades rather than refusing for the same reason: a still of the
same GIF fits under any cap that admits one frame. Frames are
composited, resized and handed to the encoder one at a time, so *our*
staging is a function of the canvas alone — but libwebp's animation
encoder retains every frame it has compressed until the container is
assembled, so peak memory does grow with the animation. The estimate
prices that retained output at six bytes per encoded pixel (4.5 measured
on noise frames, against 0.11 across the corpus: noise is what a hostile
upload chooses), plus the encoder's own canvases, which makes it
`OXIMG_MAX_ANIM_WORK`, not the canvas, that bounds it.

### Pixel pipeline

| Variable | Default | Meaning |
|---|---|---|
| `OXIMG_AUTO_ROTATE` | `1` | `0` serves the stored orientation |
| `OXIMG_ICC` | `1` | `0` strips source ICC profiles and converts CMYK naively instead of through their profile |
| `OXIMG_RESIZE` | `linear` | `srgb` resizes in sRGB space instead of linear light |
| `OXIMG_RESIZE_BACKEND` | `kernel` | `fir` selects the portable fast_image_resize convolution instead of the platform SIMD kernel |
| `OXIMG_OVERLAP` | `auto` | JPEG decode fused with resize+encode on a second thread (~-20% single-request latency); `auto` fuses while `2 x active requests <= visible CPUs`. Bytes are identical either way |
| `OXIMG_PAR` | `1` | Resize threads per request |
| `OXIMG_DCT_MARGIN` | unset | Decode-size headroom over the target: shrink-on-load, off by default. It is a **speed** knob. Scored against a lossless ground truth (100 DIV2K photographs, linear-light Lanczos reference, [dct_sweep.py](bench/quality/dct_sweep.py)), full decode is the best cell at every ratio from 2x to 14x. On a 5.3x downscale the 1.7 that used to be the default selects libjpeg's 3/8 scale: 6.4 SSIMULACRA2 points below a full decode on average, 42 on the worst image, for the same output size and the same bytes. The 1/2 scale costs 7.1 points at 2x and 2.7 at 4x. Only 6/8 stays within 0.5 at every ratio where it is reachable. Against an sRGB-space reference the 1/4 and 1/2 scales score higher than a full decode instead, so the reference decides that comparison ([#60](https://github.com/oximg/oximg/issues/60)). Set it to trade quality for decode time on large sources. The **buffered** paths ignore the default and keep 1.7 — CMYK/YCCK JPEG and WebP stage a whole frame at the decode size, so there the shrink caps peak RSS (WebP 21.7 MB against 133.9 MB full-size) rather than costing throughput; an explicit value still applies to them |
| `OXIMG_LINEAR_SHRINK` | `1` | With `OXIMG_DCT_MARGIN` unset, a 4:2:0 or grayscale JPEG whose half-size decode still leaves 1.9x for the resampler decodes luma at 1/2 scale. That is a reduction of about 3.8x or more, e.g. a 2040-wide photo into 512. The decode keeps the full 8x8 IDCT a full decode runs and averages each 2x2 in linear light, instead of running libjpeg's gamma-space 4x4 IDCT. Against a lossless ground truth (100 DIV2K photographs, q92 4:2:0 sources, linear-light reference) it costs 0.3 SSIMULACRA2 on average at 4x (worst image -0.99) and nothing measurable from 5.3x up; libjpeg's own 1/2 costs 2.7 (worst 24). Server CPU per request at fit 512 drops 11-14% on Zen 4 and about 12% on Apple M2. Smaller reductions are untouched, and so are 4:2:2 and 4:4:4 sources: their reduced chroma pairs badly with linear luma (4x: -0.94 and -0.69 on average, worst images -6.6 and -4.1). `0` decodes at full size for every reduction |
| `OXIMG_WEBP_DECODE_THREADS` | `1` | `0` disables libwebp's two-thread decode pipelining |
| `OXIMG_AVIF_DECODE_THREADS` | arch-dependent | dav1d workers: 2 on x86-64 (SMT absorbs the second thread), 1 on aarch64 |
| `OXIMG_TIMING` | unset | Print per-stage timing lines to stderr |

## Deployment

The primary hosted targets are **Cloud Run**, **Cloudflare Containers**
and **Cloudflare Workers** (experimental, wasm). Render, Railway and
Fly.io are next. [Deployment targets](docs/deploy-targets.md) compares
them with measured cost per transform and cold start, and
[`deploy/`](deploy/) holds a deploy script or config for each.

Per-platform guides live in [`docs/`](docs/):

- [Cloudflare Containers & Workers](docs/deploy-cloudflare.md) — the
  released image behind a Worker with URL-hashed instances, the
  container-sleep pitfall, and what the wasm build can and cannot do.
- [Docker / docker-compose](docs/deploy-docker.md) — tag pinning
  (`latest` rebuilds on every main push), read-only mounts, remote
  origins, graceful `docker stop`, building tuned images.
- [Kubernetes](docs/deploy-kubernetes.md) — an example Deployment
  with probes, resource limits (the worker count follows the cgroup
  CPU quota), security context, rolling-update drain behavior, and
  restoring cross-pod request coalescing via ingress URI hashing.
- [Cloud Run & serverless containers](docs/deploy-cloud-run.md) —
  the `PORT` contract, remote-origin mode, `gs://` with the service
  identity, concurrency-vs-vCPU sizing, and why per-process request
  coalescing yields nothing on scaled-out shapes.

The short version for every platform: pin an image version, put a CDN
in front (responses carry a 1-year `Cache-Control`), give the process
whole CPUs, and allow ≥10s of shutdown grace so in-flight encodes
drain.

## Not yet implemented (out of PoC scope)

- JXL output (the `@jxl` token is reserved and returns a clear error)
- Animated output from an animated **AVIF or WebP** source (those render
  their first frame; animated GIF sources do animate — see
  [Animation](#animation))
- GIF output (GIF is decode-only; `@gif` returns a clear error and GIF
  sources default to WebP)
- Response caching

## Roadmap

Rough order, subject to change (experimental PoC):

- **Per-image output format selection** — choose quantized-PNG vs
  WebP per image rather than per deployment
  ([#6](https://github.com/oximg/oximg/issues/6)).
- **JXL output** once a maintained encoder binding stabilizes.
- **Response caching** (keyed on the resolved URL + format).

## Status

Experimental PoC — APIs and the HTTP interface will change without
notice. The `@oximg` npm package is a name reservation.

## License

[Apache-2.0](LICENSE).

The compiled binary statically links third-party code (jpegli —
BSD-3-Clause, Highway — Apache-2.0, mozjpeg/libjpeg-turbo — IJG). Their
license texts and required notices are bundled in
[THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md), generated with
`cargo about`. Dependency licensing is gated in CI by `cargo deny`
([deny.toml](deny.toml)).
