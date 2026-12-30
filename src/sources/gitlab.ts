import { daysAgo, type FetchResult, type NewItem } from '../store.ts';
import { errorText, getJson, HttpError } from './http.ts';

interface Person {
  id: number;
  name: string;
}
interface Project {
  id: number;
  path_with_namespace: string;
}
interface Entry {
  iid: number;
  title: string;
  description: string | null;
  state: string;
  draft?: boolean;
  updated_at: string;
  due_date?: string | null;
  web_url: string;
  author: Person;
  assignees?: Person[];
  reviewers?: Person[];
}
interface Note {
  body: string;
  system: boolean;
  author: Person;
}

const PAGE = 100;
/** GitLab saves a project's last activity at most once an hour. */
const OVERLAP_MS = 2 * 3_600_000;
const KINDS = { merge_requests: '!', issues: '#' } as const;
type Kind = keyof typeof KINDS;

const iso = (date: Date) => `${date.toISOString().slice(0, 19)}Z`;

/** Merge requests and issues, with their comments, from every project you are a member of. */
export class GitLab {
  private api: string;
  private token: string;
  private lookbackDays: number;
  private only: string[];

  /** `only` limits it to groups or projects, such as `team/backend`. */
  constructor(url: string, token: string, lookbackDays: number, only: string[] = []) {
    this.api = `${url}/api/v4`;
    this.token = token;
    this.lookbackDays = lookbackDays;
    this.only = only.map((path) => path.toLowerCase());
  }

  private get<T>(path: string, params: Record<string, string> = {}): Promise<T> {
    return getJson<T>(`${this.api}${path}?${new URLSearchParams(params)}`, {
      headers: { 'private-token': this.token },
    });
  }

  private async pages<T>(path: string, params: Record<string, string>): Promise<T[]> {
    const all: T[] = [];
    for (let page = 1; ; page++) {
      const entries = await this.get<T[]>(path, { ...params, per_page: String(PAGE), page: String(page) });
      all.push(...entries);
      if (entries.length < PAGE) return all;
    }
  }

  async whoAmI() {
    return (await this.get<Person>('/user')).name;
  }

  /** What changed since the cursor, which is the start of the last complete fetch. */
  async fetch(cursor: string | undefined, now = new Date()): Promise<FetchResult> {
    const since = iso(cursor ? new Date(Date.parse(cursor) - OVERLAP_MS) : daysAgo(this.lookbackDays, now));
    const me = await this.get<Person>('/user');
    const projects = (
      await this.pages<Project>('/projects', { membership: 'true', simple: 'true', last_activity_after: since })
    ).filter(({ path_with_namespace: path }) => this.wanted(path.toLowerCase()));
    const items: NewItem[] = [];
    const warnings: string[] = [];
    for (const project of projects) {
      for (const kind of Object.keys(KINDS) as Kind[]) {
        try {
          for (const entry of await this.entries(project, kind, since)) {
            items.push(toItem(project, kind, entry, await this.comments(project, kind, entry), me.id));
          }
        } catch (error) {
          // A project can have issues or merge requests turned off, or hidden from this role.
          if (error instanceof HttpError && [403, 404].includes(error.status)) continue;
          warnings.push(`${project.path_with_namespace}: ${errorText(error)}`);
        }
      }
    }
    // After a problem the cursor stays, so the next fetch covers the same time again.
    return { items, warnings, ...(warnings.length === 0 && { cursor: iso(now) }) };
  }

  private wanted(path: string) {
    return this.only.length === 0 || this.only.some((p) => path === p || path.startsWith(`${p}/`));
  }

  private entries(project: Project, kind: Kind, since: string) {
    return this.pages<Entry>(`/projects/${project.id}/${kind}`, {
      scope: 'all',
      state: 'all',
      updated_after: since,
    });
  }

  /** The newest comments, oldest first. */
  private async comments(project: Project, kind: Kind, entry: Entry): Promise<Note[]> {
    const notes = await this.get<Note[]>(`/projects/${project.id}/${kind}/${entry.iid}/notes`, {
      sort: 'desc',
      order_by: 'created_at',
      per_page: '50',
    });
    return notes.filter((note) => !note.system).reverse();
  }
}

function toItem(project: Project, kind: Kind, entry: Entry, notes: Note[], me: number): NewItem {
  const path = project.path_with_namespace;
  const people = [entry.author, ...(entry.assignees ?? []), ...(entry.reviewers ?? [])];
  const names = (list?: Person[]) => list?.map((person) => person.name).join(', ');
  const facts = [
    `Status: ${entry.draft ? 'draft, ' : ''}${entry.state}`,
    `Project: ${path}`,
    names(entry.assignees) && `Assigned to: ${names(entry.assignees)}`,
    names(entry.reviewers) && `Reviewers: ${names(entry.reviewers)}`,
    entry.due_date && `Due: ${entry.due_date}`,
  ].filter(Boolean);
  return {
    id: `gitlab-${project.id}-${kind === 'issues' ? 'issue' : 'mr'}-${entry.iid}`,
    source: 'gitlab',
    title: `${path.split('/').at(-1)}${KINDS[kind]}${entry.iid} ${entry.title}`,
    body: [
      facts.join(' | '),
      entry.description ?? '',
      ...notes.map((note) => `${note.author.name}: ${note.body}`),
    ].join('\n\n'),
    author: entry.author.name,
    url: entry.web_url,
    createdAt: new Date(entry.updated_at),
    version: entry.updated_at,
    read: true,
    open: entry.state === 'opened' && people.some((person) => person.id === me),
    links: [path.split('/').at(-1)!],
  };
}
