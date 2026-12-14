"""Synthetic SDK assembly negatives. Never install this test tree as a trusted SDK."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('assembly', Path(__file__).resolve().parents[1] / 'vendor_git.py')
v = importlib.util.module_from_spec(spec)
spec.loader.exec_module(v)


class Vendor(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name).resolve()
        self.sdk = root / 'sdk'
        self.sdk.mkdir()
        self.vendor = root / 'vendor'
        self.package = self.vendor / 'demo'
        self.package.mkdir(parents=True)
        self.lock = root / 'Cargo.lock'
        self.rev = 'a' * 40
        self.source = f'git+https://example.invalid/demo?rev={self.rev}#{self.rev}'
        package = 'name = "demo"\nversion = "0.1.0"\n'
        self.lock.write_text(f'version = 4\n[[package]]\n{package}source = "{self.source}"\n')
        (self.package / 'Cargo.toml').write_text('[package]\n' + package)
        (self.package / 'lib.rs').write_text('pub fn number() -> u8 { 1 }')
        self.checksum = self.package / '.cargo-checksum.json'
        self.checksum.write_text(json.dumps(dict(package=None, files={
            p.name: v.sha(p.read_bytes()) for p in self.package.iterdir()})))
        self.approval = root / 'approval.json'
        self.approval.write_text(json.dumps({self.source: {'demo': v.sha(self.checksum.read_bytes())}}))
        self.pin = v.sha(self.approval.read_bytes())

    def stage(self):
        v.stage(self.lock, self.vendor, self.sdk, self.approval, self.pin)

    def test_exact_source(self):
        self.stage()
        root = self.sdk / 'opt/kiri-git' / v.sha(self.lock.read_bytes())
        index = json.loads((root / 'sources.json').read_bytes())
        self.assertEqual(index['sources'], [self.source])
        self.assertEqual(index['provenance'], self.pin)
        self.assertEqual(index['files']['0/demo/lib.rs'], v.sha((self.package / 'lib.rs').read_bytes()))

    def test_substitute_same_name_version(self):
        (self.package / 'lib.rs').write_text('pub fn number() -> u8 { 2 }')
        with self.assertRaises(ValueError):
            self.stage()

    def test_substitute_checksum(self):
        self.checksum.write_text('{"package":null,"files":{}}')
        with self.assertRaises(ValueError):
            self.stage()

    def test_wrong_origin(self):
        self.lock.write_text(self.lock.read_text().replace('example.invalid', 'other.invalid'))
        with self.assertRaises((ValueError, KeyError)):
            self.stage()

    def test_locked_revision_mismatch(self):
        self.lock.write_text(self.lock.read_text().replace('#'+self.rev, '#'+'b'*40))
        with self.assertRaises(ValueError):
            self.stage()

    def test_untrusted_approval(self):
        self.approval.write_text('{}')
        with self.assertRaises(ValueError):
            self.stage()

    def test_missing_file(self):
        (self.package / 'lib.rs').unlink()
        with self.assertRaises(ValueError):
            self.stage()


if __name__ == '__main__':
    unittest.main()
