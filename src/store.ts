import { mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';

export const SOURCES = ['slack', 'gmail', 'linear', 'git', 'files'] as const;
export type SourceName = (typeof SOURCES)[number];

/** One piece of Evidence as a source hands it over. */
export interface NewItem {
  id: string;
  source: SourceName;
  title: string;
  body: string;
  author: string;
  url: string;
  createdAt: Date;
  /** Changes when the original changes. An item with the same version is skipped. */
  version: string;
  /** Whether Haiku should read it. Commits and Linear issues are already short and clear. */
  read: boolean;
  /** A PDF or image that Haiku reads itself. */
  filePath?: string;
  /** An open issue assigned to the owner. */
  open?: boolean;
}

export interface FetchResult {
  items: NewItem[];
  /** Where the next fetch starts. Saved in the same transaction as the items. */
  cursor?: string;
  /** Items that no longer exist in the source. */
  gone?: string[];
  /** The items are every open issue, so any other one is closed. */
  openSnapshot?: boolean;
  /** Parts that could not be fetched this time. */
  warnings?: string[];
}

export interface Item {
  n: number;
  id: string;
  source: SourceName;
  title: string;
  body: string;
  author: string;
  url: string;
  created_at: string;
  file_path: string | null;
  state: 'new' | 'read' | 'raw' | 'failed';
  tries: number;
  error: string | null;
  summary: string;
  keywords: string;
}

export interface Todo {
  id: number;
  item_id: string | null;
  title: string;
  due: string | null;
  status: 'open' | 'done' | 'dismissed';
  ha_uid: string | null;
  /** 1 once the to-do has been seen in Home Assistant. */
  pushed: number;
  /** 1 when it was finished in Pasta and Home Assistant doesn't know yet. */
  dirty: number;
  url: string | null;
}

export interface Reading {
  summary: string;
  keywords: string[];
  todos: { title: string; due: string | null }[];
}

export interface SearchOptions {
  source?: string | undefined;
  days?: number | undefined;
  limit?: number | undefined;
}

const SCHEMA = `
  CREATE TABLE IF NOT EXISTS items (
    n INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    author TEXT NOT NULL,
    url TEXT NOT NULL,
    created_at TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    version TEXT NOT NULL,
    file_path TEXT,
    open INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    tries INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    summary TEXT NOT NULL DEFAULT '',
    keywords TEXT NOT NULL DEFAULT '',
    read_at TEXT
  );
  CREATE INDEX IF NOT EXISTS items_state ON items (state, created_at);
  CREATE INDEX IF NOT EXISTS items_time ON items (source, created_at);
  CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5 (title, summary, keywords, author, body);
  CREATE TABLE IF NOT EXISTS todos (
    id INTEGER PRIMARY KEY,
    item_id TEXT,
    title TEXT NOT NULL,
    due TEXT,
    status TEXT NOT NULL DEFAULT 'open',
    ha_uid TEXT,
    pushed INTEGER NOT NULL DEFAULT 0,
    dirty INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    closed_at TEXT
  );
  CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
`;

/** To-dos from older items are nearly always settled, so they are not created. */
const TODO_MAX_AGE_DAYS = 14;
const MAX_TRIES = 3;

const TODO_COLUMNS = `t.id, t.item_id, t.title, t.due, t.status, t.ha_uid, t.pushed, t.dirty,
  (SELECT url FROM items i WHERE i.id = t.item_id) AS url`;

export const daysAgo = (days: number, now = new Date()) =>
  new Date(now.getTime() - days * 86_400_000);

/** Everything Pasta knows, in one SQLite file. */
export class Store {
  readonly db: DatabaseSync;

  constructor(dataDir: string) {
    if (dataDir !== ':memory:') mkdirSync(dataDir, { recursive: true });
    this.db = new DatabaseSync(dataDir === ':memory:' ? dataDir : join(dataDir, 'pasta.sqlite'));
    this.db.exec('PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;');
    this.db.exec(SCHEMA);
  }

  private transaction<T>(work: () => T): T {
    this.db.exec('BEGIN IMMEDIATE');
    try {
      const result = work();
      this.db.exec('COMMIT');
      return result;
    } catch (error) {
      this.db.exec('ROLLBACK');
      throw error;
    }
  }

  private all<T>(sql: string, ...values: (string | number | null)[]): T[] {
    return this.db.prepare(sql).all(...values) as T[];
  }

  private run(sql: string, ...values: (string | number | null)[]) {
    return this.db.prepare(sql).run(...values);
  }

  getMeta(key: string): string | undefined {
    return this.all<{ value: string }>('SELECT value FROM meta WHERE key = ?', key)[0]?.value;
  }

  setMeta(key: string, value: string) {
    this.run('INSERT OR REPLACE INTO meta (key, value) VALUES (?, ?)', key, value);
  }

  /** Save one fetch: items, removals and the cursor together. Returns how many items changed. */
  saveFetch(source: SourceName, result: FetchResult, now = new Date()): number {
    return this.transaction(() => {
      let changed = 0;
      for (const item of result.items) if (this.saveItem(item, now)) changed++;
      for (const id of result.gone ?? []) this.removeItem(id);
      if (result.openSnapshot) {
        const open = new Set(result.items.map((item) => item.id));
        for (const row of this.all<{ id: string }>(
          'SELECT id FROM items WHERE source = ? AND open = 1',
          source,
        )) {
          if (!open.has(row.id)) this.run('UPDATE items SET open = 0 WHERE id = ?', row.id);
        }
      }
      if (result.cursor !== undefined) this.setMeta(`cursor:${source}`, result.cursor);
      return changed;
    });
  }

  private saveItem(item: NewItem, now: Date): boolean {
    const known = this.all<{ version: string; open: number }>(
      'SELECT version, open FROM items WHERE id = ?',
      item.id,
    )[0];
    const open = item.open ? 1 : 0;
    if (known?.version === item.version && known.open === open) return false;
    this.run(
      `INSERT INTO items (id, source, title, body, author, url, created_at, fetched_at, version, file_path, open, state)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (id) DO UPDATE SET title = excluded.title, body = excluded.body,
         author = excluded.author, url = excluded.url, created_at = excluded.created_at,
         fetched_at = excluded.fetched_at, version = excluded.version, file_path = excluded.file_path,
         open = excluded.open, state = excluded.state, tries = 0, error = NULL, summary = '', keywords = ''`,
      item.id,
      item.source,
      item.title,
      item.body,
      item.author,
      item.url,
      item.createdAt.toISOString(),
      now.toISOString(),
      item.version,
      item.filePath ?? null,
      open,
      item.read ? 'new' : 'raw',
    );
    this.index(item.id);
    return true;
  }

  private index(id: string) {
    this.run('DELETE FROM search WHERE rowid = (SELECT n FROM items WHERE id = ?)', id);
    this.run(
      `INSERT INTO search (rowid, title, summary, keywords, author, body)
       SELECT n, title, summary, keywords, author, body FROM items WHERE id = ?`,
      id,
    );
  }

  private removeItem(id: string) {
    this.run('DELETE FROM search WHERE rowid = (SELECT n FROM items WHERE id = ?)', id);
    this.run('DELETE FROM items WHERE id = ?', id);
  }

  /** The saved version of every item of a source, so unchanged originals are not opened again. */
  versions(source: SourceName): Map<string, string> {
    const rows = this.all<{ id: string; version: string }>(
      'SELECT id, version FROM items WHERE source = ?',
      source,
    );
    return new Map(rows.map((row) => [row.id, row.version]));
  }

  /** Items waiting for Haiku: messages before files, newest first. */
  unread(limit: number): Item[] {
    return this.all<Item>(
      `SELECT * FROM items WHERE state = 'new'
       ORDER BY source = 'files', created_at DESC LIMIT ?`,
      limit,
    );
  }

  readSince(since: Date): number {
    return this.all<{ count: number }>(
      'SELECT count(*) AS count FROM items WHERE read_at >= ?',
      since.toISOString(),
    )[0]!.count;
  }

  saveReading(item: Item, reading: Reading, now = new Date()) {
    this.transaction(() => {
      this.run(
        `UPDATE items SET state = 'read', summary = ?, keywords = ?, read_at = ?, error = NULL WHERE id = ?`,
        reading.summary,
        reading.keywords.join(', '),
        now.toISOString(),
        item.id,
      );
      this.index(item.id);
      // A changed original is read again; its to-dos were already offered once.
      const offered = this.all('SELECT id FROM todos WHERE item_id = ?', item.id).length > 0;
      if (offered || new Date(item.created_at) < daysAgo(TODO_MAX_AGE_DAYS, now)) return;
      for (const todo of reading.todos) this.addTodo(todo.title, todo.due, item.id, now);
    });
  }

  /** `permanent` is for an item that can never be read, such as a damaged PDF. */
  readingFailed(item: Item, error: string, permanent: boolean) {
    const tries = item.tries + 1;
    const state = permanent || tries >= MAX_TRIES ? 'failed' : 'new';
    this.run(
      'UPDATE items SET state = ?, tries = ?, error = ? WHERE id = ?',
      state,
      tries,
      error,
      item.id,
    );
  }

  getItem(id: string): Item | undefined {
    return this.all<Item>('SELECT * FROM items WHERE id = ?', id)[0];
  }

  search(query: string, options: SearchOptions = {}): Item[] {
    const words = query.match(/[\p{L}\p{N}]+/gu) ?? [];
    if (words.length === 0) return [];
    // Prefix matching catches most word endings, which matters for Finnish.
    const match = words.map((word) => (word.length > 2 ? `"${word}"*` : `"${word}"`)).join(' OR ');
    return this.all<Item>(
      `SELECT items.* FROM search JOIN items ON items.n = search.rowid
       WHERE search MATCH ? AND (? IS NULL OR items.source = ?) AND items.created_at >= ?
       ORDER BY bm25(search, 6, 4, 4, 2, 1) LIMIT ?`,
      match,
      options.source ?? null,
      options.source ?? null,
      options.days ? daysAgo(options.days).toISOString() : '',
      options.limit ?? 10,
    );
  }

  /** What is new since `since`: items Haiku has read, and commits. Documents only if recent. */
  news(since: Date): Item[] {
    return this.all<Item>(
      `SELECT * FROM items WHERE created_at >= ? AND source != 'linear' AND (state = 'read' OR source = 'git')
       ORDER BY created_at DESC LIMIT 150`,
      since.toISOString(),
    );
  }

  openIssues(): Item[] {
    return this.all<Item>('SELECT * FROM items WHERE open = 1 ORDER BY created_at DESC');
  }

  addTodo(title: string, due: string | null, itemId: string | null = null, now = new Date()): Todo {
    const { lastInsertRowid } = this.run(
      'INSERT INTO todos (item_id, title, due, created_at) VALUES (?, ?, ?, ?)',
      itemId,
      title,
      due,
      now.toISOString(),
    );
    return this.todo(Number(lastInsertRowid))!;
  }

  todo(id: number): Todo | undefined {
    return this.all<Todo>(`SELECT ${TODO_COLUMNS} FROM todos t WHERE t.id = ?`, id)[0];
  }

  /** Open to-dos, plus the ones Home Assistant still has to hear about. */
  todosToSync(): Todo[] {
    return this.all<Todo>(
      `SELECT ${TODO_COLUMNS} FROM todos t WHERE t.status = 'open' OR t.dirty = 1 ORDER BY t.id`,
    );
  }

  openTodos(): Todo[] {
    return this.all<Todo>(
      `SELECT ${TODO_COLUMNS} FROM todos t WHERE t.status = 'open' ORDER BY t.due IS NULL, t.due, t.id`,
    );
  }

  todoByUid(uid: string): Todo | undefined {
    return this.all<Todo>(`SELECT ${TODO_COLUMNS} FROM todos t WHERE t.ha_uid = ?`, uid)[0];
  }

  updateTodo(id: number, changes: Partial<Omit<Todo, 'id' | 'item_id' | 'url'>>, now = new Date()) {
    const todo = { ...this.todo(id)!, ...changes };
    this.run(
      `UPDATE todos SET title = ?, due = ?, status = ?, ha_uid = ?, pushed = ?, dirty = ?, closed_at = ?
       WHERE id = ?`,
      todo.title,
      todo.due,
      todo.status,
      todo.ha_uid,
      todo.pushed,
      todo.dirty,
      todo.status === 'open' ? null : now.toISOString(),
      id,
    );
  }

  counts(): { source: string; state: string; count: number }[] {
    return this.all(
      'SELECT source, state, count(*) AS count FROM items GROUP BY source, state ORDER BY source, state',
    );
  }
}
