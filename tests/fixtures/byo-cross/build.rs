use std::{env, path::PathBuf, process::Command};

fn main() {
    assert_eq!(env::var("TARGET").unwrap(), "x86_64-pc-windows-gnu");
    assert_ne!(env::var("HOST").unwrap(), env::var("TARGET").unwrap());
    println!("cargo:rerun-if-changed=answer.c");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let object = out.join("answer.o");
    let archive = out.join("libanswer.a");
    assert!(Command::new("x86_64-w64-mingw32-gcc")
        .args(["-c", "answer.c", "-o"])
        .arg(&object)
        .status()
        .expect("cannot launch x86_64-w64-mingw32-gcc")
        .success());
    assert!(Command::new("x86_64-w64-mingw32-ar")
        .arg("crs")
        .arg(archive)
        .arg(object)
        .status()
        .expect("cannot launch x86_64-w64-mingw32-ar")
        .success());
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=answer");
}
