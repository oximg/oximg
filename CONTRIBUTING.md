# Contributing

Small fixes can go straight to a PR. For anything larger, open an
issue first — the docs in this repo carry a lot of intent, and a short
conversation up front usually saves a rewrite.

## Build prerequisites

A stable Rust toolchain and a C/C++ toolchain, plus two tools the
**default** features already require:

- **cmake** — `crates/jpegli-sys` builds the jpegli C++ encoder from
  source.
- **nasm** — `mozjpeg-sys` assembles mozjpeg's SIMD.

So `cargo build --release` fails without them even with AVIF off.
Debian/Ubuntu: `sudo apt-get install cmake nasm`. macOS:
`brew install cmake nasm`. Alpine (musl) also needs the kernel
headers, for Highway's perf counters:
`apk add build-base cmake nasm linux-headers`.

jpegli's sources are the google/jpegli git submodule under
`crates/jpegli-sys/`. After cloning, run `scripts/jpegli-src.sh`: it
fetches the submodule and the three nested ones the build reads.
`git submodule update --init --recursive` works too, but also pulls
jpegli's test data and the third-party trees it does not build.

The `avif` feature additionally needs `pkg-config` itself, plus
SVT-AV1 >= 4.1 and dav1d visible to it (Debian/Ubuntu:
`sudo apt-get install pkg-config libdav1d-dev`; SVT-AV1
4.1 is usually too new to be packaged, so CI and the Dockerfile build
a pinned post-4.1 revision from source — the `SVT_AV1_REV` in
[.github/workflows/ci.yml](.github/workflows/ci.yml); build that
revision to match CI exactly). Everything else builds from crates.io
with no system libraries.

The MSRV is **Rust 1.90** (`rust-version` in Cargo.toml, bounded by
pic-scale and enforced by the CI `msrv` job).

## Build features

| Build | What it is |
|---|---|
| default (= `server`) | The `oximg` binary, `oximg-ctl`, and the full HTTP stack |
| `--no-default-features` | Library only — the `pipeline` API without axum/tokio/reqwest |
| `--features avif` | AVIF encode (SVT-AV1) and decode (dav1d) |
| `--features bench-internals` | Re-exposes internals for the bench tools under `bench/tools/` (compiled as examples; not public API) |

## Running the tests

```sh
cargo test --release                    # default features
cargo test --release --features avif    # if the AVIF toolchain is installed
```

What the suites assume — and deliberately don't:

- **No network.** The remote-source tests (`tests/remote_api.rs`)
  spin up local fake origins and a fake GCS metadata server; nothing
  reaches the internet.
- The server suites spawn the compiled binary on an OS-assigned port
  (`PORT=0`), so `cargo test` builds the binary as a side effect and
  never collides on a fixed port. `oximg-ctl` does the same, and
  `tests/ctl.rs` drives it as an agent would (JSON on stdout).
- All fixtures are committed under `tests/fixtures/` — no downloads,
  no generation step.
- The [S3 harness](tools/s3-harness/README.md) provides a loopback
  signature-checking store and JSON checks through `oximg-ctl`, including
  delayed/truncated error bodies, retries and key limits. Its scenarios
  also run in `tests/s3_harness.rs`; AWS credentials are never required.
- Library-level tests share one process-wide config (a `OnceLock`),
  so env-dependent tests funnel through a single `init()` — see the
  note at the top of `tests/remote_api.rs` before adding one.

## What CI checks before merge

The [CI workflow](.github/workflows/ci.yml) gates every PR on:

- `cargo fmt --check`
- clippy with `-D warnings` in four feature configurations:
  `--all-targets` (default), `--all-targets --features avif`,
  `--examples --features avif,bench-internals` (the bench tools), and
  `--no-default-features --features avif` (the library must build
  without the HTTP stack)
- `cargo test --release` with default features and with `avif` — on
  **both amd64 and arm64** (the NEON kernels are production code)
- a runtime smoke of the examples
- **MSRV**: `cargo check --release --all-targets` on Rust 1.90
- **Coverage**: `cargo llvm-cov --release --features avif
  --fail-under-lines 80` — a collapse detector, not a target (the
  suite currently sits around 86%)
- the **Ruby gem** suites on Ruby 3.2 and 3.4, plus the same suites
  against a musl build on Alpine
