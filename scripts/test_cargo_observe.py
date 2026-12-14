"""Linux only: python3 -I scripts/test_cargo_observe.py (no Cargo/network)."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name('cargo_observe.py').resolve()
TARGET = 'aarch64-unknown-linux-gnu'


def digest(data):
    return hashlib.sha256(data).hexdigest()


@unittest.skipUnless(sys.platform == 'linux', 'Linux only')
class Observer(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.state = self.root / 'state'
        self.src = 'nativelink-error/tests/error_tests.rs'
        src = self.root / self.src
        src.parent.mkdir(parents=True)
        src.write_bytes(b'#[test] fn works() {}')
        self.compiler = self.root / 'rustc'
        self.compiler.write_text('#!/bin/sh\nexit 99\n')
        self.compiler.chmod(0o555)
        self.deps = self.root / 'deps'
        self.deps.mkdir()
        self.pins = {}
        for name in ['libdirect.rlib', 'libderive.so', 'libtransitive.rlib']:
            (self.deps / name).write_bytes(name.encode())
            self.pins[str(self.deps / name)] = digest(name.encode())
        self.review = dict(cwd=str(self.root), source=str(src), source_sha256=digest(src.read_bytes()),
                           compiler=str(self.compiler), sdk_sha256='1'*64, deps=self.pins, probes=[])
        self.reviewfile = self.root / 'review.json'
        self.args = ['--crate-name','error_tests', self.src,'--test','--target',TARGET,
                     '-L','dependency='+str(self.deps),'--extern','direct='+str(self.deps/'libdirect.rlib'),
                     '--extern','derive='+str(self.deps/'libderive.so')]

    def cli(self, *args):
        return subprocess.run([sys.executable,'-I',str(SCRIPT),*map(str,args)], cwd=self.root,
                              env={'KIRI_OBSERVE_STATE':str(self.state),'UNAPPROVED':'secret'}, capture_output=True)

    def init(self):
        self.reviewfile.write_text(json.dumps(self.review))
        self.assertEqual(self.cli('init', self.state,self.reviewfile).returncode, 0)

    def wrap(self):
        return self.cli(self.compiler,*self.args)

    def finish(self):
        candidate = self.state/'candidate.json'
        pin = digest(candidate.read_bytes()) if candidate.exists() else '0'*64
        return self.cli('finish',self.state,pin)

    def test_exact_schema_and_private_capture(self):
        self.init()
        result = self.wrap()
        self.assertEqual(result.returncode, 86)
        self.assertNotIn(os.fsencode(self.root),result.stdout+result.stderr)
        self.assertEqual(self.finish().returncode,0)
        out = self.state/'observation.json'
        self.assertEqual(out.stat().st_mode & 0o077,0)
        self.assertEqual(json.loads(out.read_bytes()),dict(argv=self.args,target=TARGET,
                         sdk_sha256='1'*64,source_sha256=self.review['source_sha256'],
                         deps={Path(k).name:v for k,v in self.pins.items()}))

    def v2(self):
        host, native = self.root/'host', self.root/'native'
        host.mkdir(); native.mkdir()
        old = self.deps/'libderive.so'
        del self.pins[str(old)]
        old.unlink()
        new = host/'libhost.rlib'
        new.write_bytes(b'host'); self.pins[str(new)] = digest(b'host')
        self.args[-1] = 'host='+str(new)
        self.args += ['-Ldependency='+str(host), '-L', 'native='+str(native)]
        self.review['roots'] = dict(target=str(self.deps), host=str(host), native=str(native))
        archives = self.review['native'] = {}
        for lib in ('libring_core_0_17_14_.a', 'libring_core_0_17_14__test.a'):
            path = native/lib
            path.write_bytes(b'!<arch>\n'); archives[str(path)] = digest(path.read_bytes())

    def assert_bad_review(self):
        self.reviewfile.write_text(json.dumps(self.review))
        self.assertNotEqual(self.cli('init', self.state, self.reviewfile).returncode, 0)
        self.assertFalse(self.state.exists())

    def test_v2_exact_schema(self):
        self.v2()
        for i, libs in enumerate(([], ['-l', 'static=ring_core_0_17_14_', '-l', 'static=ring_core_0_17_14__test'])):
            self.state = self.root/f'state{i}'
            self.args += libs
            self.init()
            self.assertEqual(self.wrap().returncode, 86)
            self.assertEqual(self.finish().returncode, 0)
            self.assertEqual(json.loads((self.state/'observation.json').read_bytes()),
                             dict(argv=self.args, target=TARGET, sdk_sha256='1'*64,
                                  source_sha256=self.review['source_sha256'], deps=self.pins,
                                  roots=self.review['roots'], native=self.review['native']))

    def test_v2_partial_or_invalid_roots(self):
        self.v2()
        for key in ('roots', 'native'):
            old = self.review.pop(key); self.assert_bad_review(); self.review[key] = old
        roots = self.review['roots']; host = roots['host']
        nested = self.deps/'nested'; nested.mkdir()
        for bad in (roots['target'], str(nested), host+'/.', 'host'):
            roots['host'] = bad; self.assert_bad_review()
        roots['host'] = host; nested.rmdir()
        alias = self.root/'alias'; alias.symlink_to(host)
        roots['host'] = str(alias); self.assert_bad_review()

    def test_v2_dep_keys_and_duplicate_names(self):
        self.v2()
        src = self.deps/'libdirect.rlib'
        pin = self.pins.pop(str(src))
        for bad in (src.name, str(self.deps)+'/./'+src.name, str(self.root/src.name)):
            self.pins[bad] = pin; self.assert_bad_review(); del self.pins[bad]
        self.pins[str(src)] = pin
        duplicate = self.root/'host'/src.name
        duplicate.write_bytes(src.read_bytes()); self.pins[str(duplicate)] = pin
        self.assert_bad_review()

    def test_v2_native_pairs_magic_and_pin(self):
        self.v2()
        pins = self.review['native']; key, pin = pins.popitem()
        self.assert_bad_review()
        other = Path(key).with_name('libother.a'); other.write_bytes(b'!<arch>\n')
        pins[str(other)] = pin; self.assert_bad_review(); del pins[str(other)]; other.unlink()
        pins[key] = '0'*64; self.assert_bad_review()
        for content in (b'!<thin>\n', b'not ar'):
            Path(key).write_bytes(content); pins[key] = digest(content); self.assert_bad_review()
        Path(key).unlink(); Path(key).mkdir(); self.assert_bad_review()

    def test_v2_requires_exact_searches_and_link_libraries(self):
        self.v2()
        base = self.args[:]; roots = self.review['roots']
        searches = [['-L', 'dependency='+roots['target']], ['-Ldependency='+roots['host']],
                    ['-L', 'native='+roots['native']]]
        cases = []
        for search in searches:
            idx = next(i for i in range(len(base)) if base[i:i+len(search)] == search)
            cases.extend([base[:idx]+base[idx+len(search):], base+search])
        cases += [base+extra for extra in (['-Lframework='+roots['host']], ['-L', roots['native']],
                  ['-l', 'static=other'], ['-ldylib=ring_core_0_17_14_'], ['-lring_core_0_17_14_'], ['-l'])]
        for i, args in enumerate(cases):
            with self.subTest(case=i):
                self.state = self.root/f'state{i}'; self.args = args; self.init()
                self.assertNotEqual(self.wrap().returncode, 86)
                self.assertNotEqual(self.finish().returncode, 0)

    def test_v2_root_extras_and_shared_libraries(self):
        self.v2()
        for kind, directory in self.review['roots'].items():
            extra = Path(directory)/'libother.so'; extra.touch(); self.assert_bad_review()
            if kind != 'native':
                self.pins[str(extra)] = digest(b''); self.assert_bad_review(); del self.pins[str(extra)]
            extra.unlink()

    def test_reviewed_24_object_siblings_preserved_only_as_inputs(self):
        self.v2()
        native = Path(self.review['roots']['native'])
        obj = bytearray(64); obj[:7] = b'\x7fELF\x02\x01\x01'; obj[16:20] = bytes([1,0,183,0]); obj[20]=1; obj[52]=64
        for i in range(24):
            path = native / f'member-{i}.o'
            path.write_bytes(obj); self.review['native'][str(path)] = digest(obj)
        pin = self.review['native'].pop(str(path)); self.assert_bad_review()
        self.review['native'][str(path)] = pin
        obj[16]=3; path.write_bytes(obj); self.review['native'][str(path)] = digest(obj); self.assert_bad_review()
        obj[16]=1; path.write_bytes(obj); self.review['native'][str(path)] = pin
        self.init(); self.assertEqual(self.wrap().returncode,86); self.assertEqual(self.finish().returncode,0)
        got = json.loads((self.state/'observation.json').read_bytes())
        self.assertEqual(got['native'],self.review['native']); self.assertEqual(got['argv'],self.args)

    def test_count_budget_fits_519_and_158_without_removing_limits(self):
        self.v2()
        for role, count in [('target',519),('host',158)]:
            root = Path(self.review['roots'][role]); existing = len(list(root.iterdir()))
            for i in range(count-existing):
                path = root / f'{role}-{i}.d'; path.write_bytes(b'd'); self.pins[str(path)] = digest(b'd')
        self.init(); self.assertEqual(self.wrap().returncode,86)
        self.state = self.root/'over-count'
        root = Path(self.review['roots']['host'])
        for i in range(35):
            path = root / f'extra-{i}.d'; path.write_bytes(b'd'); self.pins[str(path)] = digest(b'd')
        self.assert_bad_review()

    def test_source_and_all_operands_share_one_byte_budget(self):
        self.v2()
        for i in range(4):
            path = self.deps / f'test-large-{i}.d'
            with path.open('wb') as f: f.truncate(128 << 20)  # sparse; must refuse before hashing
            self.pins[str(path)] = '0'*64
        self.reviewfile.write_text(json.dumps(self.review))
        result = self.cli('init', self.state, self.reviewfile)
        self.assertIn(b'aggregate-input-budget', result.stderr)
        self.assertFalse(self.state.exists())

    def test_seeded_proc_macros_remain_unrepresentable(self):
        self.v2()
        for i in range(25):
            path = Path(self.review['roots']['host']) / f'libderive_{i}.so'
            path.write_bytes(b'placeholder, not a loaded object'); self.pins[str(path)] = digest(path.read_bytes())
        self.reviewfile.write_text(json.dumps(self.review))
        result = self.cli('init', self.state, self.reviewfile)
        self.assertIn(b'proc-macro-role-runtime-and-seal-unverified', result.stderr)
        self.assertFalse(self.state.exists())
        self.review['proc_macro_approved'] = True  # checkout assertions are not evidence
        self.assert_bad_review()

    def test_v2_finish_rechecks_native_inputs(self):
        self.v2(); self.init(); self.assertEqual(self.wrap().returncode, 86)
        Path(next(iter(self.review['native']))).write_bytes(b'!<arch>\nchanged')
        self.assertNotEqual(self.finish().returncode, 0)
        self.assertFalse((self.state/'observation.json').exists())

    def test_multiple_is_sticky(self):
        self.init(); self.wrap(); self.wrap()
        self.assertNotEqual(self.finish().returncode,0)
        self.assertFalse((self.state/'observation.json').exists())

    def test_zero_refused(self):
        self.init(); self.assertNotEqual(self.finish().returncode,0)

    def test_implicit_target(self):
        self.init(); del self.args[4:6]; self.wrap()
        self.assertNotEqual(self.finish().returncode,0)

    def test_response_file(self):
        self.init(); self.args.append('@flags'); self.wrap()
        self.assertNotEqual(self.finish().returncode,0)

    def test_unreviewed_search_input(self):
        self.init(); (self.deps/'libother.rlib').touch(); self.wrap()
        self.assertNotEqual(self.finish().returncode,0)

    def test_stock_cargo_siblings_are_not_a_sealed_closure(self):
        self.init()
        for suffix in ('.d', '.rmeta'):
            (self.deps/('libdirect'+suffix)).touch()
        self.assertNotEqual(self.wrap().returncode,86)
        self.assertNotEqual(self.finish().returncode,0)

    def test_reviewed_cargo_siblings_are_pinned_not_ignored(self):
        for name in ('direct-aa.d', 'libdirect-aa.rmeta'):
            path = self.deps/name
            path.write_bytes(b'reviewed')
            self.pins[str(path)] = digest(b'reviewed')
        self.init()
        self.assertEqual(self.wrap().returncode,86)
        self.assertEqual(self.finish().returncode,0)

    def test_duplicate_basename_even_if_same_digest(self):
        duplicate = self.root/'libdirect.rlib'
        duplicate.write_bytes((self.deps/duplicate.name).read_bytes())
        self.pins[str(duplicate)] = digest(duplicate.read_bytes())
        self.reviewfile.write_text(json.dumps(self.review))
        self.assertNotEqual(self.cli('init', self.state,self.reviewfile).returncode,0)
        self.assertFalse(self.state.exists())

    def test_approved_print_probe_is_not_a_target(self):
        probe = ['-', '--crate-name','___','--print=file-names','--crate-type','rlib']
        self.review['probes'] = [probe]
        self.compiler.chmod(0o755)
        self.compiler.write_text('#!/bin/sh\nexit 0\n')
        self.init()
        self.assertEqual(self.cli(self.compiler,*probe).returncode,0)
        self.assertFalse((self.state/'candidate.json').exists())
        self.assertEqual(self.wrap().returncode,86)
        self.assertEqual(self.finish().returncode,0)

    def test_changed_transitive_after_capture(self):
        self.init(); self.wrap(); (self.deps/'libtransitive.rlib').write_bytes(b'changed')
        self.assertNotEqual(self.finish().returncode,0)

    def test_wrong_review_digest(self):
        self.init(); self.wrap()
        self.assertNotEqual(self.cli('finish',self.state,'f'*64).returncode,0)

    def test_other_compilation_not_forwarded(self):
        self.init(); self.args=[self.src.replace('error_tests','other')]
        self.assertNotIn(self.wrap().returncode,(0,86,99)); self.wrap()
        self.assertNotEqual(self.finish().returncode,0)


if __name__ == '__main__':
    unittest.main()
