#!/usr/bin/python3 -I
"""Linux only, private capture; never compiles the target. Operator controls, not project config:
init NEW_ABS_STATE REVIEW.json: trusted cwd, compiler, source and dep paths must be canonical;
source_sha256, sdk_sha256 and deps (absolute path -> digest) are independently reviewed pins;
probes is a list of exact metadata-only compiler argument vectors. Use immutable read-only mounts
for all inputs, a clean trusted Cargo config/environment, no nested wrapper/build scripts/network,
private isolated scratch, and prebuilt dependencies. Each -L dependency dir must contain ONLY
pinned .rlib/.so files or reviewed .d/.rmeta siblings (including their path disclosure). Don't prune
or modify live Cargo output to pass. Unsupported metadata queries also stop the run, even if
listed in probes. This wrapper is NOT a sandbox for Cargo.
KIRI_OBSERVE_STATE=ABS_STATE RUSTC_WRAPPER=ABS_SCRIPT: first target returns 86, not success.
After Cargo exits and ALL wrappers drain, privately review candidate.json, the actual cwd/SDK
mapping and every arg. Resolve all -L, extern, proc-macro runtime/transitive and sysroot inputs;
exclude unmodeled include!/env!, Cargo/build output, loader, linker/native or file/env inputs.
If incomplete, ambiguous or changed, discard state. Never log argv or export the private files.
finish ABS_STATE REVIEWED_CANDIDATE_SHA256: digest ATTESTS to that independent review; don't
blindly compute and pass it. observation.json is captured only, not admitted/executed/verified.
"""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

TARGET = 'aarch64-unknown-linux-gnu'
SOURCE = 'nativelink-error/tests/error_tests.rs'


class Stop(Exception):
    pass


def need(ok, reason):
    if not ok:
        raise Stop(reason)


def canonical(value):
    p = Path(value)
    need(str(p.resolve(strict=True)) == value, 'noncanonical-path')
    return p


def digest(p):
    need(p.is_file(), 'not-regular')
    h = hashlib.sha256()
    with p.open('rb') as f:
        for chunk in iter(lambda: f.read(1048576), b''):
            h.update(chunk)
    return h.hexdigest()


def unique(pairs):
    d = dict(pairs)
    need(len(d) == len(pairs), 'duplicate-key')
    return d


MANIFEST_BYTES = 1 << 20


def load(p):
    with p.open('rb') as f:
        data = f.read(MANIFEST_BYTES+1)
    need(len(data) <= MANIFEST_BYTES, 'observation-size')
    return json.loads(data, object_pairs_hook=unique)


def write(p, data):
    data = (json.dumps(data, sort_keys=True, allow_nan=False) + '\n').encode()
    need(len(data) <= MANIFEST_BYTES, 'observation-size')
    with p.open('xb') as out:
        out.write(data)


RING_LIBS = {'ring_core_0_17_14_', 'ring_core_0_17_14__test'}


def review_roots(r):
    roots = r['roots']
    need(isinstance(roots, dict) and set(roots) == {'target', 'host', 'native'}, 'root-schema')
    dirs = {kind: canonical(path) for kind, path in roots.items()}
    for kind, path in dirs.items():
        need(path.is_dir() and all(path != other and path not in other.parents
             for key, other in dirs.items() if key != kind), 'overlapping-or-invalid-root')

    native = r['native']
    expected = {str(dirs['native'] / ('lib' + name + '.a')) for name in RING_LIBS}
    need(isinstance(native, dict) and expected <= set(native), 'native-schema')
    objects = set(native) - expected
    need(len(objects) in (0, 24), 'ring-object-count')
    for key, pin in native.items():
        p = canonical(key)
        need(p.is_file(), 'not-regular')
        with p.open('rb') as f:
            if key in objects:
                need(p.parent == dirs['native'] and len(p.name) <= 255 and
                     re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_.-]*\.o', p.name), 'ring-object-name')
                hdr = f.read(64)
                need(64 <= p.stat().st_size <= 16 << 20 and len(hdr) == 64 and
                     hdr.startswith(b'\x7fELF\x02\x01\x01') and hdr[16:24] == bytes([1,0,183,0,1,0,0,0])
                     and hdr[52:54] == bytes([64,0]), 'ring-object-type')
            else:
                need(f.read(8) == b'!<arch>\n', 'native-archive-magic')
        need(digest(p) == pin, 'native-pin')

    need(all(Path(key).parent in (dirs['target'], dirs['host']) for key in r['deps']), 'dep-parent')
    for kind, path in dirs.items():
        pins = native if kind == 'native' else r['deps']
        need(all(str(entry) in pins for entry in path.iterdir()), 'unreviewed-root-entry')


