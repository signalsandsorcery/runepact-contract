# Notes for agents and contributors

The `.sasplay` interactive music format: the draft schema, fixtures, and the Rust parser and validator `runepact`.

Read [README.md](README.md) first: it says what exists today and what is planned. Do not use or document a planned API.

## Rules

- **No unsafe code.** Every crate forbids it.
- **The schema is the contract.** A change to `v1/schema.json` comes with fixtures that pass and fixtures that must fail.
- **Fixtures are not edited to make a test pass.**
- **Say draft.** The format is `0.1.0-draft`.
- **A change comes with the test that fails without it.**

## Before you push

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --locked --no-fail-fast
```

These are the commands of [the CI workflow](.github/workflows/ci.yml). `rust-toolchain.toml` pins the Rust version, and `rustup` installs it on first use.
