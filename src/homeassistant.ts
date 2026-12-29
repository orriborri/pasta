import { randomBytes } from 'node:crypto';
import type { Config } from './config.ts';
import type { Store, Todo } from './store.ts';

interface HaItem {
  uid: string;
  summary: string;
  status: 'needs_action' | 'completed';
  due?: string | null;
  description?: string | null;
}

/** Keeps Pasta's to-dos and one Home Assistant to-do list the same. */
export class HomeAssistant {
  private config: Config;
  private store: Store;
  private queue: Promise<unknown> = Promise.resolve();

  constructor(config: Config, store: Store) {
    this.config = config;
    this.store = store;
  }

  /** Ties a Home Assistant item to its to-do. The random part tells this database from an earlier one. */
  private marker(id: number | '') {
    let database = this.store.getMeta('database');
    if (!database) {
      database = randomBytes(4).toString('hex');
      this.store.setMeta('database', database);
    }
    return `[pasta:${database}-${id}`;
  }

  get ready() {
    return Boolean(this.config.haUrl && this.config.haToken);
  }

  private async action<T>(name: string, data: object, answer = false): Promise<T> {
    const [domain, service] = name.split('.');
    const url = `${this.config.haUrl}/api/services/${domain}/${service}${answer ? '?return_response' : ''}`;
    const response = await fetch(url, {
      method: 'POST',
      headers: {
        authorization: `Bearer ${this.config.haToken}`,
        'content-type': 'application/json',
      },
      body: JSON.stringify(data),
      signal: AbortSignal.timeout(20_000),
    });
    if (!response.ok) {
      const text = (await response.text()).replace(/\s+/g, ' ').slice(0, 200);
      const hint: Record<number, string> = {
        400: ` Does the action ${name} exist?`,
        401: ' Check HA_TOKEN.',
        // Home Assistant answers 500 when the list doesn't exist.
        500: ` Does the list ${this.config.haTodo} exist?`,
      };
      throw new Error(`Home Assistant ${name} answered ${text}.${hint[response.status] ?? ''}`);
    }
    return (await response.json()) as T;
  }

  async items(): Promise<HaItem[]> {
    const entity = this.config.haTodo;
    const answer = await this.action<{ service_response?: Record<string, { items?: HaItem[] }> }>(
      'todo.get_items',
      { entity_id: entity, status: ['needs_action', 'completed'] },
      true,
    );
    const items = answer.service_response?.[entity]?.items;
    // A missing list must not look like an empty one, or every to-do would be closed.
    if (!items) throw new Error(`Home Assistant has no to-do list called ${entity}`);
    return items;
  }

  async notify(title: string, message: string) {
    if (!this.ready || !this.config.haNotify) return;
    await this.action(this.config.haNotify, { title, message });
  }

  /** Runs one at a time; two at once could add the same to-do twice. */
  sync(): Promise<void> {
    const next = this.queue.then(() => this.syncNow());
    this.queue = next.catch(() => {});
    return next;
  }

  private async syncNow() {
    if (!this.ready) return;
    const items = await this.items();
    const matched = new Set<string>();
    const added: Todo[] = [];
    for (const todo of this.store.todosToSync()) {
      const item = items.find((i) =>
        todo.ha_uid ? i.uid === todo.ha_uid : i.description?.includes(`${this.marker(todo.id)}]`),
      );
      if (item) {
        matched.add(item.uid);
        await this.reconcile(todo, item);
      } else if (todo.status !== 'open') {
        this.store.updateTodo(todo.id, { dirty: 0 });
      } else if (todo.pushed) {
        // It was there before, so the owner removed it.
        this.store.updateTodo(todo.id, { status: 'dismissed' });
      } else {
        await this.add(todo);
        added.push(todo);
      }
    }
    // Anything the owner typed straight into Home Assistant.
    for (const item of items) {
      if (matched.has(item.uid) || item.status !== 'needs_action') continue;
      const known = this.store.todoByUid(item.uid);
      if (known) {
        this.store.updateTodo(known.id, { status: 'open', title: item.summary, due: day(item) });
      } else if (!item.description?.includes(this.marker(''))) {
        const todo = this.store.addTodo(item.summary, day(item));
        this.store.updateTodo(todo.id, { ha_uid: item.uid, pushed: 1 });
      }
    }
    if (added.length > 0) await this.link(added, new Set(items.map((item) => item.uid)));
  }

  /** Save the uids of new to-dos. Some lists drop descriptions, so the title is the second choice. */
  private async link(added: Todo[], before: Set<string>) {
    const fresh = (await this.items()).filter((item) => !before.has(item.uid));
    for (const todo of added) {
      const item =
        fresh.find((i) => i.description?.includes(`${this.marker(todo.id)}]`)) ??
        fresh.find((i) => i.summary === todo.title);
      // Marked as pushed either way, so a list that behaves oddly never fills up with copies.
      this.store.updateTodo(todo.id, { pushed: 1, ha_uid: item?.uid ?? null });
    }
  }

  private async reconcile(todo: Todo, item: HaItem) {
    if (todo.dirty) {
      if (item.status !== 'completed') {
        await this.action('todo.update_item', {
          entity_id: this.config.haTodo,
          item: item.uid,
          status: 'completed',
        });
      }
      this.store.updateTodo(todo.id, { dirty: 0, pushed: 1, ha_uid: item.uid });
      return;
    }
    this.store.updateTodo(todo.id, {
      pushed: 1,
      ha_uid: item.uid,
      title: item.summary,
      due: day(item),
      status: item.status === 'completed' ? 'done' : 'open',
    });
  }

  private async add(todo: Todo) {
    await this.action('todo.add_item', {
      entity_id: this.config.haTodo,
      item: todo.title,
      description: [todo.url, `${this.marker(todo.id)}]`].filter(Boolean).join('\n'),
      ...(todo.due && { due_date: todo.due }),
    });
  }
}

const day = (item: HaItem) => item.due?.slice(0, 10) ?? null;
