import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test, type TestContext } from 'node:test';
import { strToU8, zipSync } from 'fflate';
import { Files, officeText } from '../src/sources/files.ts';
import { Git } from '../src/sources/git.ts';
import { htmlText } from '../src/sources/html.ts';
import { GitLab } from '../src/sources/gitlab.ts';
import { mailText } from '../src/sources/gmail.ts';
import { Linear } from '../src/sources/linear.ts';
import { Slack } from '../src/sources/slack.ts';
import { fakeApi } from './helpers.ts';

function folder(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), 'pasta-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

const now = Date.now() / 1000;
const ts = (secondsAgo: number) => (now - secondsAgo).toFixed(6);

test('slack: new messages become one item per conversation, with names and threads', async (t) => {
  const parent = ts(300);
  const asked: URL[] = [];
  const api = await fakeApi(t, (request, _body, url) => {
    assert.equal(request.headers.authorization, 'Bearer xoxp-test');
    asked.push(url);
    switch (url.pathname) {
      case '/auth.test':
        return { ok: true, user: 'orre', team: 'T', url: 'https://t.slack.com/' };
      case '/users.conversations':
        return url.searchParams.get('cursor')
          ? { ok: true, channels: [{ id: 'C2', name: 'locked' }] }
          : { ok: true, channels: [{ id: 'C1', name: 'dev' }], response_metadata: { next_cursor: 'p2' } };
      case '/conversations.history':
        if (url.searchParams.get('channel') === 'C2') return { ok: false, error: 'not_in_channel' };
        return {
          ok: true,
          messages: [
            { ts: ts(100), bot_id: 'B1', text: 'build passed' },
            { ts: parent, thread_ts: parent, reply_count: 1, user: 'U1', text: '<@U2> can you review? &lt;3' },
          ],
        };
      case '/conversations.replies':
        return { ok: true, messages: [{ ts: parent, user: 'U1', text: 'x' }, { ts: ts(200), user: 'U2', text: 'yes' }] };
      case '/users.info':
        return { ok: true, user: { profile: { display_name: url.searchParams.get('user') === 'U1' ? 'Anna' : 'Orre' } } };
    }
    return { ok: false, error: 'unexpected' };
  });
  const result = await new Slack('xoxp-test', 14, api).fetch(undefined);
  assert.equal(result.items.length, 1);
  const [found] = result.items;
  assert.match(found!.body, /Anna: @Orre can you review\? <3\n {2}\[.*\] Orre: yes$/);
  assert.doesNotMatch(found!.body, /build passed/);
  assert.equal(found!.url, `https://t.slack.com/archives/C1/p${parent.replace('.', '')}`);
  // The channel that failed keeps its place, and is reported.
  assert.deepEqual(Object.keys(JSON.parse(result.cursor!)), ['C1']);
  assert.match(result.warnings![0]!, /locked.*not_in_channel/);

  asked.length = 0;
  await new Slack('xoxp-test', 14, api).fetch(result.cursor);
  const history = asked.find((url) => url.pathname === '/conversations.history');
  assert.equal(history!.searchParams.get('oldest'), JSON.parse(result.cursor!).C1);
});

test('linear: follows pages and reports errors', async (t) => {
  const issue = (identifier: string) => ({
    identifier, title: 'Fix login', description: null, url: `https://linear.app/${identifier}`,
    updatedAt: '2026-12-01T10:00:00Z', dueDate: '2026-12-31', priorityLabel: 'High',
    state: { name: 'In Progress' }, project: null, comments: { nodes: [{ body: 'soon', user: null }] },
  });
  let broken = false;
  const api = await fakeApi(t, (_request, body) => {
    if (broken) return { errors: [{ message: 'Authentication required' }] };
    const { after } = JSON.parse(body).variables;
    return {
      data: { viewer: { name: 'Orre', assignedIssues: {
        nodes: [issue(after ? 'A-2' : 'A-1')],
        pageInfo: { hasNextPage: !after, endCursor: 'c1' },
      } } },
    };
  });
  const result = await new Linear('key', 14, false, api).fetch();
  assert.deepEqual(result.items.map((found) => found.id), ['linear-A-1', 'linear-A-2']);
  assert.match(result.items[0]!.body, /^Status: In Progress \| Priority: High \| Due: 2026-12-31/);
  broken = true;
  await assert.rejects(new Linear('key', 14, false, api).fetch(), /Authentication required/);
});

