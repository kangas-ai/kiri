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


def load(p):
    return json.loads(p.read_bytes(), object_pairs_hook=unique)


def write(p, data):
    with p.open('x') as out:
        json.dump(data, out, sort_keys=True, allow_nan=False)
        out.write('\n')


def reviewed(r):
    need(set(r) == {'cwd','compiler','source','source_sha256','sdk_sha256','deps','probes'}, 'review-schema')
    need(canonical(r['cwd']).is_dir() and canonical(r['compiler']).is_file(), 'review-path')
    src = canonical(r['source'])
    need(str(src).endswith('/'+SOURCE) and digest(src) == r['source_sha256'], 'source-pin')
    need(re.fullmatch('[a-f0-9]{64}', r['sdk_sha256']), 'sdk-pin')
    need(isinstance(r['probes'], list) and all(isinstance(a,list) and all(isinstance(v,str) for v in a) for a in r['probes']), 'probe-schema')
    paths = r['deps']
    need(isinstance(paths, dict) and paths, 'missing-closure')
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
        elif key == '-L' and arg.startswith('-L'):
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
    for value in options(args,'-L'):
        kind, sep, directory = value.partition('=')
        need(kind == 'dependency' and sep, 'unreviewed-search-kind')
        directory = canonical(directory)
        need(directory in {Path(p).parent for p in r['deps']} and
             all(str(p) in r['deps'] for p in directory.iterdir()), 'unreviewed-search-path')
    return dict(argv=args,target=TARGET,sdk_sha256=r['sdk_sha256'],source_sha256=r['source_sha256'],deps=deps)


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
