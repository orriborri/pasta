import { daysAgo, type FetchResult, type NewItem } from '../store.ts';
import { getJson } from './http.ts';

interface Issue {
  identifier: string;
  title: string;
  description: string | null;
  url: string;
  updatedAt: string;
  dueDate: string | null;
  priorityLabel: string;
  state: { name: string };
  project: { name: string } | null;
  assignee?: { name: string } | null;
  comments: { nodes: { body: string; user: { name: string } | null }[] };
}
interface Page {
  nodes: Issue[];
  pageInfo: { hasNextPage: boolean; endCursor: string };
}
interface Answer {
  errors?: { message: string }[];
  data?: { viewer: { name: string; assignedIssues: Page }; issues?: Page };
}

const FIELDS = `
  nodes {
    identifier title description url updatedAt dueDate priorityLabel
    state { name } project { name } assignee { name }
    comments(first: 20) { nodes { body user { name } } }
  }
  pageInfo { hasNextPage endCursor }`;

const MINE = `query ($after: String) {
  viewer {
    name
    assignedIssues(first: 50, after: $after, filter: { state: { type: { in: ["started", "unstarted"] } } }) {${FIELDS}}
  }
}`;

const CHANGED = `query ($after: String, $since: DateTimeOrDuration!) {
  viewer { name }
  issues(first: 50, after: $after, filter: { updatedAt: { gte: $since } }) {${FIELDS}}
}`;

export class Linear {
  private key: string;
  private lookbackDays: number;
  private all: boolean;
  private api: string;

  /** With `all`, also every issue of your teams that changed, not only your own. */
  constructor(key: string, lookbackDays: number, all = false, api = 'https://api.linear.app/graphql') {
    this.key = key;
    this.lookbackDays = lookbackDays;
    this.all = all;
    this.api = api;
  }

  private async ask(query: string, variables: Record<string, string | null>) {
    const answer = await getJson<Answer>(this.api, {
      method: 'POST',
      headers: { authorization: this.key, 'content-type': 'application/json' },
      body: JSON.stringify({ query, variables }),
    });
    if (answer.errors?.length || !answer.data) {
      throw new Error(`Linear: ${answer.errors?.[0]?.message ?? 'empty answer'}`);
    }
    return answer.data;
  }

  private async pages(query: string, variables: Record<string, string>, pick: (data: NonNullable<Answer['data']>) => Page) {
    const issues: Issue[] = [];
    let after: string | null = null;
    do {
      const page: Page = pick(await this.ask(query, { ...variables, after }));
      issues.push(...page.nodes);
      after = page.pageInfo.hasNextPage ? page.pageInfo.endCursor : null;
    } while (after);
    return issues;
  }

  async whoAmI() {
    return (await this.ask(MINE, { after: null })).viewer.name;
  }

  /** Every open issue assigned to the owner, each time, and optionally what else changed. */
  async fetch(cursor?: string, now = new Date()): Promise<FetchResult> {
    const mine = await this.pages(MINE, {}, (data) => data.viewer.assignedIssues);
    const items = mine.map((issue) => toItem(issue, true));
    if (!this.all) return { items, openSnapshot: true };
    const known = new Set(items.map((item) => item.id));
    const since = cursor ?? daysAgo(this.lookbackDays, now).toISOString();
    const changed = await this.pages(CHANGED, { since }, (data) => data.issues!);
    items.push(...changed.map((issue) => toItem(issue, false)).filter((item) => !known.has(item.id)));
    return { items, openSnapshot: true, cursor: now.toISOString() };
  }
}

function toItem(issue: Issue, open: boolean): NewItem {
  const facts = [
    `Status: ${issue.state.name}`,
    `Priority: ${issue.priorityLabel}`,
    issue.assignee && `Assigned to: ${issue.assignee.name}`,
    issue.dueDate && `Due: ${issue.dueDate}`,
    issue.project && `Project: ${issue.project.name}`,
  ].filter(Boolean);
  const comments = issue.comments.nodes.map((c) => `${c.user?.name ?? '?'}: ${c.body}`);
  return {
    id: `linear-${issue.identifier}`,
    source: 'linear',
    title: `${issue.identifier} ${issue.title}`,
    body: [facts.join(' | '), issue.description ?? '', ...comments].join('\n\n'),
    author: '',
    url: issue.url,
    createdAt: new Date(issue.updatedAt),
    version: issue.updatedAt,
    read: true,
    open,
    links: issue.project ? [issue.project.name] : [],
  };
}
