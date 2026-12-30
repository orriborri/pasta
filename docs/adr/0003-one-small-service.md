# Pasta is one small TypeScript service with one SQLite file

Pasta had grown to 13 Rust crates and about 34,000 lines. The same data was kept in Parquet, LanceDB, Tantivy, a graph database and SQLite, and Slack and Linear depended on helper programs that were not in the repository. It could not be set up from a clone. It is now one TypeScript process that fetches, lets Haiku read each new item once, stores everything in one SQLite file, and serves MCP.

Haiku's summary, names and search words replace the hand-written extraction, the embeddings and the graph database. Full-text search over them is enough at this size, because the client asking is itself a model that can try other words.

The graph lives in Markdown: each item becomes a note in one folder of the vault, linked by the names Haiku finds. Obsidian draws it, and MCP answers graph questions from the same links in SQLite. No graph database is needed. Names with several items also get a page, rewritten from its items each time instead of patched, so mistakes don't build up.

## Considered Options

- **Trim the Rust code**: rejected because little would have remained after the pipeline, the search stack and the Slack and Linear fetchers were replaced.
- **Rust fetchers with a TypeScript agent**: rejected because two languages and two builds bring back the complexity.
- **Keep embeddings**: left out until full-text search is shown to miss things. _Changed by [ADR 0004](0004-embeddings-beside-word-search.md): they are back as an option._

## Consequences

- ADR 0001 still holds: files stay under their JD ID folders and Pasta never moves them. Proposing JD IDs, Gmail labels and the wiki's patch protocol are gone.
- ADR 0002 still holds for the originals. The migration scripts are gone; use the last Rust version in the git history if the migration is not finished.
- Old `~/.kb` data is not imported. The sources are read again.
- New text is sent to the Anthropic API. The model sits behind the AI SDK, so a local one can replace it.
