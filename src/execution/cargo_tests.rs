use super::*;

// Synthetic admission cases, not a NativeLink capture or a qualification receipt.
fn observation() -> Observation {
    let argv = "--crate-name error_tests --edition=2024 nativelink-error/tests/error_tests.rs --test --target aarch64-unknown-linux-gnu --emit=dep-info,link --out-dir /build/test -L dependency=/build/test --extern nativelink_error=/build/test/libnativelink_error-1234.rlib";
    Observation {
        argv: argv.split_whitespace().map(str::to_owned).collect(),
        target: TARGET.into(),
        sdk_sha256: "1".repeat(64),
        source_sha256: Blob::bytes(b"source").hash,
        deps: BTreeMap::from([(
            "libnativelink_error-1234.rlib".into(),
            Blob::bytes(b"dep").hash,
        )]),
    }
}

#[test]
fn reviewed_final_link_has_no_host_search_paths() {
    let o = observation();
    let args = o.arguments(&o.sdk_sha256).unwrap();
    assert!(args.contains(&"nativelink_error=deps/libnativelink_error-1234.rlib".into()));
    assert!(args.contains(&"--emit=link".into()));
    assert!(!args.iter().any(|s| s.contains("/build")));
    assert_eq!(args.last().unwrap(), OUTPUT);
}

#[test]
fn transitive_bytes_are_verified_and_bound_to_the_action() {
    let mut o = observation();
    let sdk = wire::Platform::sdk(&o.sdk_sha256);
    let make = |o: &Observation, transitive: &[u8]| {
        o.build(&sdk, &o.sdk_sha256, |hash| {
            for bytes in [&b"source"[..], &b"dep"[..], transitive] {
                if hash == Blob::bytes(bytes).hash {
                    return Ok(bytes.to_vec());
                }
            }
            anyhow::bail!("missing reviewed input")
        })
    };
    let key = "libtransitive-1234.rlib".to_owned();
    o.deps.insert(key.clone(), Blob::bytes(b"first").hash);
    let a = make(&o, b"first").unwrap();
    assert!(make(&o, b"replacement").is_err());
    o.deps.insert(key, Blob::bytes(b"replacement").hash);
    let b = make(&o, b"replacement").unwrap();
    assert_eq!(a.command, b.command);
    assert_ne!(a.root, b.root);
    assert_ne!(a.action, b.action);
}

#[test]
fn unsupported_or_mismatched_observations_stop() {
    for (from, to) in [
        ("--test", "--version"),
        (TARGET, "x86_64-unknown-linux-gnu"),
        (SOURCE, "other.rs"),
        ("--test", "@args"),
        ("--test", "-Clinker=/bin/sh"),
        ("--emit=dep-info,link", "--emit=metadata"),
        ("error_tests", "other"),
        (
            "nativelink_error=/build/test/libnativelink_error-1234.rlib",
            "nativelink_error=/build/test/libother.rlib",
        ),
    ] {
        let mut o = observation();
        *o.argv.iter_mut().find(|x| x.as_str() == from).unwrap() = to.into();
        assert!(o.arguments(&o.sdk_sha256).is_err());
    }
    let o = observation();
    assert!(o.arguments(&"2".repeat(64)).is_err());
    assert!(o
        .build(&wire::Platform::sdk(&o.sdk_sha256), &o.sdk_sha256, |_| Ok(
            b"wrong".to_vec()
        ))
        .is_err());
}
