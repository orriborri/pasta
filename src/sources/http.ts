export class HttpError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/** Fetch JSON with a time limit. Waits and retries when the service says it is busy. */
export async function getJson<T>(
  url: string,
  init: RequestInit = {},
  attempts = 4,
): Promise<T> {
  for (let attempt = 1; ; attempt++) {
    const response = await fetch(url, { ...init, signal: AbortSignal.timeout(60_000) });
    if (response.status === 429 && attempt < attempts) {
      const seconds = Number(response.headers.get('retry-after')) || attempt * 5;
      await new Promise((resolve) => setTimeout(resolve, Math.min(seconds, 60) * 1000));
      continue;
    }
    if (!response.ok) {
      const text = (await response.text()).slice(0, 300);
      throw new HttpError(response.status, `${new URL(url).host} answered ${response.status}: ${text}`);
    }
    return (await response.json()) as T;
  }
}

export const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));
