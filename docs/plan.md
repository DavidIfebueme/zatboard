# ZatBoard completion plan

Status: revision 2, after adversarial review, 2026-11-29.
Scope: take `github.com/DavidIfebueme/zatboard` from a non-functional prototype to a working v1.0 on Zcash testnet, then mainnet.

## 1. Corrections to the original audit

The independent review scored the audit 7/10. These corrections stand.

1. The CLI never sends a signature. `send_user_message` sets `signature` on a local struct then sends only `memo_text`; the wrapper always parses `signature: None`. Every command after registration is rejected at `verify_sender_identity`.
2. A fresh user sees `Authentication required`, not `Permission denied`, because the auth gate fires first. The unwritable root is the second wall.
3. A restart replays `REGISTER`, not file writes or chat lines, because `verified_users` resets too. The 5000-entry `processed_txids` clear is the in-process replay risk.
4. Chat is broken even after auth. `.chat_log` is created with owner `"coordinator"`, and `create_file` checks write permission on the parent.
5. Deleted nodes resurrect from SQLite. `save_to_db` never issues `DELETE FROM files`.
6. `get_addresses` returns stdout noise first, not the JSON blob. The value is never serialised.
7. `CONV1001` is the first ID; `PartID` is `P` plus 6 uppercase hex of `SHA256(address || b"zatboard_participant")`. The counter resets on restart.
8. Clippy exits 0 with a warning. It only fails under `-D warnings`.
9. There is no configured session timeout; `auth.rs` hardcodes 3600 and `is_user_authenticated` is never called.
10. The audit's 75-second latency framing is stale. NU7 cut blocks to 25 seconds.

## 2. Current Zcash landscape (checked 2026-11-29)

- NU6.3 "Ironwood" activated 2026-07-28 at mainnet height 3,428,143. Orchard is spend-only; new shielded value goes to the Ironwood pool; transaction version 6 adds the Ironwood bundle; notes use the quantum-recoverable plaintext (ZIP 2005). Wallets migrate Orchard funds per ZIP 318. https://z.cash/upgrade/nu6-3/ and https://zcash.github.io/ironwood/concepts.html
- NU7 activated 2026-11-05 at mainnet height 3,543,405. Target block spacing is 25 seconds (ZIP 218), v4 transactions are invalid (ZIP 2003), 60 percent of fees go to the Network Sustainability Mechanism, Sprout is frozen. https://zips.z.cash/zip-0259
- Zallet `v0.1.0-beta.4` (2026-11-02) is the official zcashd wallet replacement. JSON-RPC, async `z_sendmany`, ZIP 317 fees, memo hex capped at 512 bytes, Ironwood support, and a backup command. Its zebra backend reads a Zebra 7.0+ node's state directly. The Zaino backend was removed in beta.4, so no indexer is needed. https://github.com/zcash/zallet/releases and https://zcash.github.io/zallet/rpc/
- ZIP 2009 Revision 2 cut the ZIP 317 marginal fee from 5,000 to 1,000 zatoshis per logical action, effective at mainnet height 3,590,000 (around 2026-11-19) and testnet height 4,465,026. The minimum conventional fee is now 2,000 zatoshis (0.00002 ZEC) for a transaction with two or fewer logical actions. https://zips.z.cash/zip-2009
- `zingolib 8.0.0` (2026-10-29) and `zingo-cli 0.5.0` support NU7 and Ironwood, including ZIP 318 migration. Pinned to the librustzcash NU7 cohort: `zcash_client_backend 0.25.0`, `zcash_primitives 0.31.0`, `zcash_address 0.14.0`. zingolib speaks the lightwalletd gRPC protocol, so any compatible indexer works: lightwalletd, Zaino, or Zebra's built-in lightwalletd-compatible server. It refuses to sync against a server reporting a lightwallet protocol below 0.5.0, the release that added Ironwood. Use lightwalletd 0.6.1 or later, Zaino 0.11.0 or later, or Zebra 7 with `rpc.lightwalletd_listen_addr`. https://github.com/zingolabs/zingolib/releases/tag/zingolib_v8.0.0 and https://github.com/zcash/lightwalletd/releases/tag/v0.6.2
- Shielded message signing is still not standard. ZIP 304 (Sapling) is a draft and undeployed. The Orchard address signature ZIP was closed. Zallet `signmessage` and `verifymessage` only cover transparent P2PKH. https://zips.z.cash/zip-0304
- Memos are 512 bytes for Sapling, Orchard, and Ironwood. Zallet takes hex on send and returns hex on read. zingolib sends `MemoBytes` but its summaries API surfaces only canonical UTF-8 `Memo::Text`; other memo kinds are dropped. This constrains the wire format.
- Prior art for chunked memos: the ZecHub shielded newsletter splits a note on 512-byte boundaries and polls Zallet operation ids. https://zechub.wiki/using-zcash/shielded-newsletter

