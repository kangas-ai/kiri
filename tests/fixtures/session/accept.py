#!/usr/bin/env python3
"""One-Cargo, native/local acceptance fixture. See README.md. Python stdlib only."""

import argparse
import ast
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import time

CARGO_ARGS = ['test', '--locked', '--offline', '-p', 'session-core', '--test', 'named', '--',
              'first_value', 'second_runtime', '--show-output', '--test-threads=1']
PHASES = ('parent', 'edited', 'changed-core', 'changed-generator')


def write_fixture(root, phase):
    """Use the same canonical source/target paths for all revisions and controls."""
    value = 31
    for _ in range(8192):
        value = (value * 1664525 + 1013904223) % 2**32
    pkg = '[package]\nversion="0.1.0"\nedition="2021"\nname='
    files = {
        'Cargo.toml': '[workspace]\nmembers=["generator","library"]\nresolver="2"\n[profile.dev]\nincremental=false\n',
        'Cargo.lock': 'version = 4\n[[package]]\nname="session-core"\nversion="0.1.0"\ndependencies=["session-generated"]\n[[package]]\nname="session-generated"\nversion="0.1.0"\n',
        'generator/Cargo.toml': pkg + '"session-generated"\n',
        'generator/build.rs': '''fn main() {
    println!("cargo:rerun-if-changed=input.txt");
    let v: u32 = std::fs::read_to_string("input.txt").unwrap().trim().parse().unwrap();
    let file = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("v.rs");
    std::fs::write(file, format!("pub const V: u32 = {v};")).unwrap();
}
''',
        'generator/src/lib.rs': 'include!(concat!(env!("OUT_DIR"), "/v.rs"));\n',
        'generator/input.txt': '32\n' if phase == 'changed-generator' else '31\n',
        'library/Cargo.toml': pkg + '"session-core"\n[dependencies]\nsession-generated={path="../generator"}\n',
        # Bounded deterministic const-evaluation workload; no sleeps in the build or the tests.
        'library/src/lib.rs': '''const fn checksum(mut x: u32) -> u32 {
    let mut i = 0;
    while i < 8192 { x = x.wrapping_mul(1664525).wrapping_add(1013904223); i += 1; }
    x
}
const ANSWER: u32 = checksum(session_generated::V);
''' + ('pub fn value() -> u32 { ANSWER ^ 1 }\n' if phase == 'changed-core' else 'pub fn value() -> u32 { ANSWER }\n'),
        'library/tests/named.rs': '''#[test] fn first_value() { assert_eq!(session_core::value(), EXPECTED); }
#[test] fn second_runtime() {
    let file = std::env::var_os("SESSION_TEST_FILE").expect("missing declared runtime input");
    println!("fresh-challenge:{}", std::fs::read_to_string(file).unwrap().trim());
}
#[test] fn not_selected() { panic!("lost Cargo/libtest filters"); }
'''.replace('EXPECTED', str(value)),
        'unrelated.txt': 'parent\n' if phase == 'parent' else 'edited\n',
    }
    for name, data in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(data)
        # Distinct revision mtimes even on warm filesystem caches; never forge freshness.
        stamp = 1700000000 if phase == 'parent' else 1700010000
        os.utime(path, (stamp, stamp))


def trace_counts(prefix, cargo, rustc):
    """Only successful execs count. Refuse incomplete, unexpected or ambiguous records."""
    counts = dict(cargo=0, cargo_probes=0, core_emits=0, rustc_queries=0, harness_execs=0)
    files = list(prefix.parent.glob(prefix.name + '.*'))
    if not files:
        raise ValueError('missing exec trace')
    for path in files:
        for line in path.read_text().splitlines():
            if 'execve' not in line:
                continue
            if re.search(r'= -1 \w+ ', line):
                continue
            # strace -ff (one file per task); environment is not dumped. Refuse execveat,
            # truncated argv, or shapes we cannot parse, rather than manufacturing a zero.
            m = re.fullmatch(r'execve\(("(?:\\.|[^"\\])*"), (\[.*\]), .*\)\s+= 0', line)
            if not m:
                raise ValueError('unrecognized exec record')
            exe, args = Path(ast.literal_eval(m[1])), ast.literal_eval(m[2])
            if not all(isinstance(a, str) for a in args):
                raise ValueError('truncated argv')
            # Pinned real executables, not a rustup proxy or a rustc wrapper's argv.
            if exe.name in ('cargo', 'rustc') and exe not in (cargo, rustc):
                raise ValueError(f'unrecognized tool executable: {exe}')
            if exe == cargo:
                counts['cargo'] += 1
                counts['cargo_probes'] += int(any(a in ('-V', '-vV', '--version') for a in args))
            elif exe == rustc:
                emitting = any(a == '--emit' or a.startswith('--emit=') for a in args)
                name = args[args.index('--crate-name') + 1] if '--crate-name' in args else None
                counts['core_emits'] += int(emitting and name == 'session_core')
                counts['rustc_queries'] += int(not emitting and any(a in ('-vV', '-V', '--version', '--print') or a.startswith('--print=') for a in args))
            elif re.fullmatch(r'named-[0-9a-f]+', exe.name) and args[1:] == CARGO_ARGS[CARGO_ARGS.index('--')+1:]:
                counts['harness_execs'] += 1
    return counts


