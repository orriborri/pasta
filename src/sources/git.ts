import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import { readdir } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { promisify } from 'node:util';
import type { FetchResult, NewItem } from '../store.ts';
import { errorText } from './http.ts';

const run = promisify(execFile);

const isRepo = (dir: string) =>
  existsSync(join(dir, '.git')) || (existsSync(join(dir, 'HEAD')) && existsSync(join(dir, 'objects')));

/** Commits from every repository up to two folders below `root`. Pasta never fetches or writes. */
export class Git {
  private root: string;
  private lookbackDays: number;

  constructor(root: string, lookbackDays: number) {
    this.root = root;
    this.lookbackDays = lookbackDays;
  }

  async repos(dir = this.root, depth = 2): Promise<string[]> {
    if (isRepo(dir)) return [dir];
    if (depth === 0) return [];
    const folders = (await readdir(dir, { withFileTypes: true })).filter(
      (entry) => entry.isDirectory() && !entry.name.startsWith('.') && !/^[@#]/.test(entry.name),
    );
    return (await Promise.all(folders.map((f) => this.repos(join(dir, f.name), depth - 1)))).flat();
  }

  async fetch(): Promise<FetchResult> {
    const items: NewItem[] = [];
    const warnings: string[] = [];
    for (const repo of await this.repos()) {
      try {
        items.push(...(await this.commits(repo)));
      } catch (error) {
        warnings.push(`${basename(repo)}: ${errorText(error)}`);
      }
    }
    return { items, warnings };
  }

  private async commits(repo: string): Promise<NewItem[]> {
    const { stdout } = await run(
      'git',
      [
        // The mounted folder usually belongs to another user than the container's.
        '-c',
        `safe.directory=${repo}`,
        '-C',
        repo,
        'log',
        '--all',
        '--no-merges',
        `--since=${this.lookbackDays} days ago`,
        '--format=%H%x00%an%x00%cI%x00%s%x00%b%x01',
      ],
      { timeout: 60_000, maxBuffer: 50_000_000 },
    );
    const name = basename(repo).replace(/\.git$/, '');
    return stdout
      .split('\x01')
      .map((commit) => commit.trim().split('\x00'))
      .filter((parts) => parts.length === 5)
      .map(([hash, author, date, subject, body]) => ({
        id: `git-${name}-${hash!.slice(0, 12)}`,
        source: 'git',
        title: `[${name}] ${subject}`,
        body: body!.trim(),
        author: author!,
        url: '',
        createdAt: new Date(date!),
        version: '1',
        read: false,
      }));
  }
}
