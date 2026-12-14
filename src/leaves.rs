//! Ordinary Cargo owns the graph, scheduling, exports, diagnostics and all tests.
//! Learn only a dependency-free path rlib with a positive command/source proof.
//! The wrapper must match the actual current invocation, not the package name.
use crate::{
    cargo,
    policy::{Inventory, Policy},
    Remote,
};
use anyhow::{ensure, Context, Result};
use cargo_kiri::{safe, Blob};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};
// No cache payload, signature or presence marker is mounted in the Cargo view.
// A socket cannot be opened as an include! input. The helper has no credentials
// and the host never interprets a client-supplied filename or compiler command.
pub(crate) const CLIENT: &str = r#"import errno, fcntl, json, os, re, socket, stat, sys
# These paths are observed even by a source with no externs: Cargo's loader
# path and rustc -L. No mutable libraries, hwcaps directories or concurrent
# rustc writers. Unknown jobserver state is not an environment-string match.
deps = '/target/smol/deps'
old = os.umask(0o022); os.umask(old)
if old != 0o022 or os.listdir(deps): sys.exit(4)
meta = os.stat(deps)
if meta.st_gid != os.getegid() or meta.st_mode & stat.S_ISGID: sys.exit(4)
try: os.getxattr(deps,'system.posix_acl_default')
except OSError as exc:
    if exc.errno != errno.ENODATA: sys.exit(4)
else: sys.exit(4)
for d in os.environ.get('LD_LIBRARY_PATH','').split(':'):
    if d == '/target/smol':
        for item in os.scandir(d):
            if item.name in ('build','deps','examples','incremental','.fingerprint') and item.is_dir(follow_symlinks=False): continue
            if item.name == '.cargo-lock' and item.is_file(follow_symlinks=False) and item.stat().st_size == 0: continue
            sys.exit(4)
    elif d != deps and not os.path.realpath(d).startswith('/opt/rust/'): sys.exit(4)
m = re.fullmatch(r'-j (?:--jobserver-fds=([0-9]+,[0-9]+)(?: --jobserver-auth=\1)?|--jobserver-auth=([0-9]+,[0-9]+))', os.environ.get('CARGO_MAKEFLAGS',''))
if not m: sys.exit(4)
try:
    r,w = map(int,(m[1] or m[2]).split(','))
    a,b = os.fstat(r),os.fstat(w)
    if not (min(r,w)>=3 and os.get_inheritable(r) and os.get_inheritable(w) and stat.S_ISFIFO(a.st_mode) and (a.st_dev,a.st_ino)==(b.st_dev,b.st_ino)): sys.exit(4)
    for fd,mode in ((r,os.O_RDONLY),(w,os.O_WRONLY)):
        flags=fcntl.fcntl(fd,fcntl.F_GETFL)
        if flags & os.O_PATH or flags & os.O_ACCMODE != mode: sys.exit(4)
except OSError: sys.exit(4)
entry = sys.argv[2]
with socket.socket(socket.AF_UNIX) as s:
    s.connect(sys.argv[1]); s.sendall(open(entry+'/signature','rb').read()); s.shutdown(socket.SHUT_WR)
    with s.makefile('rb') as reply:
        if reply.read(1) == b'M': sys.exit(3)
        names, files, stdout, stderr = json.load(reply)
    for name, data in zip(names, files):
        with open('/target/smol/deps/'+name, 'xb') as f: f.write(bytes(data))
    for name, data in [('stdout',stdout),('stderr',stderr)]:
        with open(entry+'/'+name, 'wb') as f: f.write(bytes(data))
"#;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
#[path = "bin/native/shape.rs"]
mod shape;

pub fn enabled(p: &Policy, req: &cargo::Request) -> bool {
    req.op == "build"
        && req.cwd == "/src"
        && req.git.is_none()
        && p.generated_dirs.is_empty()
        && req.flags == ["--workspace", "--tests", "--profile", "smol"]
}
const DIR: &str = "/target/smol/deps";
const LIMIT: u64 = 512 << 10;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    key: Blob,
    argv: String,
    signature: String,
    files: [Vec<u8>; 3],
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[cfg(target_os = "linux")]
fn cpu() -> (libc::c_ulong, libc::c_ulong) {
    // Scalar aux-vector values only; no dereference or pointer ownership.
    unsafe {
        (
            libc::getauxval(libc::AT_HWCAP),
            libc::getauxval(libc::AT_HWCAP2),
        )
    }
}
#[cfg(not(target_os = "linux"))]
fn cpu() -> () {}

