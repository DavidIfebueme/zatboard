# Running a board

This guide takes a new operator from source to a running testnet board. It covers the coordinator. Member CLI commands appear where they matter.

## Before you start

You need:

- A Linux host with 2 vCPU, 4 GB of RAM, and 40 GB of disk for the light profile.
- Rust 1.98.1, or a release binary built with it.
- `sqlite3` for the backup and health checks.
- A testnet wallet address you control for the admin. This is a separate wallet from the board wallet.
- A way to receive testnet TAZ from a faucet.
- An indexer. Use a public endpoint, or self-host Zebra 7.

The light profile runs zingolib and talks to a public indexer. A self-hosted Zebra 7 needs 4 cores, 16 GB of RAM, and 10 to 30 GB of testnet disk. Mainnet Zebra needs about 300 GB.

## Install a release

Download `zatboard-coordinator-v0.3.0-linux-x86_64.tar.gz` and its `.sha256` from https://github.com/DavidIfebueme/zatboard/releases/tag/v0.3.0. Check the checksum and install the binary.

```sh
sha256sum --check zatboard-coordinator-v0.3.0-linux-x86_64.tar.gz.sha256
tar -xzf zatboard-coordinator-v0.3.0-linux-x86_64.tar.gz
sudo install -m 0755 zatboard-coordinator /usr/local/bin/zatboard-coordinator
```

The Docker section below runs the published image without a source checkout.

## Install from source

```sh
git clone https://github.com/DavidIfebueme/zatboard
cd zatboard
cargo build --release --locked
```

For a system service, create a dedicated user and install the coordinator:

```sh
sudo useradd --system --home-dir /var/lib/zatboard --shell /usr/sbin/nologin zatboard
sudo install -d -o zatboard -g zatboard -m 0700 /var/lib/zatboard
sudo install -d -o zatboard -g zatboard -m 0700 /etc/zatboard
sudo install -m 0755 target/release/zatboard-coordinator /usr/local/bin/zatboard-coordinator
```

`cargo install --path . --locked` also works from the checkout. `cargo install zatboard --version 0.3.0 --locked` works after the release tag publishes the crate. The 0.1.0 crate does not work.

## Initialize the coordinator

Run `init` as the service user so the wallet, seed, and config belong to that user.

```sh
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator init \
  --data-dir /var/lib/zatboard \
  --config /etc/zatboard/coordinator.conf \
  --indexer https://testnet.zec.rocks:443 \
  --chain testnet
```

`init` writes:

- `/var/lib/zatboard/` with mode 0700.
- The zingolib wallet file.
- `/var/lib/zatboard/wallet.seed` with mode 0600.
- `/etc/zatboard/coordinator.conf` with mode 0600.

It prints `board_address`, `data_dir`, and `config`. The board address is the coordinator's unified address. It is the board identity. If the wallet is recreated, the address changes and every invite must be reissued.

`init` refuses to overwrite an existing config.

## Fund the wallet

Print the board address and send testnet TAZ to it.

```sh
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator address --config /etc/zatboard/coordinator.conf
```

Faucet options include Fauzec, Valar, and the terminal faucet:

```sh
npx zcash-faucet utest1...
```

After the faucet transaction confirms, sync and check the balance:

```sh
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator balance --config /etc/zatboard/coordinator.conf
```

The output is `shielded_balance_zat=N`. Fund at least 0.5 TAZ for a small board. At 10,000 zats per reply, that covers about 5,000 replies.

## Choose an indexer

The coordinator does not run a node. It reads the chain through an indexer that speaks the lightwalletd gRPC protocol. The server must report protocol 0.5.0 or later.

### Public indexer

Set `indexer` in `coordinator.conf` to the gRPC endpoint:

```text
indexer=https://testnet.zec.rocks:443
```

Public endpoints can rate-limit or go down. Keep a second URL ready. Changing the indexer does not change the wallet or the board.

### Zebra 7 with its gRPC server

Zebra 7 includes a lightwalletd-compatible gRPC server. This example is for a bare-metal Zebra install. The compose profile uses the image's own cache directory. Set `rpc.lightwalletd_listen_addr` in `zebrad.toml`:

