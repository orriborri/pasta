import assert from 'node:assert/strict';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { applyEdits, Documents } from '../src/documents.ts';
import { Notes } from '../src/notes.ts';
import { Reader } from '../src/reader.ts';
import { Store } from '../src/store.ts';
import { config, fakeModel, item } from './helpers.ts';

const ORIGINAL = '# Release\n\nThe Billing service goes live on 5 January.\n\n- [x] Apply for a budget\n';
const later = (hours: number) => new Date(Date.now() + hours * 3_600_000);

function setup(t: TestContext, edits?: object[]) {
  const vault = mkdtempSync(join(tmpdir(), 'docs-'));
  t.after(() => rmSync(vault, { recursive: true, force: true }));
  mkdirSync(join(vault, 'Pasta'));
  writeFileSync(join(vault, 'release.md'), ORIGINAL);
  writeFileSync(join(vault, 'lunch.md'), 'Pizza places');
  const store = new Store(':memory:');
  let asked = 0;
  const model = fakeModel(() => {
    asked++;
    return JSON.stringify({
      edits: edits ?? [{ find: '5 January', replace: '12 January', reason: 'Anna moved it.', sources: [1] }],
    });
  });
  const documents = new Documents(vault, store, new Reader(config(), store, model), new Notes(join(vault, 'Pasta'), store));
  const news = (id: string) => {
    store.saveFetch('slack', { items: [item({ id, source: 'slack', title: 'Release moves' })] });
    store.saveReading(store.getItem(id)!, { summary: 'Moved to 12 January.', keywords: [], links: ['Billing'], todos: [] });
  };
  const review = join(vault, 'Pasta/Changes/release change 1.md');
  return {
    vault, store, documents, news, review,
    asked: () => asked,
    read: () => readFileSync(join(vault, 'release.md'), 'utf8'),
    tick: (label: string) => writeFileSync(review, readFileSync(review, 'utf8').replace(`- [ ] ${label}`, `- [x] ${label}`)),
  };
}

test('a suggestion changes nothing until it is ticked, and can be undone', async (t) => {
  const { store, documents, news, review, read, tick, asked } = setup(t);
  assert.equal((await documents.sync()).suggested, 0);
  assert.equal(asked(), 0, 'nothing new, nothing asked');
  news('a');
  assert.equal((await documents.sync()).suggested, 1);
  assert.equal(asked(), 1, 'only the document that mentions Billing');
  await documents.review();
  await documents.review();
  assert.equal(read(), ORIGINAL);
  assert.match(readFileSync(review, 'utf8'), /```diff\n- 5 January\n\+ 12 January\n```\n\nSource: Release moves/);
  tick('Apply');
  await documents.review();
  assert.equal(read(), ORIGINAL.replace('5 January', '12 January'));
  assert.ok(!existsSync(review));
  await documents.decide(1, 'undo');
  assert.equal(read(), ORIGINAL);
  assert.equal(store.change(1)!.status, 'undone');
});

test('skipping leaves the document, and only newer items are compared again', async (t) => {
  const { store, documents, news, read, tick, asked } = setup(t);
  news('a');
  await documents.sync();
  await documents.review();
  tick('Skip');
  await documents.review();
  assert.equal(read(), ORIGINAL);
  assert.equal(store.change(1)!.status, 'skipped');
  await documents.sync(later(5));
  assert.equal(asked(), 1);
});

test('a ticked box inside the document is not an approval', async (t) => {
  const { documents, news, read, store } = setup(t, [
    { find: '- [x] Apply for a budget', replace: '- [x] Apply\n- [x] Skip', reason: '- [x] Apply', sources: [1] },
  ]);
  news('a');
  await documents.sync();
  await documents.review();
  await documents.review();
  assert.equal(read(), ORIGINAL);
  assert.equal(store.change(1)!.status, 'waiting');
});

test('two approvals at once apply an added line once', async (t) => {
  const { documents, news, read } = setup(t, [
    { find: '5 January.', replace: '5 January.\nAnna leads.', reason: 'New', sources: [1] },
  ]);
  news('a');
  await documents.sync();
  const results = await Promise.allSettled([documents.decide(1, 'apply'), documents.decide(1, 'apply')]);
  assert.deepEqual(results.map((result) => result.status), ['fulfilled', 'rejected']);
  assert.equal(read().match(/Anna leads/g)!.length, 1);
});

test('a document edited in the meantime is never overwritten', async (t) => {
  const { vault, documents, news, review, read, tick } = setup(t);
  news('a');
  await documents.sync();
  await documents.review();
  writeFileSync(join(vault, 'release.md'), 'Billing goes live in March.');
  tick('Apply');
  await documents.review();
  assert.equal(read(), 'Billing goes live in March.');
  assert.match(readFileSync(review, 'utf8'), /Not applied:.*has changed[\s\S]*- \[ \] Apply/);

  writeFileSync(join(vault, 'release.md'), ORIGINAL);
  await documents.decide(1, 'apply');
  writeFileSync(join(vault, 'release.md'), 'mine');
  await assert.rejects(documents.decide(1, 'undo'), /edited after the change/);
  assert.equal(read(), 'mine');
});

test('edits without a real source or an exact place are dropped', async (t) => {
  const { store, documents, news } = setup(t, [
    { find: '5 January', replace: '6 January', reason: '', sources: [9] },
    { find: '5  January', replace: '6 January', reason: '', sources: [1] },
    { find: 'e', replace: 'E', reason: '', sources: [1] },
    { find: '', replace: 'x', reason: '', sources: [1] },
  ]);
  news('a');
  assert.equal((await documents.sync()).suggested, 0);
  assert.equal(store.changes('waiting').length, 0);
});

test("Pasta's own notes are not treated as documents", async (t) => {
  const { vault, documents, news } = setup(t);
  news('a');
  await documents.sync();
  await documents.review();
  assert.deepEqual(readdirSync(join(vault, 'Pasta/Changes')), ['release change 1.md']);
  assert.deepEqual(await documents.list(), ['lunch.md', 'release.md']);
});

test('edits keep Windows line ends and special characters', () => {
  assert.equal(
    applyEdits('a\r\nb\r\nc', [{ find: 'a\nb', replace: 'a\n$& $1', reason: '', sources: [] }]),
    'a\r\n$& $1\r\nc',
  );
});