fn member_files(argv: &str, member: &str) -> Option<[String; 3]> {
    let mut args = argv.split_terminator('\0');
    if args.next()? != "/src" || args.next()? != "/opt/rust/bin/rustc" {
        return None;
    }
    let mut args: Vec<_> = args.map(str::to_owned).collect();
    // Adapt only the two literal directory options; never rewrite rustc's argv.
    for i in 1..args.len() {
        if args[i - 1] == "--out-dir" {
            if args[i] != DIR {
                return None;
            }
            args[i] = shape::OUT.into();
        } else if args[i - 1] == "-L" {
            if args[i] != format!("dependency={DIR}") {
                return None;
            }
            args[i] = format!("dependency={}", shape::OUT);
        }
    }
    let call = shape::call(&args)?;
    if call.source != PathBuf::from(format!("{member}/src/lib.rs"))
        && call.source != PathBuf::from(format!("/src/{member}/src/lib.rs"))
    {
        return None;
    }
    if !call.names[2].starts_with(&format!("lib{}-", call.name)) {
        return None;
    }
    Some(call.names)
}
// Positive Rust grammar is the admission proof, not a guess from dep-info.
// Also reject evidence that the actual compiler observed anything else.
fn dep_info(bytes: &[u8], member: &str, names: &[String; 3]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut seen = std::collections::BTreeSet::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        let Some((target, inputs)) = line.split_once(':') else {
            return false;
        };
        let source = |s: &str| {
            s == format!("{member}/src/lib.rs") || s == format!("/src/{member}/src/lib.rs")
        };
        if source(target) && inputs.is_empty() {
            continue;
        }
        if !names.iter().any(|name| target == format!("{DIR}/{name}"))
            || !source(inputs.trim())
            || !seen.insert(target)
        {
            return false;
        }
    }
    seen.len() == 3
}

fn bounded(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    let file = cargo::confined(root, path)?;
    use std::os::unix::fs::PermissionsExt;
    if file.metadata()?.len() > LIMIT
        || (path.starts_with("target/") && file.metadata()?.permissions().mode() & 0o7777 != 0o644)
    {
        return Ok(None);
    }
    Ok(Some(fs::read(file)?))
}

