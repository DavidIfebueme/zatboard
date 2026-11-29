# ZatBoard

A filesystem-style bulletin board and chat over Zcash shielded memos.

Status: v0.2 rewrite in progress. The 0.1.0 release does not work. The design, decisions, and phases are in `docs/plan.md`, `docs/decisions.md`, and `docs/protocol.md`.

## Development

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
```

## License

MIT
