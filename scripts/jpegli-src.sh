#!/usr/bin/env bash
# Fetches jpegli's sources for crates/jpegli-sys: the google/jpegli
# submodule, then only the nested submodules the jpegli-static build
# reads. `git submodule update --init --recursive` also works, but pulls
# jpegli's testdata, googletest, libpng, lcms, sjpeg and zlib as well.
set -euo pipefail
cd "$(dirname "$0")/.."
git submodule update --init --depth 1 crates/jpegli-sys/jpegli
# highway and libjpeg-turbo's headers are compiled in; skcms is only
# required at configure time (see crates/jpegli-sys/build.rs).
git -C crates/jpegli-sys/jpegli submodule update --init --depth 1 \
  third_party/highway third_party/libjpeg-turbo third_party/skcms
