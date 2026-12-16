# Experimental Linux target view

This FUSE 3 helper is a **single-authority native qualification fixture**, not an installed daemon or a general Cargo target filesystem. It exposes up to eight predeclared `debug/deps` outputs as one generation while preserving ordinary sibling outputs. A trusted host owns the helper executable, mount, control channel and supervisor. The public CLI does not look it up on `PATH` or grant writer or mount authority from a checkout. Do not deploy it as a privileged service or use it to isolate mutually untrusted jobs.

Build with `./tools/target-view/build.sh /absolute/path/to/target-view` on Linux with a C compiler, `pkg-config`, FUSE 3 development files and Linux `openat2` headers. The opt-in `original_paths_and_revocation_before_and_after_binding` test also requires unprivileged FUSE mounts and `fusermount3`. On an eligible host, run:

```sh
KIRI_TEST_TARGET_VIEW=/absolute/path/to/target-view cargo test --locked --offline --lib \
  artifacts::target_view::tests::original_paths_and_revocation_before_and_after_binding -- --exact --ignored
```

This test is separate from verifying the native CLI, full-session cancellation and real-workload speed. Deliberately detached processes and cross-account restricted readers are not covered by this fixture.
