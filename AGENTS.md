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
- Differential-verified against real dpkg-divert 1.22.6 (85-case harness:
  stdout/stderr/rc/DB bytes/fs state): messages, clash/mismatch errors,
  exit codes, DB bytes, fsys-hash list/write order, rename file ops,
  option-parser semantics, env vars. Known divergence: real 1.22.6
  segfaults adding a path already self-paired in the DB (upstream NULL
  deref in diversion_describe); we report a clean clash error instead.
  Package-status checks (Essential/owned-by-self/shared) are not
  implemented — they need the dpkg status DB.

## Repository Skill

- Read `.agents/skills/sigmaos-dpkg-divert-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.
- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.

## Debian / Mint Track (Stability & Packaging)

- [ ] Signed .deb publish into trixie-sigmaos via SigmaOS-pkgs-deb/scripts/publish-deb.sh
- [ ] Installed-system verification on clean trixie: apt install sigmaos-dpkg-divert
- [ ] Output byte-identical to Debian reference implementation on trixie

Maintenance & R&D (Debian-like stability):

- Track Debian stable releases and backport safe semantics compatible with SigmaOS identity.
- Maintain a compatibility matrix: every flag/option vs. Debian reference behavior.
- Regression watch: run differential tests on every Debian point release in CI; record results in wiki/Regression-matrix.md.
