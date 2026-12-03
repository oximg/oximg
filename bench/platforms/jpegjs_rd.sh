#!/usr/bin/env bash
# Bytes at equal SSIMULACRA2, jpeg-js against oximg's wasm encoders.
# Each source is encoded at q 30..95 by all four (jpegjs_ab.mjs sweep)
# and scored against itself. Per image, log(bytes) is interpolated at
# each target score; the table is the geometric mean of the size change
# against jpeg-js, over the images where both reach that score.
#
#   bench/platforms/jpegjs_rd.sh oximg.wasm JPEGJS_DIR OUT_DIR src.png|src.jpg ...
#
# Needs magick, node, python3, and an ssimulacra2 CLI ($SSIM2, default
# `ssimulacra2`; the last number it prints, sign included, is the score:
# a badly degraded image scores below 0).
set -euo pipefail
wasm=$1 jpegjs=$2 out=$3
shift 3
here=$(cd "$(dirname "$0")" && pwd)
# The sweep and the scoring glob every file under OUT_DIR, so a reused
# one would mix an earlier run's images into this run's table.
if [ -e "$out" ] && [ -n "$(ls -A "$out")" ]; then
  echo "jpegjs_rd.sh: $out is not empty; give each run its own OUT_DIR" >&2
  exit 2
fi
mkdir -p "$out/ref" "$out/enc"
for f in "$@"; do
  n=$(basename "${f%.*}")
  magick "$f" -strip ppm:"$out/ref/$n.ppm"
  magick "$out/ref/$n.ppm" "$out/ref/$n.png"
done
node "$here/jpegjs_ab.mjs" sweep "$wasm" "$jpegjs" "$out/enc" "$out"/ref/*.ppm
export SSIM2=${SSIM2:-ssimulacra2} out
find "$out/enc" -name '*.jpg' -print0 |
  xargs -0 -P "$(nproc 2>/dev/null || sysctl -n hw.ncpu)" -I{} sh -c '
    f={}; n=$(basename "$f" .jpg)
    s=$($SSIM2 "$out/ref/${n%%__*}.png" "$f" | grep -oE -- "-?[0-9]+(\.[0-9]+)?([eE][-+]?[0-9]+)?" | tail -1)
    echo "$n $(wc -c <"$f") $s"' >"$out/scores.txt"
python3 - "$out/scores.txt" <<'EOF'
import collections, json, math, sys
pts = collections.defaultdict(list)
for line in open(sys.argv[1]):
    name, size, score = line.split()
    img, enc, _q = name.split("__")
    pts[img, enc].append((float(score), math.log(int(size))))
def at(p, t):
    p = sorted(p)
    for (s0, b0), (s1, b1) in zip(p, p[1:]):
        if s0 <= t <= s1 and s1 > s0:
            return b0 + (b1 - b0) * (t - s0) / (s1 - s0)
imgs = sorted({i for i, _ in pts})
for t in (60, 70, 80, 85):
    row = {}
    for enc in ("jpegli", "mozfast", "mozsmall"):
        d = [b - a for i in imgs
             if (a := at(pts[i, "jpegjs"], t)) is not None and (b := at(pts[i, enc], t)) is not None]
        row[enc] = {"vs_jpegjs_pct": round((math.exp(sum(d) / len(d)) - 1) * 100, 1), "n": len(d)} if d else None
    print(json.dumps({"ssimulacra2": t, **row}))
EOF
