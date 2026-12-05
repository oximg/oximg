//! Builds jpegli-static (and the highway it needs) from the
//! google/jpegli submodule with cmake, and links it with the C++ runtime of the
//! *target*.
//!
//! The binding this replaces chose that runtime with `#[cfg(target_os)]`,
//! which in a build script is the host: a Linux host cross-compiling to
//! wasm asked for libstdc++, which wasi-sdk does not ship. Everything
//! target-dependent here reads `CARGO_CFG_*` instead.

use std::env;
use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let source = manifest.join("jpegli");
    if !source.join("lib/jpegli").is_dir() {
        panic!(
            "{} is empty: run scripts/jpegli-src.sh (the submodule and the nested ones \
             the build reads; see crates/jpegli-sys/README.md)",
            source.display()
        );
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if let Ok(p) = std::thread::available_parallelism() {
        env::set_var("CMAKE_BUILD_PARALLEL_LEVEL", p.to_string());
    }

    let mut config = cmake::Config::new(&source);
    config
        .define("BUILD_SHARED_LIBS", "OFF")
        .define("BUILD_TESTING", "OFF")
        .define("JPEGLI_ENABLE_TOOLS", "OFF")
        .define("JPEGLI_ENABLE_DOXYGEN", "OFF")
        .define("JPEGLI_ENABLE_MANPAGES", "OFF")
        .define("JPEGLI_ENABLE_BENCHMARK", "OFF")
        .define("JPEGLI_ENABLE_JNI", "OFF")
        .define("JPEGLI_ENABLE_SJPEG", "OFF")
        .define("JPEGLI_ENABLE_OPENEXR", "OFF")
        .define("JPEGLI_ENABLE_FUZZERS", "OFF")
        // configure needs a CMS even though jpegli-static does not link
        // one: the bundled skcms, so lcms2 is never taken from the host.
        .define("JPEGLI_ENABLE_SKCMS", "ON")
        // The bindings are the libjpeg 8 ABI (JPEG_LIB_VERSION 80): the
        // struct layout differs from google/jpegli's default of 62.
        .define("JPEGLI_LIBJPEG_LIBRARY_SOVERSION", "8")
        .define("JPEGLI_LIBJPEG_LIBRARY_VERSION", "8.2.2")
        .build_target("jpegli-static");
    if arch == "wasm32" {
        // jpegli's error.cc includes <setjmp.h> without calling setjmp,
        // and wasi-libc refuses the header unless wasm exception
        // handling is on: shim-include/setjmp.h is empty.
        config.cxxflag(format!(
            "-isystem {}",
            manifest.join("shim-include").display()
        ));
    }
    let out = config.build().join("build");

    println!(
        "cargo:rustc-link-search=native={}",
        out.join("lib").display()
    );
    println!(
        "cargo:rustc-link-search=native={}",
        out.join("third_party/highway").display()
    );
    println!("cargo:rustc-link-lib=static=jpegli-static");
    println!("cargo:rustc-link-lib=static=hwy");

    // Any rerun-if line turns off cargo's default whole-package tracking,
    // so name the native sources too: a submodule bump must rerun cmake.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=jpegli");
    println!("cargo:rerun-if-changed=shim-include");
    // cc's convention: CXXSTDLIB names the runtime, empty means none.
    println!("cargo:rerun-if-env-changed=CXXSTDLIB");
    let cxx = match env::var("CXXSTDLIB") {
        Ok(v) => (!v.is_empty()).then_some(v),
        Err(_) => default_cxx_runtime(&arch, &os, &target_env).map(str::to_owned),
    };
    if let Some(lib) = cxx {
        println!("cargo:rustc-link-lib={lib}");
    }
}

/// The C++ runtime a target's toolchain ships: libc++ for Apple,
/// FreeBSD, OpenBSD and wasm (wasi-sdk), `c++_shared` on Android, none
/// for MSVC (the linker finds it), libstdc++ elsewhere, NetBSD included
/// (its base compiler is GCC).
fn default_cxx_runtime(arch: &str, os: &str, target_env: &str) -> Option<&'static str> {
    if target_env == "msvc" {
        None
    } else if arch == "wasm32"
        || matches!(
            os,
            "macos" | "ios" | "tvos" | "watchos" | "visionos" | "freebsd" | "openbsd"
        )
    {
        Some("c++")
    } else if os == "android" {
        Some("c++_shared")
    } else {
        Some("stdc++")
    }
}
