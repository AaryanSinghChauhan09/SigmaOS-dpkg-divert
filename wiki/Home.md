# SigmaOS-dpkg-divert

dpkg-divert-compatible binary control file generator

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `dpkg-divert`, `sigmaos-dpkg-divert`
- **Depends on:** none declared
- **Test evidence:** `cargo test; tests/build-deb.sh PASS`
- **Next milestone:** KnownFacts dep simplification, build profiles (DEB_BUILD_PROFILES), get_control custom fields

## Overview

> `dpkg-divert`-compatible binary control file generator

Generates and manages the dpkg diversion database entries that redirect a
file path to a diverted location during package install/remove — the same
mechanism real `dpkg-divert` uses for conffile and path diversion.

## Details

- **Kind:** binary + library (`sigmaos-dpkg-divert`)
- **Language:** Rust
- **Maturity:** Implemented — `cargo test`; `tests/build-deb.sh` PASS
- **License:** GPL-3.0-or-later

## Build & Test

```sh
cargo build --release
cargo test
cargo clippy -- -D warnings
cargo fmt --check
tests/build-deb.sh
```

## Usage

```sh
sigmaos-dpkg-divert --add --divert <path> --rename <package> <file>
sigmaos-dpkg-divert --list [--quiet]
sigmaos-dpkg-divert --remove [--rename] <file>
sigmaos-dpkg-divert --test <file>
```

Supported options mirror dpkg-divert: `--add`/`--remove`, `--list`,
`--test`, `--divert`, `--rename`, `--local`, `--no-rename`, `--quiet`,
`--package`, `--admindir`, `--instdir`, `--root`, `--truename`,
`--listpackage`.

## What's next

KnownFacts dependency simplification, build profiles
(`DEB_BUILD_PROFILES`), and `get_control` custom fields — see
`COMPONENT.toml`.

## See Also

- [SigmaOS-ucf](https://github.com/AaryanSinghChauhan09/SigmaOS-ucf) —
  conffile manager that is divert-aware
- [SigmaOS-dpkg-query](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-query)

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-divert)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
