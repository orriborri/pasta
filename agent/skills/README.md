# Agent skills

Source of truth for the Pasta agent skills. `agent/install-skills.sh` copies them to where agents load them.

## Global (`global/` → `~/.claude/skills`, `~/.codex/skills`)

Useful in any session that can reach Pasta.

- `personal-agent` — retrieve prior personal context from Pasta instead of guessing.
- `raw-inbox-memory` — write durable user statements to the intake folder's `Raw/` via `scripts/capture.py`.

## Vault (`vault/` → `<vault>/.claude/skills`, linked from `<vault>/.agents/skills`)

Only meaningful inside the Readpeak vault. The vault path comes from `[general].vault_path` in the config file that `PASTA_CONFIG` names, else `~/.pasta/config.toml`.

- `daily-plan` — today's top three priorities from the daily note, task board, projects, and Pasta.
- `weekly-review` — weekly retro from git history and daily notes.
- `llm-wiki` — the `vault.py` wiki upkeep cycle and JDex curation from generated pages.

## Install

```bash
agent/install-skills.sh            # global + vault
agent/install-skills.sh --global   # global only
agent/install-skills.sh --vault    # vault only
agent/install-skills.sh --force    # overwrite copies that differ from source
```

Unchanged copies are skipped. Retired global skills (`pasta-vault`, `daily-plan`) are removed from `~/.claude/skills` and `~/.codex/skills`.

## Flow

```text
user statement → raw-inbox-memory → intake Raw/ → Pasta evidence
Pasta evidence → llm-wiki (vault.py) → .llm-wiki/generated/ → curated JDex notes
personal-agent / daily-plan / weekly-review read Pasta and the vault
```
