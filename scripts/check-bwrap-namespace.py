#!/usr/bin/env python3
"""Standalone public Linux namespace smoke test. Never changes host policy or retries with privileges."""
import os
from pathlib import Path
import platform
import re
import stat
import subprocess
import tempfile


def main():
    if platform.system() != 'Linux' or platform.machine() != 'aarch64' or os.getuid() == 0:
        raise SystemExit('requires nonroot Linux ARM64')
    bwrap = Path('/usr/bin/bwrap')
    if not bwrap.is_file() or bwrap.stat().st_mode & 0o6000:
        raise SystemExit('non-setuid bubblewrap is required; namespace not tested')
    # Only the distribution shell and its loader/runtime are exposed. No SDK, checkout,
    # host home, host /usr mount, service connection, or CI environment in the namespace.
    shell = Path('/bin/dash').resolve(strict=True)
    listing = subprocess.check_output(['/usr/bin/ldd', shell], env={'LC_ALL':'C'}, text=True)
    libs = re.findall(r'(/[^\s]+)\s+\(0x[0-9a-fA-F]+\)', listing)
    if not libs or 'not found' in listing:
        raise SystemExit('distribution shell runtime unresolved')
    with tempfile.TemporaryDirectory() as tmp:
        parent = Path(tmp).resolve(); work = parent/'input'; cap = parent/'output'
        (work/'captured').mkdir(parents=True); cap.mkdir(); (work/'example').write_text('public input')
        outside = parent/'host-only'; outside.touch()
        # Refer to the output directory by fd, not a mutable action-provided path.
        fd = os.open(cap, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
        try:
            args = [bwrap,'--unshare-all','--unshare-user','--disable-userns','--cap-drop','ALL','--new-session',
                    '--die-with-parent','--clearenv','--uid','1000','--gid','1000','--tmpfs','/',
                    '--ro-bind',shell,'/bin/sh']
            for lib in libs: args.extend(['--ro-bind',Path(lib).resolve(strict=True),lib])
            args.extend(['--ro-bind',work,'/work','--bind-fd',str(fd),'/work/captured',
                         '--tmpfs','/tmp','--tmpfs','/target','--remount-ro','/','--chdir','/work',
                         '--setenv','PUBLIC_EXAMPLE','yes','--','/bin/sh','-eu','-c',
                         'test "$PUBLIC_EXAMPLE" = yes; test -z "${OUTSIDE_MARKER+x}"; '
                         'test ! -e "$1"; test -r /work/example; '
                         'if ( : >/work/example ) 2>/dev/null; then exit 31; fi; '
                         ': >/tmp/ok; : >/target/ok; printf ok >/work/captured/result', 'example',outside])
            subprocess.run(args, pass_fds=(fd,), env={'OUTSIDE_MARKER':'host'}, timeout=15, check=True)
        finally:
            os.close(fd)
        if (cap/'result').read_bytes() != b'ok' or (work/'example').read_text() != 'public input':
            raise SystemExit('unexpected public fixture result')
    print('Public synthetic namespace check passed (no worker or toolchain qualification).')


if __name__ == '__main__':
    main()
