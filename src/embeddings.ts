import type { Config } from './config.ts';
import { errorText, getJson } from './sources/http.ts';
import type { Item, SearchOptions, Store } from './store.ts';

/** About what fits in the smallest model; Ollama cuts the rest. Longer texts are still found by their words. */
const MAX_TEXT = 6000;
/** How far down each list a result can be and still count. */
const DEPTH = 50;
/** A first run can take hours on a NAS, so each round does a part and lets the other steps go on. */
const ROUND_MINUTES = 10;

/** EmbeddingGemma is trained with these prefixes, and Ollama doesn't add them. Others take plain text. */
const isGemma = (model: string) => model.startsWith('embeddinggemma');

export function documentText(model: string, item: Item): string {
  const text = [item.summary, item.keywords, item.body].filter(Boolean).join('\n').slice(0, MAX_TEXT);
  return isGemma(model) ? `title: ${item.title || 'none'} | text: ${text}` : `${item.title}\n${text}`;
}

export const queryText = (model: string, query: string) =>
  isGemma(model) ? `task: search result | query: ${query}` : query;

/** Join two ranked lists: what is high in either comes first, what is in both comes before that. */
export function mergeRanked<T>(...lists: T[][]): T[] {
  const scores = new Map<T, number>();
  for (const list of lists) {
    list.forEach((entry, rank) => scores.set(entry, (scores.get(entry) ?? 0) + 1 / (60 + rank)));
  }
  return [...scores].sort((a, b) => b[1] - a[1]).map(([entry]) => entry);
}

/** Search by meaning, with a model that runs in Ollama at home. Without one, search is by words only. */
export class Embeddings {
  private url: string;
  private model: string;
  private store: Store;

  constructor(config: Config, store: Store) {
    this.url = config.ollamaUrl;
    this.model = config.embedModel;
    this.store = store;
  }

  get ready() {
    return this.url !== '';
  }

  /** One vector of length 1, so that comparing two is a plain sum of products. */
  async embed(input: string, seconds = 120): Promise<Float32Array> {
    const { embeddings } = await getJson<{ embeddings?: number[][] }>(`${this.url}/api/embed`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ model: this.model, input, truncate: true }),
      signal: AbortSignal.timeout(seconds * 1000),
    });
    const vector = Float32Array.from(embeddings?.[0] ?? []);
    const length = Math.hypot(...vector);
    if (!Number.isFinite(length) || length === 0) throw new Error(`${this.model} gave no usable embedding`);
    return vector.map((value) => value / length);
  }

  /** Embed what is new, newest first. */
  async sync(minutes = ROUND_MINUTES): Promise<{ done: number; error?: string }> {
    const end = Date.now() + minutes * 60_000;
    let done = 0;
    let failedInARow = 0;
    for (const n of this.store.withoutVector(this.model)) {
      if (Date.now() >= end) break;
      try {
        const item = this.store.itemByNumber(n)!;
        this.store.saveVector(n, this.model, await this.embed(documentText(this.model, item)));
        done++;
        failedInARow = 0;
      } catch (error) {
        // One odd item is skipped and tried again next time. Several in a row mean Ollama is the problem.
        if (++failedInARow >= 3) return { done, error: errorText(error) };
      }
    }
    return { done };
  }

  /** Best match first, by words and by meaning. Falls back to words alone when Ollama is away. */
  async search(query: string, options: SearchOptions = {}): Promise<Item[]> {
    if (!this.ready || !query.trim()) return this.store.search(query, options);
    let vector: Float32Array;
    try {
      vector = await this.embed(queryText(this.model, query), 20);
    } catch (error) {
      console.error('embeddings: searched by words only:', errorText(error));
      return this.store.search(query, options);
    }
    const byWords = this.store.search(query, { ...options, limit: DEPTH }).map((item) => item.n);
    const byMeaning = this.store.nearest(this.model, vector, { ...options, limit: DEPTH });
    return mergeRanked(byWords, byMeaning)
      .slice(0, options.limit ?? 10)
      .map((n) => this.store.itemByNumber(n)!);
  }
}