def arm(root, phase, command, cargo, rustc, trace, parent_store=None):
    src, target, home = [root / n for n in ('src', 'target', 'cargo-home')]
    for directory in (src, target, home):
        directory.mkdir()
    write_fixture(src, phase)
    store = root / 'store'
    if parent_store:
        shutil.copytree(parent_store, store)
    else:
        store.mkdir()
    log = root / ('candidate' if command else 'control') / phase
    log.mkdir(parents=True)
    token = secrets.token_hex(16)
    runtime = root / 'runtime.txt'; runtime.write_text(token + '\n'); runtime.chmod(0o444)
    env = {**os.environ, 'HOME': str(home), 'XDG_CACHE_HOME': str(home / 'cache'),
           'CARGO_HOME': str(home), 'CARGO_TARGET_DIR': str(target),
           'RUSTC': str(rustc), 'CARGO_NET_OFFLINE': 'true', 'CARGO_INCREMENTAL': '0',
           'SESSION_TEST_FILE': str(runtime), 'SESSION_STORE': str(store),
           'SESSION_PHASE': phase, 'PATH': str(cargo.parent) + os.pathsep + os.environ['PATH']}
    for key in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'CARGO_ENCODED_RUSTFLAGS', 'RUSTFLAGS', 'SOURCE_DATE_EPOCH'):
        env.pop(key, None)
    argv = [*(command or [str(cargo)]), *CARGO_ARGS]
    prefix = log / 'exec'
    if trace:
        argv = ['strace', '-ff', '-qq', '-s', '65535', '-e', 'trace=execve,execveat', '-o', str(prefix), '--', *argv]
    start = time.monotonic()
    p = subprocess.run(argv, cwd=src, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=300)
    wall = time.monotonic() - start
    (log / 'stdout').write_bytes(p.stdout); (log / 'stderr').write_bytes(p.stderr)
    expected_fail = phase.startswith('changed-')
    output = p.stdout.decode(errors='replace')
    expected = ['test first_value ... ' + ('FAILED' if expected_fail else 'ok'), 'test second_runtime ... ok']
    observed = re.findall(r'^test \w+ \.\.\. (?:ok|FAILED|ignored)$', output, re.M)
    if observed != expected or p.returncode != (101 if expected_fail else 0) or output.splitlines().count('fresh-challenge:' + token) != 1:
        raise ValueError(f'missing/wrong fresh named verdict: {log}')
    harnesses = [x for x in target.rglob('named-*') if x.is_file() and re.fullmatch(r'named-[0-9a-f]+', x.name) and os.access(x, os.X_OK)]
    if len(harnesses) != 1:
        raise ValueError(f'not one selected executable: {log}')
    result = dict(exit=p.returncode, verdicts=observed, harness_sha256=hashlib.sha256(harnesses[0].read_bytes()).hexdigest(), wall_seconds=wall,
                  execs=trace_counts(prefix, cargo, rustc) if trace else None, traced=trace)
    (log / 'result.json').write_text(json.dumps(result, indent=2))
    # Keep only candidate-parent store. Fresh child arms can't inherit a control's or another child's target.
    if command and phase == 'parent':
        store.rename(root / 'seed')
    else:
        shutil.rmtree(store)
    for path in (src, target, home):
        shutil.rmtree(path)
    runtime.unlink()
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cargo', type=Path, required=True, help='absolute real toolchain Cargo binary, not proxy')
    parser.add_argument('--rustc', type=Path, required=True, help='absolute real compiler binary')
    parser.add_argument('--trace', action='store_true', help='Linux only: independently count execs; required for a process-count proof')
    parser.add_argument('command', nargs=argparse.REMAINDER, help='-- /path/to/adapter [prefix args] (default: clean controls only)')
    o = parser.parse_args()
    if o.command and o.command[0] == '--': o.command.pop(0)
    root = Path(tempfile.mkdtemp(prefix='public-session-fixture-')).resolve()
    print(f'Evidence: {root}', flush=True)
    cargo, rustc = (p.resolve(strict=True) for p in (o.cargo, o.rustc))
    controls = {p: arm(root, p, [], cargo, rustc, o.trace) for p in PHASES}
    if o.trace:
        for phase, result in controls.items():
            c = result['execs']
            if c['cargo'] != 1 or c['cargo_probes'] or c['core_emits'] < 1 or c['harness_execs'] != 1:
                raise ValueError(f'{phase}: incomplete control trace: {c}')
    if o.command:
        for phase in PHASES:
            r = arm(root, phase, o.command, cargo, rustc, o.trace, None if phase == 'parent' else root / 'seed')
            if r['harness_sha256'] != controls[phase]['harness_sha256']:
                raise ValueError(f'{phase}: harness differs from clean Cargo')
            if o.trace:
                c, plain = r['execs'], controls[phase]['execs']
                if plain['cargo'] != 1 or plain['core_emits'] < 1 or plain['harness_execs'] != 1:
                    raise ValueError(f'{phase}: incomplete control trace: {plain}')
                if c['cargo'] != 1 or c['cargo_probes'] or c['harness_execs'] != 1 or c['core_emits'] != (0 if phase == 'edited' else plain['core_emits']):
                    raise ValueError(f'{phase}: wrong process counts: {c}')
    print('Clean Cargo controls passed.' if not o.command else 'Candidate and clean executable/verdict controls matched.')
    print('Session launch counts: ' + ('observed (diagnostic wall only)' if o.trace else 'UNVERIFIED (no tracer)'))
    print('Verified parent-product origin and downstream file opens: UNVERIFIED by this driver; require separate receipts.')


if __name__ == '__main__':
    main()