```toml
[network]
network = "Testnet"

[state]
cache_dir = "/var/lib/zebra"

[rpc]
listen_addr = "0.0.0.0:8232"
lightwalletd_listen_addr = "0.0.0.0:9067"
```

Start Zebra:

```sh
zebrad -c /etc/zebra/zebrad.toml start
```

Point the coordinator at the gRPC address:

```text
indexer=http://127.0.0.1:9067
```

Zebra's local listener speaks plain HTTP/2 by default. Use `https` only when a TLS proxy sits in front and the certificate matches the host name.

Zebra must finish its initial sync before the coordinator can use it. On testnet this is much faster than mainnet.

### Zebra plus lightwalletd

Run Zebra 7 and lightwalletd 0.6.1 or later. Configure lightwalletd with Zebra's JSON-RPC endpoint and its own gRPC bind address, then point the coordinator at lightwalletd's gRPC address. Zaino 0.11.0 or later works the same way.

### Docker

The published image runs without the repository. Create a data directory and a config directory, then initialize and start the coordinator:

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

The repository also includes a compose file with two profiles. The public profile uses a public indexer. The self-hosted profile starts Zebra 7 and a coordinator that talks to it.

Create separate config and data directories for each profile:

```sh
mkdir -p config-public data-public config-zebra data-zebra
```

Do not copy `coordinator.conf.example` into place before `init`. `init` refuses to overwrite an existing config. It creates the config with the data directory, indexer, and chain you pass on the command line. Edit the limits in the generated file afterwards.

Export your user and group so the container writes files you own:

```sh
export ZATBOARD_UID=$(id -u)
export ZATBOARD_GID=$(id -g)
```

Initialize through compose before the first start. The `run` command overrides the service command:

```sh
docker compose --profile public-indexer run --rm --entrypoint zatboard-coordinator coordinator \
  init --data-dir /var/lib/zatboard \
  --config /etc/zatboard/coordinator.conf \
  --indexer https://testnet.zec.rocks:443 \
  --chain testnet
```

For the self-hosted profile, start Zebra first and wait until it reports a chain tip. The initial testnet sync can take a while.

```sh
docker compose --profile self-hosted up -d zebra
docker compose logs -f zebra
```

Then initialize against the Zebra gRPC address:

```sh
docker compose --profile self-hosted run --rm --entrypoint zatboard-coordinator coordinator-zebra \
  init --data-dir /var/lib/zatboard \
  --config /etc/zatboard/coordinator.conf \
  --indexer http://zebra:9067 \
  --chain testnet
```

If you do not want to wait for Zebra, initialize against the public indexer and then change `indexer` in `config-zebra/coordinator.conf` to `http://zebra:9067` before the first `poll`.

Start the profile:

```sh
docker compose --profile public-indexer up -d
```

or:

```sh
docker compose --profile self-hosted up -d
```

The compose file mounts `config-public` or `config-zebra` at `/etc/zatboard` and the matching host data directory at `/var/lib/zatboard`. The coordinator service loops `poll` every 30 seconds and restarts unless stopped.

## Create the admin

`admin init` marks a reply address as an active admin and creates the root and `/board` nodes. The reply address belongs to the human admin, not to the coordinator wallet.

```sh
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator admin init \
  --reply utest1... \
  --name admin \
  --config /etc/zatboard/coordinator.conf
```

The admin logs in later with the same challenge flow as any member. The reply wallet must stay under the admin's control.

## Issue an invite

```sh
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator invite create \
  --ttl-days 7 \
  --config /etc/zatboard/coordinator.conf
```

The output is `invite=CODE`. Send the code and the board address to the new member out of band. The invite is single-use and stored only as a hash. `invite revoke CODE` cancels an unused code.

`invite list` shows each invite's creation time, expiry, and state. It never prints a code, because the database stores only the hash. `user list` shows each user's id, name, admin flag, and status. `user ban ID|NAME` sets the ban, revokes every session for that user, and `user unban ID|NAME` clears the ban. A banned user must log in again after an unban, and existing sessions stay revoked.

## Run the coordinator

`poll` runs one ingest cycle. It syncs the wallet, reads memos at or above the cursor, waits for finality, claims new memos, handles them, and marks them processed. It is not a daemon.

### Manual loop

For a first run or a debugging session:

