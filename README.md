# ZatBoard

ZatBoard is a filesystem-style bulletin board and chat that runs over Zcash shielded memos. A coordinator owns a Zcash wallet and a SQLite database. Members send commands as memos and read replies from their own wallet.

## What ZatBoard is

- A small, invite-only board. The admin issues one-time invite codes out of band.
- A coordinator daemon with its own wallet, database, and audit table.
- A CLI for members. It keeps one wallet and one session token per board.
- A protocol built on 512-byte shielded memos. Every request and reply is an envelope in a memo.

## What ZatBoard is not

- Not end-to-end encrypted. The coordinator decrypts and stores every command, reply, and chat line. Whoever controls the coordinator can read the board.
- Not anonymous. A public indexer sees the coordinator's network address and wallet queries. Memo content stays encrypted in transit and at rest on chain, but the coordinator sees it.
- Not a file store. A file holds at most 200 bytes in v0.2. Chunked files are planned for v1.1.
- Not federated. Each coordinator runs an independent board. There is no discovery, no shared identity, and no cross-board search.
- Not ready for mainnet. Testnet comes first, then a 72-hour soak, then mainnet.

## Status

v0.3.0 is released for testnet. Mainnet waits for a 72-hour soak on a host that stays up.

The coordinator in this tree ships wallet bootstrap, indexer checks, invite creation, listing, and revocation, user listing, banning, and unbanning, register, auth, logout, whoami, ingest, `poll`, `doctor`, `transfer` with a confirmation gate, the filesystem commands (`mkdir`, `write`, `ls`, `cat`, `rm`, `chmod`, `grant`, `revoke`), and `admin init`. The user CLI ships `init`, `join`, `login`, `logout`, `boards add|list|use`, `status`, the filesystem and chat commands, and `whoami`.

Known gaps after 0.3.0:

- A health endpoint. There is no `/health` listener.
- Structured logs. Output is plain lines on stdout and stderr.
- A monthly fee ceiling in the config and the send path.
- Fee accounting per reply.
- A 16-page batch timing and a 72-hour testnet soak on a host that stays up.

No Phase 6 admin command is missing after this tree: `invite list`, `user list`, `user ban`, and `user unban` ship here.

The 0.1.0 release on crates.io does not work. Do not install it.

## Architecture

- CLI. Embeds zingolib, keeps a wallet per machine, and stores one file per board in `~/.zatboard/boards/<name>.conf` with mode 0600. The file holds `address`, `reply`, `token`, and `protocol` keys.
- Coordinator. A separate process with its own zingolib wallet, a SQLite database in WAL mode, a single writer, and a durable ingest cursor. `poll` runs one ingest cycle. Run it from a timer or a loop.
- Transport. zingolib 8.0.0 for both roles, behind the `MemoTransport` trait. The coordinator syncs before every send so a transaction is not built against a stale tip.
- Indexer options. zingolib speaks the lightwalletd gRPC protocol, so any compatible server works:
  - lightwalletd 0.6.1 or later.
  - Zaino 0.11.0 or later.
  - Zebra 7 with `rpc.lightwalletd_listen_addr` set.
  The server must report lightwallet protocol 0.5.0 or later. The poll path refuses to start below that.
- Chain. ZatBoard targets Ironwood unified addresses after NU6.3. Orchard is spend-only. Transparent and TEX addresses cannot receive a memo and are rejected.
- Blocks. NU7 set the target spacing to 25 seconds. The coordinator works in heights, not seconds, so a future spacing change does not break the cursor.
- Memos. Sapling, Orchard, and Ironwood memos hold 512 bytes. ZatBoard uses base64url text so zingolib's summary API can read it back.

## Download

The `v0.3.0` release publishes these artifacts on the GitHub release page:

- `zatboard-v0.3.0-linux-x86_64.tar.gz` for the member CLI.
- `zatboard-coordinator-v0.3.0-linux-x86_64.tar.gz` for the coordinator.
- The same two tarballs for macOS `aarch64` and `x86_64`.
- A `.sha256` file beside every tarball.
- The `ghcr.io/davidifebueme/zatboard:0.3.0` image on GHCR.

