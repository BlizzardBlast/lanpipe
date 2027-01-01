## Summary

<!-- Describe what this PR implements or fixes and which milestone or area it targets. -->

## Requirements Covered

<!-- List requirement IDs from docs/02-SRS.md (e.g., FR-1.1, SEC-1, NFR-5). -->

## Verification Gates

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo clippy --locked --all-targets --all-features -- -D warnings`
- [ ] `cargo test --locked --all-targets`
- [ ] `cargo test --locked --all-targets --features dev-no-web`
- [ ] `cargo test --doc --locked`
- [ ] Frontend checks (`cd web && npm ci && npm run check && npm run typecheck && npm run test && npm run build`)
- [ ] Security audits (if dependencies changed): `cargo audit` and `cd web && npm audit --omit=dev --audit-level=high`
- [ ] Installer scripts (if modified): `sh -n install.sh`, `shellcheck -s sh install.sh`, and `install.ps1` PowerShell AST parse

## Security & Invariants Checklist

- [ ] Zero `println!` / `print!` outside `recv` stdout piping (`ADR-006`)
- [ ] Zero implicit filesystem exposure (`SEC-2`)
- [ ] No secrets/tokens logged even at `DEBUG`/`TRACE`
- [ ] No `.unwrap()` / `.expect()` on untrusted input or I/O paths (`NFR-5`)
