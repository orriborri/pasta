import assert from 'node:assert/strict';
import { test } from 'node:test';
import { APICallError } from 'ai';
import { savedOverview, writeOverview } from '../src/overview.ts';
import { Reader } from '../src/reader.ts';
import { Store } from '../src/store.ts';
import { config, fakeModel, item } from './helpers.ts';

const apiError = (statusCode: number, message = 'nope') =>
  new APICallError({ message, statusCode, url: '', requestBodyValues: {}, isRetryable: false });

function setup(reply: Parameters<typeof fakeModel>[0], count = 1, changes = {}) {
  const store = new Store(':memory:');
  store.saveFetch('gmail', { items: Array.from({ length: count }, (_, n) => item({ id: `gmail-${n}` })) });
  return { store, reader: new Reader(config(changes), store, fakeModel(reply)) };
}

test('a reading gives a summary, search words and a checked to-do', async () => {
  const { store, reader } = setup(() => ({
    summary: 'The dentist wants 80 euros.',
    keywords: ['hammaslääkäri'], links: [],
    todos: [{ title: ' Pay\nthe dentist ', due: 'Friday' }, { title: ' ', due: null }],
  }));
  assert.deepEqual(await reader.readNew(), { read: 1, failed: 0 });
  assert.equal(store.search('hammaslääkäri')[0]!.summary, 'The dentist wants 80 euros.');
  assert.deepEqual(store.openTodos().map(({ title, due }) => ({ title, due })), [{ title: 'Pay the dentist', due: null }]);
});

test('the open to-dos are in the prompt, so follow-ups are not added twice', async () => {
  let prompt = '';
  const { store, reader } = setup((text) => {
    prompt = text;
    return { summary: '', keywords: [], links: [], todos: [] };
  });
  store.addTodo('Call the plumber', null);
  await reader.readNew();
  assert.match(prompt, /Call the plumber/);
});

test('the daily limit holds', async () => {
  const { store, reader } = setup(() => ({ summary: 'x', keywords: [], links: [], todos: [] }), 5, { dailyLimit: 2 });
  assert.equal((await reader.readNew()).read, 2);
  assert.equal((await reader.readNew()).read, 0);
  assert.equal(store.unread(10).length, 3);
});

test('a wrong key or empty credit stops the run and blames no item', async () => {
  for (const error of [apiError(401), apiError(400, 'Your credit balance is too low')]) {
    const { store, reader } = setup(() => { throw error; }, 3);
    const result = await reader.readNew();
    assert.equal(result.failed, 0);
    assert.ok(result.error);
    assert.ok(store.unread(10).every((waiting) => waiting.tries === 0));
  }
});

test('an answer that is not valid is tried three times, then left', async () => {
  const { store, reader } = setup(() => 'not json');
  for (let round = 0; round < 3; round++) await reader.readNew();
  assert.equal(store.getItem('gmail-0')!.state, 'failed');
});

test('the overview falls back to a plain list when Haiku is down', async () => {
  const { store, reader } = setup(() => { throw apiError(401); });
  store.addTodo('Pay the dentist', '2030-01-04');
  const { text, error } = await writeOverview(config(), store, reader);
  assert.match(text, /• Pay the dentist \(2030-01-04\)/);
  assert.ok(error);
  assert.equal(savedOverview(store)!.text, text);
});
