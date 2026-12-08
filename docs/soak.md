# Testnet soak

`scripts/soak.sh` runs a ZatBoard coordinator and a client workload against the public testnet for a set number of hours. It logs every command and poll cycle to a TSV file and prints a summary on exit.

The harness is a how-to. It assumes the board already exists, the client is joined, and both wallets hold testnet funds.

## Prerequisites

- A coordinator wallet with enough funds for replies, challenges, and token messages. The balance floor defaults to 5,000,000 zats.
- A client wallet with enough funds for its own commands. Each command is a shielded send.
- A reachable lightwalletd or Zaino indexer.
- The `zatboard` and `zatboard-coordinator` binaries on `PATH`, or absolute paths in the environment below.
- A coordinator config file.
- A client home directory with `client.conf` and a joined board.

Create the coordinator:

```sh
zatboard-coordinator init --data-dir /srv/zatboard/coordinator --indexer https://testnet.zec.rocks:443 --chain testnet --config /srv/zatboard/coordinator.conf
zatboard-coordinator address --config /srv/zatboard/coordinator.conf
```

Fund the printed address, then issue an invite:

```sh
zatboard-coordinator invite create --config /srv/zatboard/coordinator.conf
```

Create and join the client:

```sh
export ZATBOARD_HOME=/srv/zatboard-client
zatboard init --indexer https://testnet.zec.rocks:443 --chain testnet
zatboard join --board demo --address <coordinator-address> --invite <invite-code> --name soak-client
zatboard login --board demo
```

Fund the client address that `zatboard init` prints. Confirm both sides:

```sh
zatboard-coordinator balance --config /srv/zatboard/coordinator.conf
zatboard status --board demo
```

## Validate before a long run

`--dry-run` checks the environment, the config keys, the binaries, and the board name. It touches no network.

```sh
export ZATBOARD_COORDINATOR_CONFIG=/srv/zatboard/coordinator.conf
export ZATBOARD_CLIENT_CONFIG=/srv/zatboard-client/client.conf
export SOAK_BOARD=demo
scripts/soak.sh --dry-run
```

A valid plan ends with `status=dry-run-ok`. A missing value exits 2 and names the value.

## Run a 24-hour demo

```sh
SOAK_HOURS=24 SOAK_LOG=/srv/zatboard/soak-demo.log scripts/soak.sh
```

The demo runs 48 client iterations at the default 30-minute interval.

## Run the 72-hour v1.0 soak

Run it inside tmux or systemd so the process outlives the shell. Keep the log on persistent disk.

```sh
SOAK_HOURS=72 SOAK_LOG=/srv/zatboard/soak-v1.log scripts/soak.sh
```

The default cadence is one poll every 30 seconds, one client iteration every 30 minutes, and a coordinator restart every 12 hours.

## Environment

| Variable | Default | Meaning |
| --- | --- | --- |
| `ZATBOARD_COORDINATOR_CONFIG` | required | Coordinator config file |
| `ZATBOARD_CLIENT_CONFIG` | required | Path to `client.conf`; the harness sets `ZATBOARD_HOME` to its directory |
| `SOAK_BOARD` | required | Joined board name |
| `ZATBOARD_COORDINATOR_BIN` | `zatboard-coordinator` | Coordinator binary |
| `ZATBOARD_BIN` | `zatboard` | Client binary |
| `SOAK_HOURS` | `72` | Run length, decimals allowed |
| `SOAK_POLL_SECONDS` | `30` | Seconds between poll cycles |
| `SOAK_ITERATION_SECONDS` | `1800` | Seconds between client workloads |
| `SOAK_RESTART_HOURS` | `12` | Scheduled coordinator restart, `0` disables |
| `SOAK_LOG` | `soak.log` | TSV log path |
| `SOAK_COMMAND_TIMEOUT` | `600` | Per-command timeout in seconds |
| `SOAK_CRASH_DELAY` | `10` | Seconds before restarting a dead coordinator loop |

