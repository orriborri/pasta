# Embeddings are an optional addition to word search

ADR 0003 left embeddings out until word search was shown to miss things. The owner wants both the pages that Haiku writes and search by meaning, so embeddings are back without that proof. They sit beside word search and replace nothing.

A model in Ollama, on the owner's own hardware, turns each item into one embedding. It is stored in the same SQLite file. A search ranks items by words and by meaning, and joins the two lists by rank. Pasta works the same as before when `OLLAMA_URL` is empty or Ollama can't be reached.

## Considered Options

- **A paid embedding service**: rejected because every text and every search would go to one more company.
- **A vector database or SQLite extension**: rejected because comparing every embedding is fast enough for one person's items.
- **Several embeddings per long document**: left out to keep it small. Only the start of a long text is embedded, and word search covers the rest.
- **Embeddings instead of Haiku**: rejected because they can't write summaries, pages or to-dos.

## Consequences

- Ollama is a second service, but an optional one.
- Another model gives other numbers, so changing `PASTA_EMBED_MODEL` embeds everything again.
- Search by meaning always finds something, even when nothing fits. The client is told to skip what is only loosely related.
