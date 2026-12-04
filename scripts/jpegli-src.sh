#!/usr/bin/env bash
# Fetches jpegli's sources for crates/jpegli-sys: the libjxl submodule,
# then only the nested submodules the jpegli-static build reads.
# `git submodule update --init --recursive` also works, but pulls
# libjxl's testdata, googletest, libpng, lcms and sjpeg as well.
set -euo pipefail
cd "$(dirname "$0")/.."
git submodule update --init --depth 1 crates/jpegli-sys/libjxl
# skcms is required at configure time; brotli is found on the system
# when missing, which only some hosts have, so it is fetched too.
git -C crates/jpegli-sys/libjxl submodule update --init --depth 1 \
  third_party/highway third_party/brotli third_party/skcms third_party/libjpeg-turbo
