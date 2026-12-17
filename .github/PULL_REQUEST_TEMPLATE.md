## Summary

<!-- Describe what this PR implements or fixes and which milestone (M0–M5) it targets. -->

## Requirements Covered

<!-- List requirement IDs from docs/02-SRS.md (e.g., FR-1.1, SEC-1, NFR-5). -->

## Verification Gates

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --all-targets --all-features -- -D warnings`
- [ ] `cargo test --all-targets`
- [ ] Frontend checks (`cd web && npm ci && npm run typecheck && npm run build`) *(M1 onward)*

## Security & Invariants Checklist

- [ ] Zero `println!` / `print!` outside `recv` stdout piping (`ADR-006`)
- [ ] Zero implicit filesystem exposure (`SEC-2`)
- [ ] No secrets/tokens logged even at `DEBUG`/`TRACE`
- [ ] No `.unwrap()` / `.expect()` on untrusted input or I/O paths (`NFR-5`)
