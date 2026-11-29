# Protocol

## Envelope

A memo carries one envelope. The envelope is a 38-byte header followed by a CBOR body, then base64url encoded without padding as ASCII text.

| Field | Bytes | Notes |
| --- | --- | --- |
| magic | 1 | `0x5A` |
| version | 1 | `1` |
| kind | 1 | 1 register, 2 auth request, 3 auth, 4 command, 5 response |
| flags | 1 | bit 0 last page, bit 1 error |

Version 1 defines only bits 0 and 1. A frame with any other flag bit set is rejected.
| request id | 16 | random, echoed in the response |
| token | 16 | session token, zero for register and auth |
| page | 1 | starts at 1 |
| pages | 1 | total pages, at least 1 |

The body is CBOR. The frame layer treats it as opaque.

## Size budget

A memo is at most 512 bytes. Base64 expands by 4/3, so the raw envelope is at most 384 bytes. The header is 38 bytes, leaving 346 bytes for the body. The protocol budgets 340.

Content limits: path at most 96 bytes, depth at most 6, name at most 32 bytes, file content at most 200 bytes.

## Paging

Every envelope is page 1 of 1 unless a response is split. A response with more than one page sets `pages` and fills `page`. The client dedupes by request id and page, and fetches missing pages on demand. The coordinator serves a page only to the session that owns the request.

## Registration

1. The admin issues a one-time invite code.
2. The user sends a register envelope with the reply address, display name, and invite code.
3. The coordinator checks the invite and sends a challenge to the reply address.
4. The user returns the challenge in an auth envelope.
5. The coordinator marks the user active and sends a session token to the reply address.
6. The user stores the token with mode 0600.

## Re-login

An auth request envelope carries the reply address. The coordinator issues a fresh challenge. This is the recovery path for an expired token, a revoked token, or a lost session file.

## Commands

Every command carries the session token. Unknown tokens get no reply. Expired or revoked tokens that map to a known user get one error page per hour.

Each request has a random 16-byte id. The coordinator stores `(txid, memo_key)` and the request id, so a duplicate delivery or a crash retry does not re-execute the command.

The receive cursor is inclusive. A caller passes the last processed height, receives memos at or above it, and dedupes by transaction id and memo key.
