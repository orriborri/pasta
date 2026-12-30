import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { mkdir, readdir, readFile, rename, unlink, writeFile } from 'node:fs/promises';
import { basename, dirname, join } from 'node:path';
import { localDate } from './reader.ts';
import type { Item, Store } from './store.ts';

/** Marks a folder as written by Pasta. The files source skips such a folder, so Pasta never reads itself. */
export const NOTES_MARKER = '.pasta-notes';
const MAX_TEXT = 20_000;
const FOLDERS: Record<string, string> = {
  slack: 'Slack', gmail: 'Gmail', linear: 'Linear', gitlab: 'GitLab', files: 'Files',
};

/** Everything from this heading on belongs to the owner and is kept when Pasta rewrites a note. */
const MINE = '\n## My notes';

const hash = (text: string) => createHash('sha256').update(text).digest('hex');
const digest = (text: string) => hash(text.split(MINE)[0]!.trimEnd());

/** A name that is safe as a file name on every system and as an Obsidian link. */
export function noteName(text: string, max = 90): string {
  const clean = text
    .replace(/[\\/:*?"<>|#^[\]%\p{Cc}]/gu, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .replace(/^[. ]+/, '');
  const letters = Array.from(clean).slice(0, max);
  // File systems count bytes, and an emoji takes four or more.
  while (Buffer.byteLength(letters.join('')) > 190) letters.pop();
  return letters.join('').replace(/[. ]+$/, '') || 'Untitled';
}

/** Keeps links, tags, images and code in fetched text from becoming part of the vault. */
export const inert = (text: string) => text.replace(/[\\[\]#`<~%$]/g, '\\$&');
export const link = (name: string) => `[[${noteName(name)}]]`;

export function renderItem(item: Item): string {
  const links: string[] = JSON.parse(item.links);
  const file = basename(item.title);
  const original =
    item.source === 'files'
      ? noteName(file, 190) === file
        ? `[[${file}]]`
        : inert(item.title)
      : item.url && `<${item.url}>`;
  const text = item.body.slice(0, MAX_TEXT);
  return [
    '---',
    `pasta: ${JSON.stringify(item.id)}`,
    `source: ${item.source}`,
    `date: ${localDate(new Date(item.created_at))}`,
    ...(item.author ? [`from: ${JSON.stringify(item.author)}`] : []),
    '---',
    `# ${inert(item.title.replace(/\s+/g, ' '))}`,
    ...(item.summary ? ['', inert(item.summary)] : []),
    ...(links.length ? ['', `Links: ${links.map(link).join(' · ')}`] : []),
    ...(original ? ['', `Original: ${original}`] : []),
    // Files are in the vault already, so only their summary is worth repeating.
    ...(item.source !== 'files' && text ? ['', '## Text', '', inert(text)] : []),
    '',
  ].join('\n');
}

/** Writes items to a folder of Markdown notes that link to people, projects and places. */
export class Notes {
  readonly dir: string;
  private store: Store;

  constructor(dir: string, store: Store) {
    this.dir = dir;
    this.store = store;
  }

  /** Only an empty folder, or one Pasta already uses, so it can never write into your own notes. */
  async open() {
    if (existsSync(join(this.dir, NOTES_MARKER))) return;
    const others = (await readdir(this.dir)).filter((name) => !/^[.@#]/.test(name));
    if (others.length > 0) {
      throw new Error('PASTA_NOTES has files that Pasta did not write. Give it an empty folder of its own.');
    }
    await writeFile(join(this.dir, NOTES_MARKER), 'Pasta writes this folder.\n');
  }

  async sync(): Promise<{ written: number; kept: number }> {
    await this.open();
    const result = { written: 0, kept: 0 };
    for (const old of this.store.orphanNotes()) {
      const text = await this.untouched(old);
      if (text !== undefined && !text.includes(MINE)) await unlink(join(this.dir, old.path));
      this.store.forgetNote(old.item_id);
    }
    for (const item of this.store.itemsWithoutNote()) {
      const wrote = await this.save(item.id, () => this.path(item), renderItem(item));
      result[wrote ? 'written' : 'kept']++;
      this.store.setNoted(item.id);
    }
    return result;
  }

  /** The overview of a day, linked to what it is about. */
  async day(date: string, text: string, items: Item[], commits: Item[]) {
    await this.open();
    const list = items.flatMap((item) => {
      const note = this.store.note(item.id);
      return note ? [`- [[${basename(note.path, '.md')}]]`] : [];
    });
    const content = [
      '---', `pasta: ${JSON.stringify(`day-${date}`)}`, `date: ${date}`, '---',
      `# ${date}`, '', inert(text),
      ...(list.length ? ['', '## New', '', ...list] : []),
      ...(commits.length ? ['', '## Commits', '', ...commits.map((commit) => `- ${inert(commit.title)}`)] : []),
      '',
    ].join('\n');
    await this.save(`day-${date}`, () => `Days/Pasta ${date}.md`, content);
  }

  private path(item: Item): string {
    const date = localDate(new Date(item.created_at));
    const title = noteName(item.source === 'files' ? basename(item.title) : item.title);
    const name = item.source === 'linear' || item.source === 'gitlab' ? title : `${date} ${title}`;
    // Obsidian finds notes by name alone, so a name is used only once in all folders.
    const taken = this.store.noteNameTaken(`${name}.md`);
    return `${FOLDERS[item.source]}/${name}${taken ? ` ${hash(item.id).slice(0, 6)}` : ''}.md`;
  }

  /** The note as it is on disk, or nothing when Pasta's part was edited or the note was deleted. */
  private async untouched(note: { path: string; hash: string }): Promise<string | undefined> {
    try {
      const text = await readFile(join(this.dir, note.path), 'utf8');
      return digest(text) === note.hash ? text : undefined;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') return undefined;
      throw error;
    }
  }

  /** Returns false when the owner has edited or deleted the note, which is then left as it is. */
  async save(id: string, newPath: () => string, content: string): Promise<boolean> {
    const known = this.store.note(id);
    const old = known && (await this.untouched(known));
    if (known && old === undefined) return false;
    const path = known?.path ?? newPath();
    const full = join(this.dir, path);
    await mkdir(dirname(full), { recursive: true });
    const mine = old?.includes(MINE) ? `${MINE}${old.split(MINE).slice(1).join(MINE)}` : '';
    await writeFile(`${full}.tmp`, content + mine);
    await rename(`${full}.tmp`, full);
    this.store.saveNote(id, path, digest(content));
    return true;
  }
}
