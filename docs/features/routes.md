# Routes

## Positional

`GET /resize/{w}/{h}/{*file}`

- `{file}` may span directories. `.` / `..` / empty / `\?/#` / control
  bytes → 400. A local path that escapes `IMAGES_DIR` → 404.
- `0` on one axis is unconstrained (`/resize/750/0/…` is width-only).
  Both axes zero → 400. Each axis 1–8192.
- Optional `@{fmt}` suffix on the filename (`jpg`/`jpeg`/`png`/`webp`/
  `avif`). Exact token only: `photo@2x.jpg` is a filename. `@gif` and
  `@jxl` → 400. An unknown `@bogus` is left in the filename — 404 only
  if that literal file is absent; a file actually named `photo.jpg@bogus`
  is served.
- Signed form: `GET /{sig}/resize/{w}/{h}/{*file}` when `OXIMG_KEY` and
  `OXIMG_SALT` are set. Unsigned → 403.

```sh
oximg-ctl get /resize/100/100/photo.jpg --expect 200
oximg-ctl get /resize/750/0/photo.jpg
oximg-ctl get /resize/100/100/photo.jpg@webp
oximg-ctl sign /resize/100/100/photo.jpg --key "$OXIMG_KEY" --salt "$OXIMG_SALT"
```

### Resize modes

`GET /resize/{mode}/{w}/{h}/{*file}`, where `{mode}` is a fixed word.
A URL without a word is the fit above. There is no `inside` word.

| Word | Output |
|---|---|
| `crop` | Cover the box, then crop the centre to the box's shape. A source smaller than the box is only cut to the box's shape. `crop:{anchor}` keeps another part (below). |
| `outside` | Cover the box and keep the whole image. One side matches the box, the other is longer, up to 8192 px. A source smaller than the box keeps its size. |

- No mode enlarges.
- A mode needs both axes: a `0` axis → 400 (`crop needs both width
  and height`).
- Any other word is not a mode. It reaches the route above, where it
  is not a number → 400.
- `@{fmt}`, the axis limits and `{file}` work as above.
- The word is part of the signed path: `/{sig}/resize/crop/{w}/{h}/{*file}`.
  A signature for `/resize/100/100/x.jpg` does not authorize
  `/resize/crop/100/100/x.jpg`.

```sh
oximg-ctl get /resize/crop/100/100/photo.jpg      # 200×150 source → 100×100
oximg-ctl get /resize/crop/300/300/photo.jpg      # → 150×150, never enlarges
oximg-ctl get /resize/outside/100/100/photo.jpg   # → 133×100
oximg-ctl get /resize/crop/100/0/photo.jpg --expect 400
```

### Crop anchors

`crop:{anchor}` keeps another part of the image instead of the
centre. The anchor is part of the fixed word.

| Word | Keeps |
|---|---|
| `crop:top`, `crop:bottom` | the top or bottom edge |
| `crop:left`, `crop:right` | the left or right edge |
| `crop:top-left`, `crop:top-right`, `crop:bottom-left`, `crop:bottom-right` | that corner |

- The image overflows the box on one axis only, so only that axis
  moves the crop. On a wide image `crop:top-left` gives the same bytes
  as `crop:left`, and `crop:top` gives the same bytes as `crop`.
- `%3A` (or `%3a`) is the same as `:`, because
  `encodeURIComponent("crop:top")` gives `crop%3Atop`. Both spellings
  return the same bytes.
- The mode words are `crop`, `outside` and the eight above, and
  nothing else. Any other word is not a mode and gets the 400 above:
  `crop:center` (plain `crop` is the centre), `outside:top` (outside
  does not crop), and `crop:left-top` (the vertical word comes first).
- The anchor is signed with the word: a signature for
  `/resize/crop:top/…` does not authorize `/resize/crop/…` or
  `/resize/crop:bottom/…`. As for any path, the signature is over the
  decoded form, so it also covers `/resize/crop%3Atop/…`.

```sh
oximg-ctl get /resize/crop:left/100/100/photo.jpg     # 100×100, left edge
oximg-ctl get /resize/crop%3Aleft/100/100/photo.jpg   # the same bytes
oximg-ctl get /resize/crop:top/100/20/photo.jpg       # 100×20, top edge
oximg-ctl get /resize/crop:center/100/100/photo.jpg --expect 400
oximg-ctl get /resize/crop:top/100/0/photo.jpg --expect 400
```

## Options (Cloudflare Images grammar)

Mounted only when `OXIMG_OPTIONS_PREFIX` is set (e.g. `/image`,
`/cdn-cgi/image`). Colliding with `/health`, `/metrics`, `/resize` is
fatal at boot.

`GET {prefix}/{options}/{*file}`

- `options` is `key=value,key=value`. Keys: `width`, `height` (1–8192,
  at least one required), `quality` (1–100), `format`
  (`jpeg|png|webp|avif|auto`). Unknown or duplicate keys → 400 naming
  the key (Cloudflare silently ignores; a dropped `fit=cover` would
  change pixels, so fail-closed is deliberate).
- Filename is literal: no `@{fmt}` on this route. `format=` owns the
  choice; absent/`auto` = same negotiation as a bare positional URL.
- Signed form: `GET /{sig}{prefix}/{options}/{*file}`. The signed
  material is the percent-decoded path, raw option order included.

```sh
oximg-ctl --env OXIMG_OPTIONS_PREFIX=/image \
  get /image/width=100,quality=80/photo.jpg
```

## Always on / opt-in

| Path | When | Notes |
|---|---|---|
| `GET /health` | always | body `ok`; used by `oximg-ctl` spawn |
| `GET /metrics` | `OXIMG_METRICS=1` | Prometheus text; **outside** the signing scheme |
| `OPTIONS` on image routes | always | 204, `Allow: GET, HEAD, OPTIONS`. Not signature-checked. oximg does not emit CORS headers |

## Precedence (output format)

explicit `@{fmt}` / `format=` > `Accept` negotiation (`OXIMG_AUTO_FORMAT`) > source format (GIF → WebP).

Negotiation off (default): no `Vary`. Negotiation on: `Vary: Accept` on every 200, including explicit-format responses.

## Signing

imgproxy-style: `base64url(HMAC-SHA256(key, salt || path))` over the
percent-decoded path, unpadded. One signature covers every
percent-encoding of that same decoded path (`%2F` vs `/`). It does
**not** cover a different `@{fmt}` — `/photo.jpg` and
`/photo.jpg@webp` are different signed material. Vectors in
`tests/server.rs` (`signing_gate`) and
`rubygem/oximg-rails/test/server_signer_test.rb` — `oximg-ctl sign`
must match them.

`/metrics` also exposes `oximg_gif_output_total{outcome}`: successful GIF
pipeline calls by [output decision](formats.md#gif-animation-decisions),
including still fallbacks. Coalesced followers and errors do not increment
it; the ordinary request counters still count HTTP responses.
