# Pasta changes the owner's documents only after approval

Documents go out of date while the news about them arrives in chats, issues and mails. Pasta compares its new items with the Markdown files in `PASTA_DOCS` and suggests small edits. Each edit replaces one exact piece of text and names the items it is based on. The owner approves it by ticking a box in the vault or by telling Claude.

The text behind a suggestion can come from anyone who can send a mail or write a comment, and the model can be wrong. An automatic edit would put both into documents people trust, where a mistake is easy to miss.

## Considered Options

- **Edit automatically**: rejected for the reasons above.
- **Rewrite whole documents**: rejected because the owner could not see what changed.
- **Open merge requests in GitLab**: a good fit for documents that live in a repository, but it needs a token that can write. Left for later.

## Consequences

- An edit is refused when its place in the document changed in the meantime.
- The previous text is kept in the database, so a change can be undone until the document is edited again.
