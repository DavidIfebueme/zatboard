# Changelog

## Unreleased

### Changed
- Start the v0.2 rewrite. The 0.1.0 client and coordinator are removed.
- Add the framed envelope codec and the memo transport boundary.
- Pin the Rust toolchain, commit the lockfile, and add CI.
- Add the zingolib wallet bootstrap and the coordinator init, address, balance, sync, seed, and transfer commands.
- Add the zingolib transport adapter and the block-hash cursor check. Each transport send now carries one memo.
- Add the persistent ingest cursor, inbound dedupe, the indexer protocol gate, and the coordinator poll command.
- Add the wire handler, invite admin commands, rate limits, request response cache, and the live register/auth/whoami test.
- Sync before every transport send so transactions are not built against a stale chain tip.
- Add filesystem nodes, ancestor ACLs, admin bootstrap, and the ls, cat, mkdir, write, rm, chmod, grant, and revoke dispatch.
- Extend the live auth test with mkdir, write, ls, and cat.
- Add response paging, the persistent outbox with retries, the balance floor, and chat history.

## 0.1.0 - 2026-02-17

### Added
- Functional `zatboard` CLI subcommands for connect, register, auth, command, and poll.
- Client local bootstrap persistence in `client_data/client_state.json`.
- Retry-aware polling behavior in the user CLI.
- Integration coverage for registration/authentication flow and conversation-id command flow.
- Smoke install tests for binary presence and CLI usage output.
- Message transaction parser (`Message::from_zingo_transaction`) with tests.

### Changed
- `zingo-cli` command execution now uses argument-safe parsing and structured argument passing.
- Memo parsing now returns explicit parsing errors instead of silently dropping malformed payloads.
- Coordinator registration/auth challenge flow now stores and verifies challenges.
- Coordinator logging paths now avoid panic-prone string slicing.
- Coordinator now supports configurable DB filename and cache TTL through runtime options.
- Coordinator session cleanup now synchronizes session mappings, verified users, and pending challenges.
- Coordinator runtime now bounds response cache growth and processed txid memory growth.

### Fixed
- Registration runtime panic from out-of-bounds string slicing.
- Send memo amount handling path to respect provided zatoshi values.
- Placeholder parser panic path in `message.rs`.
