# Decisions

## D1. Transport

zingolib 8 is the client for both the coordinator and the CLI. It speaks the lightwalletd gRPC protocol, so the indexer can be lightwalletd, Zaino, or Zebra's gRPC server. The indexer must report lightwallet protocol 0.5.0 or later.

Rejected: Zallet as the default. It is the official wallet, but it needs a Zebra node and is still beta. It remains an optional adapter.

## D2. Identity

A challenge is sent to the user's shielded mailbox. The user returns it to prove they can decrypt it. The coordinator then issues an opaque session token.

Rejected: address signatures. ZIP 304 is a draft, and Orchard address signatures are not standardized.

## D3. Wire format

The envelope is a 38-byte binary header plus a length-prefixed binary body, base64url encoded without padding. A 512-byte memo holds at most 384 raw bytes, leaving 346 body bytes. The plan budgets 340.

The body starts with a tag byte and uses big-endian integers, `u16` byte lengths before UTF-8 strings, and fixed 16-byte fields for ids and challenges. A maximum `Write` with a 96-byte path and 200-byte content encodes to 303 bytes.

Rejected: CBOR. No CBOR crate resolves offline in this environment, so the codec and its dependencies would not build.

Rejected: JSON. Escaping quotes, backslashes, and control characters in a 200-byte content field can overflow the 346-byte budget, and a decoder has to reject duplicate keys and non-canonical numbers to stay deterministic.

Rejected: raw binary memo. zingolib's summary API keeps only text memos, so the envelope is still base64 text.

## D4. Storage

SQLite with WAL, a normalized schema, a single writer, and real transactions.

Rejected: rewriting the whole tree on every command. The 0.1.0 store loses deletions and can corrupt on crash.

## D5. Permissions

Ancestor-checked ACL, private by default, explicit owner, admin group, no silent overwrite.

Rejected: per-node checks only. They leak private subtrees.

## D6. Responses

Base64 text, pages of at most 340 body bytes. One memo per page. The client fetches further pages on demand and dedupes by request id and page.

Rejected: single un-chunked replies. A 20-line history is already 1,129 bytes.

## D7. Fees and abuse

The board is invite-only. The admin issues one-time invite codes. The coordinator pays for replies, challenges, and token messages with a balance floor and a monthly ceiling. Users pay their own command fees.

Rejected: proof of work on open registration. Invite-only makes it unnecessary.

## D8. Confirmations and reorgs

Act after a configurable finality depth, default 1 on testnet and 6 on mainnet. Persist the cursor height and block hash. Verify continuity and rescan on mismatch. Commands are idempotent by request id and transaction.

## D9. Addresses

Board reply addresses must be unified addresses with a shielded receiver. Admin transfers accept any address that can receive a memo, which excludes transparent and TEX addresses. Both reject a UA with no shielded receiver.

## D10. Validation boundary

The wire handler validates the reply address with `wallet::parse_shielded_recipient` before calling `Identity::register`. The identity service validates the display name with `identity::validate_display_name`. The store enforces uniqueness. Internal callers and tests may call the identity service with already-validated input.

## D11. Expired and revoked tokens

The handler drops a command whose token does not verify, including expired and revoked tokens. The per-hour `EAUTH` reply is deferred until the client CLI needs it, because mapping an expired token to a user requires a token index that outlives the session. The client shows a timeout and suggests `login`.

## D12. Audit row timing

The filesystem service writes the audit row immediately after the mutation in a separate statement. A crash between the two can lose the audit row or leave a mutation unrecorded. The Phase 4 outbox transaction will wrap the state change and the audit row together, and the audit test moves with it.

## D13. Command replay and the outbox

The outbox commits response pages after the filesystem mutation, not in the same transaction. A crash between the two replays the memo on the next poll. Chat writes carry the request id and a unique `(node_id, request_id)` key, so a replay stores one line. The other mutations replay to a state-correct result with an error response (`file exists`, `not found`), which the client resolves by reading the path. A full transaction wrap stays a Phase 6 hardening item.

A failed send records an attempt and waits before the next try. The first retry is immediate, then the delay starts at 30 seconds and doubles up to an hour. Fee accounting per send is deferred to Phase 6 because a transport send returns a transaction id, not a fee; the wallet summary holds the fee.

## D14. Client response cache

The client keeps no response cache across runs. Each command is one request with a fresh id, and the wallet memo history is the durable record. A retry uses a new request.

## D15. Batched replies

The coordinator sends up to 16 outbox pages in one shielded transaction. Each page is a zero-value output with its own memo. `send_many` is atomic: one transaction, one txid, or an error. A post-broadcast local failure returns the txid. An unknown broadcast outcome requeues with backoff and is never individual-retried until it reaches five batch attempts, when it escalates to individual sends like any other transient failure. A multi-transaction proposal is a protocol error; the pages are marked sent with the first txid and the warning is logged. A recipient or memo validation failure is isolated and dead-lettered after five attempts. Wallet and ambiguous failures never dead-letter and stay on a capped one-hour backoff. A dead page is revived by a client page request.

Batching links up to 16 replies in one transaction. The recipients are shielded, so the link reveals only that the coordinator served them together. `outbox_batch_size = 1` disables batching. The batch size is 16 because it equals the page cap and stays far below the transaction and block action limits.

## D16. Testnet finality default

The testnet default finality depth is 1. The original 10 made a fresh join wait ten blocks before the coordinator would answer, while the client waited only five minutes. Mainnet stays at 6. An operator can raise the testnet value in `coordinator.conf` for a stricter reorg policy. D15 covers the batched-replies decision in the 0.3.0 feature.

## D17. Response compression

A compressed response page carries status 4 and a raw DEFLATE stream. The status byte is the codec identifier, so status 5 can mean Brotli later without a new envelope version. An old client fails cleanly with `InvalidStatus(4)`.

Compression is opt-in per session. The client sends `Caps` tag 14 with bit 0 after login, fire and forget, because an old coordinator drops the tag and a wait would become a timeout. The coordinator stores the bit in `sessions.caps` and compresses only when `compression_enabled` is on. The flag defaults to false for the first release and flips only if the fee ledger shows a win.

The coordinator truncates to 32 KiB before deflating, because a DEFLATE stream cannot be cut and still inflated. It then shrinks the char prefix until the compressed stream fits 16 pages. It falls back to raw unless the compressed page count is strictly less than the pre-truncation raw count.

A compressed reply is not written to the `responses` cache. Replay serves the stored first-page envelope without rebuilding, so caching a compressed page would send status 4 to a session that never advertised the capability. A duplicate request rebuilds the reply instead.

The client inflates with a 48 KiB output cap, requires the decoder to consume every input byte, and validates UTF-8. The cap bounds a decompression bomb. Rejected: a ratio-derived limit, which a small adversarial stream defeats.
