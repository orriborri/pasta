import assert from 'node:assert/strict';
import type { AddressInfo } from 'node:net';
import { test, type TestContext } from 'node:test';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';
import { Pasta } from '../src/pasta.ts';
import { serve } from '../src/server.ts';
import { Store } from '../src/store.ts';
import { config, item } from './helpers.ts';

const token = 'a-long-test-token-123';

async function setup(t: TestContext) {
  const pasta = new Pasta(config({ token }), new Store(':memory:'));
  pasta.store.saveFetch('gmail', { items: [item()] });
  const server = serve(pasta, 0);
  await new Promise((resolve) => server.once('listening', resolve));
  t.after(() => server.close());
  return { pasta, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}` };
}

test('only the right token gets in', async (t) => {
  const { url } = await setup(t);
  for (const authorization of ['', 'Bearer wrong', token]) {
    const response = await fetch(`${url}/mcp`, { method: 'POST', headers: { authorization } });
    assert.equal(response.status, 401);
  }
  assert.equal((await fetch(`${url}/health`)).status, 200);
});

test('an MCP client can search, read and manage to-dos', async (t) => {
  const { pasta, url } = await setup(t);
  const client = new Client({ name: 'test', version: '1' });
  const transport = new StreamableHTTPClientTransport(new URL(`${url}/mcp`), {
    requestInit: { headers: { authorization: `Bearer ${token}` } },
  });
  await client.connect(transport as Parameters<Client['connect']>[0]);
  t.after(() => client.close());
  const call = async (name: string, args = {}) => {
    const result = (await client.callTool({ name, arguments: args })) as {
      isError?: boolean;
      content: { text: string }[];
    };
    return result.isError ? { error: result.content[0]!.text } : JSON.parse(result.content[0]!.text);
  };
  assert.deepEqual((await client.listTools()).tools.map((tool) => tool.name).sort(), [
    'add_todo', 'daily_overview', 'decide_change', 'finish_todo', 'get_item', 'list_todos', 'related', 'search', 'status', 'suggested_changes',
  ]);
  const [hit] = await call('search', { query: 'dentist', days: 7 });
  assert.equal(hit.id, 'gmail-1');
  assert.match((await call('get_item', { id: hit.id })).text, /80 euros/);
  const { id } = await call('add_todo', { title: 'Pay', due: '2030-01-04' });
  assert.equal((await call('daily_overview')).todos[0].title, 'Pay');
  await call('finish_todo', { id });
  assert.deepEqual(await call('list_todos'), []);
  assert.ok((await call('add_todo', { title: 'x', due: '2030-02-31' })).error);
  assert.ok((await call('finish_todo', { id: 999 })).error);
  assert.equal(pasta.store.openTodos().length, 0);
});
