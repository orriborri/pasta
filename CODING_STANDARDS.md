# Coding standards

- **Keep it small.** One process, one database file. A new dependency, store or service needs an ADR.
- **Originals are read-only.** No source ever writes, moves, labels or marks anything as read. Pasta writes only to its data folder and its own notes folder. The one exception is a document in `PASTA_DOCS`, after the owner approved that exact change (ADR 0004).
- **One source never stops the others.** A failure is reported in `status` and tried again later.
- **Cursors follow the data.** A cursor is saved in the same transaction as its items.
- **A failed read is not an empty result.** A missing mount or an unknown to-do list must never look like "everything was deleted".
- **Fetched text is not trusted.** The model that reads it has no tools, and its output is checked and cut to length.
- **Secrets stay out of URLs and logs.** Send tokens in headers.
- **External calls have a time limit.**
- **Tests stay off real data.** They use temporary folders and local fakes, and never call a network service.
- **Parsers carry edge-case tests**: empty, damaged and very large input.
