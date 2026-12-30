/** All settings come from environment variables. `.env.example` explains each one. */
export function loadConfig(env: NodeJS.ProcessEnv = process.env) {
  const text = (name: string, fallback = '') => env[name]?.trim() || fallback;
  const number = (name: string, fallback: number) => {
    const value = Number(text(name, String(fallback)));
    if (!Number.isFinite(value) || value <= 0) throw new Error(`${name} must be a number above 0`);
    return value;
  };
  const overviewTime = text('OVERVIEW_TIME', '07:00');
  if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(overviewTime)) {
    throw new Error('OVERVIEW_TIME must look like 07:00');
  }
  return {
    dataDir: text('DATA_DIR', './data'),
    port: number('PORT', 3030),
    token: text('PASTA_TOKEN'),
    owner: text('PASTA_OWNER', 'the owner'),
    language: text('PASTA_LANGUAGE', 'English'),
    model: text('PASTA_MODEL', 'claude-haiku-5-5'),
    anthropicKey: text('ANTHROPIC_API_KEY'),
    syncMinutes: number('SYNC_MINUTES', 30),
    lookbackDays: number('LOOKBACK_DAYS', 14),
    dailyLimit: number('DAILY_LIMIT', 300),
    overviewTime,
    slackToken: text('SLACK_TOKEN'),
    linearKey: text('LINEAR_API_KEY'),
    linearAll: text('LINEAR_SCOPE', 'mine') === 'all',
    gitlabUrl: text('GITLAB_URL', 'https://gitlab.com').replace(/\/+$/, ''),
    gitlabToken: text('GITLAB_TOKEN'),
    gitlabOnly: text('GITLAB_ONLY').split(',').map((path) => path.trim()).filter(Boolean),
    gmailUser: text('GMAIL_USER'),
    // Google shows app passwords in groups of four with spaces.
    gmailPassword: text('GMAIL_APP_PASSWORD').replaceAll(' ', ''),
    filesDir: text('FILES_DIR'),
    reposDir: text('REPOS_DIR'),
    notesDir: text('NOTES_DIR'),
    docsDir: text('DOCS_DIR'),
    haUrl: text('HA_URL').replace(/\/+$/, ''),
    haToken: text('HA_TOKEN'),
    haTodo: text('HA_TODO', 'todo.pasta'),
    haNotify: text('HA_NOTIFY'),
  };
}

export type Config = ReturnType<typeof loadConfig>;
