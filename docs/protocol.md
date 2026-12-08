# Protocol

## Envelope

A memo carries one envelope. The envelope is a 38-byte header followed by a length-prefixed binary body, then base64url encoded without padding as ASCII text.

| Field | Bytes | Notes |
| --- | --- | --- |
| magic | 1 | `0x5A` |
| version | 1 | `1` |
| kind | 1 | 1 register, 2 auth request, 3 auth, 4 command, 5 response |
| flags | 1 | bit 0 last page, bit 1 error |
| request id | 16 | random, echoed in the response |
| token | 16 | session token, zero for register and auth |
| page | 1 | starts at 1 |
| pages | 1 | total pages, at least 1 |

Version 1 defines only bits 0 and 1. A frame with any other flag bit set is rejected.

The frame layer treats the body as opaque bytes.

## Body

The body starts with a tag byte. Integers are big-endian. A string is a `u16` byte length followed by UTF-8 bytes. A byte field is a `u16` byte length followed by raw bytes. Byte arrays are fixed at 16 bytes in version 1.

| Tag | Body | Layout |
| --- | --- | --- |
| 1 | Register | tag, string reply, string name, string invite |
| 2 | Auth request | tag, string reply |
| 3 | Auth | tag, 16 challenge bytes |
| 4 | Command | tag, command tag, fields |
| 5 | Response | tag, status byte, payload |

Command tags and fields:

| Tag | Command | Fields |
| --- | --- | --- |
| 1 | Ls | string path |
| 2 | Cat | string path |
| 3 | Mkdir | string path |
| 4 | Write | string path, string data, `u8` force |
| 5 | Rm | string path |
| 6 | Chat | string path, string text |
| 7 | History | string path, `u8` limit, presence byte, optional `i64` before |
| 8 | Chmod | string path, `u8` mode |
| 9 | Grant | string path, `i64` user id, `u8` permission |
| 10 | Revoke | string path, `i64` user id, `u8` permission |
| 11 | Page | 16 request id bytes, `u8` page |
| 12 | Whoami | none |
| 13 | Logout | none |
| 14 | Caps | `u8` bits |

The presence byte is 1 when `before` follows and 0 when it is absent. Any other value is invalid. Modes are 1 private, 2 members read, 3 members write. Permissions are 1 read, 2 write.

Response status and payload:

| Status | Response | Payload |
| --- | --- | --- |
| 0 | Ok | string data |
| 1 | Err | `u8` code, string message |
| 2 | Challenge | 16 challenge bytes |
| 3 | Token | 16 token bytes |
| 4 | Compressed | byte field of raw DEFLATE data |

The status byte identifies the codec. Status 4 is raw DEFLATE (RFC 1951) of the UTF-8 response text. Status 5 is reserved for Brotli. An old client rejects status 4 with `InvalidStatus` instead of misparsing the page.

Error codes are 1 EAUTH, 2 EACL, 3 ENOTFOUND, 4 EINVAL, 5 ERATE, 6 EBUSY, 7 EINTERNAL.

A decoder rejects a truncated body, an unknown tag, a string that is not valid UTF-8, trailing bytes, a declared length that exceeds the remaining input, and any invalid enum value.

## Size budget

A memo is at most 512 bytes. Base64 expands by 4/3, so the raw envelope is at most 384 bytes. The header is 38 bytes, leaving 346 bytes for the body. The frame allows 346. The response builder budgets 342.

A maximum `Write` with a 96-byte path and 200-byte content encodes to 303 body bytes, inside the budget.

Content limits: path at most 96 bytes, depth at most 6, name at most 32 bytes, file content at most 200 bytes.

## Paging

Every envelope is page 1 of 1 unless a response is split. A response with more than one page sets `pages` and fills `page`. The client dedupes by request id and page, and fetches missing pages on demand. The coordinator serves a page only to the session that owns the request.

A response is capped at 16 pages of at most 342 data bytes each. When the data does not fit, the last page ends with a `[truncated]` marker. A coordinator may carry several pages in one transaction, one memo output per page. The client matches pages by request id and page, so the transaction boundary does not change assembly.

A compressed response is split after deflation, so each page carries part of one DEFLATE stream. The client learns the codec from page 1 and rejects a later page with a different status. The `[truncated]` marker sits inside the compressed stream, so a reader finds it only after inflating the reassembled text. The coordinator truncates to 32 KiB before deflating, then shrinks the prefix until the compressed bytes fit 16 pages. A compressed reply is never written to the response cache, so a replay always serves a raw cached page.

## Capability handshake

A client sends `Caps` with bit 0 set after it receives a session token. Bit 0 means the client can inflate raw DEFLATE. The command is fire and forget. An old coordinator drops the unknown tag silently, and the client does not wait for a reply.

The coordinator stores the bits on the session row, keyed by the token hash. The flag is per session, so a re-login starts at zero and the client sends `Caps` again. `Caps` runs through the command path, so it consumes one hourly rate-limit slot. Compression stays off unless the coordinator sets `compression_enabled`.

## Registration

1. The admin issues a one-time invite code.
2. The user sends a register envelope with the reply address, display name, and invite code.
3. The coordinator checks the invite and sends a challenge to the reply address.
4. The user returns the challenge in an auth envelope.
5. The coordinator marks the user active and sends a session token to the reply address.
6. The user stores the token with mode 0600.

Re-registration from a known reply address is refused. `AuthRequest` is the recovery path for an expired or lost session, and existing sessions stay valid until expiry or revocation.

## Re-login

An auth request envelope carries the reply address. The coordinator issues a fresh challenge. This is the recovery path for an expired token, a revoked token, or a lost session file.

## Commands

Every command carries the session token. Unknown tokens get no reply. Expired or revoked tokens are dropped with no reply, because the handler cannot map them to a user without a token index that outlives the session. The per-hour error page is deferred.

Each request has a random 16-byte id. The coordinator stores `(txid, memo_key)` and the request id, so a duplicate delivery or a crash retry does not re-execute the command.

The receive cursor is inclusive. A caller passes the last processed height, receives memos at or above it, and dedupes by transaction id and memo key.