test('git: reads commits from normal and bare repositories', async (t) => {
  const root = folder(t);
  const repo = join(root, 'team', 'site');
  mkdirSync(repo, { recursive: true });
  const git = (...args: string[]) => execFileSync('git', args, { cwd: repo });
  git('init', '-q');
  git('-c', 'user.name=Orre', '-c', 'user.email=o@example.com', 'commit', '-q', '--allow-empty', '-m', 'Add menu', '-m', 'With icons');
  execFileSync('git', ['clone', '-q', '--bare', repo, join(root, 'copy.git')], { stdio: 'ignore' });
  const { items, warnings } = await new Git(root, 14).fetch();
  assert.deepEqual(warnings, []);
  assert.deepEqual(items.map((found) => found.title).sort(), ['[copy] Add menu', '[site] Add menu']);
  assert.equal(items[0]!.body, 'With icons');
});

test('files: skips unchanged ones, notices removed ones, ignores Synology folders', async (t) => {
  const root = folder(t);
  mkdirSync(join(root, '41 House', '@eaDir'), { recursive: true });
  writeFileSync(join(root, '41 House', 'plan.md'), 'Tiles');
  writeFileSync(join(root, '41 House', 'scan.pdf'), '%PDF');
  writeFileSync(join(root, '41 House', 'model.stl'), 'solid');
  writeFileSync(join(root, '41 House', '@eaDir', 'thumb.jpg'), 'x');
  const files = new Files(root);
  const first = await files.fetch(new Map());
  const byId = Object.fromEntries(first.items.map((found) => [found.id, found]));
  assert.deepEqual(Object.keys(byId).sort(), [
    'files-41 House/model.stl', 'files-41 House/plan.md', 'files-41 House/scan.pdf',
  ]);
  assert.equal(byId['files-41 House/plan.md']!.body, 'Tiles');
  assert.equal(byId['files-41 House/scan.pdf']!.filePath, join(root, '41 House', 'scan.pdf'));
  assert.equal(byId['files-41 House/model.stl']!.read, false);

  const known = new Map(first.items.map((found) => [found.id, found.version]));
  rmSync(join(root, '41 House', 'plan.md'));
  const second = await files.fetch(known);
  assert.deepEqual(second.items, []);
  assert.deepEqual(second.gone, ['files-41 House/plan.md']);
});

test('files: an empty folder is treated as a missing mount, not as deleted files', async (t) => {
  await assert.rejects(new Files(folder(t)).fetch(new Map([['files-a', '1']])), /Is the folder mounted/);
});

test('files: a damaged Office file is still found by name', async (t) => {
  const root = folder(t);
  writeFileSync(join(root, 'broken.docx'), 'not a zip');
  const { items } = await new Files(root).fetch(new Map());
  assert.equal(items[0]!.read, false);
});

test('office text: Word paragraphs and Excel cells', () => {
  const docx = zipSync({
    'word/document.xml': strToU8('<w:p><w:r><w:t>Hello &amp; welcome</w:t></w:r></w:p><w:p><w:t>Bye</w:t></w:p>'),
  });
  assert.equal(officeText(docx, '.docx').trim(), 'Hello & welcome\nBye');
  const xlsx = zipSync({
    'xl/sharedStrings.xml': strToU8('<sst><si><t>Rent</t></si></sst>'),
    'xl/worksheets/sheet1.xml': strToU8(
      '<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"/><c r="C1"><v>950</v></c></row>',
    ),
  });
  assert.equal(officeText(xlsx, '.xlsx'), 'Rent\t\t950');
});

test('mail text: HTML-only mails, attachments and empty mails', async () => {
  const mail = (...lines: string[]) => Buffer.from(lines.join('\r\n'));
  const html = mail(
    'Content-Type: multipart/mixed; boundary=b', '', '--b', 'Content-Type: text/html; charset=utf-8', '',
    '<style>p{}</style><p>Hei <b>äiti</b></p><p>Soita!</p>', '--b', 'Content-Type: application/pdf',
    'Content-Disposition: attachment; filename="lasku.pdf"', '', 'x', '--b--', '',
  );
  assert.equal(await mailText(html), 'Hei äiti\n\nSoita!\n\n[attachment: lasku.pdf]');
  assert.equal(await mailText(mail('Content-Type: text/plain', '', 'Hello')), 'Hello');
  assert.equal(await mailText(Buffer.alloc(0)), '');
});

