import type { LanguageModel } from 'ai';
import type { Config } from './config.ts';
import { HomeAssistant } from './homeassistant.ts';
import { Documents } from './documents.ts';
import { Notes } from './notes.ts';
import { Pages } from './pages.ts';
import { dayItems, savedOverview, writeOverview } from './overview.ts';
import { localDate, Reader } from './reader.ts';
import { Files } from './sources/files.ts';
import { Git } from './sources/git.ts';
import { GitLab } from './sources/gitlab.ts';
import { Gmail } from './sources/gmail.ts';
import { errorText } from './sources/http.ts';
import { Linear } from './sources/linear.ts';
import { Slack } from './sources/slack.ts';
import { Store, type FetchResult, type SourceName } from './store.ts';

interface Source {
  fetch: () => Promise<FetchResult>;
  check: () => Promise<string>;
}

export interface StepStatus {
  at: string;
  ok: boolean;
  message: string;
}

const log = (step: string, message: string) => console.log(`${new Date().toISOString()} ${step}: ${message}`);

/** The whole service: fetch, let Haiku read, keep the to-do list and overview up to date. */
export class Pasta {
  readonly config: Config;
  readonly store: Store;
  readonly reader: Reader;
  readonly home: HomeAssistant;
  readonly notes: Notes | undefined;
  readonly documents: Documents | undefined;
  readonly sources: Partial<Record<SourceName, Source>> = {};
  private stopped = false;

  constructor(config: Config, store = new Store(config.dataDir), model?: LanguageModel) {
    this.config = config;
    this.store = store;
    this.reader = new Reader(config, store, model);
    this.home = new HomeAssistant(config, store);
    this.notes = config.notesDir ? new Notes(config.notesDir, store) : undefined;
    this.documents = config.docsDir
      ? new Documents(config.docsDir, store, this.reader, this.notes)
      : undefined;
    const cursor = (name: SourceName) => store.getMeta(`cursor:${name}`);
    if (config.slackToken) {
      const slack = new Slack(config.slackToken, config.lookbackDays);
      this.sources.slack = {
        fetch: () => slack.fetch(cursor('slack')),
        check: async () => {
          const me = await slack.whoAmI();
          return `${me.user} in ${me.team}`;
        },
      };
    }
    if (config.gmailUser && config.gmailPassword) {
      const gmail = new Gmail(config.gmailUser, config.gmailPassword, config.lookbackDays);
      this.sources.gmail = { fetch: () => gmail.fetch(cursor('gmail')), check: () => gmail.whoAmI() };
    }
    if (config.linearKey) {
      const linear = new Linear(config.linearKey, config.lookbackDays, config.linearAll);
      this.sources.linear = { fetch: () => linear.fetch(cursor('linear')), check: () => linear.whoAmI() };
    }
    if (config.gitlabToken) {
      const gitlab = new GitLab(config.gitlabUrl, config.gitlabToken, config.lookbackDays, config.gitlabOnly);
      this.sources.gitlab = { fetch: () => gitlab.fetch(cursor('gitlab')), check: () => gitlab.whoAmI() };
    }
    if (config.reposDir) {
      const git = new Git(config.reposDir, config.lookbackDays);
      this.sources.git = {
        fetch: () => git.fetch(),
        check: async () => `${(await git.repos()).length} repositories`,
      };
    }
    if (config.filesDir) {
      const files = new Files(config.filesDir);
      this.sources.files = {
        fetch: () => files.fetch(store.versions('files')),
        check: async () => `${await files.count()} files`,
      };
    }
  }

  private report(step: string, ok: boolean, message: string) {
    const status: StepStatus = { at: new Date().toISOString(), ok, message };
    const before = this.store.getMeta(`status:${step}`);
    this.store.setMeta(`status:${step}`, JSON.stringify(status));
    const repeated = before !== undefined && (JSON.parse(before) as StepStatus).message === message;
    if (!repeated || !ok) log(step, message);
  }

  status(): Record<string, StepStatus> {
    const steps = [...Object.keys(this.sources), 'haiku', 'notes', 'documents', 'home-assistant', 'overview'];
    return Object.fromEntries(
      steps.flatMap((step) => {
        const saved = this.store.getMeta(`status:${step}`);
        return saved ? [[step, JSON.parse(saved)]] : [];
      }),
    );
  }