def input_budget(r):
    deps = r['deps']
    need(isinstance(deps, dict) and deps, 'missing-closure')
    if 'roots' in r:
        roots = r['roots']; native = r['native']
        need(isinstance(native, dict) and len(native) in (2,26), 'native-count')
        limits = {roots['target']:576, roots['host']:192}
        counts = dict.fromkeys(limits,0)
        for key in deps:
            parent = str(Path(key).parent); need(parent in limits,'dep-parent')
            counts[parent] += 1; need(counts[parent] <= limits[parent],'dependency-count-budget')
    else:
        native = {}; need(len(deps) <= 512,'dependency-count-budget')
    total = 0
    for path in [r['source'], *deps, *native]:
        f = canonical(path); need(f.is_file(),'not-regular')
        size = f.stat().st_size
        cap = (16 if path in native and path.endswith('.o') else 128) << 20
        need(0 < size <= cap,'input-file-budget')
        total += size; need(total <= 512 << 20,'aggregate-input-budget')


def reviewed(r):
    base = {'cwd','compiler','source','source_sha256','sdk_sha256','deps','probes'}
    need(set(r) in (base, base | {'roots', 'native'}), 'review-schema')
    input_budget(r)
    need(canonical(r['cwd']).is_dir() and canonical(r['compiler']).is_file(), 'review-path')
    src = canonical(r['source'])
    need(str(src).endswith('/'+SOURCE) and digest(src) == r['source_sha256'], 'source-pin')
    need(re.fullmatch('[a-f0-9]{64}', r['sdk_sha256']), 'sdk-pin')
    need(isinstance(r['probes'], list) and all(isinstance(a,list) and all(isinstance(v,str) for v in a) for a in r['probes']), 'probe-schema')
    paths = r['deps']
    need(isinstance(paths, dict) and paths, 'missing-closure')
    if 'roots' in r:
        review_roots(r)
        # A digest alone does not distinguish a proc macro from a native shared library.
        need(not any(key.endswith('.so') for key in paths), 'proc-macro-role-runtime-and-seal-unverified')
    deps = {}
    for key,pin in paths.items():
        p = canonical(key)
        need(re.fullmatch(r'(?:lib[\w-]+\.(?:so|rlib|rmeta)|[\w-]+\.d)',p.name,re.ASCII) and p.name not in deps, 'dep-basename')
        need(digest(p) == pin, 'dependency-pin')
        deps[p.name] = pin
    return deps


def options(args, key):
    values = []
    for i, arg in enumerate(args):
        if arg == key:
            need(i+1 < len(args), 'missing-value')
            values.append(args[i+1])
        elif arg.startswith(key+'='):
            values.append(arg[len(key)+1:])
        elif key in ('-L', '-l') and arg.startswith(key):
            values.append(arg[2:])
    return values


