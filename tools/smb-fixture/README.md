# Disposable SMB2 fixture

This optional test tool uses Python 3.11+ and Impacket 0.13.0. It never configures system file
sharing. It binds loopback on ephemeral ports, exposes only temporary directories and removes
the child server and directories when the test run ends. Credentials `u` / `p` are fixture-only.

Install the fixture dependency in a temporary virtual environment and install cargo-nextest:

```sh
python3 -m venv /tmp/arkex-smb-venv
/tmp/arkex-smb-venv/bin/pip install -r tools/smb-fixture/requirements.txt
/tmp/arkex-smb-venv/bin/python tools/smb-fixture/run.py
/tmp/arkex-smb-venv/bin/python tools/smb-fixture/run.py --faults
```

Run from a prepared development checkout with the project's pinned Rust toolchain and native
build dependencies available. Cargo build settings such as `CARGO_TARGET_DIR` and `CMAKE` are
inherited. On macOS, prepare the Apple renderer patches as described in `CONTRIBUTING.md`.

The healthy run tests streaming, cancellation, filename/cache identity, cross-share moves,
read-only denial and the GPUI connection/rename flow. It does not inject network failures.
The share names are `ArkeX`, `Other` and `ReadOnly`; the CREATE handler enforces the last share's
read-only policy because Impacket's simple SMB2 server does not enforce its `readOnly` setting.

`--faults` runs only `smb_fault_*` tests. Its dedicated filenames define explicit server-side cases:

| Name | Behavior |
| --- | --- |
| `early-eof.bin` | READ returns EOF from offset 256 KiB despite the larger open-file size |
| `stale-listing` | The first QUERY_DIRECTORY invalidates that tree while TCP stays alive |
| `stale-read-head.bin`, `stale-download.bin` | The first READ invalidates that tree |
| `stale-upload.bin` | The first WRITE invalidates that tree without writing data |
| `rename-lost-reply.txt` | Rename succeeds, then its response reports a lost tree |

Tree invalidation occurs once per owned fixture path. A new session can access it; the old tree
continues to reject CREATE. All fault behavior lives in this fixture, outside production code.

For interoperability checks, healthy `arke-remote` SMB tests can instead use an explicitly owned
loopback Samba/Windows fixture via `ARKE_TEST_SMB` and `ARKE_TEST_SMB_PASSWORD`. The app cross-share
test additionally requires writable `Other` and read-only `ReadOnly` shares. Do not run the fault
tests against a healthy server. This fixture does not qualify SMB3 signing/encryption, real domain
authentication, junctions, native Windows/MSVC, Linux desktop or macOS 13/Intel behavior.
