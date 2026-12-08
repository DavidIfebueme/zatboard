# Threat model

This document covers the ZatBoard coordinator, the member CLI, and the memo protocol. It names the assets, the actors, the threats, and the mitigations. It also states what ZatBoard does not defend against.

Status labels:

- Shipped: present in this tree.
- Partial: some of the control is present in this tree.
- Planned: specified in `docs/plan.md` and not in this tree.
- Out of scope: not a ZatBoard goal.

## Scope

ZatBoard is an invite-only board. A coordinator owns a Zcash wallet, a SQLite database, and an admin identity. Members prove control of a shielded reply address, receive a session token, and send commands as memos.

The coordinator reads every memo addressed to it by design. There is no end-to-end encryption between members.

## Assets

- The coordinator wallet seed and spending keys.
- The coordinator balance, which pays for replies, challenges, and tokens.
- Member session tokens.
- Invite codes.
- Board content: files, folders, chat lines, and history.
- The admin identity, the root node, and the ACL.
- The ingest cursor, the inbound dedupe table, and the audit table.
- Member metadata: reply addresses, display names, timestamps, and access patterns.
- Availability of the board.

## Actors

- Member. An invited user with an active session. Can read and write what the ACL allows.
- Admin. A member with the admin flag. Can issue and revoke invites, manage users, and own the root.
- Coordinator operator. Runs the host, holds the wallet seed, and can read the database. Trusted by design.
- Indexer operator. Runs lightwalletd, Zaino, or Zebra's gRPC server. Sees the coordinator's network address and wallet queries. Cannot decrypt memos.
- Network observer. Sees IP traffic, timing, and transaction volume on the public chain.
- Uninvited attacker. Can send memos to the board address and probe the endpoint.
- Malicious member. Has a valid token and tries to exceed its grants, spam, or drain the wallet.
- Compromised member device. An attacker holds a token or reply wallet.

## Trust boundaries

- Member device. Trusted by the member. Holds the wallet, the seed, and the session token.
- Coordinator host. Trusted with all content and the reply budget. A compromise here defeats confidentiality and integrity.
- Indexer. Untrusted for privacy. Trusted for chain data availability and correctness, limited by block hash checks and finality.
- Zcash chain. Public. Memos are encrypted to the recipient's shielded address.
- Release artifacts. Trusted as built by the project. The lockfile is committed and the toolchain is pinned, but there is no reproducible build attestation yet.

## Threats and mitigations

| Threat | Path | Mitigation | Status |
| --- | --- | --- | --- |
| Impersonation | Attacker sends a command as another member | No sender field. Identity is the session token, issued only after a challenge to the reply mailbox | Shipped |
| Replay | Attacker resends a valid memo or request | Random 16-byte request id, unique `(txid, memo_key)`, persistent inbound table, response cache | Shipped |
| Invite guessing or theft | Attacker guesses or steals an invite code | 50-bit code, stored as a hash, single use, 7-day default expiry, revocable, bound to the first reply address that redeems it | Shipped |
| Spam | Attacker floods the board address with memos | Invite-only registration, envelope and base64 filter, no reply to unknown tokens, daily challenge budget, hourly command limit, failed-attempt lockout | Partial |
| Denial of wallet | Attacker forces many paid replies | No reply to unknown tokens, daily challenge budget, hourly command limit, balance floor and monthly ceiling | Partial |
| ACL bypass | Member reads or writes outside a grant | Read requires read on every ancestor. Write requires write on the parent and the target. Reads of missing and forbidden paths share one error | Shipped |
| Path traversal | Member sends `..`, empty names, or deep paths | Component parser rejects `.`, `..`, NUL, empty names, depth over 6, names over 32 bytes, paths over 96 bytes | Shipped |
| Token theft | Attacker copies a session file or token | 128-bit random token, SHA-256 at rest, mode 0600 file, 30-day expiry, revocation, logout | Partial |
| Coordinator compromise | Attacker gets the host or database | File modes, dedicated user, hardened unit, encrypted backups, small balance, no end-to-end claim | Partial |
| Reorg | A confirmed memo disappears or moves | Finality depth, block hash continuity check, rescan window, idempotent commands | Shipped |
| Fee exhaustion | A bug or spam wave drains the wallet | Invite-only access, quotas, fee accounting, balance floor, monthly ceiling | Shipped |
| Oversized or malformed memo | Parser panic or resource use | 512-byte memo cap, 346-byte body cap, typed decoder with strict errors | Partial |
| Database corruption | Crash during a write | WAL, real transactions, a single writer, `busy_timeout`, backups | Shipped |
| Indexer privacy loss | Public indexer sees the coordinator's IP and queries | Document it. Self-host Zebra for operators who care | Shipped |
| Secret leakage in logs | Seed, token, or reply address in output | No seed or token is printed by the current commands. Address redaction is not implemented | Partial |

