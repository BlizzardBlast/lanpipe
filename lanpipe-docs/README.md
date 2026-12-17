# `lanpipe` — Pre-Implementation Engineering Documentation Package

**Project:** LAN Drop & Pipe (`lanpipe`)
**Target Version:** v1.0.0
**Language / Runtime:** Rust (Edition 2024, MSRV 1.88+) + Embedded TypeScript/Preact SPA
**Package Purpose:** Complete, self-contained specification and architectural blueprint for handing off implementation to an AI coding agent or engineering team.

---

## Package Directory & Reading Order

Read the documents in the order listed below before writing any production code. Each document builds on the canonical identifiers (`FR-*`, `NFR-*`, `SEC-*`, `ADR-*`) established in the earlier files.

| # | File | Purpose | Primary Consumer |
|---|---|---|---|
| 0 | [`AGENTS.md`](AGENTS.md) | Coding-agent operating manual: hard invariants, Rust/TS conventions, forbidden patterns, build & verification commands | Implementing Agent |
| 1 | [`docs/01-PRD.md`](docs/01-PRD.md) | Product vision, user pain points, personas, core user journeys, v1.0 scope boundaries, and success metrics | Product / Agent Context |
| 2 | [`docs/02-SRS.md`](docs/02-SRS.md) | Canonical Software Requirements Specification: numbered `FR-*`, `NFR-*`, and `SEC-*` requirements with acceptance criteria & CLI reference | All |
| 3 | [`docs/03-ARCHITECTURE.md`](docs/03-ARCHITECTURE.md) | Modular monolith architecture, multi-port topology, `AppState` design, concurrency, memory budgets, graceful shutdown, and repo layout | Backend Engineer / Agent |
| 4 | [`docs/04-API-AND-PROTOCOLS.md`](docs/04-API-AND-PROTOCOLS.md) | Exact HTTP REST contracts, `tus` v1.0.0 headers, HTTP `Range` & streaming ZIP rules, WebSocket JSON schemas, and CLI exit codes | Backend & Frontend |
| 5 | [`docs/05-SECURITY-THREAT-MODEL.md`](docs/05-SECURITY-THREAT-MODEL.md) | LAN STRIDE threat model, capability-token -> HMAC cookie handshake, path containment rules, DNS rebinding defense, TLS, and proxy auth | Security / Backend |
| 6 | [`docs/06-FRONTEND-UX-SPEC.md`](docs/06-FRONTEND-UX-SPEC.md) | Zero-install embedded SPA specification: adaptive tab routing, `tus` resumable client state machine, ANSI viewer, plain-HTTP clipboard fallback | Frontend Engineer / Agent |
| 7 | [`docs/07-DECISIONS-ADRS.md`](docs/07-DECISIONS-ADRS.md) | Architecture Decision Records (`ADR-001` through `ADR-008`) explaining the rationale and trade-offs behind key technical choices | All |
| 8 | [`docs/08-IMPLEMENTATION-PLAN.md`](docs/08-IMPLEMENTATION-PLAN.md) | Phased build roadmap (`M0`–`M5`), verified crate versions, `Cargo.toml` blueprint, dependency graph, and milestone exit gates | Implementing Agent |
| 9 | [`docs/09-TEST-AND-QA-PLAN.md`](docs/09-TEST-AND-QA-PLAN.md) | Automated unit/integration/security/performance test matrix and cross-device manual QA checklist mapped 1:1 to every requirement ID | QA / Implementing Agent |
| 10 | [`REVIEW-REPORT.md`](REVIEW-REPORT.md) | Automated + editorial pre-handover audit verifying traceability, cross-document consistency, and zero unresolved ambiguities | Project Owner / Agent |

---

## Quick Handover Prompt for Your Coding Agent

When starting an implementation session, point your agent to this package with:

> Read `AGENTS.md` first, then review `docs/02-SRS.md`, `docs/03-ARCHITECTURE.md`, `docs/04-API-AND-PROTOCOLS.md`, `docs/05-SECURITY-THREAT-MODEL.md`, and `docs/08-IMPLEMENTATION-PLAN.md`. Implement Milestone M0 first, run all verification gates listed in `AGENTS.md` and `docs/08-IMPLEMENTATION-PLAN.md`, and do not start Milestone M1 until M0 passes cleanly.
