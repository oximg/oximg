# oximg-jpegli-sys

Raw FFI bindings to [jpegli](https://github.com/google/jpegli), the
libjpeg-compatible JPEG codec, built from source with cmake. This is
[oximg](https://github.com/oximg/oximg)'s binding; it replaces the
unmaintained `jpegli-sys` 0.1.0 and keeps its API (the `jpegli_*`
libjpeg entry points), so it is imported as `jpegli_sys`.

## Sources

`libjxl/` is a git submodule pinned to libjxl
`3d6e26b2e58a6069f9fee37b5ccef77567997b30`, the commit `jpegli-sys`
0.1.0+0.10.2 built, so output is byte-identical to it. The version's
build metadata names that commit. In a checkout, fetch it with
`scripts/jpegli-src.sh`: the submodule plus the four nested ones the
build reads (highway, brotli, skcms, libjpeg-turbo). The published
crate carries those sources.

## What differs from jpegli-sys 0.1.0

- The C++ runtime is chosen by the **target**, not the host: libc++
  for Apple, FreeBSD, OpenBSD and wasm; `c++_shared` on Android;
  nothing on MSVC; libstdc++ elsewhere, NetBSD included. Set `CXXSTDLIB` to override it (empty for
  none), as with the `cc` crate.
- On wasm32, an empty `shim-include/setjmp.h` stands in for wasi-libc's,
  which refuses to compile without wasm exception handling; jpegli
  includes the header but never calls `setjmp`.
- On `wasm32-unknown-unknown`, where `libc` has no `FILE`, `FILE` is an
  opaque type.

## License

The bindings are BSD-3-Clause (`LICENSE`, from jpegli-sys). jpegli and
the libraries it builds carry their own licenses inside `libjxl/`.
