# Contributing

ZatBoard is a small Rust project with a strict review bar. Read `docs/plan.md`, `docs/decisions.md`, `docs/protocol.md`, and `docs/engineering.md` before you change code.

## Before you start

- Open an issue for a change that touches the protocol, the schema, the wire format, or the security model.
- Keep a pull request to one phase or one concern. The plan treats each phase as one reviewed change.
- Do not mix a refactor with a behavior change.
- Do not change the crate version. The release pull request owns the version.

## Development setup

Install Rust through rustup. The repository pins the toolchain in `rust-toolchain.toml`, so rustup selects it automatically.

```sh
git clone https://github.com/DavidIfebueme/zatboard
cd zatboard
cargo build --locked
```

The build needs a C toolchain and the usual native dependencies for zingolib and bundled SQLite. On Debian or Ubuntu:

```sh
sudo apt-get install build-essential clang cmake libclang-dev libssl-dev pkg-config protobuf-compiler
```

If the crates registry is unreachable, use a warm local cache:

```sh
CARGO_NET_OFFLINE=true cargo build --locked
```

## Required gates

Every pull request must pass:

```sh
cargo fmt --all -- --check
cargo clippy --offline --all-targets --all-features -- -D warnings
cargo test --offline --all-features
```

Drop `--offline` when the registry is reachable. Never drop `-D warnings`. Any warning fails the gate.

The live testnet test is ignored by default. Do not make it the only proof of a protocol change. Use `FakeTransport` for deterministic tests and run the live test only when you have funded wallets:

```sh
ZATBOARD_CLIENT_CONFIG=client.conf \
ZATBOARD_COORDINATOR_CONFIG=coordinator.conf \
cargo test --test live_auth -- --ignored
```

## No comments

Do not write comments in Rust, TOML, or YAML. That includes line comments, block comments, doc comments, commented-out code, and commented configuration.

Documentation belongs in the README, `docs/`, commit messages, and pull request descriptions. There is no exception.

## Test bar

A test must earn its place. Before you add one, answer three questions:

1. What observable behavior or invariant does it protect?
2. What credible regression makes it fail?
3. Why does existing coverage not already catch that failure?

If any answer is missing, do not add the test.

Do not add:

- Assertion-free probes.
- Tests that restate the source.
- Exact string or import greps.
- Self-comparisons.
- Mocks that implement the behavior under test.
- Duplicate coverage at a weaker layer.
- Test-only exports or flags.
- Names that promise more than the input exercises.

Use one owner-boundary test per contract. Prefer a table-driven case or a shared fixture over a near-duplicate. A regression test must fail on the pre-fix code for the intended reason.

The mix is unit tests for pure logic, property tests for ACL and envelope invariants, integration tests through `FakeTransport` for lifecycle and idempotency, one live testnet test, and one 72-hour soak.

## Commit conventions

Use Conventional Commits:

```text
feat(scope): add the thing
fix(scope): correct the behavior
docs: update the runbook
test(scope): cover the invariant
refactor(scope): simplify the path
chore: update the toolchain
```

Rules:

- Imperative mood in the subject.
- One logical change per commit.
- Explain the why in the body when the subject cannot carry it.
- Reference the issue in the body, not the subject.
- Keep the subject under 72 characters.
- Never commit a seed, token, invite code, wallet file, or generated data directory.

## Pull request conventions

- Branch from `master`. Use a short name such as `phase-3-fs` or `fix/ingest-cursor`.
- Title the pull request with the same Conventional Commit shape as the main commit.
- Describe what changed, why, and how you verified it.
- List the gates you ran with their results.
- Call out anything you could not verify.
- Link the issue or the plan phase.
- Keep the diff small enough to review in one pass.
- Update the README, `docs/`, and `CHANGELOG.md` when behavior or operations change.
- Do not commit build output, editor files, or local config.

A pull request with a failing gate is not ready for review. A pull request with a skipped gate needs a reason in the description.

## Review

An independent reviewer reads each pull request before the next phase starts. Accepted findings are fixed in the same pull request, not a follow-up.

Reviewers check:

- Behavior against the plan and the protocol.
- Security boundaries: authentication, ACL, input limits, and error paths.
- Test value, not test count.
- The no comments rule.
- Documentation accuracy.

## License

By contributing, you agree that your contribution is licensed under the MIT license in `LICENSE`.