Download from https://github.com/DavidIfebueme/zatboard/releases/tag/v0.3.0, check the `.sha256`, and put the binaries on `PATH`. The same tag publishes the 0.3.0 crate, so `cargo install zatboard --version 0.3.0 --locked` is a third path. The 0.1.0 crate on crates.io does not work.

## Docker quickstart

This path needs Docker and no source checkout. The image carries both binaries.

```sh
mkdir -p zatboard-data zatboard-config
docker run --rm -u "$(id -u):$(id -g)" -e HOME=/var/lib/zatboard \
  -v "$PWD/zatboard-data:/var/lib/zatboard" \
  -v "$PWD/zatboard-config:/etc/zatboard" \
  ghcr.io/davidifebueme/zatboard:0.3.0 \
  init --data-dir /var/lib/zatboard \
  --config /etc/zatboard/coordinator.conf \
  --indexer https://testnet.zec.rocks:443 \
  --chain testnet

docker run -d --name zatboard-coordinator --restart unless-stopped \
  -u "$(id -u):$(id -g)" -e HOME=/var/lib/zatboard \
  -v "$PWD/zatboard-data:/var/lib/zatboard" \
  -v "$PWD/zatboard-config:/etc/zatboard" \
  --entrypoint sh ghcr.io/davidifebueme/zatboard:0.3.0 \
  -c "while true; do zatboard-coordinator poll --config /etc/zatboard/coordinator.conf; sleep 30; done"
```

The config directory must be writable for `init`. Keep the data directory on durable storage: it holds the wallet, the seed, and the database.

## Coordinator quickstart

Build from source when you want the checkout.

```sh
git clone https://github.com/DavidIfebueme/zatboard
cd zatboard
cargo install --path . --locked
```

Initialize the wallet, database directory, and config. `init` needs the indexer because it reads the chain tip for the wallet birthday.

```sh
zatboard-coordinator init \
  --data-dir "$HOME/zatboard" \
  --indexer https://testnet.zec.rocks:443 \
  --chain testnet \
  --config "$HOME/zatboard/coordinator.conf"
```

It prints the board address, the data directory, and the config path. The address is the board identity. Back up the seed before you open the board.

Fund the wallet. Send testnet TAZ to the printed address from a faucet, then check the balance.

```sh
zatboard-coordinator address --config "$HOME/zatboard/coordinator.conf"
zatboard-coordinator balance --config "$HOME/zatboard/coordinator.conf"
```

Testnet faucets include Fauzec, Valar, and `npx zcash-faucet <address>`. TAZ has no value.

Choose an indexer. Use a public lightwalletd or Zebra endpoint, or self-host Zebra 7 with its gRPC server. Change `indexer` in `coordinator.conf` and restart the poll loop. `docs/run-a-board.md` covers both paths.

Create the admin. It marks the reply address as an active admin and creates the root and `/board` nodes.

```sh
zatboard-coordinator admin init \
  --reply utest1... \
  --name admin \
  --config "$HOME/zatboard/coordinator.conf"
```

Issue the first invite. The code is one-time, expires in 7 days by default, and is stored only as a hash.

```sh
zatboard-coordinator invite create --ttl-days 7 --config "$HOME/zatboard/coordinator.conf"
```

Run the coordinator. `poll` is one cycle, not a daemon. Use the systemd timer or the Docker loop in `docs/run-a-board.md`.

```sh
zatboard-coordinator poll --config "$HOME/zatboard/coordinator.conf"
```

Run `doctor` to check the config, wallet sync, indexer protocol, synced height, balance, and database integrity in one pass.

```sh
zatboard-coordinator doctor --config "$HOME/zatboard/coordinator.conf"
```

Back up the data directory and config while `poll` is stopped. The database uses WAL, so a plain file copy while it runs can be inconsistent. The runbook has the full procedure.

```sh
mkdir -p "$HOME/zatboard-backup"
sqlite3 "$HOME/zatboard/zatboard.db" ".backup '$HOME/zatboard-backup/zatboard.db'"
```

