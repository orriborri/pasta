import assert from 'node:assert/strict';
import { test } from 'node:test';
import { daysAgo, Store } from '../src/store.ts';
import { item } from './helpers.ts';

const save = (store: Store, ...items: ReturnType<typeof item>[]) => store.saveFetch('gmail', { items });

test('an unchanged item is saved once, a changed one is read again', () => {
  const store = new Store(':memory:');
  assert.equal(save(store, item()), 1);
  assert.equal(save(store, item()), 0);
  store.saveReading(store.unread(1)[0]!, { summary: 'Pay it', keywords: [], links: [], todos: [] });
  assert.equal(store.unread(10).length, 0);
  assert.equal(save(store, item({ version: '2', body: 'Now 90 euros' })), 1);
  assert.equal(store.unread(10).length, 1);
});

test('reading a changed item again does not offer its to-dos twice', () => {
  const store = new Store(':memory:');
  const reading = { summary: '', keywords: [], links: [], todos: [{ title: 'Pay the dentist', due: '2030-01-04' }] };
  save(store, item());
  store.saveReading(store.unread(1)[0]!, reading);
  save(store, item({ version: '2' }));
  store.saveReading(store.unread(1)[0]!, { ...reading, todos: [{ title: 'Pay dentist now', due: null }] });
  assert.deepEqual(store.openTodos().map((todo) => todo.title), ['Pay the dentist']);
});

test('old items give no to-dos', () => {
  const store = new Store(':memory:');
  save(store, item({ createdAt: daysAgo(30) }));
  store.saveReading(store.unread(1)[0]!, { summary: '', keywords: [], links: [], todos: [{ title: 'Pay', due: null }] });
  assert.equal(store.openTodos().length, 0);
});

test('search finds words, word beginnings, Finnish letters and Haiku keywords', () => {
  const store = new Store(':memory:');
  save(
    store,
    item({ id: 'a', title: 'Kylpyhuoneen remontti', body: 'Laatat saapuvat maanantaina' }),
    item({ id: 'b', title: 'Lunch', body: 'Pizza?' }),
  );
  store.saveReading(store.getItem('a')!, { summary: '', keywords: ['bathroom'], links: [], todos: [] });
  for (const query of ['remontti', 'kylpyhuone', 'BATHROOM', 'laatat pizza']) {
    assert.ok(store.search(query).some((hit) => hit.id === 'a'), query);
  }
  assert.equal(store.search('nothing').length, 0);
});

test('search survives quotes and search syntax in the query', () => {
  const store = new Store(':memory:');
  save(store, item());
  for (const query of ['"dentist', 'dentist AND', 'NEAR(dentist', "den'tist*", '', '---', 'title:dentist']) {
    assert.doesNotThrow(() => store.search(query), query);
  }
});

test('a removed item disappears from search', () => {
  const store = new Store(':memory:');
  save(store, item());
  store.saveFetch('gmail', { items: [], gone: ['gmail-1'] });
  assert.equal(store.search('dentist').length, 0);
  assert.equal(store.getItem('gmail-1'), undefined);
});

test('an issue that leaves the open list is no longer open', () => {
  const store = new Store(':memory:');
  const issue = item({ id: 'linear-A-1', source: 'linear', open: true, read: false });
  store.saveFetch('linear', { items: [issue], openSnapshot: true });
  assert.equal(store.openIssues().length, 1);
  store.saveFetch('linear', { items: [], openSnapshot: true });
  assert.equal(store.openIssues().length, 0);
});

test('a failed save keeps neither the items nor the cursor', () => {
  const store = new Store(':memory:');
  const broken = item({ id: 'x', createdAt: new Date('nonsense') });
  assert.throws(() => store.saveFetch('gmail', { items: [item(), broken], cursor: 'next' }));
  assert.equal(store.getItem('gmail-1'), undefined);
  assert.equal(store.getMeta('cursor:gmail'), undefined);
});
