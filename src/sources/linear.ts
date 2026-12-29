import type { FetchResult, NewItem } from '../store.ts';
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
  comments: { nodes: { body: string; user: { name: string } | null }[] };
}
interface Answer {
  errors?: { message: string }[];
  data?: {
    viewer: {
      name: string;
      assignedIssues: { nodes: Issue[]; pageInfo: { hasNextPage: boolean; endCursor: string } };
    };
  };
}

const QUERY = `query ($after: String) {
  viewer {
    name
    assignedIssues(first: 50, after: $after, filter: { state: { type: { in: ["started", "unstarted"] } } }) {
      nodes {
        identifier title description url updatedAt dueDate priorityLabel
        state { name } project { name }
        comments(first: 20) { nodes { body user { name } } }
      }
      pageInfo { hasNextPage endCursor }
    }
  }
}`;

export class Linear {
  private key: string;
  private api: string;

  constructor(key: string, api = 'https://api.linear.app/graphql') {
    this.key = key;
    this.api = api;
  }

  private async page(after: string | null) {
    const answer = await getJson<Answer>(this.api, {
      method: 'POST',
      headers: { authorization: this.key, 'content-type': 'application/json' },
      body: JSON.stringify({ query: QUERY, variables: { after } }),
    });
    if (answer.errors?.length || !answer.data) {
      throw new Error(`Linear: ${answer.errors?.[0]?.message ?? 'empty answer'}`);
    }
    return answer.data.viewer;
  }

  async whoAmI() {
    return (await this.page(null)).name;
  }

  /** Every open issue assigned to the owner, each time. */
  async fetch(): Promise<FetchResult> {
    const items: NewItem[] = [];
    let after: string | null = null;
    do {
      const { assignedIssues } = await this.page(after);
      items.push(...assignedIssues.nodes.map(toItem));
      after = assignedIssues.pageInfo.hasNextPage ? assignedIssues.pageInfo.endCursor : null;
    } while (after);
    return { items, openSnapshot: true };
  }
}

function toItem(issue: Issue): NewItem {
  const facts = [
    `Status: ${issue.state.name}`,
    `Priority: ${issue.priorityLabel}`,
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
    read: false,
    open: true,
    links: issue.project ? [issue.project.name] : [],
  };
}
