#!/usr/bin/env python3
"""Verify NativeLink f22e642's generated Rust against a local Bazel JSON-lines BEP.

Usage: python3 -I scripts/check-nativelink-protos.py CHECKOUT [BEP.json]
Without a BEP, emit the candidate inventory fingerprint from public source only.
Reads only; never imports the checkout or follows a BEP URI.
"""

import argparse
import ast
import hashlib
import json
from pathlib import Path


def verify(checkout, bep):
    proto = checkout / 'nativelink-proto'
    # The upstream updater prepends this literal to each package, not to lib.rs.
    (license_text,) = [ast.literal_eval(node.value) for node in
                       ast.parse((proto / 'update_protos.py').read_bytes()).body
                       if isinstance(node, ast.Assign) and any(
                           isinstance(t, ast.Name) and t.id == '_RUST_LICENSE'
                           for t in node.targets)]
    header = license_text.encode('utf-8')
    packages = sorted((proto / 'genproto').glob('*.pb.rs'))
    if len(packages) != 18 or len(header) != 641:
        raise ValueError('unexpected source inventory or upstream license')
    expected = {}
    for path in [*packages, proto / 'genproto/lib.rs']:
        data = path.read_bytes()
        if path.name != 'lib.rs':
            if not data.startswith(header):
                raise ValueError(f'{path.name}: missing exact upstream prefix')
            data = data[len(header):]
        expected['nativelink-proto/' + path.name] = (len(data), hashlib.sha256(data).hexdigest())

    if bep is None:
        inventory = json.dumps(expected, sort_keys=True, separators=(',', ':')).encode()
        print('Candidate inventory SHA-256 (no BEP checked):', hashlib.sha256(inventory).hexdigest())
        return

    seen = set()
    with bep.open('rb') as lines:
        for line in lines:
            event = json.loads(line)
            for f in event.get('namedSetOfFiles', {}).get('files', []):
                name = f['name']
                if name in expected:
                    if (int(f['length']), f['digest']) != expected[name]:
                        raise ValueError(f'{name}: candidate differs from BEP')
                    seen.add(name)
    if missing := expected.keys() - seen:
        raise ValueError('missing BEP entries: ' + ', '.join(sorted(missing)))
    print('18/18 package bodies match after removing exactly 641 license bytes; lib.rs matches unchanged.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('checkout', type=Path)
    parser.add_argument('bep', nargs='?', type=Path)
    args = parser.parse_args()
    try:
        verify(args.checkout, args.bep)
    except (OSError, KeyError, ValueError, SyntaxError) as err:
        parser.exit(1, f'proof failed: {err}\n')
