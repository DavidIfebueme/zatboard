# ZatBoard

A filesystem-style bulletin board and chat over Zcash shielded memos.

Status: v0.2 rewrite in progress. The 0.1.0 release does not work. The design, decisions, and phases are in `docs/plan.md`, `docs/decisions.md`, and `docs/protocol.md`.

## Coordinator

The coordinator owns a zingolib wallet and its data directory.

```
cargo run --bin zatboard-coordinator -- init --data-dir ./coordinator_data --indexer https://testnet.zec.rocks:443 --chain testnet
cargo run --bin zatboard-coordinator -- address
cargo run --bin zatboard-coordinator -- balance
cargo run --bin zatboard-coordinator -- sync
cargo run --bin zatboard-coordinator -- seed
cargo run --bin zatboard-coordinator -- transfer --to ADDRESS --zats 50000000
cargo run --bin zatboard-coordinator -- poll
cargo run --bin zatboard-coordinator -- invite create --ttl-days 7
cargo run --bin zatboard-coordinator -- invite revoke CODE
cargo run --bin zatboard-coordinator -- admin init --reply UA --name admin
```

`init` writes `coordinator.conf`, `coordinator_data/wallet.seed`, and the zingolib wallet file. The data directory is mode 0700 and the wallet, seed, and config files are mode 0600. Fund the printed address with testnet TAZ before running the coordinator. `address` and `seed` work offline. `balance`, `sync`, and `transfer` need the indexer. `transfer` sends TAZ from the coordinator wallet to another shielded address.

zingolib 8.0.0 prices sends at the pre-2009 ZIP 317 minimum of 10,000 zats, so 0.5 TAZ covers about 5,000 replies. A future zingolib release that adopts ZIP 2009 Revision 2 will cut that to 2,000 per reply.

`poll` runs one ingest cycle, records new memos in `coordinator_data/zatboard.db`, and processes envelopes. `invite create` prints a one-time code. A member registers with it, receives a challenge at their shielded address, authenticates, and gets a 30-day session token. `admin init` creates the admin, the root, and `/board`. Members can create and write under `/board`; private subtrees stay private. It rejects an indexer below lightwallet protocol 0.5.0.

Testnet faucets: Fauzec, Valar, and `npx zcash-faucet <address>`.

## Development

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

## License

MIT
