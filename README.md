# Pasta

A small personal second brain for one person, running on a NAS. It does six things:

- **Daily overview**: every morning, what is due, what needs an answer and what is new.
- **To-do list**: to-dos found in your mail, chats and files show up in Home Assistant. Ticking them works from both sides.
- **Graph**: every mail, chat, issue and file becomes a Markdown note in your Obsidian vault, linked to the people, projects and places it is about.
- **Pages that stay up to date**: each person, project and place gets a page that is rewritten when something new comes in.
- **Your own documents**: when something new shows that a document is outdated, Pasta suggests a change. You approve or skip it.
- **Search**: ask Claude, or any other MCP client, about your own mail, chats, issues, commits and files.

```
Slack  Gmail  Linear  GitLab  Git  NAS files
              │ every 30 minutes, read-only
              ▼
      one SQLite file ◄── Haiku reads each new item once:
              │            summary, search words, to-dos
     ┌────────┴─────────┐
     ▼                  ▼
Home Assistant     Claude (MCP)
to-dos, overview   search, overview, to-dos
```

One container, one database file, no build step.

## Set up

1. Copy the settings and fill in what you use. Start with one source and add more later.

   ```sh
   cp .env.example .env
   ```

2. In Home Assistant, add the **Local to-do** integration with a list called `Pasta`. Other list types can lack due dates.

3. Check that every connection works:

   ```sh
   docker compose build
   docker compose run --rm pasta node src/main.ts check
   ```

   Each line says `OK`, `NO` with the reason, or `-` when it is off.

4. Start it:

   ```sh
   docker compose up -d
   docker compose logs -f
   ```

The data folder must be writable for `PASTA_UID`:`PASTA_GID`. The first overview is written right after the first sync if it is already past `OVERVIEW_TIME`.

### Notes and graph

Make a new, empty folder in your Obsidian vault and set `PASTA_NOTES` to it. Pasta writes there and nowhere else:

```
Pasta/
  Pages/Bathroom renovation.md   how things stand now, with links to the sources
  Gmail/2026-12-29 Tiles arrive Monday.md
  Slack/  Linear/  Files/
  Days/Pasta 2026-12-29.md     the overview, linked to that day's notes
```

Haiku picks the names, so a mail about the bathroom can link to `[[Viktor]]` and `[[Bathroom renovation]]`. If you have a note with that name, the link goes to it. If not, the name still shows up in Obsidian's graph (keep "Existing files only" off).

A page appears once three items mention a name. It is rewritten from the newest 60 items when something new arrives, at most every three hours, and each statement links to the notes behind it. To add your own text, put it under a heading `## My notes` at the end: Pasta keeps that part.

If you already have a note called `Viktor` in `PASTA_FILES`, its page is called `Viktor (Pasta)`.

A note you edit above that heading, or delete, is yours from then on: Pasta doesn't change or recreate it. Commits are listed in the day's note and get no notes of their own.

### Your own documents

Set `PASTA_DOCS` to a folder with Markdown files. It can be your whole vault. When new items mention a name that is in a document, Haiku checks whether the document is still right. If not, it suggests small edits, each with its source.

Nothing changes until you decide, in one of two ways:

- **In Obsidian:** open the note in `Pasta/Changes/`, look at the old and new text, and tick *Apply* or *Skip*. Pasta acts on it within a minute or so.
- **In Claude:** ask "what does Pasta want to change?" and answer there. Claude can also undo a change, as long as you haven't edited the document since.

A document gets one suggestion at a time and is checked at most every three hours. Documents over 60,000 characters are skipped.

### Work and home apart

Run two copies, so work and private data never share a database, an API key or a vault:

```sh
cp .env.example .env.work
```

In `.env.work`, set `PASTA_ENV=.env.work`, another `PASTA_PORT`, `PASTA_DATA=./data-work`, its own `PASTA_TOKEN`, and the work sources, for example `GITLAB_TOKEN`, `LINEAR_API_KEY` and `LINEAR_SCOPE=all`. If both use Home Assistant, give each its own `HA_TODO` list. Then:

```sh
mkdir data-work
docker compose -p pasta-work --env-file .env.work up -d --build
```

Work material goes to the Anthropic API, so get your employer's approval and use a key they accept.

### Slack token

Create an app at <https://api.slack.com/apps>, add these **user token scopes**, and install it to your workspace:
`channels:read`, `channels:history`, `groups:read`, `groups:history`, `im:read`, `im:history`, `mpim:read`, `mpim:history`, `users:read`.
A workspace can require an admin to approve the app.

### Connect Claude

The address is `http://<nas>:3030/mcp`, with the header `Authorization: Bearer <PASTA_TOKEN>`. In Claude Code:

```sh
claude mcp add --transport http pasta http://<nas>:3030/mcp --header "Authorization: Bearer <PASTA_TOKEN>"
```

The connection is plain HTTP, so keep it on your home network or a VPN. Custom connectors on claude.ai connect from Anthropic's servers and can't reach an address that is only on your home network.

## Good to know

- **What leaves your home:** the text of new mails, chats and documents goes to the Anthropic API, and so do PDFs and images. Check your employer's rules before you add a work Slack or mailbox.
- **Costs:** Haiku reads each item once, and `DAILY_LIMIT` caps it. Updating pages costs a little extra. With many old files the first pass takes several days: messages go first, then files, newest first. What waits is already searchable by its own text or file name.
- **Gmail:** only the inbox, without the Promotions and Social categories. The names of attachments are kept, not their content.
- **Slack:** conversations you are in, without bots. Replies are read together with the message they belong to, so a reply to an older thread is missed.
- **Linear and GitLab:** open issues and merge requests you are part of are in the overview, not copied to the to-do list.
- **GitLab:** merge requests and issues with their newest 50 comments, from projects you are a member of. Code and wikis are not read.
- **Files:** text, Word, Excel, PowerPoint, PDF and images. Anything else is found by name.
- **To-dos** are only created from items newer than 14 days. One you delete in Home Assistant doesn't come back.
- **Backup:** stop the container and copy the data folder. It can also be rebuilt from the sources, apart from to-dos.

## Develop

Needs Node 22.18 or newer, which runs TypeScript directly.

```sh
npm install
npm test
npm run types
node --env-file=.env src/main.ts check
```

| File | What it does |
|---|---|
| `src/sources/` | One file per source. Each returns items and a cursor |
| `src/store.ts` | The SQLite file: items, search and to-dos |
| `src/reader.ts` | What Haiku is asked, and what happens when it fails |
| `src/homeassistant.ts` | Keeps the two to-do lists the same |
| `src/overview.ts` | The morning overview |
| `src/notes.ts` | The Markdown notes and their links |
| `src/pages.ts` | The pages that are kept up to date |
| `src/documents.ts` | Suggested changes to your own documents |
| `src/server.ts` | The MCP tools |
| `src/pasta.ts` | Ties it together and runs the schedule |

Up to December 2026 Pasta was a Rust workspace. [ADR 0003](docs/adr/0003-one-small-service.md) explains the change; the old code is in the git history.