```sh
while true; do
  zatboard-coordinator poll --config /etc/zatboard/coordinator.conf
  sleep 30
done
```

A 30 second interval is a reasonable default. The chain produces a block every 25 seconds.

### systemd

The repository ships a hardened unit and a timer.

```sh
sudo install -m 0644 systemd/zatboard-coordinator.service /etc/systemd/system/
sudo install -m 0644 systemd/zatboard-coordinator.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now zatboard-coordinator.timer
```

The unit runs as the `zatboard` user, reads `/etc/zatboard/coordinator.conf`, writes only to `/var/lib/zatboard`, and has `ProtectSystem=strict`, `NoNewPrivileges=true`, and `PrivateTmp=true`.

Check it:

```sh
systemctl status zatboard-coordinator.timer
systemctl list-timers zatboard-coordinator.timer
journalctl -u zatboard-coordinator.service -n 100 --no-pager
```

### Docker

The compose coordinator service runs this loop:

```sh
while true; do zatboard-coordinator poll --config /etc/zatboard/coordinator.conf; sleep 30; done
```

Logs go to the container log:

```sh
docker compose logs -f coordinator
```

## Logs

The coordinator writes to stdout and stderr. There is no structured log format and no HTTP health endpoint in this tree. The plan adds both before mainnet.

- A processed memo prints `txid=<txid> height=<height>`.
- A handler error prints `txid=<txid> handler error: <message>`.
- A transport or store error exits `poll` with a non-zero status and prints the error.

Under systemd, the timer starts a new service run 30 seconds after the previous run finishes. Use `journalctl -u zatboard-coordinator.service` to read the output.

## Health

There is no `/health` endpoint yet. Use these checks:

```sh
zatboard-coordinator doctor --config /etc/zatboard/coordinator.conf
zatboard-coordinator address --config /etc/zatboard/coordinator.conf
zatboard-coordinator balance --config /etc/zatboard/coordinator.conf
systemctl status zatboard-coordinator.timer
```

`doctor` loads the config, opens the wallet, syncs, prints the indexer protocol version, the synced height, and the shielded balance, then runs a SQLite integrity check. It exits non-zero when a check fails. `address` opens the wallet offline. It proves the data directory and wallet file are readable. `balance` needs the indexer and proves sync works. A balance that stops changing while the chain moves means the indexer is stale or down.

Check the database is not stuck:

```sh
sqlite3 /var/lib/zatboard/zatboard.db \
  "SELECT height, hex(block_hash) FROM cursor;"
```

The cursor height should advance as blocks confirm. If it does not, read the poll error.

## Back up

Back up four things:

1. The zingolib wallet file.
2. `wallet.seed`.
3. `zatboard.db`.
4. `coordinator.conf`.

The seed is the important one. The database holds users, invites, sessions, and the cursor. Rebuilding it by rescanning the chain is slow and loses session state. Back up both.

Stop the poll loop before copying. SQLite runs in WAL mode, so a plain copy while a writer runs can be inconsistent.

```sh
sudo systemctl stop zatboard-coordinator.timer
sudo systemctl stop zatboard-coordinator.service
sudo install -d -o zatboard -g zatboard -m 0700 /var/backups/zatboard
sudo -u zatboard sqlite3 /var/lib/zatboard/zatboard.db \
  ".backup '/var/backups/zatboard/zatboard.db'"
sudo tar -C /var/lib -czf /var/backups/zatboard/data.tar.gz zatboard
sudo cp /etc/zatboard/coordinator.conf /var/backups/zatboard/
sudo systemctl start zatboard-coordinator.timer
```

The tar is the restore source. The `.backup` file is a second, SQLite-consistent copy of the database.

If `sqlite3` is not installed, copy the whole data directory after the timer is stopped, including any `zatboard.db-wal` and `zatboard.db-shm` files. A stopped copy is safe.

Encrypt the backup at rest and keep it off the host. Never commit a seed, token, wallet file, or config that contains a secret.

Restore:

