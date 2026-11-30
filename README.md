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
```

`init` writes `coordinator.conf`, `coordinator_data/wallet.seed`, and the zingolib wallet file. The data directory is mode 0700 and the wallet, seed, and config files are mode 0600. Fund the printed address with testnet TAZ before running the coordinator. `address` and `seed` work offline. `balance`, `sync`, and `transfer` need the indexer. `transfer` sends TAZ from the coordinator wallet to another shielded address.

Testnet faucets: Fauzec, Valar, and `npx zcash-faucet <address>`.

## Development

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

## License

MIT
