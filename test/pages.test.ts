import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { Notes } from '../src/notes.ts';
import { Pages } from '../src/pages.ts';
import { Reader } from '../src/reader.ts';
import { Store } from '../src/store.ts';
import { config, fakeModel, item } from './helpers.ts';

function setup(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), 'pages-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(dir, { recursive: true });
  const store = new Store(':memory:');
  let now = 'Tiles arrive Monday.';
  const model = fakeModel(() =>
    JSON.stringify({
      now,
      open: [{ text: 'Who pays?', sources: [99] }],
      facts: [{ text: 'Tiles cost 800 euros', sources: [1, 1, 42] }],
    }),
  );
  const notes = new Notes(dir, store);
  const pages = new Pages(store, new Reader(config(), store, model), notes);
  const add = (id: string) => {
    store.saveFetch('gmail', { items: [item({ id, title: `Mail ${id}` })] });
    store.saveReading(store.getItem(id)!, { summary: 's', keywords: [], links: ['Viktor', 'Bathroom'], todos: [] });
  };
  const age = () => store.db.exec("UPDATE pages SET written_at = '2020-01-01'");
  const read = (name = 'Viktor') => readFileSync(join(dir, `Pages/${name}.md`), 'utf8');
  return { dir, store, notes, pages, add, age, read, say: (text: string) => (now = text) };
}

test('a page appears after three items and cites only real ones', async (t) => {
  const { notes, pages, add, read } = setup(t);
  add('a');
  add('b');
  await notes.sync();
  assert.equal((await pages.sync()).written, 0);
  add('c');
  await notes.sync();
  assert.equal((await pages.sync()).written, 2);
  assert.match(read(), /Tiles cost 800 euros \(\[\[[^\]|]+ Mail \w\|1\]\]\)/);
  assert.match(read(), /Connected: \[\[Bathroom\]\]/);
  assert.doesNotMatch(read(), /Who pays/);
});

test('new items update the page, own text under "My notes" stays', async (t) => {
  const { dir, store, pages, add, age, read, say } = setup(t);
  for (const id of ['a', 'b', 'c']) add(id);
  await pages.sync();
  assert.equal((await pages.sync()).written, 0);
  writeFileSync(join(dir, 'Pages/Viktor.md'), `${read()}\n## My notes\n\nCall before 9.\n`);
  add('d');
  say('Tiles have arrived.');
  assert.equal((await pages.sync()).written, 0, 'not again so soon');
  age();
  assert.equal((await pages.sync()).written, 2);
  assert.match(read(), /Tiles have arrived\.[\s\S]*## My notes\n\nCall before 9\.\n$/);
  assert.match(store.page('VIKTOR')!, /Tiles have arrived/);
  add('e');
  age();
  await pages.sync();
  assert.equal(read().match(/## My notes/g)!.length, 1);
});

test('an own note with the same name is left alone', async (t) => {
  const { store, pages, add, read } = setup(t);
  store.saveFetch('files', { items: [item({ id: 'files-x', source: 'files', title: 'people/Viktor.md' })] });
  for (const id of ['a', 'b', 'c']) add(id);
  await pages.sync();
  assert.match(read('Viktor (Pasta)'), /^---\npasta: "page-Viktor"/);
});

test('a name with Finnish letters gets one page, not one per sync', async (t) => {
  const { store, pages } = setup(t);
  for (const [id, name] of [['a', 'Äiti'], ['b', 'äiti'], ['c', 'Äiti']] as const) {
    store.saveFetch('gmail', { items: [item({ id })] });
    store.saveReading(store.getItem(id)!, { summary: '', keywords: [], links: [name], todos: [] });
  }
  assert.equal((await pages.sync()).written, 1);
  assert.equal((await pages.sync()).written, 0);
  assert.equal(store.linkedTo('ÄITI', 5).length, 3);
});