- **License compliance**
  ([compliance.yml](.github/workflows/compliance.yml)):
  `cargo deny check`, and `THIRD-PARTY-LICENSES.md` must match the
  dependency tree — after adding or bumping a dependency, regenerate
  it:

  ```sh
  cargo install cargo-about@0.9.2 --locked --features cli   # CI pins 0.9.2
  cargo about generate --features avif about.hbs -o THIRD-PARTY-LICENSES.md
  ```

  See [Third-party notices](#third-party-notices) when a check about
  license notices fails.

The short local loop that catches most of it:

```sh
cargo fmt --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release
```

`scripts/check.sh quick` runs the same three, plus a check that the fuzz lockfile is current, on the `agent` profile
(release codegen without fat LTO, so an edit relinks in seconds instead
of ~100 s); `scripts/check.sh full` runs everything CI's amd64 test job
does, on release. Both print one JSON summary.

## Third-party notices

Every artifact (release archive, platform gem, Docker image) ships
the license notices of the code inside it. Three checks can fail on a
normal PR. Each failure message says what to do.

- **`tests/third_party_notices.rs`** (part of `cargo test`). A new
  dependency links C code: a `-sys` crate builds a vendored library,
  or a build script compiles C. cargo-about only reads the license that
  a crate declares, so it misses code under another license in the
  same crate. The test lists the library and the crate. Find the
  license file of that code in the crate's sources, add a row to
  `LINKED`, pin the file in `about.toml`, and regenerate the bundle.
- **docker.yml, "Dynamic libraries are the expected ones".** The
  binary in the image now needs a shared library the check does not
  know, often from a new apt package. If its Debian package keeps
  `/usr/share/doc/<package>/copyright`, add the name to the list. If
  the Dockerfile builds or copies the library, copy its license files
  into the image too, and add them to the check before it.
- **ci.yml, rubygem-musl, "Build the musl binary in Alpine".** The
  musl build is static, so musl is inside the binary and its COPYRIGHT
  is in the bundle under a `## musl libc <version>` heading. The job
  reads the version that rustc links. rust:alpine follows Rust stable,
  so this can fail on a PR that changed nothing here, after rustc moves
  to a new musl. Put `COPYRIGHT` from that musl tag in the musl section
  of `about.hbs`, then regenerate the bundle.

Before a new license joins the allow list in `deny.toml`, read what
it asks for binary distribution. Some ask for more than the text,
like the IJG sentence at the top of the bundle.

## Control CLI

`oximg-ctl` is the JSON control plane over the real `oximg` binary:
spawn the server, GET a path, probe, resize, sign, or walk a fixture
matrix. stdout is one JSON object (except `--help` and `--version`).
Docker images still copy only `oximg`. The compressed feature map (how
to reach a behavior and what proof looks like) is
[`docs/features/`](docs/features/). Agents must follow
[`.claude/skills/verify/SKILL.md`](.claude/skills/verify/SKILL.md)
(the Cursor and Grok skills point there): `cargo test` green is not
done until ctl JSON matches the map.

```sh
cargo build --release                 # both oximg and oximg-ctl
./target/release/oximg-ctl get /resize/100/100/photo.jpg
./target/release/oximg-ctl matrix --source photo.jpg --box 100x100
cargo test --release --test ctl
```

## The Ruby gems

`rubygem/oximg` (drives the binary) and `rubygem/oximg-rails` (builds
and signs URLs for the server) — see
[rubygem/README.md](rubygem/README.md) for the packaging story. Both
suites run against a real oximg build rather than a stub — the CLI
grammar and the signing scheme are the contracts between the two
languages, and a stub would agree with whatever the gem believes:

```sh
cargo build    # debug is fine; the tests find target/{debug,release}/oximg
cd rubygem/oximg && bundle install && bundle exec rake test
cd ../oximg-rails && bundle install && bundle exec rake test
```

Ruby >= 3.2 (the declared floor; CI also runs the current release).
Without a binary the integration tests skip rather than fail, so the
unit halves stay runnable on a machine with no Rust toolchain;
`OXIMG_BIN` points the gem at any other binary.

## Fuzzing

The hand-written parser layer has two `cargo fuzz` targets under
`fuzz/` (`options_parse`, `probe`), smoke-fuzzed by CI on every
`main` push and dug into weekly. Locally (nightly toolchain):

```sh
cargo +nightly fuzz run options_parse
```

A crashing input uploaded by a red CI run reproduces with
`cargo fuzz run <target> <artifact>`.

## Changelog

User-visible changes get an entry under `[Unreleased]` in
[CHANGELOG.md](CHANGELOG.md) (Keep a Changelog format);
internal-only changes don't.
