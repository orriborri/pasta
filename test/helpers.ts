import { createServer, type IncomingMessage } from 'node:http';
import type { AddressInfo } from 'node:net';
import type { TestContext } from 'node:test';
import { MockLanguageModelV4 } from 'ai/test';
import { loadConfig, type Config } from '../src/config.ts';
import type { NewItem, Reading } from '../src/store.ts';

export const config = (changes: Partial<Config> = {}): Config => ({ ...loadConfig({}), ...changes });

export const item = (changes: Partial<NewItem> = {}): NewItem => ({
  id: 'gmail-1',
  source: 'gmail',
  title: 'Invoice from the dentist',
  body: 'Please pay 80 euros by Friday.',
  author: 'Dentist <info@dentist.example>',
  url: 'https://mail.example/1',
  createdAt: new Date(),
  version: '1',
  read: true,
  ...changes,
});

type Handler = (request: IncomingMessage, body: string, url: URL) => unknown;

/** A local HTTP server that answers JSON. A handler can return `{ status, json }` for an error. */
export async function fakeApi(t: TestContext, handler: Handler): Promise<string> {
  const server = createServer(async (request, response) => {
    let body = '';
    for await (const chunk of request) body += chunk;
    const result = handler(request, body, new URL(request.url!, 'http://fake')) as {
      status?: number;
      json?: unknown;
    };
    const failed = typeof result?.status === 'number' && 'json' in result;
    response
      .writeHead(failed ? result.status! : 200, { 'content-type': 'application/json' })
      .end(JSON.stringify(failed ? result.json : result));
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  t.after(() => server.close());
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}

/** A stand-in for Haiku. */
export function fakeModel(reply: (prompt: string) => Reading | string) {
  return new MockLanguageModelV4({
    doGenerate: async ({ prompt }) => {
      const result = reply(JSON.stringify(prompt));
      return {
        content: [{ type: 'text', text: typeof result === 'string' ? result : JSON.stringify(result) }],
        finishReason: { unified: 'stop', raw: undefined },
        usage: {
          inputTokens: { total: 1, noCache: 1, cacheRead: undefined, cacheWrite: undefined },
          outputTokens: { total: 1, text: 1, reasoning: undefined },
        },
        warnings: [],
      };
    },
  });
}