## 3. Target and non-goals

Target v1.0: a coordinator daemon and a CLI that let an invited user register, log in, create folders, write short files, chat in folders, and read history over Zcash memos on testnet, with no manual copying, no lost writes, and no cross-user leaks. The board is invite-only. Only the admin can issue an invite, and only active members can read or write any content.

Non-goals for v1.0:

- End-to-end encryption between users. The coordinator reads and stores content by design.
- Proving control of a shielded address with a signature. No standard exists.
- Multi-coordinator federation.
- Files larger than one memo. Chunked blobs land in v1.1.
- Web UI. v1.1.
- Charging users. v1.1.

## 4. Architecture decisions

D1. Transport. zingolib 8 for both the coordinator and the CLI, behind a `MemoTransport` trait. The coordinator is an independent daemon with its own wallet and database. zingolib speaks the lightwalletd gRPC protocol, so it can use lightwalletd, Zaino, or Zebra's built-in lightwalletd-compatible server. Use a server at protocol 0.5.0 or later. Rationale: one stack for both roles, direct sync control, no subprocess per command, and no full Zallet node for a small board. Trade-off: the coordinator depends on an indexer, so the plan includes a health check, a pinned protocol version, and a Zallet adapter as a later option for operators who prefer a full-node wallet.

D2. Identity. A challenge sent to the user's shielded mailbox, returned by the user to prove they can decrypt it, then an opaque session token. Rationale: memos carry no sender, and no shielded signature standard exists. This binds identity to a mailbox the user controls without inventing crypto.

D3. Wire format, text-safe. The envelope is a 38-byte binary header plus a compact length-prefixed binary body, then base64url without padding, then sent as a UTF-8 memo. Rationale: zingolib's read path drops non-text memos, and a raw binary header with random ids is essentially never valid UTF-8. Base64 costs 4/3, so a 512-byte memo holds at most 384 raw bytes. Header 38 leaves 346 body bytes, and the response builder budgets 340. The body is a hand-written codec because no CBOR crate resolves offline and JSON escaping wastes the budget. `debug decode` and hex logs keep it inspectable. The raw-bytes read path (`wallet_transactions` outputs) is a v1.1 option, not a dependency.

D4. Storage. SQLite with WAL, a normalized schema, a single writer task, and real transactions. Rationale: the current whole-tree rewrite loses deletions and can corrupt on crash.

D5. Permissions. Ancestor-checked ACL, private by default, explicit owner, admin group, no silent overwrite. Rationale: the current model leaks private subtrees and lets anyone overwrite a file in a writable directory.

D6. Responses. Base64 text, pages of at most 340 body bytes. One memo per page. One transaction per page by default, with an option to batch several pages into one `z_sendmany` if the wallet accepts repeated recipients. The client fetches further pages on demand and dedupes them by `(request id, page)`. Rationale: a 20-line history is already 1,129 bytes, and silent truncation is unacceptable.

D7. Fees and abuse. The board is invite-only, so registration is gated by a one-time invite code issued by the admin, not by proof of work. The coordinator pays for every reply, challenge, and token message, with a balance floor, a monthly fee ceiling, per-user quotas, and a daily challenge budget. Users pay their own command fees, which the CLI must surface. User-paid replies and subscriptions are v1.1.

D8. Confirmations and reorgs. Act on a memo only after `FINALITY_DEPTH` confirmations, default 1 on testnet and 6 on mainnet. The testnet default is low so a demo joins in one block; an operator can raise it for a stricter reorg policy. Persist the cursor height and block hash, and verify chain continuity on every sync. If the hash no longer matches, halt ingest, log `REORG_DETECTED`, and rescan from the fork point with a configurable window (at least 20 blocks on testnet). Commands are idempotent by request id and `(txid, memo_key)`, so re-application is safe. Effects of a transaction that vanishes after finality are not rolled back automatically; the runbook covers reconciliation.

