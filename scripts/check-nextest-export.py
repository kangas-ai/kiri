#!/usr/bin/env python3
"""Linux operator gate. Supply RUST_BIN, KIRI_BIN (offline-proof cargo-kiri),
NEXTEST_BIN (stock cargo-nextest), KIRI_PROOF_SDK and a NEW absolute evidence dir.
Use private, credential-free offline ARM64 runner with the verified SDK mounted,
working bwrap/user namespaces and /usr/bin/strace. No fetching or native control build.
"""
import json
import os
import platform
import re
import shutil
import subprocess
import sys
from pathlib import Path


VERSION = '0.9.152'
TOOLS = ('cargo', 'rustc', 'rustdoc')


def require(ok, message):
    if not ok:
        raise SystemExit(message)


def main():
    require(platform.system() == 'Linux' and platform.machine() == 'aarch64'
            and os.getuid() != 0, 'requires non-root Linux ARM64')
    require(len(sys.argv) == 2, 'expected a new absolute evidence directory')
    os.umask(0o077)
    root = Path(sys.argv[1])
    require(root.is_absolute() and root == root.resolve(), 'expected canonical path')
    root.mkdir()
    print(f'Evidence: {root}', flush=True)
    src, store, home, guard = [root / n for n in ('source', 'store', 'home', 'guard')]
    for directory in (src, store, home, guard, src / 'src', src / 'tests'):
        directory.mkdir()
    require(os.environ.get('NEXTEST_BIN'), f'supply stock cargo-nextest {VERSION} in NEXTEST_BIN')
    require(os.access('/usr/bin/strace', os.X_OK), 'missing /usr/bin/strace for consumer audit')
    rust = Path(os.environ['RUST_BIN'])
    kiri = Path(os.environ['KIRI_BIN'])
    nx = Path(os.environ['NEXTEST_BIN'])
    for exe in (rust / 'cargo', kiri, nx):
        require(exe.is_absolute() and exe.is_file() and os.access(exe, os.X_OK),
                f'expected executable: {exe}')
    require(kiri.name == 'cargo-kiri', 'expected KIRI_BIN ending in cargo-kiri')
    sdk = os.environ['KIRI_PROOF_SDK']
    require(re.fullmatch('[a-f0-9]{64}', sdk), 'expected verified SDK SHA-256')
    env = {'HOME': str(home), 'PATH': f'{kiri.parent}:{rust}:/usr/bin:/bin',
           'LC_ALL': 'C', 'CARGO_HOME': str(home / 'cargo'), 'CARGO_NET_OFFLINE': 'true'}

    def run(label, argv, environ, rc=0):
        with (root / (label + '.out')).open('wb') as stdout, (root / (label + '.err')).open('wb') as stderr:
            p = subprocess.run(argv, cwd=src, env=environ, stdout=stdout, stderr=stderr, timeout=600)
        require(p.returncode == rc, f'{label}: exit {p.returncode}, expected {rc}; see {root}')
        return (root / (label + '.out')).read_text()

    version = run('version', [nx, 'nextest', '--version'], env)
    require(re.search(rf'\bcargo-nextest {re.escape(VERSION)}(?:\s|$)', version),
            f'expected stock cargo-nextest {VERSION}, got {version!r}')
    (src / 'Cargo.toml').write_text('[package]\nname="gate-probe"\nversion="0.1.0"\nedition="2021"\n[workspace]\n')
    (src / 'Cargo.lock').write_text('version = 3\n\n[[package]]\nname = "gate-probe"\nversion = "0.1.0"\n')
    (src / 'src/lib.rs').write_text('''pub fn witness(name: &str) {
    let root = std::env::var_os("GATE_WITNESSES").expect("test ran during export");
    std::fs::OpenOptions::new().create_new(true).write(true)
        .open(std::path::Path::new(&root).join(name)).unwrap();
}
#[test]
fn library_runs() { witness("library"); }
''')
    (src / 'tests/second.rs').write_text('''#[test]
fn integration_runs() {
    gate_probe::witness("integration");
    assert!(std::env::var_os("GATE_FAIL").is_none(), "fresh-verdict-canary");
}
#[test]
#[ignore]
fn ignored_runs() { gate_probe::witness("ignored"); }
''')
    metrics = {}
    for role, outcome in [('writer', 'published'), ('reader', 'hit')]:
        dest = root / role
        run(role, [rust / 'cargo', 'kiri', 'test', '--workspace', '--tests', '--no-run',
                   '--kiri-nextest', '--kiri-out', dest], env | {
                       'KIRI_PROOF_ROLE': role, 'KIRI_PROOF_SOURCE': str(src),
                       'KIRI_PROOF_CACHE': str(store), 'KIRI_PROOF_SDK': sdk})
        records = [json.loads(s[5:]) for s in (root / (role + '.err')).read_text().splitlines() if s.startswith('KIRI ')]
        require(len(records) == 1 and records[0]['outcome'] == outcome, f'{role}: wrong outcome')
        metrics[role] = records[0]
        require(records[0]['launched'] == 0 and records[0]['passed'] is None, f'{role}: expected build-only export')
        for name in ('cargo-metadata', 'binaries-metadata', 'runtime-requirements'):
            require((dest / 'nextest' / (name + '.json')).is_file(), f'{role}: missing {name}')
        obligations = json.loads((dest / 'nextest/runtime-requirements.json').read_text())
        require(obligations['runtime-closure'] == 'not-verified', 'export claimed runtime closure')
        if role == 'writer':
            require(records[0]['compiles'] > 0, 'writer did not compile')
            shutil.rmtree(dest)  # reader cannot accidentally use writer paths
    require(metrics['reader']['compiles'] == 0 and metrics['reader']['recipe'] == metrics['writer']['recipe'],
            'reader did not reuse writer recipe without compilation')
    for tool in TOOLS:
        trap = guard / tool
        trap.write_text('#!/bin/sh\nprintf "%s\\n" "$0" >> "$GATE_TRIPS"\nexit 97\n')
        trap.chmod(0o700)
    trips = root / 'tool-trips'
    consumer = {'HOME': str(home), 'PATH': str(guard), 'LC_ALL': 'C',
                'CARGO': str(guard / 'cargo'), 'RUSTC': str(guard / 'rustc'),
                'RUSTDOC': str(guard / 'rustdoc'), 'GATE_TRIPS': str(trips)}
    args = ['--cargo-metadata', dest / 'nextest/cargo-metadata.json',
            '--binaries-metadata', dest / 'nextest/binaries-metadata.json',
            '--workspace-remap', src, '--target-dir-remap', dest / 'target']

    def consume(label, cmd, names, flags=(), rc=0):
        marks = root / (label + '-witnesses')
        marks.mkdir()
        trace = root / (label + '.exec')
        stdout = run(label, ['/usr/bin/strace', '-f', '-qq', '-s', '4096', '-e', 'trace=execve,execveat',
                             '-o', trace, nx, 'nextest', cmd, *args, *flags], consumer | {
                                 'GATE_WITNESSES': str(marks), **({'GATE_FAIL': '1'} if rc else {})}, rc)
        calls = trace.read_text()
        paths = re.findall(r'execve\("([^"]+)"', calls)
        require(str(nx) in paths and 'execveat(' not in calls, f'{label}: incomplete or unexpected exec trace')
        require(not trips.exists() and not any(Path(p).name in TOOLS for p in paths),
                f'{label}: consumer attempted a forbidden tool')
        require({p.name for p in marks.iterdir()} == set(names), f'{label}: incorrect fresh execution witnesses')
        return stdout

    listing = json.loads(consume('list', 'list', [], ['--message-format', 'json']))
    suites = listing['rust-suites'].values()
    actual = {s['binary-name']: {n: t['ignored'] for n, t in s['testcases'].items()} for s in suites}
    require(len(suites) == 2 and actual == {'gate_probe': {'library_runs': False},
            'second': {'integration_runs': False, 'ignored_runs': True}}, 'incorrect targets, tests or ignored flags')
    consume('normal', 'run', ['library', 'integration'])
    consume('ignored', 'run', ['ignored'], ['--run-ignored', 'only'])
    consume('failure', 'run', ['integration'], ['-E', 'test(=integration_runs)'], rc=100)
    require('fresh-verdict-canary' in (root / 'failure.err').read_text() + (root / 'failure.out').read_text(),
            'failure did not come from the selected assertion')
    # Known OUT_DIR/linked-path closure gaps must not result in a usable export.
    (src / 'build.rs').write_text('fn main() {}\n')
    rejected = root / 'unsupported'
    run('closure', [kiri, 'test', '--workspace', '--tests', '--no-run', '--kiri-nextest',
                    '--kiri-out', rejected], env | {'KIRI_PROOF_ROLE': 'writer',
                    'KIRI_PROOF_SOURCE': str(src), 'KIRI_PROOF_CACHE': str(store),
                    'KIRI_PROOF_SDK': sdk}, rc=1)
    require(not rejected.exists() and 'unsupported runtime closure' in (root / 'closure.err').read_text(),
            'expected explicit closure rejection without an export')
    print(f'PASS: stock nextest {VERSION}; reader hit; fresh default, ignored and failed verdicts; closure rejection')


if __name__ == '__main__':
    main()
