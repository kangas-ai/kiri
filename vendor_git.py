"""Trusted SDK assembly only: stage reviewed cargo-vendor Git packages, never fetch."""
import hashlib
import json
from pathlib import Path
import re
import sys
import tomllib


def require(ok):
    if not ok:
        raise ValueError('unsupported or inconsistent locked Git vendor input')


def sha(data):
    return hashlib.sha256(data).hexdigest()


def regular(path):
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= 1 << 30)
    return path.read_bytes()


def stage(lock, vendor, sdk, approval, pin):
    provenance = regular(approval)
    require(sha(provenance) == pin)
    approved = json.loads(provenance)
    observed = {}
    data = regular(lock)
    packages = tomllib.loads(data.decode())['package']
    wanted = {}
    for pkg in packages:
        source = pkg.get('source', '')
        if not source.startswith('git+'):
            continue
        require(re.fullmatch(r'git\+https://[a-zA-Z0-9.-]+/[a-zA-Z0-9._/-]+\?rev=([0-9a-f]{40})#\1', source))
        key = (pkg['name'], pkg['version'])
        require(key not in wanted)
        wanted[key] = source
    require(wanted and vendor.is_dir() and not vendor.is_symlink())
    selection = {}
    for entry in vendor.iterdir():
        require(not entry.is_symlink() and entry.is_dir())
        raw = regular(entry / '.cargo-checksum.json')
        checks = json.loads(raw)
        if checks['package'] is not None:
            continue  # registry package; keep using the normal registry vendor root
        pkg = tomllib.loads(regular(entry / 'Cargo.toml').decode())['package']
        key = (pkg['name'], pkg['version'])
        require(key in wanted and key not in selection)
        require(approved[wanted[key]][entry.name] == sha(raw))
        observed.setdefault(wanted[key], {})[entry.name] = sha(raw)
        selection[key] = entry, checks['files']
    require(selection.keys() == wanted.keys() and observed == approved)
    root = sdk / 'opt' / 'kiri-git' / sha(data)
    require(sdk.is_absolute() and sdk.resolve(strict=True) == sdk)
    for directory in [sdk / 'opt', root.parent]:
        directory.mkdir(exist_ok=True)
        require(directory.resolve(strict=True) == directory)
    root.mkdir()
    sources = sorted(set(wanted.values()))
    files = {}
    for key, (entry, expected) in selection.items():
        dest = root / str(sources.index(wanted[key])) / entry.name
        dest.mkdir(parents=True)
        actual = {}
        for path in entry.rglob('*'):
            require(not path.is_symlink() and '.git' not in path.relative_to(entry).parts)
            if path.is_dir():
                continue
            payload = regular(path)
            relative = path.relative_to(entry)
            output = dest / relative
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(payload)
            output.chmod(0o644)
            digest = sha(payload)
            files[output.relative_to(root).as_posix()] = digest
            if str(relative) != '.cargo-checksum.json':
                actual[relative.as_posix()] = digest
        require(expected == actual and sha(regular(dest / '.cargo-checksum.json')) == approved[wanted[key]][entry.name])
    index = dict(lock=sha(data), sources=sources, files=files, provenance=pin)
    (root / 'sources.json').write_text(json.dumps(index, sort_keys=True, separators=(',', ':')))


if __name__ == '__main__':
    if len(sys.argv) != 6:
        raise SystemExit('vendor_git.py CARGO_LOCK REVIEWED_CARGO_VENDOR_DIRECTORY SDK_STAGE APPROVAL_JSON APPROVAL_SHA256')
    stage(*map(Path, sys.argv[1:5]), sys.argv[5])