D9. Wallets target Ironwood UAs only. Reject transparent addresses, TEX addresses, and UAs with no shielded receiver. Rationale: a memo to a transparent address is either rejected or public.

## 5. Domain model

Envelope header, 38 bytes:

| Field | Bytes |
| --- | --- |
| magic `0x5A` | 1 |
| version | 1 |
| kind | 1 |
| flags | 1 |
| request id | 16 |
| token | 16 |
| page | 1 |
| pages | 1 |

The body is a compact length-prefixed binary codec. `version` is 1. `kind` is `Register`, `AuthRequest`, `Auth`, `Command`, or `Response`. `flags` carries `last_page` and `error`. A page body is at most 340 bytes. Every encoded envelope must be at most 512 bytes after base64url, and the encoder refuses to produce one that is not.

```rust
enum Body {
    Register { reply: String, name: String, invite: String },
    AuthRequest { reply: String },
    Auth { challenge: [u8; 16] },
    Command(Command),
    Response(Response),
}

enum Command {
    Ls { path: String },
    Cat { path: String },
    Mkdir { path: String },
    Write { path: String, data: String, force: bool },
    Rm { path: String },
    Chat { path: String, text: String },
    History { path: String, limit: u8, before: Option<i64> },
    Chmod { path: String, mode: Mode },
    Grant { path: String, user_id: i64, perm: Perm },
    Revoke { path: String, user_id: i64, perm: Perm },
    Page { request_id: [u8; 16], page: u8 },
    Whoami,
    Logout,
}

enum Response {
    Ok { data: String },
    Err { code: ErrorCode, message: String },
    Challenge { value: [u8; 16] },
    Token { value: [u8; 16] },
}
```

`chown` is dropped in v1.0. Ownership transfer is an admin action, exposed only through the coordinator CLI.

Database tables:

- `users(id, reply_ua, display_name, is_admin, status, created_at)`, with `UNIQUE(reply_ua)` and `UNIQUE(display_name COLLATE NOCASE)`. Display names are 3 to 32 characters, `[a-z0-9_-]`. Re-registration from a known reply address is refused with an already-registered error and never creates a second row. `AuthRequest` is the recovery path, and existing sessions stay valid until expiry or revocation.
- `sessions(token_hash, user_id, created_at, expires_at, revoked_at)`, unique `token_hash`.
- `nodes(id, parent_id, name, kind, owner_id, content, visibility, created_at, updated_at)`, unique `(parent_id, name)`. `content` is at most 200 bytes in v1. `visibility` is `Private`, `MembersRead`, or `MembersWrite`.
- `invites(code_hash, created_by, created_at, expires_at, used_by, used_at)`, unique `code_hash`.
- `acl(node_id, user_id, can_read, can_write)`, primary key `(node_id, user_id)`.
- `chats(id, node_id, user_id, body, created_at)`.
- `inbound(txid, memo_key, height, block_hash, received_at, processed_at, text)`, unique `(txid, memo_key)`. `memo_key` is a 32-byte hash supplied by the transport: Zallet uses the output index, zingolib uses `SHA256(memo_text)`.
- `outbox(id, user_id, request_id, txid, page, pages, payload, attempts, next_attempt, status, last_error)`.
- `cursor(key, height, block_hash)`.
- `audit(id, actor_id, action, target, at)`.

Content limits: path at most 96 bytes, depth at most 6, name at most 32 bytes, content at most 200 bytes. These are chosen so a `Write` with a full path and full content still fits in 340 body bytes with binary codec overhead, and every encoded envelope must fit the 346-byte frame limit. v1.1 lifts them with chunked blobs.

## 6. Protocol

Registration:

1. The admin issues a one-time invite code out of band. The code is 10 characters of Crockford base32 (50 bits), stored only as a hash, expires in 7 days by default, and can be revoked.
2. User sends `Register { reply UA, name, invite }`.
3. Coordinator validates that the UA parses and has a shielded receiver, checks the invite hash and expiry, and marks the invite used in the same transaction that creates the pending user. It stores `SHA256(challenge)` and sends `Response::Challenge` to the reply UA. Ten-minute expiry.
4. User sends `Auth { challenge }`.
5. Coordinator verifies the hash, marks the user active, creates a 16-byte token, stores `SHA256(token)`, and sends `Response::Token` to the reply UA. Thirty-day expiry.
6. User stores the token in `~/.zatboard/boards/<name>.conf` with mode 0600.