## What the harness exercises

Each client iteration logs in and then creates one note, one chat line, and reads the folder back. Every iteration writes to the same folder under `/board/soak-<run>`.

| Path | What it proves |
| --- | --- |
| Coordinator poll loop | Ingest, cursor continuity, and inbound dedupe survive a long run |
| Outbox flush | Replies are queued, sent, and retried without loss |
| `login` every iteration | Expired sessions recover through the normal login path |
| `mkdir`, `write`, `cat` | Node creation, ACL checks, and content round trip |
| `chat`, `history` | Chat storage and history paging |
| `ls` | Directory listing and paging |
| Scheduled restart | The cursor, store, and sessions survive a coordinator restart |
| Balance records | Fees are tracked and the balance floor is visible |

The harness does not inject reorgs, spam, or low-balance states. Test those separately with the unit and live tests.

## Log format

`SOAK_LOG` is tab-separated with six columns:

```text
timestamp  event  run  iteration  status  detail
```

- `timestamp` is Unix seconds.
- `event` is `run`, `balance`, `poll`, `coordinator`, `login`, `mkdir`, `write`, `chat`, `history`, `ls`, `cat`, or `restart_check`.
- `run` is the run id, also used in the folder name.
- `iteration` is the client iteration number, or `-`.
- `status` is `ok`, `fail`, or `retry`. A `poll retry` means the outbox held a page after a send failure. The next poll retries it.
- `detail` is free text with tabs and newlines replaced by spaces.

The raw coordinator output goes to `SOAK_LOG.raw`. The current poll output goes to `SOAK_LOG.poll`.

Read the failures:

```sh
awk -F '\t' '$5 != "ok"' soak.log
```

Count events by type:

```sh
awk -F '\t' '{ print $2, $5 }' soak.log | sort | uniq -c
```

## Acceptance criteria

A run passes when the summary ends with `result=pass` and all of these hold:

- `failures=0`, `crashes=0`, `poll_errors=0`.
- Every `write` note is readable with `cat` after the next restart.
- The folder listing grows by one note per iteration.
- History returns the chat lines in order.
- Each outgoing wallet transaction has a `spends` row, and the wallet fee sum matches `sum(coalesce(fee_actual_zat, fee_est_zat))` in `spends` for the run window. Balance deltas are noisy because change and incoming notes move the balance, so compare fees tx to tx. Run one more `poll` after the workload stops so the last batch's actual fee is reconciled before you compare.
- No duplicate notes or chat lines appear for one iteration.

`poll_retries` may be greater than zero. A retry that later succeeds is the outbox working, not a failure.

Capture these for the release:

- `soak.log` and `soak.log.raw`.
- The printed summary.
- The git commit and binary checksums.
- The start and end balances for both wallets.
- The start and end timestamps.
- The host, indexer, and chain.

## Cleanup

Stop the harness with Ctrl-C or `systemctl stop`. The exit trap records the end balances and prints the summary.

Preserve the log before deleting anything:

```sh
cp soak.log soak.log.raw /srv/zatboard/archive/
```

Remove the run folder as an admin when it is no longer useful:

```sh
zatboard rm --board demo --path /board/soak-<run>
```

Leave the wallets funded if the next run uses the same board.

## Batch reply smoke

Date: 2026-12-03. Network: testnet, indexer `https://testnet.zec.rocks:443`.

A two-output zero-value batch with distinct memos from the funded client wallet:

```text
txid    487ed8974ac8485bcfc812c46038669b77fc7115060316a654890488ecd0521e
height  4691257
fee_zat 15000
memos   batch-memo-a (self), batch-memo-b (coordinator)
```

The sender wallet shows both outgoing memos. The coordinator wallet received `batch-memo-b` at height 4691257. One transaction carried both memos. The fee matches the ZIP 317 formula for three actions at 5,000 zats each.
