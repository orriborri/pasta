import { daysAgo, type FetchResult, type NewItem } from '../store.ts';
import { errorText, getJson } from './http.ts';

interface Message {
  ts: string;
  user?: string;
  text?: string;
  subtype?: string;
  bot_id?: string;
  thread_ts?: string;
  reply_count?: number;
  files?: { name?: string }[];
}
interface Conversation {
  id: string;
  name?: string;
  user?: string;
  is_im?: boolean;
}
interface Page {
  ok: boolean;
  error?: string;
  response_metadata?: { next_cursor?: string };
}

/** Longer batches are split, so one busy channel doesn't become one giant item. */
const MAX_CHUNK = 12_000;

export class Slack {
  private names = new Map<string, string>();
  private token: string;
  private lookbackDays: number;
  private api: string;

  constructor(token: string, lookbackDays: number, api = 'https://slack.com/api') {
    this.token = token;
    this.lookbackDays = lookbackDays;
    this.api = api;
  }

  private async call<T>(method: string, params: Record<string, string> = {}): Promise<T & Page> {
    const query = new URLSearchParams(params);
    const page = await getJson<T & Page>(`${this.api}/${method}?${query}`, {
      headers: { authorization: `Bearer ${this.token}` },
    });
    if (!page.ok) throw new Error(`Slack ${method}: ${page.error}`);
    return page;
  }

  private async pages<K extends string, T>(
    method: string,
    key: K,
    params: Record<string, string>,
  ): Promise<T[]> {
    const all: T[] = [];
    let cursor = '';
    do {
      const page = await this.call<Record<K, T[]>>(method, {
        ...params,
        limit: '200',
        ...(cursor && { cursor }),
      });
      all.push(...page[key]);
      cursor = page.response_metadata?.next_cursor ?? '';
    } while (cursor);
    return all;
  }

  async whoAmI() {
    return this.call<{ user: string; team: string; url: string }>('auth.test');
  }

  private async name(user: string): Promise<string> {
    const known = this.names.get(user);
    if (known) return known;
    let name = user;
    try {
      const { user: info } = await this.call<{
        user: { real_name?: string; name?: string; profile?: { display_name?: string } };
      }>('users.info', { user });
      name = info.profile?.display_name || info.real_name || info.name || user;
    } catch {
      // Users from other workspaces can be hidden; their ID is still useful.
    }
    this.names.set(user, name);
    return name;
  }

  private async readable(text: string): Promise<string> {
    let result = text;
    for (const [mention, user] of text.matchAll(/<@([A-Z0-9]+)(?:\|[^>]*)?>/g)) {
      result = result.replaceAll(mention, `@${await this.name(user!)}`);
    }
    return result
      .replace(/<([^|>]+)\|([^>]+)>/g, '$2 ($1)')
      .replace(/<([^>]+)>/g, '$1')
      .replaceAll('&lt;', '<')
      .replaceAll('&gt;', '>')
      .replaceAll('&amp;', '&');
  }

  /** New messages per conversation. The cursor is the last seen time in each one. */
  async fetch(cursor: string | undefined): Promise<FetchResult> {
    const seen: Record<string, string> = cursor ? JSON.parse(cursor) : {};
    const start = (daysAgo(this.lookbackDays).getTime() / 1000).toFixed(6);
    const { url: team } = await this.whoAmI();
    const conversations = await this.pages<'channels', Conversation>(
      'users.conversations',
      'channels',
      { types: 'public_channel,private_channel,im,mpim', exclude_archived: 'true' },
    );
    const items: NewItem[] = [];
    const warnings: string[] = [];
    for (const conversation of conversations) {
      const label = conversation.is_im
        ? `DM with ${await this.name(conversation.user ?? conversation.id)}`
        : `#${conversation.name}`;
      try {
        const messages = await this.pages<'messages', Message>('conversations.history', 'messages', {
          channel: conversation.id,
          oldest: seen[conversation.id] ?? start,
        });
        if (messages.length === 0) continue;
        messages.reverse();
        items.push(...(await this.toItems(conversation.id, label, team, messages)));
        seen[conversation.id] = messages.at(-1)!.ts;
      } catch (error) {
        // Its cursor stays where it was, so the next fetch tries again.
        warnings.push(`${label}: ${errorText(error)}`);
      }
    }
    return { items, cursor: JSON.stringify(seen), warnings };
  }

  private async toItems(channel: string, label: string, team: string, messages: Message[]) {
    const items: NewItem[] = [];
    let lines: string[] = [];
    let authors = new Set<string>();
    let first: string | undefined;
    let last = '';
    const flush = () => {
      if (!first) return;
      items.push({
        id: `slack-${channel}-${first}`,
        source: 'slack',
        title: `${label}: ${lines[0]!.replace(/^\[.*?\] /, '').slice(0, 80)}`,
        body: lines.join('\n'),
        author: [...authors].join(', '),
        url: `${team}archives/${channel}/p${first.replace('.', '')}`,
        createdAt: new Date(Number(last) * 1000),
        version: last,
        read: true,
      });
      lines = [];
      authors = new Set();
      first = undefined;
    };
    const add = async (message: Message, indent: string) => {
      // Joins, topic changes and bots are noise here.
      if (message.bot_id || !message.user) return;
      if (message.subtype && !['file_share', 'thread_broadcast', 'me_message'].includes(message.subtype)) return;
      const author = await this.name(message.user);
      const files = (message.files ?? []).map((file) => ` [file: ${file.name}]`).join('');
      const time = new Date(Number(message.ts) * 1000).toLocaleString('sv-SE').slice(0, 16);
      lines.push(`${indent}[${time}] ${author}: ${await this.readable(message.text ?? '')}${files}`);
      authors.add(author);
      first ??= message.ts;
      if (Number(message.ts) > Number(last)) last = message.ts;
    };
    for (const message of messages) {
      await add(message, '');
      if (message.reply_count && message.thread_ts === message.ts) {
        const replies = await this.pages<'messages', Message>('conversations.replies', 'messages', {
          channel,
          ts: message.ts,
        });
        for (const reply of replies.slice(1)) await add(reply, '  ');
      }
      if (lines.join('\n').length > MAX_CHUNK) flush();
    }
    flush();
    return items;
  }
}
