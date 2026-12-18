# SigmaOS-dpkg-divert

`dpkg-divert`-compatible file diversion manager for SigmaOS (`#![forbid(unsafe_code)]`, `#![deny(clippy::all)]`, `GPL-3.0-or-later`).

## Capabilities

- Manages package file diversions (`--add`, `--remove`, `--list`, `--listpackage`, `--truename`) with `--local` and `--package` ownership tracking.
- Supports `--admindir`, `--instdir`, `--root`, `--divert`, and `--rename`/`--no-rename` semantics with atomic database updates.

## Usage

```sh
dpkg-divert [--local | --package PKG] [--divert PATH] [--add|--remove|--list] <file>
```

## Verification

- `cargo fmt --all -- --check`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo test --offline`

## Roadmap

- Wire `dpkg-divert` checks into `SigmaOS-pkgs/debian/` maintainer-script QA and `SigmaOS-lintian` rules.
