# oximg-jpegli-sys

Raw FFI bindings to [jpegli](https://github.com/google/jpegli), the
libjpeg-compatible JPEG codec, built from source with cmake. This is
[oximg](https://github.com/oximg/oximg)'s binding; it replaces the
unmaintained `jpegli-sys` 0.1.0 and keeps its API (the `jpegli_*`
libjpeg entry points), so it is imported as `jpegli_sys`.

## Sources

`jpegli/` is a git submodule of [google/jpegli](https://github.com/google/jpegli)
pinned to `c7d342c25d3587ac0110c915989ad94f414b6c8d` (2026-11-18);
upstream has no tags. The version's build metadata names that commit.
In a checkout, fetch it with `scripts/jpegli-src.sh`: the submodule
plus the three nested ones the build reads (highway, libjpeg-turbo,
skcms). The published crate carries those sources.

0.1.0 built libjxl `3d6e26b` (2024-04-08), the commit `jpegli-sys`
0.1.0+0.10.2 built. google/jpegli keeps libjxl's history, so 0.2.0 is
the same code 58 jpegli commits later. Note for callers:
`jpegli_set_defaults` picks 4:2:0 since `f602da1` (2024-04-19), and
`jpegli_set_quality` picks its quant tables by the sampling in place
when it runs, so set the sampling factors before it. `jpegli_set_xyb_mode`,
`jpegli_set_cicp_transfer_function` and `jpegli_use_standard_quant_tables`
go before `jpegli_set_defaults`, which reads them (`src/lib.rs` has the
order in full).

## What differs from jpegli-sys 0.1.0

- jpegli's own API extensions are bound (0.3.0): `jpegli_set_distance`,
  `jpegli_set_psnr`, `jpegli_quality_to_distance`,
  `jpegli_enable_adaptive_quantization`, `jpegli_set_xyb_mode`,
  `jpegli_set_cicp_transfer_function`, `jpegli_set_progressive_level`,
  `jpegli_use_standard_quant_tables`, `jpegli_set_input_format` /
  `jpegli_set_output_format` (UINT8, UINT16, FLOAT; FLOAT16 is declared
  upstream but rejected) and `jpegli_bytes_per_sample`.
  `tests/api.rs` calls each one and checks its effect on the output.
- `jpegli_calc_jpeg_dimensions` has its real name; 0.1.0 and 0.2.0
  declared `jpegli_calc_jpegli_dimensions`, which cannot link.

- The C++ runtime is chosen by the **target**, not the host: libc++
  for Apple, FreeBSD, OpenBSD and wasm; `c++_shared` on Android;
  nothing on MSVC; libstdc++ elsewhere, NetBSD included. Set `CXXSTDLIB` to override it (empty for
  none), as with the `cc` crate.
- The build uses the bundled skcms, so configure never picks up a
  host lcms2 (it needs one CMS even though jpegli-static links none).
- On wasm32, an empty `shim-include/setjmp.h` stands in for wasi-libc's,
  which refuses to compile without wasm exception handling; jpegli
  includes the header but never calls `setjmp`.
- On `wasm32-unknown-unknown`, where `libc` has no `FILE`, `FILE` is an
  opaque type.

## License

The bindings are BSD-3-Clause (`LICENSE`, from jpegli-sys). jpegli and
the libraries it builds carry their own licenses inside `jpegli/`.