Invite rules: one code, one user. A failed redemption does not burn the code. Three failed attempts from the same UA block it for an hour. The admin CLI can list, create, and revoke codes. There is no public registration path and no proof of work.

Re-login: `AuthRequest { reply UA }` looks up the user and issues a fresh challenge. It is how a user recovers from an expired or revoked token or a lost session file. Unknown reply addresses get no challenge, to avoid paying for them.

Every command carries the token. The coordinator hashes it, checks expiry and revocation, and maps it to a user. Unknown tokens get no reply because replying to random tokens is a denial-of-wallet vector. Expired or revoked tokens also get no reply, because mapping them to a user needs a token index that outlives the session. The per-hour `Err(EAUTH)` reply is deferred. The CLI prints a timeout hint that names `zatboard login`.

Page fetches carry the original request id and page number. The coordinator serves a page only if the token maps to the same user that owns the original request. The client dedupes pages by `(request_id, page)`.

Errors are explicit. `Response::Err` carries a code (`EAUTH`, `EACL`, `ENOTFOUND`, `EINVAL`, `ERATE`, `EBUSY`, `EINTERNAL`). Rejected commands always get one error page, except the unknown-token case above.

Dedupe and replay: each request has a 16-byte id. `inbound(txid, memo_key)` is unique. A repeated request id returns the cached response from the outbox instead of re-executing. The state change and the outbox rows commit in one transaction.

Server-internal memos. zingolib writes `Memo::Arbitrary` change memos on its own sends. The ingest filter accepts only memos that start with the envelope magic after base64 decoding, and drops self-sends and anything else at trace level. No string matching.

## 7. Security model

Threats and mitigations:

- Spoofed sender. There is no sender field. Identity is the token, issued only after a mailbox challenge.
- Token theft. Tokens are 128-bit, stored hashed, file mode 0600, revocable, expiring.
- Replay. Unique request id, unique `(txid, memo_key)`, persisted inbound table.
- Spam and denial of wallet. Invite-only registration, per-UA quotas, per-hour send caps, daily challenge budget, balance floor, monthly fee ceiling, max pages per request.
- Stolen or guessed invite. Codes are 50 bits, hashed at rest, single-use, expiring, revocable, and bound to the first UA that redeems them.
- Registering someone else's UA. The attacker cannot answer the challenge, so the account stays pending and the invite is spent. The admin can revoke and reissue.
- ACL bypass. Read requires read on every ancestor, not just the node. Writes require write on the parent and the node. Uniform `ENOTFOUND` for both missing and forbidden paths, so existence does not leak.
- Board visibility. `MembersRead` and `MembersWrite` are node columns because per-user ACL rows cannot express "all active members". Root is admin-only. `/board` is `MembersWrite`.
- Chat. Posting requires write on the folder; reading history requires read.
- Path traversal. Parse into components, reject `.`, `..`, NUL, empty, depth over 6, names over 32 bytes, total path over 96 bytes.
- Oversized input. Reject any memo over 512 bytes, any body that does not decode, any unknown version or kind.
- Parser panic. Typed binary decoding plus a fuzz target.
- SQLite corruption. WAL, transactions, single writer, `busy_timeout`, backup command.
- Reorg. Finality depth, block-hash continuity, configurable rescan, idempotent commands.
- Coordinator compromise. Content is readable by design. Document it. Do not claim E2E privacy.
- Malicious coordinator. Out of scope. Document that the coordinator is trusted.
- Fee exhaustion. Balance floor and alert. Refuse new registrations below the floor. Track monthly spend against the ceiling. Size quotas against ZIP 218 per-block action limits and measure them in the soak.
- Secret leakage. Wallet seed and session tokens never in logs. UAs redacted to a prefix. Config mode 0600.

## 8. Transport and multiple boards

```rust
#[async_trait]
trait MemoTransport {
    async fn own_address(&self) -> Result<String>;
    async fn balance_zat(&self) -> Result<u64>;
    async fn synced_height(&self) -> Result<u32>;
    async fn block_hash(&self, height: u32) -> Result<[u8; 32]>;
    async fn sync(&self) -> Result<()>;
    async fn received_since(&self, height: u32) -> Result<Vec<InboundMemo>>;
    async fn send(&self, to: &str, memo: &[u8]) -> Result<TxId>;
}

struct InboundMemo {
    txid: String,
    memo_key: [u8; 32],
    height: u32,
    block_hash: [u8; 32],
    text: String,
}
```

