import assert from 'node:assert/strict';
import { test, type TestContext } from 'node:test';
import { documentText, Embeddings, mergeRanked, queryText } from '../src/embeddings.ts';
import { Pasta } from '../src/pasta.ts';
import { daysAgo, Store } from '../src/store.ts';
import { config, fakeApi, item } from './helpers.ts';

/** Stands in for a model: one number per topic, so texts about the same topic are close. */
const TOPICS = [/tile|plumber|bathroom|kylpy/i, /pizza|lunch|food/i, /invoice|pay/i];
const meaning = (text: string) => TOPICS.map((topic) => (topic.test(text) ? 3 : 0.1));

async function setup(t: TestContext, changes: { embedModel?: string } = {}, broken: (input: string) => boolean = () => false) {
  const inputs: string[] = [];
  const ollamaUrl = await fakeApi(t, (_request, body) => {
    const { input } = JSON.parse(body);
    inputs.push(input);
    if (broken(input)) return { status: 500, json: { error: 'NaN' } };
    return { embeddings: [meaning(input)] };
  });
  const store = new Store(':memory:');
  const settings = config({ ollamaUrl, ...changes });
  return { store, inputs, settings, embeddings: new Embeddings(settings, store) };
}

const mails = [
  item({ id: 'tiles', title: 'Monday', body: 'The tiles arrive and the plumber comes at nine.' }),
  item({ id: 'lunch', title: 'Friday', body: 'Pizza?', createdAt: daysAgo(20) }),
];
const ids = (items: { id: string }[]) => items.map(({ id }) => id);

test('search finds an item that shares no word with the question', async (t) => {
  const { store, embeddings } = await setup(t);
  store.saveFetch('gmail', { items: mails });
  assert.deepEqual(await embeddings.sync(), { done: 2 });
  assert.equal(store.search('bathroom renovation').length, 0);
  assert.equal((await embeddings.search('bathroom renovation'))[0]!.id, 'tiles');
});

test('source, days and limit also hold for search by meaning', async (t) => {
  const { store, embeddings } = await setup(t);
  store.saveFetch('gmail', { items: mails });
  await embeddings.sync();
  assert.deepEqual(ids(await embeddings.search('food', { days: 7 })), ['tiles']);
  assert.deepEqual(ids(await embeddings.search('food', { limit: 1 })), ['lunch']);
  assert.deepEqual(await embeddings.search('food', { source: 'slack' }), []);
});

test('only new and changed items are embedded, and a removed one is forgotten', async (t) => {
  const { store, inputs, embeddings } = await setup(t);
  store.saveFetch('gmail', { items: mails });
  await embeddings.sync();
  assert.equal((await embeddings.sync()).done, 0);
  store.saveReading(store.getItem('lunch')!, { summary: 'An invitation', keywords: [], links: [], todos: [] });
  assert.equal((await embeddings.sync()).done, 1);
  assert.match(inputs.at(-1)!, /An invitation/);
  store.saveFetch('gmail', { items: [], gone: ['tiles'] });
  assert.deepEqual(ids(await embeddings.search('bathroom')), ['lunch']);
});

test('another model embeds everything again and never mixes with the old one', async (t) => {
  const { store, settings, embeddings } = await setup(t);
  store.saveFetch('gmail', { items: mails });
  await embeddings.sync();
  const other = new Embeddings({ ...settings, embedModel: 'bge-m3' }, store);
  assert.deepEqual(await other.search('bathroom'), []);
  assert.equal((await other.sync()).done, 2);
  assert.equal((await other.search('bathroom'))[0]!.id, 'tiles');
});

test('one odd item is skipped, and an outage stops the round', async (t) => {
  let down = false;
  const { store, embeddings } = await setup(t, {}, (input) => down || /Pizza/.test(input));
  store.saveFetch('gmail', { items: mails });
  assert.deepEqual(await embeddings.sync(), { done: 1 });
  assert.equal(store.withoutVector('embeddinggemma').length, 1);
  down = true;
  store.saveFetch('gmail', { items: [1, 2, 3, 4].map((n) => item({ id: `more-${n}` })) });
  const { done, error } = await embeddings.sync();
  assert.equal(done, 0);
  assert.match(error!, /500/);
});

test('without Ollama, or when it is down, search still works by words', async (t) => {
  t.mock.method(console, 'error', () => {});
  const store = new Store(':memory:');
  store.saveFetch('gmail', { items: mails });
  for (const ollamaUrl of ['', 'http://127.0.0.1:1']) {
    const embeddings = new Embeddings(config({ ollamaUrl }), store);
    assert.deepEqual(ids(await embeddings.search('plumber')), ['tiles'], ollamaUrl);
  }
});

test('a sync embeds new items and reports it', async (t) => {
  const { store, settings } = await setup(t);
  const pasta = new Pasta(settings, store);
  store.saveFetch('gmail', { items: mails });
  await pasta.sync();
  assert.equal(pasta.status().embeddings!.message, 'embedded 2, waiting 0');
});

test('EmbeddingGemma gets its prefixes, other models plain text, and long texts are cut', () => {
  const store = new Store(':memory:');
  store.saveFetch('gmail', { items: [item({ title: '', body: 'x'.repeat(1_000_000) })] });
  const long = store.getItem('gmail-1')!;
  assert.match(documentText('embeddinggemma:300m', long), /^title: none \| text: x/);
  assert.ok(documentText('bge-m3', long).length < 10_000);
  assert.equal(queryText('embeddinggemma', 'tiles'), 'task: search result | query: tiles');
  assert.equal(queryText('bge-m3', 'tiles'), 'tiles');
});

test('a result in both lists comes before one that is first in only one', () => {
  assert.deepEqual(mergeRanked([1, 2], [3, 2]), [2, 1, 3]);
});
