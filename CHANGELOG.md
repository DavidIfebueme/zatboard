# Changelog

## 0.3.0 - 2026-12-03

### Added
- Batch up to 16 coordinator replies in one shielded transaction, with per-page memos, dead-lettering, and a client pre-scan that avoids duplicate page sends.

### Fixed
- Default the testnet finality depth to 1 so a fresh join does not wait ten blocks while the client times out.

### Notes
- Rolling back to 0.2.0 resends dead outbox pages unless they are marked sent or deleted first.

## 0.2.0 - 2026-11-30

### Added
- Filesystem and chat commands with ancestor ACLs and an audit trail.
- Admin commands for invite listing, user listing, user bans, and unbans.

### Changed
- Rewrite the project for v0.2. The 0.1.0 client and coordinator are removed and the 0.1.0 release is unsupported.
- Replace the JSON message path with a framed binary envelope carried in a 512-byte memo.
- Add the zingolib transport, the durable ingest cursor, the finality check, and the reorg rescan.
- Add invite-only registration, mailbox challenge auth, hashed tokens and invites, and rate limits.
- Add the coordinator wallet, transfer, invite create, invite revoke, doctor, invite list, user list, and user ban commands.
- Add filesystem nodes, ancestor ACLs, admin bootstrap, and the ls, cat, mkdir, write, rm, chmod, grant, and revoke dispatch.
- Add response paging, the persistent outbox with retries, the balance floor, and chat history.
- Require confirmation before a transfer.
- Add the user CLI for init, join, login, logout, boards, status, ls, cat, write, mkdir, rm, chmod, grant, revoke, chat, history, and whoami.
- Add the operations guide, threat model, Docker and systemd scaffolding, config example, and release workflow.
- Add the contributor and security policies.

### Known gaps
- A health endpoint and structured logs.
- The monthly fee ceiling and per-send fee accounting.
- A 72-hour testnet soak before mainnet.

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