`ZingolibTransport` is the v1.0 adapter. It maps the v8 transaction-summary and send APIs to this shape, uses a long-lived sync task, and reports the indexer's protocol version at startup. `FakeTransport` is in-memory and is what the test suite uses. `ZalletTransport` is an optional later adapter.

Phase 1 starts with a spike: one text envelope sent and received through zingolib on testnet, against lightwalletd, Zaino, and Zebra's gRPC server if available. If any path drops the memo, the wire format changes before any other code is written.

### Board identity

A board is a coordinator wallet plus its database. The board's identity is the coordinator's unified address. There is no global registry and no shared backend. Each coordinator runs an independent instance with its own wallet, database, invite list, and admin.

The CLI keeps one file per board in `~/.zatboard/boards/<name>.conf`, mode 0600, with the board address, reply address, token, and protocol version. Commands take `--board <name>` or use the active board. The same user address can join several boards, each with its own token. Tokens are never shared between boards.

One board per coordinator wallet in v1.0. A person who wants two boards runs two instances with separate wallets and databases. This keeps keys and content isolated and avoids a board id in every memo. A future version can add a board id for multi-tenant hosting.

### Running a coordinator

A coordinator does not need to clone the source. Ship three artifacts:

- A release binary per platform.
- A Docker image, with a compose file for the self-hosted indexer profile.
- A `cargo install zatboard` path once 0.2.0 is published.

The operator does four things:

1. `zatboard-coordinator init --name "My Board"` creates the wallet, the database, the config, and an admin token. It prints a board card with the name, address, protocol version, and a first invite code.
2. Fund the wallet with a small ZEC balance for reply fees.
3. Point the config at an indexer: a public lightwalletd or Zebra endpoint, or a local one.
4. Start the daemon. `zatboard-coordinator doctor` checks the indexer protocol version, sync height, balance, and database integrity.

The indexer is chain infrastructure, not board infrastructure. Many coordinators can share one indexer. A coordinator who wants independence runs Zebra 7 with `rpc.lightwalletd_listen_addr`, or Zebra plus lightwalletd, and points zingolib at it.

Invites are per board. The admin issues one-time codes out of band, and the board card is the thing an operator sends to a prospective member. The board card is a single URI, so it can be pasted, sent as text, or shown as a QR code:

```text
zatboard://join?name=My%20Board&address=u1...&v=1&invite=ABCD-EFGH-JK
```

The CLI parses it, stores the board, and runs register plus login. The invite is optional in the URI and can be entered separately. There is no discovery protocol in v1.0. A public directory of boards is an optional later feature.

Cross-board features, such as a shared identity, cross-posting, or global search, are out of scope. Two coordinators cannot read each other's content.

## 9. Phases

Each phase ends in a verifiable state. Do not start the next phase until its exit criteria pass.

### Phase 0: decisions, hygiene, harness (2 to 3 days)

- Record D1 to D9 in `docs/decisions.md`.
- Delete `auth.rs`, `user_session.rs`, signature code in `message.rs`, JSON-RPC stubs, stale docs.
- Pin the toolchain, commit `Cargo.lock`, add CI: fmt, clippy with `-D warnings`, test.
- Add `MemoTransport` and `FakeTransport`.
- Add the envelope module with round-trip and size tests.

Exit: CI green; every envelope kind round-trips; no encoded envelope exceeds 512 bytes.

### Phase 1: transport spike and adapter (5 to 7 days)

- Spike: base64 text envelope through zingolib on testnet, against lightwalletd (0.6.1 or later), Zaino (0.11 or later), and Zebra 7's gRPC server.
- `ZingolibTransport` for the coordinator and the CLI.
- Indexer protocol check, health state, and a clear startup error below 0.5.0.
- Height cursor, block hash, `inbound` dedupe, finality depth.
- Reorg detection and rescan.

Exit: two wallets exchange a memo on testnet; the same code works against lightwalletd and Zebra's gRPC server; a restart resumes at the cursor; a duplicate memo is not processed twice; a reorged-out transaction is detected by block-hash discontinuity and the rescan window is exercised.

### Phase 2: envelope and identity (5 to 6 days)

