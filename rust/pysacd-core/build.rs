//! Links the scarletbook C library for the `scarletbook` feature: the shared library of the
//! release pinned in `scarletbook.lock`, unpacked by `tools/scarletbook.py fetch` into the
//! directory named by `SCARLETBOOK_DIR` (`include/`, `lib/`). The static library is not used
//! here: it carries its own copy of Rust's standard library, which would clash with this
//! crate's. Without the feature nothing is linked and this script does nothing.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SCARLETBOOK_DIR");
    if env::var_os("CARGO_FEATURE_SCARLETBOOK").is_none() {
        return;
    }
    let dir = match env::var_os("SCARLETBOOK_DIR") {
        Some(d) => PathBuf::from(d),
        None => panic!("the `scarletbook` feature needs SCARLETBOOK_DIR (tools/scarletbook.py fetch --dest DIR)"),
    };
    let lib = dir.join("lib");
    let so = lib.join("libscarletbook_ffi.so.2");
    if !so.exists() {
        panic!("{} not found: the feature links the shared library of the pinned release", so.display());
    }
    // `-lscarletbook_ffi` needs the unversioned name: a link in OUT_DIR points at the soname's file.
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let link = out.join("libscarletbook_ffi.so");
    let _ = std::fs::remove_file(&link);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&so, &link).expect("linking libscarletbook_ffi.so");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=dylib=scarletbook_ffi");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
}
