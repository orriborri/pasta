# Wiki upkeep container

One bounded headless pass of `llm-wiki/run-upkeep.sh`: Claude Code runs the
`llm-wiki` skill against the vault, using `vault.py` and the `pasta-kb` MCP
server (`kb-mcp`, configured by `mcp.json`). It is the container version of
`llm-wiki/systemd/pasta-llm-wiki.timer`; run one or the other, not both.

It reads untrusted evidence with a model, so it gets only a model key, read-only
indexes, and write access to nothing in the vault except `.llm-wiki/`.

## Prepare

1. Initialise the wiki root once and install the vault skills (from a host checkout):

   ```sh
   python3 llm-wiki/vault.py init --wiki "$PASTA_VAULT/.llm-wiki" --registry <registry.json>
   agent/install-skills.sh --vault --vault-path "$PASTA_VAULT"
   ```

2. Install `pasta.example.toml` as `PASTA_WIKI_CONFIG`.
3. Put `ANTHROPIC_API_KEY=…` in a private file named by `PASTA_WIKI_PROVIDER_ENV`.
4. Pin `CLAUDE_CODE_VERSION` to a version you have tested, and set
   `PASTA_KB_DATA`, `PASTA_VAULT` and `PASTA_WIKI_STATE` (agent HOME and run logs).
5. Run one pass by hand and read the last lines of its log:

   ```sh
   docker compose -f deploy/synology/wiki/compose.yaml run --rm wiki
   ```

`WIKI_MAX_PAGES`, `WIKI_PAGE_SIZE` and `WIKI_BUDGET_USD` bound each pass, as on the host.
