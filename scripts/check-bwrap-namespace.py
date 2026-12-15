#!/usr/bin/env python3
"""Standalone public Linux namespace smoke test. Never changes host policy or retries with privileges."""
import os
from pathlib import Path
import platform
import re
import stat
import tarfile
import subprocess
import tempfile


def executable(parent):
    installed = Path('/usr/bin/bwrap')
    try:
        mode = installed.stat().st_mode
    except FileNotFoundError:
        print('bubblewrap missing at /usr/bin/bwrap; checking the Ubuntu package', flush=True)
    else:
        if stat.S_ISREG(mode) and mode & 0o111 and not mode & 0o6000:
            print('using installed non-setuid bubblewrap', flush=True)
            return installed
        print(f'installed bubblewrap unusable (mode {stat.S_IMODE(mode):04o}, '
              f'setuid={bool(mode & stat.S_ISUID)}, setgid={bool(mode & stat.S_ISGID)}); '
              'checking original package mode', flush=True)

    # Signed Ubuntu archives only; no sudo, dpkg install, maintainer scripts, profiles or sysctl changes.
    source = Path('/etc/apt/sources.list.d/ubuntu.sources')
    if not source.is_file(): raise SystemExit('Ubuntu sources unavailable; namespace not tested')
    package = parent/'package'; package.mkdir(); lists = package/'lists'; (lists/'partial').mkdir(parents=True)
    apt = ['/usr/bin/apt-get', '-o', 'Dir::Etc::sourcelist='+str(source), '-o', 'Dir::Etc::sourceparts=-',
           '-o', 'Dir::State::lists='+str(lists), '-o', 'APT::Get::AllowUnauthenticated=false']
    subprocess.run(apt+['update'], cwd=package, check=True, timeout=120)
    subprocess.run(apt+['download','bubblewrap'], cwd=package, check=True, timeout=60)
    deb, = package.glob('bubblewrap_*_arm64.deb')
    # Inspect the mode recorded in the archive, not a possibly privilege-stripped extraction.
    archive = package/'data.tar'
    with archive.open('xb') as f:
        subprocess.run(['/usr/bin/dpkg-deb','--fsys-tarfile',deb], stdout=f, check=True)
    with tarfile.open(archive, 'r:') as tar:
        item, = [m for m in tar if m.name in ('./usr/bin/bwrap','usr/bin/bwrap')]
        if not item.isreg() or item.mode & 0o6000 or not item.mode & 0o111 or not 0 < item.size <= 2<<20:
            raise SystemExit(f'distro bubblewrap is not an ordinary executable (mode {item.mode:04o}); namespace not tested')
        data = tar.extractfile(item).read()
        if len(data) != item.size: raise SystemExit('incomplete distro binary; namespace not tested')
    path = package/'bwrap'; path.write_bytes(data); path.chmod(0o500)
    print('using uninstalled distro binary; attempting namespace with unmodified runner policy', flush=True)
    return path


def main():
    if platform.system() != 'Linux' or platform.machine() != 'aarch64' or os.getuid() == 0:
        raise SystemExit('requires nonroot Linux ARM64')
    # Only the distribution shell and its loader/runtime are exposed. No SDK, checkout,
    # host home, host /usr mount, service connection, or CI environment in the namespace.
    shell = Path('/bin/dash').resolve(strict=True)
    listing = subprocess.check_output(['/usr/bin/ldd', shell], env={'LC_ALL':'C'}, text=True)
    libs = re.findall(r'(/[^\s]+)\s+\(0x[0-9a-fA-F]+\)', listing)
    if not libs or 'not found' in listing:
        raise SystemExit('distribution shell runtime unresolved')
    with tempfile.TemporaryDirectory() as tmp:
        parent = Path(tmp).resolve(); bwrap = executable(parent); work = parent/'input'; cap = parent/'output'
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
                         'if ( : >/work/example ); then exit 31; fi; '
                         ': >/tmp/ok; : >/target/ok; printf ok >/work/captured/result', 'example',outside])
            subprocess.run(args, pass_fds=(fd,), env={'OUTSIDE_MARKER':'host'}, timeout=15, check=True)
        finally:
            os.close(fd)
        if (cap/'result').read_bytes() != b'ok' or (work/'example').read_text() != 'public input':
            raise SystemExit('unexpected public fixture result')
    print('Public synthetic namespace check passed (no worker or toolchain qualification).')


if __name__ == '__main__':
    main()
