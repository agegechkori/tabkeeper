import type { FilterRule, RuleList } from './filter';
import { betterSettings } from './native';
import type { Settings } from './settings';

/** A page as `tabkeeper serve` takes it. Without `html`, the server fetches the page. */
export interface SentPage {
  url: string;
  title?: string;
  html?: string;
  /** The name of its tab's group, for the lists' group rules. Left out for a tab in no group. */
  group?: string;
  /** Its tab is in a group whose name couldn't be read: the server leaves it out while there are group rules. */
  group_unknown?: boolean;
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
  /** The waiting pages get summaries only; `tabkeeper revise-tags` tags them later. */
  tags_later: boolean;
  /** Tab by tab, in the order sent. Missing from an older tabkeeper. */
  pages?: PageOutcome[];
}

/** What became of one sent page (the server's `PageOutcome`). */
export interface PageOutcome {
  /**
   * added, retried or waiting (it waits to be archived); archived (already); failed_before (failed,
   * and not tried again without the page's HTML: a page not found, behind a login or not HTML, or, with
   * an older tabkeeper, any);
   * duplicate; filtered; not_web; invalid.
   */
  outcome: string;
  /** The page as the archive knows it, to ask about it later; null if it isn't in the archive. */
  key: string | null;
  /** The server has what it needs of the page, so its tab isn't needed for it any more. */
  kept: boolean;
  /** For a duplicate: the position, in the request, of the tab its page was taken from. */
  same_as?: number;
  /** For failed_before: why it failed: not_found, blocked (a login wall or bot protection) or unsupported_type. */
  reason?: string;
}

/** Where a page is (`POST /api/pages/status`). */
export interface PageState {
  key: string;
  /** archived: summarized and saved, its note written. */
  state: 'waiting' | 'archived' | 'failed' | 'unreachable' | 'unknown';
}

/** The archive, as `GET /api/status` reports it. */
export interface Status {
  version: string;
  pending: number;
  done: number;
  failed: number;
  unreachable: number;
  /** Archived pages waiting for `tabkeeper revise-tags` to tag them. */
  waiting_for_tags?: number;
  /**
   * Whether pages are tagged as they're archived, unless a send asks for summaries only. False: the
   * server leaves every page's tags for later (`serve --tags-later`). Missing: an older tabkeeper,
   * which tags every page.
   */
  tags_at_import?: boolean;
  working: boolean;
  error: string | null;
}

/** A problem talking to the server, worded for the person using the extension. */
export class ServerError extends Error {
  constructor(
    message: string,
    /** The server's answer, when it answered with an error. */
    readonly status?: number,
    /** Other settings may work: none were set, the server can't be reached, or it refused the token. */
    readonly settingsWrong = false,
  ) {
    super(message);
  }
}

/** How to set the extension up, said after what went wrong. */
const SET_UP =
  'Run `tabkeeper connect-browsers` once to let the extension find it by itself, or copy the token `tabkeeper serve` prints into the settings.';

/**
 * A request to the server. If the settings don't work (none yet, the server can't be reached, or
 * it refused the token), it's sent once more with those `tabkeeper native-host` gives, if they
 * differ, and those are kept.
 */
async function request(settings: Settings, path: string, init: RequestInit = {}): Promise<Response> {
  try {
    return await attempt(settings, path, init);
  } catch (err) {
    if (!(err instanceof ServerError) || !err.settingsWrong) throw err;
    const better = await betterSettings(settings);
    if (!better) throw err;
    return attempt(better, path, init);
  }
}

async function attempt(settings: Settings, path: string, init: RequestInit): Promise<Response> {
  if (!settings.token) {
    throw new ServerError(`tabkeeper isn't set up yet. ${SET_UP}`, undefined, true);
  }
  let url: URL;
  try {
    url = new URL(path, settings.server);
  } catch {
    throw new ServerError(
      `"${settings.server}" isn't a server address. It should look like http://127.0.0.1:7343.`,
      undefined,
      true,
    );
  }
  let response: Response;
  try {
    response = await fetch(url, {
      ...init,
      headers: { ...init.headers, Authorization: `Bearer ${settings.token}` },
    });
  } catch {
    throw new ServerError(`Can't reach tabkeeper at ${settings.server}. Is \`tabkeeper serve\` running?`, undefined, true);
  }
  if (response.status === 401) {
    throw new ServerError(`tabkeeper refused the token. ${SET_UP}`, 401, true);
  }
  if (response.status === 403) {
    throw new ServerError('tabkeeper only answers requests to 127.0.0.1 or localhost: use one of them in the server address.');
  }
  if (!response.ok) {
    const text = (await response.text()).slice(0, 300);
    throw new ServerError(`tabkeeper answered ${response.status}${text ? `: ${text}` : ''}`, response.status);
  }
  return response;
}

/** How long the server may take to answer a question about its pages. */
const ANSWER_WAIT_MS = 20_000;

export async function getStatus(settings: Settings): Promise<Status> {
  const response = await request(settings, '/api/status', { signal: AbortSignal.timeout(ANSWER_WAIT_MS) });
  return response.json() as Promise<Status>;
}

/** Sends pages to archive; with `tagsLater`, for summaries only, their tags coming later. */
export async function postPages(settings: Settings, pages: SentPage[], tagsLater = false): Promise<Received> {
  const response = await request(settings, '/api/pages', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ pages, tags_later: tagsLater }),
  });
  const received = (await response.json()) as Received;
  // An older tabkeeper doesn't say: it tagged the pages, and it doesn't say
  // what became of each tab.
  return {
    ...received,
    tags_later: received.tags_later === true,
    pages: Array.isArray(received.pages) ? received.pages : undefined,
  };
}

/** Where each of these pages is, by the keys the server gave them. */
export async function getPageStates(settings: Settings, keys: string[]): Promise<PageState[]> {
  const response = await request(settings, '/api/pages/status', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ keys }),
    // A server that took the request and doesn't answer mustn't hold up the next checks.
    signal: AbortSignal.timeout(ANSWER_WAIT_MS),
  });
  return ((await response.json()) as { pages: PageState[] }).pages;
}

/** The server's block and allow lists; undefined from a tabkeeper that has none to give. */
export async function getFilter(settings: Settings): Promise<FilterRule[] | undefined> {
  try {
    const response = await request(settings, '/api/filter', { signal: AbortSignal.timeout(ANSWER_WAIT_MS) });
    return ((await response.json()) as { rules: FilterRule[] }).rules;
  } catch (err) {
    if (err instanceof ServerError && err.status === 404) return undefined;
    throw err;
  }
}

async function changeFilter(settings: Settings, path: string, rule: string, list: RuleList): Promise<FilterRule[]> {
  const response = await request(settings, path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ rule, list }),
    signal: AbortSignal.timeout(ANSWER_WAIT_MS),
  });
  return ((await response.json()) as { rules: FilterRule[] }).rules;
}

/** Adds a rule to a list: the server keeps it, and answers with every rule. */
export function addFilterRule(settings: Settings, rule: string, list: RuleList): Promise<FilterRule[]> {
  return changeFilter(settings, '/api/filter', rule, list);
}

/** Removes a rule added from here; the server answers with every rule. */
export function removeFilterRule(settings: Settings, rule: string, list: RuleList): Promise<FilterRule[]> {
  return changeFilter(settings, '/api/filter/remove', rule, list);
}
