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
