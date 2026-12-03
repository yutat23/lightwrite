//! Builds PCRE2 from the sources the Swift app already uses (Sources/CPCRE2), with the same
//! settings, when the `bundled-pcre2` feature is on. The macOS app links the Rust core next to
//! SwiftPM's CPCRE2, so the FFI crate turns the feature off and uses those symbols instead.

use std::env;
use std::path::PathBuf;

fn main() {
    if env::var_os("CARGO_FEATURE_BUNDLED_PCRE2").is_none() {
        return;
    }
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../Sources/CPCRE2");
    println!("cargo:rerun-if-changed={}", root.display());

    println!("cargo:rerun-if-env-changed=LIGHTWRITE_SKIP_PCRE2");
    let target = env::var("TARGET").unwrap();
    let msvc = target.contains("msvc");
    if env::var_os("LIGHTWRITE_SKIP_PCRE2").is_some() {
        // For `cargo check` against a target with no C compiler here (Windows from a Mac).
        // Anything linked from such a build lacks the `pcre2_*_8` symbols.
        println!("cargo:warning=LIGHTWRITE_SKIP_PCRE2 is set: PCRE2 is not compiled for {target}");
        return;
    }

    let mut build = cc::Build::new();
    build
        .include(root.join("include"))
        .include(root.join("src"))
        .define("HAVE_CONFIG_H", None)
        .define("PCRE2_CODE_UNIT_WIDTH", "8")
        .define("PCRE2_STATIC", None)
        .define("SUPPORT_UNICODE", None)
        .define("SUPPORT_JIT", None)
        .define("HAVE_STDINT_H", None)
        .define("HAVE_INTTYPES_H", None)
        .define("HAVE_LIMITS_H", None)
        .define("HAVE_STRING_H", None)
        .define("HAVE_STDLIB_H", None)
        .warnings(false);
    if !msvc {
        build.define("HAVE_UNISTD_H", None).define("HAVE_BUILTIN_MUL_OVERFLOW", None);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join("src"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "c"))
        .collect();
    files.sort();
    build.files(files).compile("pcre2");
}
