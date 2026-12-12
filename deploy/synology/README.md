# Synology deployment: three containers

Fetching data and running a model over it need opposite permissions, so they run
in separate containers. Ingested Slack messages, email and files are untrusted
text: the container that feeds them to a model holds nothing worth stealing, and
the container that holds source credentials never runs a model.

| Container | Runs | Source credentials | `/kb` (indexes) | `/vault` | Model key |
|---|---|---|---|---|---|
| `ingest/` | `kb sync` (one-shot, scheduled) | yes | read-write (only writer) | read-only | no |
| `wiki/` | `llm-wiki/run-upkeep.sh` (one-shot, scheduled) | no | read-only | read-only, except `.llm-wiki/` | yes |
| `hermes/` | chat assistant (Telegram) | no | read-only | read-only | yes |

`assistant.compose.yaml` (one-shot `pasta-assistant` tools, no network) is unchanged.

Shared directories, all on local NAS storage (never SMB/NFS):

- `PASTA_KB_DATA`: Pasta indexes. Written by ingest only; a lock file
  (`/kb/.pasta-ingest.lock`) keeps overlapping ingest runs from writing at once.
- `PASTA_VAULT`: canonical JDex vault. Read-only everywhere; the wiki container
  additionally mounts `<vault>/.llm-wiki` read-write for generated pages and cursor state.
- `PASTA_ASSISTANT_DATA`: assistant captures and tasks. Written by Hermes; ingest
  reads it to index captures.
- `PASTA_GMAIL_EVIDENCE` (optional overlays): written by ingest, read-only in Hermes.

Schedule the one-shots with Synology Task Scheduler, for example:

```sh
# every 15 minutes
docker compose -f deploy/synology/ingest/compose.yaml run --rm ingest
# daily, after an ingest run
docker compose -f deploy/synology/wiki/compose.yaml run --rm wiki
```

Each one-shot takes a Pasta config of its own (`pasta.example.toml` beside its
compose file), so the source settings live with ingest only.