test('html text: entities, hidden parts and hostile input', () => {
  assert.equal(
    htmlText('<head><title>x</title></head><STYLE>a{}</STYLE><!-- hi --><td>1&nbsp;&euro;</td><td>&#228;&#x1F600;&bogus;</td>').replace('hi --> ', ''),
    '1 € ä😀&bogus;',
  );
  assert.equal(htmlText(''), '');
  assert.equal(htmlText('a < b'), 'a < b');
  const start = performance.now();
  for (const piece of ['<', '<style>', '<div>', '&', '<!--', ' ', '\n']) htmlText(piece.repeat(500_000));
  assert.ok(performance.now() - start < 5000);
});

test('linear: "all" adds changed issues of others, which are not open for the owner', async (t) => {
  const issue = (identifier: string) => ({
    identifier, title: 'x', description: null, url: '', updatedAt: '2026-12-01T10:00:00Z', dueDate: null,
    priorityLabel: 'None', state: { name: 'Done' }, project: { name: 'Billing' }, comments: { nodes: [] },
  });
  const page = (...ids: string[]) => ({ nodes: ids.map(issue), pageInfo: { hasNextPage: false, endCursor: '' } });
  let since = '';
  const api = await fakeApi(t, (_request, body) => {
    const { query, variables } = JSON.parse(body);
    if (query.includes('assignedIssues')) return { data: { viewer: { name: 'O', assignedIssues: page('A-1') } } };
    since = variables.since;
    return { data: { viewer: { name: 'O' }, issues: page('A-1', 'A-2') } };
  });
  const { items, cursor } = await new Linear('key', 14, true, api).fetch('2026-12-01T00:00:00Z');
  assert.equal(since, '2026-12-01T00:00:00Z');
  assert.deepEqual(items.map(({ id, open }) => [id, open]), [['linear-A-1', true], ['linear-A-2', false]]);
  assert.deepEqual(items[1]!.links, ['Billing']);
  assert.ok(cursor);
});

test('gitlab: merge requests and issues with comments, only from chosen projects', async (t) => {
  const me = { id: 7, name: 'Orre' };
  const anna = { id: 8, name: 'Anna' };
  let broken = false;
  const paths: string[] = [];
  const entry = (iid: number, changes = {}) => ({
    iid, title: 'Fix login', description: 'Why', state: 'opened', updated_at: '2026-12-29T10:00:00Z',
    web_url: `https://gl/${iid}`, author: anna, ...changes,
  });
  const api = await fakeApi(t, (request, _body, url) => {
    assert.equal(request.headers['private-token'], 'glpat');
    paths.push(url.pathname + url.search);
    const path = url.pathname.replace('/api/v4', '');
    if (path === '/user') return me;
    if (path === '/projects') {
      return [{ id: 1, path_with_namespace: 'Team/shop' }, { id: 2, path_with_namespace: 'team-old/x' }];
    }
    if (path === '/projects/1/merge_requests') {
      if (broken) return { status: 502, json: {} };
      // A full first page means there may be another one.
      return url.searchParams.get('page') === '1'
        ? Array.from({ length: 100 }, (_, n) => entry(n + 1, n === 0 ? { draft: true, reviewers: [me] } : {}))
        : [entry(101, { state: 'merged', author: me })];
    }
    if (path === '/projects/1/issues') return { status: 403, json: { message: 'forbidden' } };
    if (path.endsWith('/notes')) {
      return [{ body: 'newer', system: false, author: me }, { body: 'changed label', system: true, author: me }, { body: 'older', system: false, author: anna }];
    }
    return { status: 500, json: { path } };
  });
  const gitlab = new GitLab(api, 'glpat', 14, ['team']);
  const now = new Date('2026-12-30T12:00:00Z');
  const result = await gitlab.fetch(undefined, now);
  assert.deepEqual(result.warnings, []);
  assert.equal(result.items.length, 101);
  const [first] = result.items;
  assert.equal(first!.title, 'shop!1 Fix login');
  assert.match(first!.body, /^Status: draft, opened \| Project: Team\/shop \| Reviewers: Orre\n\nWhy\n\nAnna: older\n\nOrre: newer$/);
  assert.deepEqual([0, 1, 100].map((n) => result.items[n]!.open), [true, false, false]);
  assert.ok(paths.some((path) => path.includes('scope=all') && path.includes('updated_after=2026-12-16T12')));

  assert.equal(result.cursor, '2026-12-30T12:00:00Z');
  broken = true;
  const failed = await gitlab.fetch(result.cursor, now);
  assert.equal(failed.cursor, undefined);
  assert.match(failed.warnings![0]!, /Team\/shop: .*502/);
});
