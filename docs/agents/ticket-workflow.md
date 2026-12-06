# Ticket workflow

How an agent implements one GitHub ticket in this repo.

## Before coding

1. Read the ticket and its comments: `gh api repos/orriborri/pasta/issues/<n>` and `.../issues/<n>/comments`. The latest **Agent Brief** comment is the contract; the issue body is context.
2. Read `GLOSSARY.md` and every ADR in `docs/adr/`. Use glossary terms in names, tests and commit messages.

## Build and test

- The workspace needs `protoc`, `pkg-config` and OpenSSL headers (`apt-get install -y protobuf-compiler pkg-config libssl-dev`), as CI installs.
- Test one crate while you work: `cargo test -p <crate>`. Package names come from each crate's `Cargo.toml` (`crates/assistant` is `pasta-assistant`, `crates/backend` is `pasta-backend`, etc.).
- Before committing, run what CI runs: `cargo build --workspace`, `cargo clippy --workspace -- -D warnings`, and `cargo test --workspace`. Lints are clippy `pedantic` and `nursery` at warn, so `-D warnings` makes every one of them fatal. For changes to `crates/assistant`, `crates/kb-fetchers`, `crates/common` or the root `Cargo.toml`/`Cargo.lock`, also run what the `Assistant tools` workflow runs: `cargo fmt -p pasta-assistant -- --check`, `cargo test --locked -p pasta-assistant -p kb-fetchers` and `cargo clippy --locked -p pasta-assistant -p kb-fetchers --all-targets -- -D warnings`.
- CI always runs the `llm-wiki/` tests; if you touch `llm-wiki/`, run `python3 -m unittest discover -s llm-wiki/tests -p 'test_*.py'`.

## Commit

One commit per ticket, on the current branch, with a message that ends with `(#<n>)`. Don't push; the coordinator pushes after review.
