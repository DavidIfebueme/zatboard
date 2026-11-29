# Engineering rules

## Comments

No comments in code. No line comments, no block comments, no doc comments, no commented-out code. Documentation lives in the README, `docs/`, commit messages, and pull request descriptions. This applies to Rust, test files, scripts, and configuration.

## Tests

A test must earn its place. Before adding one, answer three questions:

1. What observable behavior or invariant does it protect?
2. What credible regression makes it fail?
3. Why does existing coverage not already catch that failure?

If any answer is missing, do not add the test.

Rejected patterns: assertion-free probes, tests that restate source, exact string or import greps, self-comparisons, mocks that implement the behavior under test, duplicate coverage at a weaker layer, test-only exports or flags, and names that promise more than the input exercises.

One owner-boundary test per contract. Prefer a table-driven case or a shared fixture over a near-duplicate. A bug regression must fail on the pre-fix code for the intended reason.

The test mix is unit tests for pure logic, property tests for ACL and envelope invariants, integration tests through `FakeTransport` for lifecycle and idempotency, one live testnet test, and one 72-hour soak.

## Workflow

Each phase is one branch, one pull request, and one reviewed change. Conventional Commits for every commit. No phase lands with a failing check.

Required checks:

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

Every pull request is reviewed by an independent reviewer before the next phase starts. Accepted findings are fixed in the same pull request.