def observation(r, args):
    deps = reviewed(r)
    need(all(x not in ('--','-') and not x.startswith('@') for x in args), 'indirect-argument')
    need(options(args,'--target') == [TARGET] and options(args,'--crate-name') == ['error_tests']
         and args.count('--test') == 1, 'target-shape')
    sources = [x for x in args if x.endswith('.rs')]
    need(len(sources) == 1 and sources[0] in (SOURCE,'tests/error_tests.rs') and
         str((Path(r['cwd'])/sources[0]).resolve(strict=True)) == r['source'], 'source-path')
    externs = options(args,'--extern')
    need(externs, 'missing-extern')
    for value in externs:
        name, sep, path = value.partition('=')
        need(sep and re.fullmatch(r'[A-Za-z_]\w*',name,re.ASCII) and path in r['deps'] and path.endswith(('.rlib','.so')), 'unreviewed-extern')
    record = dict(argv=args,target=TARGET,sdk_sha256=r['sdk_sha256'],source_sha256=r['source_sha256'],deps=deps)
    searches = options(args, '-L')
    if 'roots' in r:
        roots = r['roots']
        expected = ['dependency='+roots['target'], 'dependency='+roots['host'], 'native='+roots['native']]
        need(sorted(searches) == sorted(expected), 'unreviewed-search-list')
        need(all(lib in {'static='+name for name in RING_LIBS} for lib in options(args, '-l')), 'unreviewed-library')
        return dict(record, roots=roots, native=r['native'], deps=r['deps'])
    for value in searches:
        kind, sep, directory = value.partition('=')
        need(kind == 'dependency' and sep, 'unreviewed-search-kind')
        directory = canonical(directory)
        need(directory in {Path(p).parent for p in r['deps']} and
             all(str(p) in r['deps'] for p in directory.iterdir()), 'unreviewed-search-path')
    return record


def probe(args):
    if args in (['-vV'], ['--version']):
        return True
    # Cargo's empty-stdin metadata query. Never pass an arbitrary switch or input through.
    if args[:3] != ['-', '--crate-name', '___']:
        return False
    words = iter(args[3:]); printed = False
    allowed = {'--target':{TARGET}, '--print':{'file-names','sysroot','split-debuginfo','crate-name','cfg','target-libdir'},
               '--crate-type':{'bin','lib','rlib','dylib','cdylib','staticlib','proc-macro'}}
    for token in words:
        if token == '-Wwarnings':
            continue
        key,sep,value = token.partition('=')
        if key not in allowed or (value if sep else next(words,None)) not in allowed[key]:
            return False
        printed |= key == '--print'
    return printed


def main(cli):
    need(sys.platform == 'linux', 'linux-required')
    os.umask(0o077)
    if len(cli) == 3 and cli[0] == 'init':
        state = Path(cli[1]); need(state.is_absolute() and state.parent.resolve(strict=True) == state.parent, 'state-path')
        r = load(Path(cli[2])); reviewed(r)
        state.mkdir(mode=0o700); write(state/'review.json',r); (state/'lock').touch(exist_ok=False)
        return 0
    finish = len(cli) == 3 and cli[0] == 'finish'
    state = canonical(cli[1] if finish else os.environ['KIRI_OBSERVE_STATE'])
    st = state.stat(); need(state.is_dir() and st.st_uid == os.getuid() and st.st_mode & 0o077 == 0,'state-not-private')
    with (state/'lock').open('rb') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        need(not (state/'refused').exists(), 'previous-refusal')
        candidate = state/'candidate.json'; out = state/'observation.json'
        try:
            r = load(state/'review.json')
            need(not out.exists(), 'session-finished')
            if finish:
                need(candidate.exists() and digest(candidate) == cli[2], 'missing-or-unreviewed-candidate')
                c = load(candidate); need(c == observation(r,c['argv']), 'review-mismatch')
                # Atomically publish the reviewed bytes (no overwrite).
                os.link(candidate,out)
                return 0
            need(cli and cli[0] == r['compiler'], 'unexpected-compiler')
            args = cli[1:]
            if args in r['probes'] and probe(args):
                rc = subprocess.run(cli, stdin=subprocess.DEVNULL, env={}).returncode
                need(rc == 0,'metadata-probe-failed'); return 0
            need(not candidate.exists(), 'multiple-invocations')
            need(str(Path.cwd()) == r['cwd'], 'unexpected-cwd')
            record = observation(r,args); write(candidate,record)
            print('captured-private-candidate',file=sys.stderr)
            return 86
        except BaseException:
            (state/'refused').touch(); out.unlink(missing_ok=True)
            raise


if __name__ == '__main__':
    try:
        sys.exit(main(sys.argv[1:]))
    except Stop as exc:
        print('refused:',exc,file=sys.stderr); sys.exit(2)
    except Exception:
        print('refused: invalid-control-or-input',file=sys.stderr); sys.exit(2)