- Envelope encode and decode, version and size limits.
- Register, challenge, auth, re-login, token; hashed storage; expiry and revocation.
- Invite codes: create, list, revoke; one-time redemption; expiry; failed-attempt lockout.
- Quotas, daily challenge budget, UA validation.
- Error responses and dedupe by request id.

Exit: end-to-end login with a valid invite; an invalid or used invite is refused; re-login after token loss; wrong, expired, and revoked tokens rejected; a replayed request does not re-execute.

### Phase 3: storage and permissions (6 to 8 days)

- New schema and migrations, including the unique constraints.
- Single writer, WAL, transactions.
- Ancestor ACL, uniform errors, owner, admin, `/board` bootstrap.
- No silent overwrite; `write` requires `force`.
- Audit log.

Exit: property tests show no read or write outside grants, including through ancestors; concurrent commands do not corrupt state; a deleted node stays deleted after restart.

### Phase 4: responses, chat, paging (5 to 7 days)

- Response builder with pages and error pages.
- Persistent outbox with retries, backoff, balance guard, fee accounting.
- Chat table and history pagination.
- `ls` and `cat` pagination.

Exit: a 5 KB `history` arrives complete in pages; a page fetched with another user's token is refused; a failed send retries and is never lost; the coordinator stops sending below the floor.

### Phase 5: CLI and boards (5 to 7 days)

- Embedded zingolib; `init`, `join`, `boards add`, `boards list`, `boards use`, `register`, `login`, `ls`, `cat`, `write`, `rm`, `mkdir`, `chat`, `history`, `chmod`, `grant`, `revoke`, `whoami`, `logout`, `status`.
- Board config keyed by name and address, mode 0600, one token per board.
- `join` consumes a board card and invite code, then registers and logs in.
- Send then wait for the matching response, with a timeout, a progress line, and a `login` hint.
- Local response cache and pretty output.
- Funding guidance and balance display, because the user pays their own command fees.

Exit: a new user funds a testnet wallet, joins two different boards with the same reply address, creates a folder, chats, and reads history on each, with no manual copying and no token crossover.

### Phase 6: operations, docs, release (5 to 7 days)

- Admin CLI: `invite create`, `invite list`, `invite revoke`, `user list`, `user ban`, plus config wiring for network, chain, quotas, fees, logging.
- Before mainnet, `transfer` prints a recipient, amount, and balance summary and requires `--yes` or an interactive confirmation.
- `zatboard-coordinator init` board card and `doctor` checks: indexer protocol, sync height, balance, database integrity.
- Release binaries, a Docker image, and a compose file for the self-hosted indexer profile.
- Structured logs and a health endpoint.
- Systemd unit, SQLite backup command, wallet backup docs.
- Rewrite README, protocol spec, threat model, runbook, SECURITY.md, `docs/run-a-board.md`.
- Release 0.2.0.

Exit: a second person runs an independent board from the docs alone, with no source clone.

### Phase 7: testnet soak and review (3 to 5 days)

- 72-hour soak with three users and 1,000 commands.
- Restart, duplicate delivery, reorg, spam, low balance, ZIP 218 action limits.
- External security review; fix findings.

Exit: no lost or duplicated writes; memory stable; limits documented.

### v1.1: chunked files, web board, fees (3 to 4 weeks)

- Blob manifest and chunk reassembly for files.
- Read-only HTTP API backed by the same database.
- Web board.
- User-paid registration or subscription.

## 10. Effort

| Phase | Days |
| --- | --- |
| 0 | 2 to 3 |
| 1 | 5 to 7 |
| 2 | 5 to 6 |
| 3 | 6 to 8 |
| 4 | 5 to 7 |
| 5 | 5 to 7 |
| 6 | 5 to 7 |
| 7 | 3 to 5 |
| Total | 36 to 50 |

That is 7 to 10 working weeks for v1.0, or 9 to 12 weeks with a 20 percent buffer. The demo cut (Phases 0, 2, a stripped 1 and 3, and a basic 5) is 3 weeks. v1.1 adds 3 to 4 weeks.

## 11. Risks