```sh
sudo systemctl stop zatboard-coordinator.timer
sudo systemctl stop zatboard-coordinator.service
sudo tar -C /var/lib -xzf /var/backups/zatboard/data.tar.gz
sudo cp /var/backups/zatboard/coordinator.conf /etc/zatboard/coordinator.conf
sudo chown -R zatboard:zatboard /var/lib/zatboard /etc/zatboard
sudo chmod 0700 /var/lib/zatboard /etc/zatboard
sudo chmod 0600 /var/lib/zatboard/wallet.seed /etc/zatboard/coordinator.conf
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator address --config /etc/zatboard/coordinator.conf
sudo systemctl start zatboard-coordinator.timer
```

The restored address must match the address in the board card. If it does not, the wrong wallet or seed was restored.

## Upgrade

1. Stop the timer or the compose service.
2. Make a backup.
3. Build or download the new coordinator binary.
4. Install it over the old one.
5. Run `sync` and one `poll` by hand.
6. Start the timer or service.
7. Watch the first few poll cycles.

```sh
sudo systemctl stop zatboard-coordinator.timer
sudo systemctl stop zatboard-coordinator.service
cargo build --release --locked
sudo install -m 0755 target/release/zatboard-coordinator /usr/local/bin/zatboard-coordinator
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator sync --config /etc/zatboard/coordinator.conf
sudo -u zatboard env HOME=/var/lib/zatboard \
  zatboard-coordinator poll --config /etc/zatboard/coordinator.conf
sudo systemctl start zatboard-coordinator.timer
```

Database migrations run on first open. Back up before an upgrade for that reason.

Do not change the version by hand. The release pull request owns the version.

## Runbook

### Reorg

The coordinator persists the cursor height and block hash. Every poll checks that the stored hash still matches the chain. A mismatch means a reorg.

On a mismatch, the coordinator resets the cursor to `height - rescan_depth`, reads that block hash, and re-reads memos from there. Defaults are 1 confirmation and 20 blocks of rescan on testnet, and 6 and 6 on mainnet.

Commands are idempotent by request id and by `(txid, memo_key)`, so re-reading a memo does not re-apply it. A duplicate delivery is ignored.

What the operator does:

- For a shallow reorg, nothing. The next poll resets the cursor and rescans.
- Check `balance` and one known file after the next poll.
- If reorgs repeat, raise `finality_depth` and `rescan_depth` in `coordinator.conf` and restart the timer.
- If a write disappears after it was applied, reconcile from the audit table and ask the member to repeat the write. Do not edit the database while `poll` runs.

This tree does not print a separate reorg line. The reset is silent, so the cursor height is the signal.

### Low balance

The coordinator pays every reply, challenge, and token message. When the balance runs out, sends fail and members stop getting replies.

Symptoms:

- `poll` exits with a send error.
- Members report timeouts.
- `balance` returns a number near zero.

Response:

```sh
zatboard-coordinator balance --config /etc/zatboard/coordinator.conf
```

Send more TAZ to the board address. On testnet, 0.1 to 0.5 TAZ is plenty for a small board. On mainnet, size the balance against 10,000 zats per reply and the number of replies you expect per month.

This tree has an automatic balance floor and a monthly fee ceiling. It records every send in the spends ledger. The estimate is recorded at send time and the actual fee is filled from the wallet on the next `poll`.

### Indexer outage

`poll` fails and the timer retries on its next tick. No state is lost because the cursor is durable.

1. Check whether the indexer is reachable.
2. Change `indexer` in `coordinator.conf` to a working endpoint.
3. Run `sync`.
4. Run `poll`.
5. Restart the timer.

A new indexer may be behind. Wait for it to reach the cursor height before expecting new memos. The cursor is by height and block hash, so a switch does not skip work.

### Lost session

A member who loses the session file or lets the token expire runs:

```sh
zatboard login --board <name>
```

The CLI sends an auth request with the member's reply address. The coordinator issues a fresh challenge to that address. The member returns it and gets a new 30 day token. Existing sessions stay valid until they expire or are revoked.

If the member lost the reply wallet, the address cannot answer the challenge. The admin has to issue a new invite for a new address and run `user ban ID|NAME` on the old identity. Do not edit the database by hand while the coordinator runs.

### Lost coordinator wallet

If the wallet file is lost but `wallet.seed` survives, restore the seed with zingolib's recovery flow. If both are lost, the board address is gone. Reissue every invite. On testnet this is acceptable. On mainnet the seed must be backed up before the board opens.