  /** One round. A source that fails never stops the others. */
  async sync() {
    for (const [name, source] of Object.entries(this.sources) as [SourceName, Source][]) {
      try {
        const result = await source.fetch();
        const changed = this.store.saveFetch(name, result);
        const warnings = result.warnings ?? [];
        this.report(
          name,
          warnings.length === 0,
          [`${changed} new or changed`, ...warnings.slice(0, 5)].join('; '),
        );
      } catch (error) {
        this.report(name, false, errorText(error));
      }
    }
    if (this.reader.ready) {
      const { read, failed, error } = await this.reader.readNew();
      const waiting = this.store.counts().reduce((sum, row) => sum + (row.state === 'new' ? row.count : 0), 0);
      this.report(
        'haiku',
        !error,
        `read ${read}, failed ${failed}, waiting ${waiting}${error ? `; stopped: ${error}` : ''}`,
      );
    }
    if (this.notes) {
      try {
        const { written, kept } = await this.notes.sync();
        const pages = await new Pages(this.store, this.reader, this.notes).sync();
        this.report(
          'notes',
          !pages.error,
          `wrote ${written}, left ${kept} that you changed, updated ${pages.written} pages${pages.error ? `; stopped: ${pages.error}` : ''}`,
        );
      } catch (error) {
        this.report('notes', false, errorText(error));
      }
    }
    if (this.documents) {
      try {
        const { suggested, error } = await this.documents.sync();
        this.report('documents', !error, `suggested ${suggested} changes${error ? `; stopped: ${error}` : ''}`);
      } catch (error) {
        this.report('documents', false, errorText(error));
      }
    }
    await this.reviewChanges();
    await this.syncTodos();
  }

  /** Acts on changes that were ticked in the vault. */
  async reviewChanges() {
    try {
      await this.documents?.review();
    } catch (error) {
      this.report('documents', false, errorText(error));
    }
  }

  async syncTodos() {
    if (!this.home.ready) return;
    try {
      await this.home.sync();
      this.report('home-assistant', true, 'to-do list is up to date');
    } catch (error) {
      this.report('home-assistant', false, errorText(error));
    }
  }

  /** Once a day, at or after the set time. */
  async overviewIfDue(now = new Date()) {
    const time = now.toLocaleTimeString('sv-SE').slice(0, 5);
    if (time < this.config.overviewTime || savedOverview(this.store)?.date === localDate(now)) return;
    const { text, error } = await writeOverview(this.config, this.store, this.reader);
    try {
      const { items, commits } = dayItems(this.store, now);
      await this.notes?.day(localDate(now), text, items, commits);
    } catch (failure) {
      this.report('notes', false, errorText(failure));
    }
    try {
      await this.home.notify('Pasta', text);
      this.report('overview', !error, error ? `sent without Haiku: ${error}` : 'ready');
    } catch (failure) {
      this.report('overview', false, `written but not sent: ${errorText(failure)}`);
    }
  }

  async run() {
    let nextSync = 0;
    while (!this.stopped) {
      try {
        if (Date.now() >= nextSync) {
          nextSync = Date.now() + this.config.syncMinutes * 60_000;
          await this.sync();
        } else {
          await this.reviewChanges();
          await this.syncTodos();
        }
        await this.overviewIfDue();
      } catch (error) {
        log('pasta', errorText(error));
      }
      await new Promise((resolve) => setTimeout(resolve, 60_000));
    }
  }

  stop() {
    this.stopped = true;
    this.store.db.close();
  }

  /** Try every connection once and say in plain words what works. */
  async check(): Promise<boolean> {
    let good = true;
    const line = async (name: string, setting: string, on: boolean, work: () => Promise<string>) => {
      if (!on) return console.log(`-   ${name}: off (${setting} is not set)`);
      try {
        console.log(`OK  ${name}: ${await work()}`);
      } catch (error) {
        good = false;
        console.log(`NO  ${name}: ${errorText(error)}`);
      }
    };
    const settings = {
      slack: 'SLACK_TOKEN',
      gmail: 'GMAIL_USER and GMAIL_APP_PASSWORD',
      linear: 'LINEAR_API_KEY',
      gitlab: 'GITLAB_TOKEN',
      git: 'REPOS_DIR',
      files: 'FILES_DIR',
    } satisfies Record<SourceName, string>;
    for (const [name, setting] of Object.entries(settings) as [SourceName, string][]) {
      const source = this.sources[name];
      await line(name, setting, Boolean(source), () => source!.check());
    }
    await line('haiku', 'ANTHROPIC_API_KEY', this.reader.ready, async () => {
      await this.reader.write('Say OK.', 'Answer with one word.');
      return this.config.model;
    });
    await line('notes', 'NOTES_DIR', Boolean(this.notes), async () => {
      await this.notes!.open();
      return this.config.notesDir;
    });
    await line('documents', 'DOCS_DIR', Boolean(this.documents), async () => {
      return `${(await this.documents!.list()).length} Markdown documents`;
    });
    await line('home assistant', 'HA_URL and HA_TOKEN', this.home.ready, async () => {
      return `${this.config.haTodo} has ${(await this.home.items()).length} items`;
    });
    return good;
  }
}
