use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set"));
    let engine = PathBuf::from("../linuxdoom-1.10");
    let sdk =
        PathBuf::from(env::var_os("WASI_SDK_PATH").unwrap_or_else(|| "/opt/wasi-sdk-20.0".into()));
    let clang = sdk.join("bin/clang");
    let ar = sdk.join("bin/llvm-ar");
    let flags = "-O2 -MMD -MP -Wno-absolute-value -Wno-logical-not-parentheses -Wno-sizeof-pointer-memaccess -Wno-uninitialized -Wno-pointer-sign -Wno-incompatible-pointer-types -Wno-unsequenced -Wno-unused-but-set-variable -Wno-unused-const-variable -Wno-unused-variable -Wno-implicit-function-declaration -DHEADLESS -D_WASI_EMULATED_PROCESS_CLOCKS -DWASISDK -DNEBULA -DQUIET_XQD";

    println!("cargo:rerun-if-changed={}", engine.display());
    println!("cargo:rerun-if-changed=doom_bridge.c");
    println!("cargo:rerun-if-env-changed=WASI_SDK_PATH");
    let status = Command::new("make")
        .arg("-C")
        .arg(&engine)
        .arg(format!("O={}", out.display()))
        .arg(format!("CC={}", clang.display()))
        .arg(format!("AR={}", ar.display()))
        .arg(format!("CFLAGS={flags}"))
        .arg(out.join("libdoom.a"))
        .status()
        .expect("failed to run make for DOOM");
    assert!(status.success(), "DOOM engine build failed");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=doom");
}