### Config errors

`coordinator.conf` is key=value, not TOML. The loader rejects an unknown key, a duplicate key, an empty value, a zero value, and a malformed line. It does not accept comments.

Use `coordinator.conf.example` as the starting point and keep every key on its own line:

```text
data_dir=/var/lib/zatboard
indexer=https://testnet.zec.rocks:443
chain=testnet
finality_depth=1
rescan_depth=20
daily_challenge_limit=100
hourly_command_limit=60
failed_attempt_limit=3
lockout_seconds=3600
balance_floor_zat=5000000
max_monthly_fee_zat=0
outbox_batch_size=16
compression_enabled=false
```

`compression_enabled` turns on response compression for sessions that advertise DEFLATE support. The default is false. A client sends the capability after login, and the coordinator stores it on the session. When the switch is off, every reply stays raw. Turn it on only after measuring the multi-page fraction and fee per reply with the fee ledger.

`outbox_batch_size` sets how many reply pages one transaction carries. The default is 16. Set it to 1 to disable batching.

`max_monthly_fee_zat` caps the fees the coordinator records in a UTC month. The default is 0, which disables the ceiling. When a batch would push the month past the cap, `poll` stops with `monthly fee ceiling reached` and leaves the pages queued. At 80 percent of the cap the coordinator prints one alert per month. Raise the cap or top up the wallet to clear a block. Set the cap above one batch estimate. A 16-page batch estimates about 95,000 zats, so a lower cap blocks every flush. The alert is evaluated on outbox flushes, not on direct challenge or error sends. A config file written by this version does not load in a 0.3.0 binary, because the parser rejects unknown keys.

A relative `data_dir` resolves against the directory that holds the config file. Use an absolute path for a service.

## Troubleshooting

### Fee breakdown

Every broadcast is one `spends` row. `fee_actual_zat` is filled from the wallet on the next `poll` once the transaction is visible, and `fee_est_zat` stands in until then. A page fee is an attribution, not a charge to the recipient. When zingolib splits a batch into more than one transaction, each txid gets a row and the pages and estimate sit on the first row, so the pre-reconciliation total is not doubled.

```sh
sqlite3 /var/lib/zatboard/zatboard.db <<'SQL'
SELECT reason,
       count(*) AS txns,
       sum(pages) AS pages,
       sum(coalesce(fee_actual_zat, fee_est_zat)) AS zat
FROM spends
GROUP BY reason;
SQL
```

Join the outbox to the ledger for fee per reply:

```sh
sqlite3 /var/lib/zatboard/zatboard.db <<'SQL'
SELECT o.user_id, o.request_id, count(*) AS pages, s.txid,
       coalesce(s.fee_actual_zat, s.fee_est_zat) AS fee_zat
FROM outbox o
JOIN spends s ON s.txid = o.txid
GROUP BY o.user_id, o.request_id, s.txid;
SQL
```

### Dead reply pages

`doctor` fails when the outbox has dead pages. A dead page is a reply the coordinator could not send after five validation failures. The client can revive it by requesting the page again. To set one aside without a client request, mark it sent:

```sh
sqlite3 /var/lib/zatboard/zatboard.db \
  "UPDATE outbox SET status = 'sent', sent_at = strftime('%s','now'), dead_at = NULL WHERE id = <id>;"
```

To drop it instead, run `DELETE FROM outbox WHERE id = <id>;`. Stop the poll loop before editing the database by hand.



| Symptom | Likely cause | Check |
| --- | --- | --- |
| `indexer reports lightwallet protocol ...` | Server is older than 0.5.0 | Upgrade the indexer or use another |
| `failed to read config` | Wrong path or permissions | `ls -l /etc/zatboard/coordinator.conf` |
| `unknown key` | Typo or TOML syntax | Compare with `coordinator.conf.example` |
| `missing --to` | Transfer called without a recipient | `transfer --to ADDRESS --zats N [--yes]` |
| `invalid recipient` | Transparent or TEX address | Use a shielded UA |
| Members time out | Balance empty or indexer down | `balance`, then indexer |
| Cursor does not move | Poll failing or no confirmations | `journalctl`, `balance` |
| Address changed after restore | Wrong seed or wallet | Compare with the board card |
