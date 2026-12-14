use anyhow::{ensure, Result};
use std::{fs, path::Path};

pub fn left_source(value: u32) -> String {
    format!("pub fn value() -> u32 {{ {value} }}\n")
}

pub fn fixture(path: &Path, variant: &str) -> Result<()> {
    let vendor = variant.starts_with("vendor-");
    let dynamic = variant.starts_with("dynamic-");
    let procedural = variant.starts_with("macro-");
    let variant = if vendor || dynamic || procedural {
        let (_, edit) = variant.split_once('-').unwrap();
        ensure!(
            matches!(edit, "base" | "leaf" | "missing") || (vendor && edit == "bad-lock"),
            "unknown edit"
        );
        edit
    } else {
        ensure!(
            matches!(variant, "base" | "leaf" | "sibling" | "fail" | "core"),
            "unknown variant"
        );
        variant
    };
    fs::create_dir(path)?;
    fs::write(
        path.join("Cargo.toml"),
        "[workspace]\nresolver=\"2\"\nmembers=[\"left\",\"right\",\"app\"]\n",
    )?;
    let mut lock = String::from("version = 4\n");
    for name in ["app", "left", "right"] {
        let dir = path.join(name);
        fs::create_dir_all(dir.join("src"))?;
        let mut cargo = format!(
            "[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[dependencies]\n"
        );
        lock.push_str(&format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\n"
        ));
        let text = match name {
            "app" => {
                lock.push_str("dependencies = [\"left\", \"right\"]\n");
                cargo.push_str("left={path=\"../left\"}\nright={path=\"../right\"}\n");
                let expected = if variant == "fail" { 8 } else { 7 };
                let marker = if variant == "core" {
                    "// changed root\n"
                } else {
                    ""
                };
                format!("{marker}#[test] fn sum() {{ assert_eq!(left::value()+right::value(), {expected}); }}\n")
            }
            "left" => left_source(if variant == "leaf" { 6 } else { 3 }),
            _ => "pub fn value() -> u32 { 4 }\n".to_string(),
        };
        let text = if vendor && name == "left" {
            cargo.push_str("itoa=\"=1.0.19\"\n");
            lock.push_str("dependencies = [\"itoa\"]\n");
            if variant != "missing" {
                fs::write(
                    dir.join("src/number.rs"),
                    if variant == "leaf" { "6u32" } else { "3u32" },
                )?;
            }
            r#"pub fn value() -> u32 {
    itoa::Buffer::new().format(include!("number.rs")).parse().unwrap()
}
"#
            .to_owned()
        } else if dynamic && name == "left" {
            // Deliberately omit a rerun-if-changed for the actual input.
            fs::write(
                dir.join("build.rs"),
                r#"fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-lib=m");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy("number.rs", out.join("generated.rs")).unwrap();
}
"#,
            )?;
            if variant != "missing" {
                fs::write(
                    dir.join("number.rs"),
                    if variant == "leaf" { "6u32" } else { "3u32" },
                )?;
            }
            r#"pub fn value() -> u32 { include!(concat!(env!("OUT_DIR"), "/generated.rs")) }
"#
            .to_owned()
        } else if procedural && name == "left" {
            cargo.push_str("\n[lib]\nproc-macro=true\n");
            if variant != "missing" {
                fs::write(
                    dir.join("number.rs"),
                    if variant == "leaf" { "6u32" } else { "3u32" },
                )?;
            }
            r#"extern crate proc_macro;
#[proc_macro]
pub fn value(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/number.rs");
    std::fs::read_to_string(file).unwrap().parse().unwrap()
}
"#
            .to_owned()
        } else if procedural && name == "app" {
            text.replace("left::value()", "left::value!()")
        } else {
            text
        };
        fs::write(dir.join("Cargo.toml"), cargo)?;
        fs::write(dir.join("src/lib.rs"), text)?;
    }
    if vendor {
        let checksum = if variant == "bad-lock" {
            "0".repeat(64)
        } else {
            "3bd1574e617a9a6c1f8f8181bd7e841e1f20e4277607ef28945765188d6284d4".to_owned()
        };
        lock.push_str(&format!(
            r#"
[[package]]
name = "itoa"
version = "1.0.19"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
"#
        ));
    }
    fs::write(path.join("Cargo.lock"), lock)?;
    if variant == "sibling" {
        fs::write(
            path.join("left/src/added.rs"),
            "// unused but now visible\n",
        )?;
    }
    Ok(())
}
