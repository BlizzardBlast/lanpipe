# Contributing to `lanpipe`

Thank you for your interest in contributing to `lanpipe`!

## Before You Start

1. Read [`AGENTS.md`](AGENTS.md) for the non-negotiable architectural invariants, coding standards, and forbidden anti-patterns.
2. Review the canonical engineering specifications in [`docs/`](docs/README.md) in precedence order:
   1. [`docs/05-SECURITY-THREAT-MODEL.md`](docs/05-SECURITY-THREAT-MODEL.md)
   2. [`docs/04-API-AND-PROTOCOLS.md`](docs/04-API-AND-PROTOCOLS.md)
   3. [`docs/02-SRS.md`](docs/02-SRS.md)
   4. [`docs/03-ARCHITECTURE.md`](docs/03-ARCHITECTURE.md)
   5. [`docs/06-FRONTEND-UX-SPEC.md`](docs/06-FRONTEND-UX-SPEC.md)
3. Check the milestone roadmap in [`docs/08-IMPLEMENTATION-PLAN.md`](docs/08-IMPLEMENTATION-PLAN.md) and test matrix in [`docs/09-TEST-AND-QA-PLAN.md`](docs/09-TEST-AND-QA-PLAN.md).

## Engineering Standards

* **Rust:** Edition 2024, MSRV `1.88.0`, `#![forbid(unsafe_code)]`.
* **Stdio Discipline:** Never call `println!` or `print!` outside `recv` payload output; all banners, QR codes, diagnostics, and logs go strictly to `stderr`.
* **Panic Isolation:** Never use `.unwrap()` or `.expect()` on untrusted input, network I/O, filesystem I/O, or lock acquisitions in non-test code.
* **Security:** Constant-time comparisons (`subtle::ConstantTimeEq`) for secrets/MACs; never log capability tokens or `lanpipe_sid` cookies.

## Local Verification Gates

All checks must pass with zero warnings before submitting a pull request:

```bash
# Formatting
cargo fmt --all -- --check

# Strict linting (default & all-features)
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings

# Unit, integration & doc tests
cargo test --locked --all-targets
cargo test --locked --all-targets --features dev-no-web
cargo test --doc --locked

# Frontend linting, typecheck, unit tests & production build
cd web && npm ci && npm run check && npm run typecheck && npm run test && npm run build && cd ..

# Installer scripts (if modified)
sh -n install.sh && shellcheck -s sh install.sh
# Plus PowerShell AST parse of install.ps1

# Security audits (if dependencies changed)
# cargo audit && cd web && npm audit --omit=dev --audit-level=high
```

## Pull Requests

* Keep PRs scoped to a single milestone or focused fix.
* Include automated unit and/or integration tests covering every new requirement or bug fix.
* Use clear Conventional Commit style messages (e.g., `feat(m1): ...`, `fix(auth): ...`, `chore: ...`).
