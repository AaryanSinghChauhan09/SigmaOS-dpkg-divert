# Changelog

## Unreleased

### Added

- ship changelog.Debian.gz in .deb payload (2026-12-20, `2aad499`)
- add .deb packaging for the SigmaOS Debian overlay (2026-12-20, `0a375bb`)
- Add agent status (2026-12-09, `dfc4415`)
- Implement real dpkg-divert (2026-12-09, `2f75732`)

### Fixed

- strip ELF payload and repair changelog test (2026-12-20, `d308cd4`)
- reference common-licenses/GPL-3 in copyright (2026-12-20, `1c2522e`)

### Changed

- Refresh AI-AGENT-STATUS.md (2026-12-09, `78a9b33`)
- Rewrite dpkg-divert for byte-level fidelity to real 1.22.6 (2026-12-09, `e6de4ea`)
- Finish dpkg-divert refactor: fix compile errors, align CLI/tests (2026-12-09, `23a524f`)
- Clippy cleanups (2026-12-09, `bdcdbd3`)
