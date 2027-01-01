# Notes for agents and contributors

The `.sasplay` interactive music format: its schemas, a conformance kit, and the Rust crates that read (`runepact-reader`) and write (`runepact-writer`) songs. The crate `runepact` is the parser of the first draft; it does not open the songs of today.

Read [README.md](README.md) first: it says what exists today and what is planned. Do not use or document a planned API.

## Rules

- **No unsafe code.** Every crate forbids it.
- **The schema is the contract.** The songs of today are format version 3, [`v3/schema.json`](v3/schema.json). A change to a schema comes with songs or fixtures that pass and ones that must fail.
- **Fixtures are not edited to make a test pass.**
- **Say draft.** The format may still change. Do not mix up its three numbers: `proposalVersion` 2 and 3 are the songs of today, `contractVersion` `0.1.0-draft` is the first draft in `v1/`, and `protocolVersion` `1.0.0` is the open protocol in [docs/SPECIFICATION.md](docs/SPECIFICATION.md).
- **A change comes with the test that fails without it.**

## Before you push

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo test --workspace --locked --no-fail-fast
```

These are the commands of [the CI workflow](.github/workflows/ci.yml). `rust-toolchain.toml` pins the Rust version, and `rustup` installs it on first use.
