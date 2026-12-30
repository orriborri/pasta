import assert from 'node:assert/strict';
import { test, type TestContext } from 'node:test';
import { HomeAssistant } from '../src/homeassistant.ts';
import { Store } from '../src/store.ts';
import { config, fakeApi } from './helpers.ts';

interface Entry { uid: string; summary: string; status: string; due?: string; description?: string }

async function setup(t: TestContext, options: { keepDescription?: boolean; missing?: boolean } = {}) {
  const list: Entry[] = [];
  let next = 1;
  const url = await fakeApi(t, (request, body, address) => {
    assert.equal(request.headers.authorization, 'Bearer secret');
    const data = JSON.parse(body);
    if (address.pathname.endsWith('get_items')) {
      return { changed_states: [], service_response: options.missing ? {} : { 'todo.pasta': { items: list } } };
    }
    if (address.pathname.endsWith('add_item')) {
      list.push({
        uid: `u${next++}`, summary: data.item, status: 'needs_action', due: data.due_date,
        ...(options.keepDescription !== false && { description: data.description }),
      });
    }
    if (address.pathname.endsWith('update_item')) {
      Object.assign(list.find((entry) => entry.uid === data.item)!, { status: data.status });
    }
    return [];
  });
  const store = new Store(':memory:');
  return { list, store, home: new HomeAssistant(config({ haUrl: url, haToken: 'secret' }), store) };
}

test('a to-do is added once, even when syncs overlap', async (t) => {
  const { list, store, home } = await setup(t);
  store.addTodo('Pay the dentist', '2030-01-04');
  await Promise.all([home.sync(), home.sync(), home.sync()]);
  assert.equal(list.length, 1);
  assert.equal(list[0]!.due, '2030-01-04');
});

test('a list without descriptions does not fill up with copies', async (t) => {
  const { list, store, home } = await setup(t, { keepDescription: false });
  store.addTodo('Pay', null);
  await home.sync();
  await home.sync();
  assert.equal(list.length, 1);
  assert.equal(store.openTodos().length, 1);
});

test('ticking, renaming and deleting in Home Assistant reach Pasta', async (t) => {
  const { list, store, home } = await setup(t);
  const [done, renamed, removed] = ['a', 'b', 'c'].map((title) => store.addTodo(title, null));
  await home.sync();
  list[0]!.status = 'completed';
  list[1]!.summary = 'b2';
  list.splice(2, 1);
  await home.sync();
  assert.equal(store.todo(done!.id)!.status, 'done');
  assert.equal(store.todo(renamed!.id)!.title, 'b2');
  assert.equal(store.todo(removed!.id)!.status, 'dismissed');
  await home.sync();
  assert.equal(list.length, 2);
});

test('finishing in Pasta ticks it in Home Assistant', async (t) => {
  const { list, store, home } = await setup(t);
  const todo = store.addTodo('a', null);
  await home.sync();
  store.updateTodo(todo.id, { status: 'done', dirty: 1 });
  await home.sync();
  assert.equal(list[0]!.status, 'completed');
  assert.equal(store.todo(todo.id)!.dirty, 0);
});

test('to-dos typed into Home Assistant are picked up, and can be reopened', async (t) => {
  const { list, store, home } = await setup(t);
  list.push({ uid: 'mine', summary: 'Buy nappies', status: 'needs_action' });
  await home.sync();
  await home.sync();
  assert.deepEqual(store.openTodos().map((todo) => todo.title), ['Buy nappies']);
  list[0]!.status = 'completed';
  await home.sync();
  assert.equal(store.openTodos().length, 0);
  list[0]!.status = 'needs_action';
  await home.sync();
  assert.equal(store.openTodos().length, 1);
});

test('a missing list never closes to-dos', async (t) => {
  const { store, home } = await setup(t, { missing: true });
  const todo = store.addTodo('a', null);
  store.updateTodo(todo.id, { pushed: 1, ha_uid: 'u1' });
  await assert.rejects(home.sync(), /no to-do list called todo.pasta/);
  assert.equal(store.todo(todo.id)!.status, 'open');
});

test('after a database reset, items of the old database are kept and not mixed up', async (t) => {
  const { list, store, home } = await setup(t);
  store.addTodo('old, done', null);
  store.addTodo('old, open', null);
  await home.sync();
  list[0]!.status = 'completed';
  const fresh = new Store(':memory:');
  const again = new HomeAssistant((home as unknown as { config: ReturnType<typeof config> }).config, fresh);
  fresh.addTodo('new', null);
  await again.sync();
  await again.sync();
  assert.deepEqual(fresh.openTodos().map((todo) => todo.title).sort(), ['new', 'old, open']);
  assert.equal(list.length, 3);
});