pub async fn build(
    remote: &Remote,
    p: &Policy,
    work: &Path,
    req: &cargo::Request,
    realm: &Blob,
    source: &Inventory,
) -> Result<cargo::Built> {
    // Cargo graph discovery can observe manifests, lock, layout and config. Do
    // not stage a row learned with a different set of targets or build scripts.
    let layout: Vec<_> = source
        .iter()
        .map(|(n, (m, b))| (n, m, (!n.ends_with(".rs")).then_some(b)))
        .collect();
    let shape = Blob::of(&(realm, cpu(), layout))?;
    let mut keys = BTreeMap::new();
    let mut servers = tokio::task::JoinSet::new();
    let scratch = tempfile::tempdir_in(work)?;
    let mut budget = 32u64 << 20;
    for (name, (_, blob)) in source {
        if keys.len() >= 32 {
            break;
        }
        let Some(member) = name.strip_suffix("/src/lib.rs") else {
            continue;
        };
        if !source.contains_key(&format!("{member}/Cargo.toml"))
            || blob.size > 64 << 10
            || !shape::simple_source(&fs::read(work.join("src").join(name))?)
        {
            continue;
        }
        let key = Blob::of(&(&shape, name, blob))?;
        let dir = work.join("pilot/leaves/src").join(member);
        fs::create_dir_all(&dir)?;
        let row = if let Some(record) = remote.lookup(&key).await? {
            ensure!(record.size <= 12 << 20, "oversize leaf row");
            if record.size > budget {
                continue;
            }
            budget -= record.size;
            let row: Row = serde_json::from_slice(
                &crate::record(remote, &record, &scratch.path().join(&key.hash)).await?,
            )?;
            ensure!(row.key == key, "wrong leaf record");
            let names = member_files(&row.argv, member).context("unsupported leaf record")?;
            ensure!(
                row.signature
                    .starts_with(&format!("{}  -\n", Blob::bytes(row.argv.as_bytes()).hash)),
                "wrong command signature"
            );
            ensure!(
                dep_info(&row.files[0], member, &names),
                "unexpected recorded leaf inputs"
            );
            Some((
                row.signature,
                serde_json::to_vec(&(names, row.files, row.stdout, row.stderr))?,
            ))
        } else {
            None
        };
        // sun_path is bounded. An unrepresentable package is not eligible.
        let socket = dir.join("socket");
        if socket.as_os_str().len() >= 104 {
            continue;
        }
        let listener = UnixListener::bind(socket)?;
        servers.spawn(async move {
            loop {
                let (mut client, _) = listener.accept().await?;
                let mut sig = Vec::new();
                (&mut client).take(256).read_to_end(&mut sig).await?;
                if let Some((_, bytes)) = row
                    .as_ref()
                    .filter(|(signature, _)| signature.as_bytes() == sig)
                {
                    client.write_all(b"H").await?;
                    client.write_all(bytes).await?;
                } else {
                    client.write_all(b"M").await?;
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), std::io::Error>(())
        });
        keys.insert(format!("/src/{member}"), key);
    }
    let built = tokio::select! {
        result = cargo::compile(p,work,req) => result?,
        _ = servers.join_next(), if !servers.is_empty() => anyhow::bail!("leaf server stopped"),
    };
    servers.abort_all();
    eprintln!(
        "KIRI_LEAVES {}",
        serde_json::json!({"candidate_packages":keys.len(),"restored":built.leaf_hits,"compiles":built.compiles,"learning_blocked_by_cargo":built.cargo_boundary || built.leaf_graph_rejected})
    );
    ensure!(
        built.leaf_hits == 0 || !(built.cargo_boundary || built.leaf_graph_rejected),
        "leaf restored in unqualified Cargo graph"
    );
    if built.cargo_boundary
        || built.leaf_graph_rejected
        || !work.join("tmp/trace/leaves").try_exists()?
    {
        return Ok(built);
    }
    for entry in cargo::trace(work, "leaves")?.lines() {
        safe(entry)?;
        let trace = |file: &str| cargo::trace(work, &format!("{entry}/{file}"));
        let env = trace("env")?;
        let Some(pkg) = env
            .split_terminator('\0')
            .find_map(|s| s.strip_prefix("CARGO_MANIFEST_DIR="))
        else {
            continue;
        };
        let Some(key) = keys.get(pkg) else { continue };
        let argv = trace("argv")?;
        let Some(names) = member_files(&argv, &pkg[5..]) else {
            continue;
        };
        let mut files = Vec::new();
        for name in &names {
            if let Some(bytes) = bounded(work, &format!("target/smol/deps/{name}"))? {
                files.push(bytes);
            }
        }
        let Ok(files): Result<[Vec<u8>; 3], _> = files.try_into() else {
            continue;
        };
        if !dep_info(&files[0], &pkg[5..], &names) {
            continue;
        }
        let rlib = format!("{DIR}/{}", names[2]);
        let expected_manifest = format!("{pkg}/Cargo.toml");
        let archive = cargo::confined(work, &rlib[1..])?.metadata()?;
        use std::os::unix::fs::MetadataExt;
        let reported = built
            .build_targets
            .iter()
            .filter(|target| target["manifest"].as_str() == Some(&expected_manifest))
            .filter_map(|target| target["files"].as_array())
            .flatten()
            .filter_map(|file| file.as_str())
            .filter(|path| path.starts_with("/target/") && path.ends_with(".rlib"))
            .any(|path| {
                cargo::confined(work, &path[1..])
                    .and_then(|p| Ok(p.metadata()?))
                    .is_ok_and(|m| (m.dev(), m.ino()) == (archive.dev(), archive.ino()))
            });
        if !reported {
            continue;
        }
        let (Some(stdout), Some(stderr)) = (
            bounded(work, &format!("tmp/trace/{entry}/stdout"))?,
            bounded(work, &format!("tmp/trace/{entry}/stderr"))?,
        ) else {
            continue;
        };
        let row = Row {
            key: key.clone(),
            argv,
            signature: trace("signature")?,
            files,
            stdout,
            stderr,
        };
        let bytes = serde_json::to_vec(&row)?;
        if bytes.len() > 12 << 20 {
            continue;
        }
        let record = Blob::bytes(&bytes);
        let temp = tempfile::tempdir_in(work)?;
        let file = temp.path().join("record");
        fs::write(&file, bytes)?;
        remote
            .publish_files(
                key,
                &record,
                BTreeMap::from([(record.clone(), file)]),
                temp.path(),
            )
            .await?;
    }
    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuse_additional_observed_leaf_inputs() {
        let outputs = ["r.d".into(), "libr.rmeta".into(), "libr.rlib".into()];
        let good = outputs
            .iter()
            .map(|n| format!("{DIR}/{n}: r/src/lib.rs\n\n"))
            .collect::<String>()
            + "r/src/lib.rs:\n";
        assert!(dep_info(good.as_bytes(), "r", &outputs));
        for extra in [
            "# env-dep:STAMP=1\n",
            "sibling.rs:\n",
            "/target/other: r/src/lib.rs\n",
        ] {
            assert!(!dep_info((good.clone() + extra).as_bytes(), "r", &outputs));
        }
        assert!(!dep_info(
            good.replace(": r/src/lib.rs", ": r/src/lib.rs /src/other")
                .as_bytes(),
            "r",
            &outputs
        ));
    }
}
