import { loadConfig } from './config.ts';
import { Pasta } from './pasta.ts';
import { serve } from './server.ts';
import { errorText } from './sources/http.ts';

const command = process.argv[2] ?? 'run';

try {
  const pasta = new Pasta(loadConfig());
  if (command === 'check') {
    process.exitCode = (await pasta.check()) ? 0 : 1;
    pasta.stop();
  } else if (command === 'run') {
    if (pasta.config.token.length < 16) {
      throw new Error('Set PASTA_TOKEN to at least 16 characters, for example from: openssl rand -hex 24');
    }
    if (Object.keys(pasta.sources).length === 0) console.warn('No source is set up yet. See .env.example.');
    if (!pasta.reader.ready) {
      console.warn('ANTHROPIC_API_KEY is not set: items are searchable, but get no summaries or to-dos.');
    }
    const server = serve(pasta, pasta.config.port);
    console.log(`Pasta listens on port ${pasta.config.port}`);
    for (const signal of ['SIGTERM', 'SIGINT'] as const) {
      process.once(signal, () => {
        server.close();
        pasta.stop();
        process.exit(0);
      });
    }
    await pasta.run();
  } else {
    throw new Error(`Unknown command "${command}". Use: run or check`);
  }
} catch (error) {
  console.error(errorText(error));
  process.exitCode = 1;
}
