# ADR-0004: Use golden-master parity testing against Python Rosey

Status: Superseded (not implemented)
Date: 2026-05-23

## Context

The existing Python implementation has useful behavior, tests, and edge cases. Starting from scratch risks losing this behavior.

## Decision

Use golden-master parity tests.

The Python implementation will produce normalized JSON outputs for selected fixtures. The Rust implementation must match those outputs unless an intentional behavior change is documented.

## Status update (2026-12-13)

The golden-master harness was never wired into Cargo: `tests/golden/parser_golden.rs` was
not a test target and its expected JSON files were never generated. The Python reference
repository is no longer present in this workspace, so the harness cannot be regenerated.
The dead harness and exporter were removed.

Parity is now covered by:

- table-driven parser tests in `crates/rosey-core/tests/patterns_tests.rs`;
- shared fixtures under `tests/fixtures` exercised by `crates/rosey-core/tests/fixture_tests.rs`
  and `crates/rosey-fs/tests/scanner_tests.rs`;
- cross-crate metadata tests that seed the provider cache instead of calling the network.

If a Python reference is restored, a new ADR should reintroduce a wired golden harness.

## Consequences

Positive:

- preserves known-good behavior
- gives agents objective success criteria
- enables module-by-module migration
- reduces rewrite risk

Negative:

- golden files require maintenance
- not all behavior should be matched exactly
- intentional differences must be documented

## Alternatives considered

- Manual rewrite from docs: rejected as too error-prone.
- Direct line-by-line port: rejected because Rust should have its own clean architecture.