- Indexer protocol drift. zingolib refuses to sync below lightwallet protocol 0.5.0. Mitigation: pin a minimum, check at startup, use lightwalletd 0.6.1 or later, Zaino 0.11 or later, or Zebra 7's gRPC server.
- Public indexer privacy. A public indexer sees the coordinator's IP and wallet queries, though not memo content. Mitigation: document it; self-host Zebra for operators who care.
- Text-only memo reading in zingolib. Mitigation: base64 wire format; the spike proves it before build-out.
- 512-byte limit. Mitigation: paging, small v1 content caps, v1.1 blobs.
- Fee spend and spam. Mitigation: invite-only registration, quotas, balance floor, monthly ceiling, daily challenge budget.
- Reorgs deeper than finality. Mitigation: block-hash continuity, halt and rescan, idempotent commands, runbook.
- Ironwood migration for users holding Orchard funds. Mitigation: document it; zingolib 8 handles it; do not build on Orchard.
- NU7.1 may move to 20-second blocks. Mitigation: use heights, never seconds.
- Multiple independent boards fragment the community. Mitigation: a board card and a simple directory later; do not build federation in v1.0.
- Centralization per board. Mitigation: state it plainly in the README. The transport is the same for every board, so leaving one is cheap.

## 12. Deployment and cost

The coordinator needs a wallet with chain access. It is not itself a node. Three supported profiles:

| Profile | What runs | Node needed | Resources |
| --- | --- | --- | --- |
| Light, public indexer | zingolib + a public lightwalletd or Zebra endpoint | No | 2 vCPU, 4 GB RAM, 40 GB disk |
| Light, self-hosted indexer | zingolib + Zebra 7 gRPC, or Zebra + lightwalletd | Yes | 4 cores, 16 GB RAM, 300 GB mainnet disk (10 to 30 GB testnet) |
| Full-node wallet, optional | Zallet + Zebra | Yes | 4 cores, 16 GB RAM, 300 GB mainnet disk |

Zebra mainnet uses about 300 GB and recommends 16 GB of RAM. Testnet is much lighter. The CLI needs no node and no Zallet. It embeds zingolib and talks to an indexer. Several coordinators can share one indexer.

Testnet resources for development: the public indexer `https://testnet.zec.rocks:443` is reachable over HTTP/2 and is the default for the spike. Faucet options include Fauzec, Valar, the jinolabs faucet, and `npx zcash-faucet <address>`, which mines a short proof of work from the terminal. TAZ has no value. Public indexers can be rate-limited or flaky, so the indexer URL is config, the startup check reports protocol version and lag, and the runbook lists failover endpoints.

Fees are paid by the sender of each transaction. The user pays for their command memo. The coordinator pays for every reply, challenge, and token message, because those are separate transactions from the coordinator. There is no protocol way to make the recipient pay for a future transaction. A user who wants to prepay replies must attach a payment to the command, which is the v1.1 stamp model.

The coordinator's funded balance is only for fees. Its sends carry zero value plus a memo. zingolib 8.0.0 still prices with the pre-2009 ZIP 317 constants because the pinned librustzcash 0.31.0 has not adopted ZIP 2009 Revision 2: 5,000 zatoshis per logical action, minimum 10,000. A two-action reply costs 10,000 zatoshis (0.0001 ZEC). A 1 ZEC balance covers about 10,000 replies before refill. When zingolib adopts Revision 2, the same reply costs 2,000.

The monthly ceiling is a config value, for example `max_monthly_fee_zat = 100_000_000` (1 ZEC) for a small board. At 10,000 zatoshis per reply, that covers about 10,000 replies per month. The coordinator records every fee in the spends ledger, refuses to send once the ceiling is reached, and alerts at 80 percent. It protects against a bug, a compromised token, or a spam wave draining the wallet. It is not a charge to users. Each coordinator sets their own ceiling.

## 13. Definition of done

- Two invited users on testnet complete register, login, re-login, mkdir, write, chat, and history with no manual copying.
- A second, independent coordinator runs its own wallet and database, invites its own user, and one CLI talks to both boards without token crossover.
- A registration attempt without a valid invite is refused, and a used invite cannot be reused.
- No lost or duplicated writes across restart, crash, duplicate delivery, or reorg.
- A 5 KB `history` arrives complete in pages, and a page fetch with another user's token is refused.
- ACL property tests pass, including ancestor traversal and uniform errors; the envelope fuzzer finds no panic.
- The coordinator survives a 72-hour soak with stable memory, a working balance guard and monthly ceiling, and measured ZIP 218 headroom.
- The docs let a stranger run a board with no source clone.

## 14. Open questions for the owner

