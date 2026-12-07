# Coding standards

Judgement calls the reviewer enforces. Mechanical rules live in CI (`cargo fmt`, clippy `pedantic` + `nursery` with `-D warnings`) and aren't repeated here.

- **Parsers carry edge-case tests.** Code that parses a file format (frontmatter, manifests, registry JSON, filenames) has tests for: CRLF line endings, an empty input, a missing section, a delimiter appearing inside a value or the body, and a key that is a prefix of another key.
- **Behaviour changes are named.** A PR that changes what a user or another module can observe lists each change with an old → new example in its body. The reviewer checks every reader of the changed format.
- **Glossary terms in names.** Types, functions and tests use the terms in `GLOSSARY.md` (JD ID, Intake, Evidence, Original), not their `_Avoid_` synonyms.
- **ADRs are respected.** A change that contradicts `docs/adr/` says so in the PR body and explains why.
- **Nothing switches off silently.** When a change disables a feature until later work lands, the code logs a warning saying what is off and why, and the PR body lists it. In `pasta-assistant`, which has no logger, that means a line on stderr plus a field in the command's JSON output. Items a batch skips are counted and listed, never dropped without trace.
- **Secrets never print.** A type holding an API key, token or password implements `Debug` by hand and redacts the secret; it never derives `Debug`.
- **Tests stay off real data.** Tests use temporary directories and fake or local adapters. They never read the user's config or data directory, and never reach a network service.
- **Replacements keep implicit duties.** When code replaces older code (a refactor, a new helper, an in-place clear instead of a delete), the PR checks what the old code did as a side effect, such as upgrading an on-disk schema, creating directories or ordering writes, and keeps or deliberately drops each one.
- **Reads stay read-only.** A query path never creates or writes files, directories or databases. Pasta runs on read-only NAS mounts, so open writable stores lazily, only on paths that write.
- **No new full scans.** A change that makes a hot path (search, MCP queries, sync) read the Parquet corpus more often than before says so in the PR body with a reason.
- **Fetchers get config from the registry.** A fetcher's constructor takes every setting it needs as arguments. Only `SourceRegistry::from_config` reads the loaded config. A fetcher never calls a global config loader, at construction or at fetch time, so tests that build the registry from a test config never touch the user's files.
- **External commands have a time limit.** Code that runs another program (a converter, `git`, `glab`) closes its stdin, reads its output without blocking, and kills it after a set time. If the program can't start at all, the run fails with an error instead of recording every input as failed.
- **File rewrites keep the file's identity.** Code that rewrites a user file through a temp file and rename resolves symlinks first, and keeps the original's permissions on the new file and any backup.
- **Generated scripts are run in tests.** Code that writes a shell script or command line for someone else to run has a test that runs it through `sh` with a recording fake binary and hostile names (quotes, `$(...)`, backticks, a leading `-`, glob characters), and checks each argument arrives as written.
- **Format changes keep a fixture.** Before changing code that writes an on-disk format, save a file written by the current code under the crate's `fixtures/` and add a test that the new code reads it. Where the files are immutable, also test that the new code rewrites it byte for byte.
- **A failed read is not an empty file.** Code that reads a file and later writes it back never turns a read error into an empty value (`unwrap_or_default`, `.ok()`, `if let Ok`). Only `NotFound` may mean "start empty"; any other error stops the write and is reported with the path.
- **Local test servers bypass proxies.** An HTTP client built in a test to talk to a local listener calls `.no_proxy()`, so the test passes whether or not `HTTP_PROXY` is set.
- **Secrets stay out of URLs.** Send API keys and tokens in headers, not query parameters. HTTP errors and logs print URLs.
