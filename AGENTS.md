# AGENTS.md — SigmaOS-dpkg-divert

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

## Rules

- No unsafe code (`#![forbid(unsafe_code)]`).
- No hardcoded secrets — env vars or secret manager only.
- GPL-3.0-or-later. SigmaOS identity only; no upstream project references.
- Single `main` branch; feature branches only for work needing tests.
- Tests follow AAA pattern.
- Component manifest: `COMPONENT.toml`. Interconnect: `tools-sigmaos.sh`.
- NO DEMO & NO STUB — real working code only.

## Component notes

- `dpkg-divert`-compatible diversion manager: `/var/lib/dpkg/diversions`
  3-line entries (original, divert-to, package/`:`), add/remove/list/
  listpackage/truename, --package/--local/--divert/--rename/--test/
  --quiet, --admindir/--instdir/--root (parse-order admin-dir reset),
  atomic `diversions-new`+rename writes, glob --list patterns.
- Differential-verified against real dpkg-divert 1.22.x: messages,
  clash/mismatch errors, exit codes, DB bytes, and rename file ops.
