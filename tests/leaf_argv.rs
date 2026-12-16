//! Portable characterization of the Linux leaf command grammar, not a sandbox test.
#[path = "../src/bin/native/shape.rs"]
mod shape;

#[test]
fn leaf_admission_does_not_normalize_command_identity() {
    use cargo_kiri::Blob;
    use shape::{call, Decline};
    assert!(shape::simple_source(b"pub fn value() -> u8 { 7 }"));
    let inspect = |trace: &str| {
        call(trace.split_terminator('\0').skip(2), "/target/smol/deps").map(|c| {
            assert_eq!(c.name, "leaf");
            assert_eq!(c.source, std::path::Path::new("leaf/src/lib.rs"));
            c.names
        })
    };
    let prefix = "/src /opt/rust/bin/rustc --crate-name leaf --edition=2021 leaf/src/lib.rs --error-format=json --json=diagnostic-rendered-ansi,artifacts --crate-type lib --emit=dep-info,metadata,link -C codegen-units=1 -C metadata=abcd -C extra-filename=-abcd --out-dir /target/smol/deps -L dependency=/target/smol/deps";
    let raw = |flags: &str| {
        format!(
            "{}\0",
            format!("{prefix} {flags}")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join("\0")
        )
    };
    let first = raw("--check-cfg cfg(docsrs,test) --cap-lints allow");
    let reordered = raw("--cap-lints allow --check-cfg cfg(docsrs,test)");
    let names = ["leaf-abcd.d", "libleaf-abcd.rmeta", "libleaf-abcd.rlib"];
    assert_eq!(inspect(&first).unwrap(), names);
    assert_eq!(inspect(&reordered).unwrap(), names);
    assert_eq!(
        Blob::bytes(first.as_bytes()).hash,
        "5793965a997300e639e611cce6a243ae62ee8b42ab8d8e145573f25c46e84301"
    );
    assert_ne!(
        Blob::bytes(first.as_bytes()),
        Blob::bytes(reordered.as_bytes())
    );
    assert_eq!(
        inspect(&raw("--cap-lints allow --cap-lints allow")),
        Err(Decline::Duplicate)
    );
    assert_eq!(inspect(&raw("--cap-lints")), Err(Decline::Missing));
    assert_eq!(
        inspect(&raw("--extern unreviewed")),
        Err(Decline::Unsupported)
    );
    assert_eq!(
        inspect(&first.replacen("/target/smol/deps", "/target/debug/deps", 1)),
        Err(Decline::Layout)
    );
    assert_eq!(
        inspect(&first.replace(
            "dependency=/target/smol/deps",
            "dependency=/target/debug/deps"
        )),
        Err(Decline::Layout)
    );
}
