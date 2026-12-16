#!/usr/bin/env python3
"""Opt-in Unix checks against actual installed clients; no registry dependencies."""

import argparse
import hashlib
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time


MANIFEST = '[package]\nname="session-life"\nversion="0.1.0"\nedition="2021"\n'
LOCK = 'version = 4\n[[package]]\nname="session-life"\nversion="0.1.0"\n'
TEST = '''#[test] fn fresh_value() {
    let value = std::fs::read_to_string("challenge").unwrap();
    println!("challenge:{}", value.trim());
}
#[test] fn cancel_tree() {
    let mut child = std::process::Command::new("/bin/sleep").arg("120").spawn().unwrap();
    std::fs::write("starting", format!("{} {}", std::process::id(), child.id())).unwrap();
    std::fs::rename("starting", "started").unwrap();
    let _ = child.wait();
}
'''


def fixture(root):
    (root / 'src').mkdir()
    (root / 'src/lib.rs').write_text('')
    (root / 'tests').mkdir()
    (root / 'tests/probe.rs').write_text(TEST)
    (root / 'Cargo.toml').write_text(MANIFEST)
    (root / 'Cargo.lock').write_text(LOCK)


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def cancel(root, prefix, env):
    # New session so a failed candidate cannot signal the test driver. Signal ONLY
    # the top-level process: killing its process group would test the caller instead.
    marker = root / 'started'
    with (root / 'cancel.log').open('wb') as log:
        p = subprocess.Popen([*prefix, 'test', '--offline', '--locked', '--test', 'probe', '--',
                              'cancel_tree', '--exact'], cwd=root, env=env, stdout=log,
                             stderr=subprocess.STDOUT, start_new_session=True)
        children = []
        try:
            deadline = time.monotonic() + 120
            while not marker.exists():
                if p.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError(f'harness did not reach cancellation marker: {log.name}')
                time.sleep(0.05)
            children = list(map(int, marker.read_text().split()))
            if len(set(children)) != 2 or not all(pid > 1 and alive(pid) for pid in children):
                raise RuntimeError('missing live harness and descendant')
            p.terminate()
            if p.wait(timeout=10) == 0:
                raise RuntimeError('cancelled session reported success')
            deadline = time.monotonic() + 5
            while any(map(alive, children)) and time.monotonic() < deadline:
                time.sleep(0.05)
            if any(map(alive, children)):
                raise RuntimeError(f'cancel left fixture children alive: {children}')
        finally:
            # Clean only our own invocation and fixture children. No kill-by-name.
            for pid in reversed(children):
                if pid > 1 and alive(pid):
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
            try:
                os.killpg(p.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            p.wait(timeout=10)


def identify(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def rollback(root, bin_name, releases, pins, env):
    # A stable selector, not a copied cargo-kiri file pretending to be `kiri`.
    # Each release directory must contain the entire independently staged install.
    selected = root / 'selected'
    command = [str(selected / bin_name), 'test', '--offline', '--locked', '--test', 'probe',
               '--', 'fresh_value', '--exact', '--show-output']
    for i, index in enumerate((0, 1, 0)):
        next_link = root / 'next'
        next_link.symlink_to(releases[index], target_is_directory=True)
        next_link.replace(selected)
        binary = selected / bin_name
        if identify(binary) != pins[index]:
            raise RuntimeError('selected executable does not match expected release pin')
        challenge = os.urandom(16).hex()
        (root / 'challenge').write_text(challenge)
        result = subprocess.run(command, cwd=root, env=env, capture_output=True, timeout=120)
        (root / f'arm-{i}.out').write_bytes(result.stdout + result.stderr)
        lines = result.stdout.decode().splitlines()
        if result.returncode or lines.count('test fresh_value ... ok') != 1 or lines.count('challenge:' + challenge) != 1:
            raise RuntimeError(f'arm {i}: expected a fresh named verdict: {root}')
        print(f'arm {i}: {pins[index]} fresh_value passed')


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--tool-bin', type=Path, required=True, help='native pinned Cargo and rustc bin, not rustup proxies')
    sub = cli.add_subparsers(dest='mode', required=True)
    c = sub.add_parser('cancel')
    c.add_argument('client', type=Path, help='installed kiri (or installed cargo-kiri for direct invocation)')
    r = sub.add_parser('rollback')
    for label in ('a', 'b'):
        r.add_argument('--bin-' + label, type=Path, required=True, help='complete installed release bin directory')
        r.add_argument('--sha-' + label, required=True, help='expected executable SHA-256 from the release receipt')
    o = cli.parse_args()
    root = Path(tempfile.mkdtemp(prefix='public-session-life-')).resolve()
    print(f'Evidence: {root}', flush=True)
    fixture(root)
    home = root / 'home'; home.mkdir()
    tools = o.tool_bin.resolve(strict=True)
    for name in ('cargo', 'rustc'):
        if not (tools / name).is_file():
            cli.error('missing pinned ' + name)
    env = {'HOME': str(home), 'PATH': os.pathsep.join((str(tools), '/usr/bin', '/bin')),
           'CARGO_HOME': str(home / 'cargo'), 'CARGO_TARGET_DIR': str(root / 'target'),
           'CARGO_NET_OFFLINE': 'true', 'RUSTC': str(tools / 'rustc'), 'LC_ALL': 'C'}
    if o.mode == 'cancel':
        cancel(root, [str(o.client.resolve(strict=True))], env)
        print('Cancellation reached harness and its sleeping descendant.')
    else:
        if o.sha_a == o.sha_b:
            cli.error('A and B must be different released executable digests')
        rollback(root, 'kiri', [o.bin_a.resolve(strict=True), o.bin_b.resolve(strict=True)],
                 [o.sha_a, o.sha_b], env)


if __name__ == '__main__':
    main()
