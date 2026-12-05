use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=NHSPICE_NATIVE_LIB_DIR");
    let Some(directory) = env::var_os("NHSPICE_NATIVE_LIB_DIR").map(PathBuf::from) else {
        panic!("Set NHSPICE_NATIVE_LIB_DIR to the NHSPICE native shared build directory");
    };
    let target = env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    let (link_name, runtime_name) = match target.as_str() {
        "windows" => ("ngspice.lib", "ngspice.dll"),
        "linux" => ("libngspice.so", "libngspice.so"),
        _ => panic!("NHSPICE shared target is unsupported: {target}"),
    };
    let link = directory.join(link_name);
    let runtime = directory.join(runtime_name);
    assert!(
        directory.is_absolute() && link.is_file() && runtime.is_file(),
        "Expected build-owned NHSPICE native artifacts in {}",
        directory.display()
    );
    println!("cargo:rerun-if-changed={}", link.display());
    println!("cargo:rerun-if-changed={}", runtime.display());
    println!("cargo:rerun-if-changed=../../src/nhspice/nhspice.h");
    println!("cargo:rustc-link-search=native={}", directory.display());
    println!("cargo:rustc-link-lib=dylib=ngspice");
}