## Threat detail

### Impersonation

A memo carries no authenticated sender. Anyone can send a memo to the board address with any content. The protocol never trusts a name, an address, or a claimed identity inside a memo.

A member proves control of a reply address by decrypting a random challenge and returning it. The coordinator then issues a 16-byte token and stores only its hash. Every command must carry the token. A token maps to one user.

Residual risk: whoever controls the reply wallet is that identity. A member who loses the wallet loses the ability to answer challenges. A member who shares the wallet shares the identity.

### Replay

Every request carries a random 16-byte id. The coordinator stores `(txid, memo_key)` in an inbound table with a unique key, and it caches the response by user and request id. A repeated memo or a crash retry returns the cached response instead of applying the command again.

The ingest cursor is persisted with the block hash. A restart continues from the cursor and does not re-register users or re-apply writes.

Residual risk: the response cache grows with use. It has no eviction in this tree.

### Spam

Registration needs a valid invite. An uninvited sender cannot become a member by sending memos.

The transport filter accepts only memos that decode as a valid envelope and body. Unknown tokens get no reply, so random memos do not buy a paid response. The daily challenge budget caps how many challenges the coordinator will send in a day. The hourly command limit caps work per user. Repeated failed registration attempts for the same reply address and invite code lock that pair for an hour.

Residual risk: an attacker can still send memos to the board address. Those memos cost the attacker a fee and cost the coordinator a sync, not a reply.

### Denial of wallet

The coordinator pays for every reply. An attacker who can trigger replies can spend the board's balance.

Controls:

- No reply to an unknown token. This is the main control and it is shipped.
- A daily challenge budget for registration.
- A per-user hourly command limit.
- A balance floor that stops sends when the wallet is low. Shipped.
- A monthly fee ceiling. Shipped.
- A persistent outbox with retries. Shipped. Fee accounting per reply. Shipped.

The current tree has the floor, the outbox, the spends ledger, and the monthly ceiling. The coordinator records an estimate at send and fills the actual fee from the wallet on the next poll, so an operator can watch the month spend instead of only the balance.

Residual risk: a compromised member token can spend up to the hourly limit until the token is revoked or the balance runs out.

### Batched replies

The coordinator can put up to 16 reply pages in one transaction, each as a zero-value output with its own memo. An observer sees one transaction with several shielded outputs, not the recipient addresses or the memo contents. Recipients can decrypt only their own output, so they do not learn the other recipients. The visible fact is that the coordinator served several replies at once. An operator who wants one transaction per reply sets `outbox_batch_size = 1`. A crash after broadcast can resend a batch; the client dedupes by request id and page, so content is not duplicated for the member, but up to 16 page fees can be wasted.

### ACL bypass

The design uses an ancestor-checked ACL. A read requires read permission on the node and on every ancestor. A write requires write permission on the parent and on the target. Nodes are private by default. `/board` is members-write. The root is owned by the admin and readable by members.

A read of a missing path and a read of a forbidden path return the same not-found error, so a member cannot probe for existence through reads.

Status: shipped. The coordinator serves the filesystem commands through the ancestor ACL.

### Path traversal

