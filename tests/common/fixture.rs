use anyhow::{ensure,Result};
use std::{fs,path::Path};

pub fn fixture(path: &Path, variant: &str) -> Result<()> {
    ensure!(matches!(variant, "base"|"leaf"|"sibling"|"fail"|"core"), "unknown variant");
    fs::create_dir(path)?;
    fs::write(path.join("Cargo.toml"), "[workspace]\nresolver=\"2\"\nmembers=[\"left\",\"right\",\"app\"]\n")?;
    let mut lock = String::from("version = 4\n");
    for name in ["app","left","right"] {
        let dir = path.join(name);
        fs::create_dir_all(dir.join("src"))?;
        let mut cargo = format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[dependencies]\n");
        lock.push_str(&format!("\n[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\n"));
        let text = match name {
            "app" => {
                lock.push_str("dependencies = [\"left\", \"right\"]\n");
                cargo.push_str("left={path=\"../left\"}\nright={path=\"../right\"}\n");
                let expected = if variant == "fail" {8} else {7};
                let marker = if variant == "core" {"// changed root\n"} else {""};
                format!("{marker}#[test] fn sum() {{ assert_eq!(left::value()+right::value(), {expected}); }}\n")
            },
            "left" if variant == "leaf" => "pub fn value() -> u32 { 6 }\n".to_string(),
            "left" => "pub fn value() -> u32 { 3 }\n".to_string(),
            _ => "pub fn value() -> u32 { 4 }\n".to_string(),
        };
        fs::write(dir.join("Cargo.toml"),cargo)?;
        fs::write(dir.join("src/lib.rs"),text)?;
    }
    fs::write(path.join("Cargo.lock"),lock)?;
    if variant == "sibling" { fs::write(path.join("left/src/added.rs"),"// unused but now visible\n")?; }
    Ok(())
}