## User quickstart

The user CLI embeds zingolib and keeps one file per board.

```sh
zatboard init
zatboard join 'zatboard://join?name=demo&address=u1...&v=1&invite=ABCD-EFGH-JK' --name alice
zatboard login --board demo
zatboard ls --path / --board demo
zatboard cat --path /board/hello.txt --board demo
zatboard write --path /board/hello.txt --data "hello" --board demo
zatboard chat --path /board --text "hello" --board demo
zatboard history --path /board --limit 20 --board demo
```

The flag spelling above matches the shipped CLI.

A user needs a funded wallet too. The user pays the fee for every command memo. The CLI shows the balance and a funding hint when a send fails.

## Fees

The sender of a transaction pays its fee.

- A member pays for each command memo.
- The coordinator pays for every reply, challenge, and token message. Up to 16 reply pages share one transaction from the coordinator wallet.
- No protocol mechanism makes the recipient pay for a future transaction. Prepaid reply credits are the v1.1 stamp model.

zingolib 8.0.0 still uses the pre-2009 ZIP 317 constants. A send costs 5,000 zats per logical action with a 10,000 zats minimum. A two-action reply therefore costs 10,000 zats.

- 0.5 TAZ is 50,000,000 zats, about 5,000 replies.
- 1 ZEC is 100,000,000 zats, about 10,000 replies.

When zingolib adopts ZIP 2009 Revision 2, a two-action reply costs 2,000 zats. The coordinator does not carry value in its sends. Its funded balance is for fees only.

## Limits

| Item | Limit |
| --- | --- |
| Memo | 512 bytes |
| Envelope body | 346 bytes |
| Response page body | 340 bytes |
| File content | 200 bytes |
| Path | 96 bytes |
| Path depth | 6 levels |
| Name | 32 bytes |
| Display name | 3 to 32 characters, `[a-z0-9_-]` |
| Invite code | 10 Crockford base32 characters, 50 bits |
| Session token | 16 bytes, 30 day expiry |
| Challenge | 16 bytes, 10 minute expiry |

The protocol splits a response larger than one page. The client fetches pages on demand and dedupes them by request id and page number. A page is served only to the session that owns the original request. Paging is specified in `docs/protocol.md` and lands with the response builder.

## Security

- Invite-only. There is no public registration path and no proof of work.
- Challenge auth. The coordinator sends a random challenge to the member's shielded address and issues a token only when the member returns it. This proves mailbox control without a shielded signature standard.
- Hashed secrets. Session tokens and invite codes are stored as SHA-256 hashes. The CLI keeps the raw token in a mode 0600 file.
- ACLs. Reads require read permission on every ancestor. Writes require write permission on the parent and the target. Reads of missing and forbidden paths return the same error.
- Audit. The database has an audit table, and every filesystem mutation writes a row to it. Admin CLI actions do not write audit rows yet.
- Trusted coordinator. The coordinator is trusted with all content. There is no end-to-end encryption between users.

See `docs/threat-model.md` for the full threat list and the non-goals.

## Development gates

```sh
cargo fmt --all -- --check
cargo clippy --offline --all-targets --all-features -- -D warnings
cargo test --offline --all-features
```

The live testnet test is ignored by default. Set `ZATBOARD_CLIENT_CONFIG` and `ZATBOARD_COORDINATOR_CONFIG` to two config files and run `cargo test --test live_auth -- --ignored` when you have funded wallets.

## Documentation

- `docs/plan.md`: scope, phases, effort, and risks.
- `docs/decisions.md`: D1 to D14.
- `docs/protocol.md`: envelope, body, commands, and paging.
- `docs/engineering.md`: comments, tests, and workflow rules.
- `docs/run-a-board.md`: install, operate, back up, upgrade, and recover.
- `docs/threat-model.md`: assets, actors, threats, and non-goals.
- `SECURITY.md`: disclosure process and supported versions.
- `CONTRIBUTING.md`: development setup and review rules.
- `CHANGELOG.md`: release history.

## License

MIT
