//! Builds PCRE2 (`core/pcre2`, a pinned copy of the C sources) into the crate. The Rust core is
//! the app's only copy of PCRE2: the macOS app gets it through the FFI static library.

use std::env;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("pcre2");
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
