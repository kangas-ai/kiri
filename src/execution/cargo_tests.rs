use super::*;

// Synthetic admission cases, not a NativeLink capture or a qualification receipt.
fn observation() -> Observation {
    let argv = "--crate-name error_tests --edition=2024 nativelink-error/tests/error_tests.rs --test --target aarch64-unknown-linux-gnu --emit=dep-info,link --out-dir /build/test -L dependency=/build/test --extern nativelink_error=/build/test/libnativelink_error-1234.rlib";
    Observation {
        argv: argv.split_whitespace().map(str::to_owned).collect(),
        target: TARGET.into(),
        sdk_sha256: "1".repeat(64),
        source_sha256: Blob::bytes(b"source").hash,
        roots: None,
        native: None,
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

// Synthetic ar framing + ELF identity, not a linkable control object.
fn archive(tag: &str, elf_type: u8, machine: u8) -> Vec<u8> {
    let mut object = vec![0u8; 64];
    object[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    object[16] = elf_type;
    object[18] = machine;
    object[20] = 1;
    object[52] = 64;
    object.extend(tag.bytes());
    let mut bytes = format!(
        "!<arch>\n{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
        "member.o/",
        0,
        0,
        0,
        644,
        object.len()
    )
    .into_bytes();
    bytes.extend(&object);
    if object.len() % 2 == 1 {
        bytes.push(b'\n');
    }
    bytes
}

#[test]
fn archives_must_contain_only_embedded_aarch64_objects() {
    assert!(static_archive(&archive("", 1, 183)).is_ok());
    for bad in [
        archive("", 3, 183),
        archive("", 1, 62),
        b"!<thin>\n".to_vec(),
        b"!<arch>\n".to_vec(),
        archive("", 1, 183)[..80].to_vec(),
    ] {
        assert!(static_archive(&bad).is_err());
    }
}

fn ring() -> Observation {
    let mut o = observation();
    let direct = o.deps.pop_first().unwrap();
    o.deps.insert(format!("/build/test/{}", direct.0), direct.1);
    o.deps.insert(
        "/build/host/libhost-abcd.rlib".into(),
        Blob::bytes(b"host").hash,
    );
    o.roots = Some(Roots {
        target: "/build/test".into(),
        host: "/build/host".into(),
        native: "/build/ring".into(),
    });
    o.native = Some(
        RING.iter()
            .map(|name| {
                (
                    format!("/build/ring/lib{name}.a"),
                    Blob::bytes(&archive(name, 1, 183)).hash,
                )
            })
            .collect(),
    );
    o.argv.extend(
        [
            "-L",
            "dependency=/build/host",
            "-L",
            "native=/build/ring",
            "-l",
            "static=ring_core_0_17_14_",
        ]
        .map(str::to_owned),
    );
    o
}

#[test]
fn ring_plan_keeps_search_order_root_types_and_archive_bytes() {
    let o = ring();
    let sdk = wire::Platform::sdk(&o.sdk_sha256);
    let args = o.arguments(&o.sdk_sha256).unwrap();
    let searches: Vec<_> = args
        .windows(2)
        .filter(|v| v[0] == "-L")
        .map(|v| v[1].as_str())
        .collect();
    assert_eq!(
        searches,
        [
            "dependency=target-deps",
            "dependency=host-deps",
            "native=ring-native"
        ]
    );
    assert!(args.contains(&"nativelink_error=target-deps/libnativelink_error-1234.rlib".into()));
    let mut contents = vec![b"source".to_vec(), b"dep".to_vec(), b"host".to_vec()];
    contents.extend(RING.iter().map(|name| archive(name, 1, 183)));
    let build = |o: &Observation, files: &[Vec<u8>]| {
        o.build(&sdk, &o.sdk_sha256, |d| {
            files
                .iter()
                .find(|f| Blob::bytes(f).hash == d)
                .cloned()
                .context("missing test input")
        })
    };
    let a = build(&o, &contents).unwrap();
    let root = wire::Directory::decode(a.blobs[&a.root].as_slice()).unwrap();
    assert_eq!(
        root.directories
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        [
            "host-deps",
            "nativelink-error",
            "ring-native",
            "target-deps"
        ]
    );
    let arch = contents.pop().unwrap();
    assert!(build(&o, &contents).is_err());
    let mut o = o;
    for pin in o.native.as_mut().unwrap().values_mut() {
        if *pin == Blob::bytes(&arch).hash {
            *pin = Blob::bytes(b"!<thin>\n...").hash;
        }
    }
    contents.push(b"!<thin>\n...".to_vec());
    assert!(build(&o, &contents).is_err());
}

#[test]
fn ring_rejects_ambiguous_roots_missing_archives_and_dynamic_search() {
    for fix in 0..10 {
        let mut o = ring();
        match fix {
            0 => o.roots.as_mut().unwrap().host = "/build/test".into(),
            1 => o.roots.as_mut().unwrap().host = "/build/test/host".into(),
            2 => {
                o.native.as_mut().unwrap().pop_first();
            }
            3 => {
                o.native
                    .as_mut()
                    .unwrap()
                    .insert("/build/ring/libring.so".into(), "a".repeat(64));
            }
            4 => {
                o.deps.insert(
                    "/build/host/libnativelink_error-1234.rlib".into(),
                    "a".repeat(64),
                );
            }
            5 => {
                o.deps
                    .insert("/build/test/../host/libwrong.rlib".into(), "a".repeat(64));
            }
            6 => {
                o.argv.push("-ldylib=ring_core_0_17_14_".into());
            }
            7 => {
                o.argv.extend(["-L".into(), "native=/usr/lib".into()]);
            }
            8 => {
                o.roots = None;
            }
            _ => {
                o.deps
                    .insert("/build/host/libambient.so".into(), "a".repeat(64));
            }
        }
        assert!(o.arguments(&o.sdk_sha256).is_err(), "case {fix}");
    }
}

#[test]
fn seeded_object_inventory_is_exact_and_never_forms_link_arguments() {
    let mut o = ring();
    let legacy = o.arguments(&o.sdk_sha256).unwrap();
    let obj = &archive("", 1, 183)[68..];
    let pins: BTreeMap<_, _> = (0..24)
        .map(|i| (format!("test-member-{i}.o"), Blob::bytes(obj).hash))
        .collect();
    assert!(o.approve_objects(Some(&pins)).is_err());
    for (name, pin) in &pins {
        o.native
            .as_mut()
            .unwrap()
            .insert(format!("/build/ring/{name}"), pin.clone());
    }
    assert!(o.approve_objects(None).is_err());
    o.approve_objects(Some(&pins)).unwrap();
    assert_eq!(legacy, o.arguments(&o.sdk_sha256).unwrap());
    for bad in [
        "/build/ring/unlisted.o",
        "/another/test-member-0.o",
        "/build/ring/input.so",
    ] {
        let map = o.native.as_mut().unwrap();
        let was = map.remove("/build/ring/test-member-0.o").unwrap();
        map.insert(bad.into(), was.clone());
        assert!(o.approve_objects(Some(&pins)).is_err());
        let map = o.native.as_mut().unwrap();
        map.remove(bad);
        map.insert("/build/ring/test-member-0.o".into(), was);
    }
    o.native
        .as_mut()
        .unwrap()
        .insert("/build/ring/test-member-0.o".into(), "f".repeat(64));
    assert!(o.approve_objects(Some(&pins)).is_err());
}

#[test]
fn loose_object_type_refuses_dynamic_or_wrong_machine() {
    assert!(relocatable(&archive("", 1, 183)[68..]));
    assert!(!relocatable(&archive("", 3, 183)[68..]));
    assert!(!relocatable(&archive("", 1, 62)[68..]));
    assert!(!relocatable(&[0; 64]));
}
