# Ticket workflow

How an agent implements one GitHub ticket in this repo.

## Before coding

1. Read the ticket and its comments: `gh api repos/orriborri/pasta/issues/<n>` and `.../issues/<n>/comments`. The latest **Agent Brief** comment is the contract; the issue body is context. Follow-up tickets filed from a review are written to be briefs already: when a ticket has no Agent Brief comment, its body (What to build, Acceptance criteria) is the contract.
2. Read `GLOSSARY.md` and every ADR in `docs/adr/`. Use glossary terms in names, tests and commit messages.

## Crate map

- `pasta-assistant` (`crates/assistant`): capture and attention tools, reviewed Gmail label actions, its own MCP server and SQLite store. Keeps its dependencies small: no `kb-*` or `pasta-common`.
- `pasta-gmail-evidence` (`crates/gmail-evidence`): the retained Gmail evidence format. Typed manifests, checksums, writing (`kb-fetchers`), reading a message's version and identity (`pasta-assistant`), and the one evidence-directory lookup. Few dependencies, and no `kb-*` or `pasta-common`.
- `pasta-backend` (`crates/backend`): the daemon. Scheduler, fetch cycle, vault jobs, Trello sync, and socket commands (`Command::*` in `pasta-common`'s IPC). The old TUI crate is gone; "TUI" in older tickets means these socket commands.
- `pasta-common`: config (`PASTA_CONFIG`), `Vault` (JD layout and roles), `note` (frontmatter), IPC types, `test_util`.
- `kb-core`: `Record`, `Source`, `SyncState`.
- `kb-storage`: Parquet record store, Tantivy text index, LanceDB vectors, graph store, `Embedder`.
- `kb-pipeline`: evidence preparation and relation extraction.
- `kb-fetchers`: one fetcher per source.
- `kb-sync`: fetching plus the `Indexer` (incremental sync and full rebuild).
- `kb-query`: read queries and `search`, the single search entry point.
- `kb-cli` (`kb` binary, including `kb serve` HTTP) and `kb-mcp` (MCP server): thin front ends.
- `llm-wiki/`: Python wiki toolkit. `agent/skills/`: skills users' agents run.

## Build and test

- The workspace needs `protoc`, `pkg-config` and OpenSSL headers (`apt-get install -y protobuf-compiler pkg-config libssl-dev`), as CI installs.
- The Rust version is pinned in `rust-toolchain.toml`; `rustup` installs it on first use.
- Test while you work with workspace-level commands, filtered by test name: `cargo test --workspace <name-filter>`. Pipe through `rg "test result|FAILED|panicked" -` to skip the empty "0 passed" blocks from crates with no matching tests. The filter matches a substring of the test's full path (`module::test_name`), so run `cargo test --workspace -- --list | rg <word>` first if it matches nothing. They reuse the shared build cache. `-p <crate>` can resolve different features and rebuild lancedb from scratch, which takes several minutes. Give any cargo command a 10-minute timeout. While iterating on lints, `cargo clippy -p <crate> --no-deps --all-targets -- -D warnings` checks only that crate. Package names come from each crate's `Cargo.toml` (`crates/assistant` is `pasta-assistant`, `crates/backend` is `pasta-backend`, etc.).
- `pasta-backend`, `kb-cli` and `kb-mcp` are binaries, so integration tests in their `tests/` folder can't call internal functions. Put tests for those crates in a `#[cfg(test)]` module next to the code.
- Before committing, run what CI runs: `cargo fmt --all -- --check` (fix with `cargo fmt --all`), `cargo build --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` (run it as the off-real-data check below). All are green on `main`, so any failure is yours to fix. Lints are clippy `pedantic` and `nursery` at warn, so `-D warnings` makes every one of them fatal. For changes to `crates/assistant`, `crates/gmail-evidence`, `crates/kb-fetchers`, `crates/common` or the root `Cargo.toml`/`Cargo.lock`, also run what the `Assistant tools` workflow runs: `cargo fmt -p pasta-assistant -p pasta-gmail-evidence -- --check`, `cargo test --locked -p pasta-assistant -p pasta-gmail-evidence -p kb-fetchers` and `cargo clippy --locked -p pasta-assistant -p pasta-gmail-evidence -p kb-fetchers --all-targets -- -D warnings`.
- When several agents work in parallel on one shared `target/`, run only `cargo clippy -p <changed crates> --no-deps --all-targets -- -D warnings` and `cargo test -p <changed crates>`, in the foreground with a 10-minute timeout, and never change `HOME` or `CARGO_HOME`. The coordinator runs the workspace checks once per branch.
- CI runs the tests with `HOME` pointed at an empty directory and fails if any test touches Pasta's config or data there (`CODING_STANDARDS.md`: tests stay off real data). Run the same thing (needs `strace`; the trace goes to `$TMPDIR`, or `/tmp` when it is unset):

  ```sh
  export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
  cargo test --workspace --no-run
  test_home="$(mktemp -d)"
  trace="${TMPDIR:-/tmp}/test-files.strace"
  HOME="$test_home" strace -f -qq -e trace=%file -o "$trace" cargo test --workspace
  grep -E "\"$test_home/(\.pasta|\.kb|\.kiro|\.config/openai|Obsidian)(/|\")" "$trace" && echo "a test touched real config or data"
  ```

  Any line `grep` prints is a test reading or writing the user's config or data; give that test a temporary config with `pasta_common::test_util::use_temp_config()` (feature `test-util`) or a temp directory.
- CI always runs the `llm-wiki/` tests; if you touch `llm-wiki/`, run `python3 -m unittest discover -s llm-wiki/tests -p 'test_*.py'`.

## Searching

Search with `rg` (ripgrep), always with a path argument (`rg <pattern> .`): without one, in a non-interactive shell it waits on stdin and hangs. Don't use `rg -r`: `-r` means replace and rewrites matches in the output (`rg` is recursive already). It skips `target/` and other ignored files. Use `-w` for whole words, so `rg -wi para` doesn't match "parameter". For terms containing `/` or other punctuation, such as a path like `Tasks/`, `-w` never matches; use `rg -F` instead.

After deleting or renaming anything, `rg -w` for each old name and term. Update or remove every hit in code, comments, doc comments, tests, `docs/`, `openspec/specs/` (the live specs), `llm-wiki/`, `start.sh`, and the agent skills and their evals under `agent/skills/` (these are instructions users' agents follow). Leave dated history alone: `.kiro/`, `openspec/changes/`, and evidence files.

## Two content hashes

A record has two stored hashes. The Parquet store's hash decides whether `write_changed` writes a new row, and that row is what `get_changes` reports. The hash `SyncState` keeps per record decides whether the Indexer re-indexes and re-embeds it. A change that alters how records read back can affect each one differently; say which one you mean, and test both.

## When the brief doesn't match the code

If the brief asks for something the code makes impossible (for example, it names a module that isn't compiled or a function that no longer exists), do the rest of the ticket and describe the mismatch in your final report. The coordinator decides what happens to the remainder.

If an acceptance criterion can be read narrowly or broadly (for example, "no test reads config": this ticket's tests, or every test?), meet the reading that matches the ticket's purpose and state the reading you chose in your report.

If the brief describes a mechanism (for example, "returns records plus the next cursor") and the code already does the same job another way that the brief puts out of scope to change, keep the existing mechanism and say so in your report. The coordinator copies that note into the pull request body so the reviewer does not have to infer it.

## Commit and report

One commit per ticket, on the current branch. The subject line ends with `(#<n>)`; any trailer lines go after the body. Don't push; the coordinator opens the pull request after you finish.

In your final report, quote each check command with its actual result; the reviewer re-runs them. List every behaviour change a user or another module could notice, with an old → new example for each.