- Does the coordinator use a public indexer or a self-hosted Zebra (with its gRPC server or lightwalletd)?
- Who funds the coordinator's reply fees, and what monthly ceiling do you want for the first board?
- Is the goal a v1.0 product, or the 3-week demo?

## 15. Owner dependencies

| Phase | Need | Blocking | Default if silent |
| --- | --- | --- | --- |
| 0 | Where the work lives: local clone or a branch on GitHub | No | Work in the local clone, then push a branch when granted |
| 1 | Testnet indexer URL | Only if the default fails | `https://testnet.zec.rocks:443` |
| 1 | Testnet funds for two wallets | Yes, for the live spike | Try `npx zcash-faucet`; ask for one faucet claim if it needs a browser |
| 2 to 4 | Invite expiry, display name rules, content caps | No | 7 days, 3 to 32 chars, 200 bytes |
| 5 | Board name and first admin | No | `ZatBoard`, admin token printed at init |
| 6 | Release targets | No | GitHub release, Docker image, crates.io 0.2.0 |
| 7 | A host that stays up for the 72-hour soak | Yes, for the soak | This machine if it does not sleep |
| Mainnet | A funded coordinator wallet and an indexer choice | Yes, for mainnet | None until v1.0 passes on testnet |
| Any | Push access to `DavidIfebueme/zatboard` | No | Local branch and a patch series |

## 16. Engineering rules

These apply to every phase and every file.

- No comments in code. No line comments, no block comments, no doc comments, no commented-out code. Documentation lives in README, `docs/`, and commit messages. Tests and scripts follow the same rule.
- Tests must earn their place. Before adding one, answer: what observable behavior or invariant does it protect, what credible regression makes it fail, and why existing coverage does not already catch that. If any answer is missing, do not add it.
- No pseudo tests. No assertion-free probes, no tests that restate source, no exact string or import greps, no self-comparisons, no mocks that implement the behavior under test, no duplicate coverage at a weaker layer, no test-only exports or flags.
- One owner-boundary test per contract. Prefer a table-driven case or a shared fixture over a near-duplicate. A bug regression must fail on the pre-fix code for the intended reason.
- The test mix is: unit tests for pure logic, property tests for ACL and envelope invariants, integration tests through `FakeTransport` for lifecycle and idempotency, exactly one live testnet end-to-end test, and a 72-hour soak. No other live tests.
- The existing 67 tests are not preserved. They assert the fake sender and the `"sig"` shortcut. A few filesystem behavior tests may survive after review.
- pstack rules apply throughout: poteto-mode for non-trivial work, unslop for prose, no-comments for code, test-audit for every test, text-tree-diagrams for diagrams, deslop before commit, prove-it-works against the real artifact, sequence work into verifiable units.
- Each phase is one branch and one reviewed change. No phase lands with a failing check. No skipped clippy or fmt.

## 17. Testnet wallet handoff

I generate both wallets with zingolib, not the user.

1. `zatboard-coordinator init` creates the coordinator wallet with a birthday at the current testnet tip, a fresh seed, and a unified address. It prints the address and writes the seed to a gitignored file with mode 0600.
2. `zatboard init` creates the test user wallet the same way.
3. I give the user two `utest1...` addresses.
4. The user funds each from a faucet with one drip, 0.1 to 1 TAZ.
5. I verify with `balance` and the first sync, then run the Phase 1 spike.

The coordinator address is the board address. If the wallet is recreated, the board address changes and invites must be reissued. On testnet that is acceptable. On mainnet the seed is backed up before the board opens.

No seed, token, or wallet file is committed. They live under `./coordinator_data` and `./client_data`, both gitignored, mode 0600.

## 18. Soak host

The 72-hour soak is a real-time run, not a test suite. It runs the coordinator, one or two clients, and the public indexer for three days. It catches what a fake clock and an in-process test cannot: memory and file-descriptor growth, SQLite WAL growth, sync lag and indexer hiccups, reorg handling across roughly 10,000 blocks, outbox backlog and retries, duplicate delivery, fee-accounting drift, session and invite expiry, restart recovery, and log growth.

The host needs 2 vCPU, 2 to 4 GB of RAM, 20 GB of disk, and a network connection that does not sleep. This machine works if it stays awake. Otherwise a small testnet VPS is enough. The soak starts only after Phases 0 to 6 pass, and a 24-hour run is an acceptable demo substitute.
