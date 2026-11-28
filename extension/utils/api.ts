import type { Settings } from './settings';

/** A page as `tabkeeper serve` takes it. Without `html`, the server fetches the page. */
export interface SentPage {
  url: string;
  title?: string;
  html?: string;
}

/** What became of the pages of a request (the server's `Received`). */
export interface Received {
  added: number;
  retried: number;
  waiting: number;
  known: number;
  duplicates: number;
  filtered: number;
  not_web: number;
  invalid: string[];
}

/** The archive, as `GET /api/status` reports it. */
export interface Status {
  version: string;
  pending: number;
  done: number;
  failed: number;
  unreachable: number;
  working: boolean;
  error: string | null;
}

/** A problem talking to the server, worded for the person using the extension. */
export class ServerError extends Error {}

async function request(settings: Settings, path: string, init: RequestInit = {}): Promise<Response> {
  if (!settings.token) {
    throw new ServerError('No token yet: copy the one `tabkeeper serve` prints into the settings.');
  }
  let url: URL;
  try {
    url = new URL(path, settings.server);
  } catch {
    throw new ServerError(`"${settings.server}" isn't a server address. It should look like http://127.0.0.1:7343.`);
  }
  let response: Response;
  try {
    response = await fetch(url, {
      ...init,
      headers: { ...init.headers, Authorization: `Bearer ${settings.token}` },
    });
  } catch {
    throw new ServerError(`Can't reach tabkeeper at ${settings.server}. Is \`tabkeeper serve\` running?`);
  }
  if (response.status === 401) {
    throw new ServerError('tabkeeper refused the token: copy the one `tabkeeper serve` prints into the settings.');
  }
  if (response.status === 403) {
    throw new ServerError('tabkeeper only answers requests to 127.0.0.1 or localhost: use one of them in the server address.');
  }
  if (!response.ok) {
    const text = (await response.text()).slice(0, 300);
    throw new ServerError(`tabkeeper answered ${response.status}${text ? `: ${text}` : ''}`);
  }
  return response;
}

export async function getStatus(settings: Settings): Promise<Status> {
  return (await request(settings, '/api/status')).json() as Promise<Status>;
}

export async function postPages(settings: Settings, pages: SentPage[]): Promise<Received> {
  const response = await request(settings, '/api/pages', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ pages }),
  });
  return response.json() as Promise<Received>;
}
