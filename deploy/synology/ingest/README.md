# Ingest container

`kb sync` on a schedule. This is the only container with source credentials and
the only writer of `/kb`. It runs no model.

## Prepare

1. Install `pasta.example.toml` as the file named by `PASTA_INGEST_CONFIG` and add
   your source settings (`[gog] account`, Slack and Linear options, …).
2. Put the source CLIs Pasta calls (`gog`, `slack-api`, `linear-api`, `glab`) in
   `$PASTA_INGEST_TOOLS/bin`; they are on `PATH` inside the container. They must
   run on Debian bookworm.
3. `PASTA_INGEST_HOME` is the container's HOME: the source CLIs' auth state (so
   OAuth tokens can refresh) and the local embedding model cache. Mount it in no
   other container.
4. Set `PASTA_KB_DATA`, `PASTA_VAULT` and `PASTA_ASSISTANT_DATA` to the same
   directories the other containers use, then run once by hand:

   ```sh
   docker compose -f deploy/synology/ingest/compose.yaml run --rm ingest sync
   ```

Arguments after `ingest` go to `kb`, e.g. `run --rm ingest sync --source files,assistant`.
A run that starts while another holds `/kb/.pasta-ingest.lock` exits 0 without syncing.

For durable Gmail originals add `-f deploy/synology/ingest/gmail-evidence.compose.yaml`.

## NAS files source (MarkItDown)

`kb sync files` reads Originals under approved JD ID folders in the read-only
`/vault` mount and stores their Extracted text. The image installs MarkItDown
into `/opt/markitdown` and links it as `/usr/local/bin/markitdown`. To install it
by hand on a host instead, run `pip install 'markitdown[pdf,docx,xlsx,pptx]'`
(plain `pip install markitdown` has no PDF or Office converters) and set
`[files] markitdown` to the command's path. Check it once with
`markitdown <file.docx>` before relying on the source. OCR and Docling are not
part of this source; scans and images are listed as not indexed.