The path parser splits on `/`, rejects empty components, `.`, `..`, and NUL, and enforces:

- 96 bytes for the whole path.
- 6 levels.
- 32 bytes per name.

Status: shipped. The limits match `docs/protocol.md`.

### Token theft

Tokens are 128-bit random values. The coordinator stores `SHA256(token)` and compares hashes. Tokens expire after 30 days. `logout` revokes the current token. The CLI will store the raw token in a mode 0600 file under `~/.zatboard`; that client path is the Phase 5 surface.

Residual risk: a token in memory or in a debug trace is usable until it expires or is revoked. There is no per-device revocation list beyond the session table.

### Coordinator compromise

The coordinator sees all content by design. An attacker with host access can read the database, the wallet seed, and the session hashes. They can also spend the wallet balance.

Mitigations:

- The data directory is mode 0700. The seed, wallet file, and config are mode 0600.
- The service runs as a dedicated user with a hardened unit.
- Backups are encrypted and stored off the host.
- The wallet holds only fee money.
- The README and this document do not claim end-to-end privacy.

Residual risk: high. There is no way to make the coordinator unable to read content without end-to-end encryption, which is out of scope.

### Reorg

A memo is applied only after `finality_depth` confirmations. Defaults are 1 on testnet and 6 on mainnet. The cursor stores the height and block hash. Every poll checks continuity. On a mismatch, the coordinator resets to `height - rescan_depth` and re-reads.

Commands are idempotent by request id and by `(txid, memo_key)`, so re-application is safe.

Residual risk: a reorg deeper than the rescan window, or a memo that vanishes after it was applied. The runbook covers reconciliation. ZatBoard does not roll back effects automatically.

### Fee exhaustion

The sender pays each transaction. A member pays for command memos. The coordinator pays for replies, challenges, and tokens.

The invite gate limits who can cause replies. Quotas limit how often. The balance floor, the spends ledger, and the monthly fee ceiling are in this tree.

### Malformed input

The decoder rejects a memo over 512 bytes, a body over 346 bytes, an unknown version or kind, a truncated body, an unknown tag, invalid UTF-8, trailing bytes, and invalid enum values. The frame layer refuses to produce an envelope that does not fit.

Status: partial. The size caps and typed decoder are shipped. A fuzz target is planned.

### Indexer privacy

A public indexer sees the coordinator's IP address, the wallet's queries, and the timing of syncs. It does not see memo plaintext, because memos are encrypted to the coordinator's shielded address. It can infer board activity from transaction volume.

Mitigation: run Zebra 7 with its gRPC server, or Zebra plus lightwalletd, on the same host or a private network. Document the choice.

### Database integrity

SQLite runs in WAL mode with real transactions and a single writer. A crash does not leave a half-applied command.

Residual risk: disk failure and operator error. Backups are the control.

## Non-goals

- End-to-end encryption between members. The coordinator reads content by design.
- Protection from a malicious coordinator. The operator is trusted with content and funds.
- Protection from a malicious indexer that lies about chain data. Block hash continuity and finality reduce the risk but do not remove it.
- Network anonymity. IP addresses and timing are visible to the indexer and the network.
- Shielded address signatures. No deployed standard exists, so ZatBoard uses mailbox challenges.
- Federation, shared identity, or cross-board search.
- Multi-tenant isolation on one coordinator. Run one board per coordinator wallet and database.
- Protection of a member device from malware or a stolen wallet.
- Availability under a network-level denial of service.
- Bugs in Zcash, zingolib, SQLite, or the Rust toolchain. The project pins versions and commits the lockfile, but it does not audit those dependencies.
- Legal, tax, or regulatory compliance for a board's content.
- A public bug bounty program.

## Assumptions

- The coordinator host is administered by someone who wants the board to work and does not tamper with it.
- The indexer returns the canonical chain, or the coordinator notices a block hash mismatch.
- Members keep their reply wallet and session token on a device they control.
- The Zcash shielded pools and the lightwalletd protocol work as documented.
- Testnet TAZ has no value. Mainnet arrives only after the soak.
