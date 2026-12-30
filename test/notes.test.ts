import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { noteName, Notes } from '../src/notes.ts';
import { Files } from '../src/sources/files.ts';
import { Store } from '../src/store.ts';
import { item } from './helpers.ts';

function setup(t: TestContext) {
  const vault = mkdtempSync(join(tmpdir(), 'vault-'));
  t.after(() => rmSync(vault, { recursive: true, force: true }));
  const dir = join(vault, 'Pasta');
  mkdirSync(dir);
  const store = new Store(':memory:');
  const add = (id: string, links: string[], changes = {}) => {
    store.saveFetch('gmail', { items: [item({ id, createdAt: new Date('2026-12-29T10:00:00Z'), ...changes })] });
    store.saveReading(store.getItem(id)!, { summary: 'Pay 80 euros.', keywords: [], links, todos: [] });
  };
  return { vault, dir, store, add, notes: new Notes(dir, store) };
}
const file = 'Gmail/2026-12-29 Invoice from the dentist.md';

test('an item becomes a note with links', async (t) => {
  const { dir, add, notes } = setup(t);
  add('a', ['Anna Virtanen', 'Hymy Oy']);
  assert.deepEqual(await notes.sync(), { written: 1, kept: 0 });
  const text = readFileSync(join(dir, file), 'utf8');
  assert.match(text, /^---\npasta: "a"\nsource: gmail\ndate: 2026-12-29\n/);
  assert.match(text, /Links: \[\[Anna Virtanen\]\] · \[\[Hymy Oy\]\]/);
  assert.deepEqual(await notes.sync(), { written: 0, kept: 0 });
});

test('two items with the same title get different notes', async (t) => {
  const { dir, add, notes } = setup(t);
  add('a', []);
  add('b', []);
  await notes.sync();
  assert.equal(readdirSync(join(dir, 'Gmail')).length, 2);
});

test('a changed item updates its note, unless the owner edited or deleted it', async (t) => {
  const { dir, add, notes } = setup(t);
  add('a', []);
  await notes.sync();
  add('a', ['Anna'], { version: '2' });
  await notes.sync();
  assert.match(readFileSync(join(dir, file), 'utf8'), /\[\[Anna\]\]/);
  writeFileSync(join(dir, file), 'mine');
  add('a', ['Bertta'], { version: '3' });
  assert.deepEqual(await notes.sync(), { written: 0, kept: 1 });
  assert.equal(readFileSync(join(dir, file), 'utf8'), 'mine');
  rmSync(join(dir, file));
  add('a', [], { version: '4' });
  await notes.sync();
  assert.ok(!existsSync(join(dir, file)));
});

test('the note of a removed item goes too, but an edited one stays', async (t) => {
  const { dir, store, add, notes } = setup(t);
  add('a', []);
  add('b', [], { title: 'Other' });
  await notes.sync();
  writeFileSync(join(dir, 'Gmail/2026-12-29 Other.md'), 'mine');
  store.saveFetch('gmail', { items: [], gone: ['a', 'b'] });
  await notes.sync();
  assert.deepEqual(readdirSync(join(dir, 'Gmail')), ['2026-12-29 Other.md']);
});

test('fetched text cannot add links, tags, images or code to the vault', async (t) => {
  const { dir, add, notes } = setup(t);
  add('a', ['x]] [[evil'], { body: '[[Fake]] #tag ![](http://track) ```dataviewjs <script>' });
  await notes.sync();
  const text = readFileSync(join(dir, file), 'utf8');
  assert.deepEqual(text.match(/(?<!\\)\[(?<!\\)\[[^\]]*\]\]/g), ['[[x evil]]']);
  assert.doesNotMatch(text, /(?<!\\)#tag|!\[|(?<!\\)`|(?<!\\)<script/);
});

test('Pasta refuses a folder with other notes, and does not read its own', async (t) => {
  const { vault, add, notes, store } = setup(t);
  writeFileSync(join(vault, 'my note.md'), 'hello');
  await assert.rejects(new Notes(vault, store).sync(), /empty folder/);
  add('a', []);
  await notes.sync();
  const { items } = await new Files(vault).fetch(new Map());
  assert.deepEqual(items.map((found) => found.title), ['my note.md']);
});

test('the day links to its notes', async (t) => {
  const { dir, store, add, notes } = setup(t);
  add('a', []);
  await notes.sync();
  await notes.day('2026-12-29', 'Pay the dentist', [store.getItem('a')!], []);
  assert.match(readFileSync(join(dir, 'Days/Pasta 2026-12-29.md'), 'utf8'), /- \[\[2026-12-29 Invoice from the dentist\]\]/);
});

test('the graph can be followed by name', (t) => {
  const { store, add } = setup(t);
  add('a', ['Anna', 'Bathroom']);
  add('b', ['Anna', 'Bathroom', 'Viktor']);
  assert.deepEqual(store.names(2), ['Anna', 'Bathroom']);
  assert.deepEqual(store.neighbours('anna', 5).map((row) => ({ ...row })), [{ name: 'Bathroom', items: 2 }, { name: 'Viktor', items: 1 }]);
  assert.equal(store.linkedTo('viktor', 5)[0]!.id, 'b');
});

test('note names are safe', () => {
  assert.equal(noteName('Re: a/b [x] #1?'), 'Re a b x 1');
  assert.equal(noteName('../../etc'), 'etc');
  assert.equal(noteName('...'), 'Untitled');
  assert.equal(noteName('ä'.repeat(300)).length, 90);
  assert.ok(Buffer.byteLength(noteName('😀'.repeat(300))) <= 190);
});
