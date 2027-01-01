# Security Policy

## Security Posture

`lanpipe` is designed for **Zero-Trust Local Networks** (shared office, conference, or café Wi-Fi subnets). The full STRIDE threat model, cryptographic primitives, path containment rules, and required HTTP response headers are documented in [`docs/05-SECURITY-THREAT-MODEL.md`](docs/05-SECURITY-THREAT-MODEL.md).

Key security invariants enforced in code:

* 256-bit `OsRng` capability token handshake exchanged for an HMAC-SHA256 `HttpOnly; SameSite=Lax` session cookie (`subtle::ConstantTimeEq`).
* Zero implicit `$PWD` exposure; all shared resources use opaque IDs.
* Server-side `Origin` allowlist, Fetch Metadata (`Sec-Fetch-Site`: `cross-site` and `same-site` rejected on mutations and `/ws`), and per-IP `/join` failure rate limiting blocking cross-site requests, DNS rebinding, and CSWSH.
* Strict `--read-only` enforcement and loopback-only `--proxy` upstream defaults.
* `#![forbid(unsafe_code)]` across the entire Rust crate.

## Supported Versions

| Version | Supported |
|---|---|
| `0.1.x` | Yes |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for suspected security vulnerabilities.

Instead, report vulnerabilities privately via GitHub Security Advisories:
`https://github.com/BlizzardBlast/lanpipe/security/advisories/new`

Please include:
* A clear description of the vulnerability and affected component/endpoint.
* Reproduction steps or a minimal proof of concept.
* Potential impact and any suggested remediation.

We aim to acknowledge reports within 48 hours and provide a remediation timeline once verified.
