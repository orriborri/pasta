# CLAUDE.md

Pasta is one small TypeScript service. Read `README.md` first, then `CODING_STANDARDS.md`.

- Check your work with `npm run types` and `npm test`.
- Node runs the `.ts` files directly: no build step, no enums, no constructor parameter properties, and imports end in `.ts`.
- Use the terms in `GLOSSARY.md` and respect `docs/adr/`.

## Agent skills

- Issues are tracked in GitHub Issues on `orriborri/pasta`, via the `gh` CLI. See `docs/agents/issue-tracker.md`.
- Triage labels: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.
- Domain docs: `GLOSSARY.md` and `docs/adr/`. See `docs/agents/domain.md`.
