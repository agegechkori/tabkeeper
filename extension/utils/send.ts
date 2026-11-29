import type { Received, SentPage } from './api';

/** What the extension needs to know of a tab. */
export interface TabInfo {
  id?: number;
  url?: string;
  title?: string;
}

/** A page's HTML is cut to this many characters; the server cuts it to 5 MB anyway. */
export const MAX_HTML_CHARS = 5_000_000;
/** Requests stay under this many characters of HTML (the server takes up to 64 MB)… */
export const MAX_BATCH_CHARS = 12_000_000;
/** …and this many pages. */
export const MAX_BATCH_PAGES = 20;
/** Tabs read at the same time. */
const READ_AT_ONCE = 4;

/** Only web pages can be archived: not browser pages, files or extension pages. */
export function isWebPage(url: string | undefined): url is string {
  return url !== undefined && /^https?:\/\//i.test(url);
}

/**
 * The tabs' pages, in tab order: each web page's URL and title, and its HTML
 * as the browser has it when `read` can get it (not from a tab that isn't
 * loaded, or a page the browser keeps scripts out of). Without HTML, the
 * server fetches the page.
 */
export async function readTabs<T extends TabInfo>(
  tabs: T[],
  read: (tab: T) => Promise<string | undefined>,
  progress: (read: number, total: number) => void | Promise<void> = () => {},
): Promise<{ pages: SentPage[]; notWeb: number }> {
  const web = tabs.filter((tab) => isWebPage(tab.url));
  const pages: SentPage[] = new Array(web.length);
  let next = 0;
  let done = 0;
  await progress(0, web.length);
  const worker = async () => {
    while (next < web.length) {
      const i = next++;
      const tab = web[i]!;
      let html: string | undefined;
      try {
        html = await read(tab);
      } catch {
        html = undefined;
      }
      pages[i] = {
        url: tab.url!,
        ...(tab.title ? { title: tab.title } : {}),
        ...(html ? { html: html.slice(0, MAX_HTML_CHARS) } : {}),
      };
      done += 1;
      await progress(done, web.length);
    }
  };
  await Promise.all(Array.from({ length: Math.min(READ_AT_ONCE, web.length) }, worker));
  return { pages, notWeb: tabs.length - web.length };
}

/** Splits pages into requests of at most `maxChars` of HTML and `maxPages` pages; a bigger page goes alone. */
export function batches(pages: SentPage[], maxChars = MAX_BATCH_CHARS, maxPages = MAX_BATCH_PAGES): SentPage[][] {
  const out: SentPage[][] = [];
  let batch: SentPage[] = [];
  let chars = 0;
  for (const page of pages) {
    const size = page.html?.length ?? 0;
    if (batch.length > 0 && (batch.length >= maxPages || chars + size > maxChars)) {
      out.push(batch);
      batch = [];
      chars = 0;
    }
    batch.push(page);
    chars += size;
  }
  if (batch.length > 0) out.push(batch);
  return out;
}

export function emptyReceived(): Received {
  return { added: 0, retried: 0, waiting: 0, known: 0, duplicates: 0, filtered: 0, not_web: 0, invalid: [], tags_later: false };
}

export function addReceived(a: Received, b: Received): Received {
  return {
    added: a.added + b.added,
    retried: a.retried + b.retried,
    waiting: a.waiting + b.waiting,
    known: a.known + b.known,
    duplicates: a.duplicates + b.duplicates,
    filtered: a.filtered + b.filtered,
    not_web: a.not_web + b.not_web,
    invalid: [...a.invalid, ...b.invalid],
    tags_later: a.tags_later || b.tags_later,
  };
}

/** Sends the pages in batches, one request after another, and adds up what the server says. */
export async function sendPages(
  pages: SentPage[],
  post: (batch: SentPage[]) => Promise<Received>,
  progress: (sent: number, total: number) => void | Promise<void> = () => {},
): Promise<Received> {
  let received = emptyReceived();
  let sent = 0;
  for (const batch of batches(pages)) {
    await progress(sent, pages.length);
    received = addReceived(received, await post(batch));
    sent += batch.length;
  }
  await progress(sent, pages.length);
  return received;
}

const count = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** What happened to the tabs, in a sentence. */
export function describe(received: Received, notWeb: number, sent: number): string {
  if (sent === 0) {
    return notWeb > 0 ? `Nothing to send: ${count(notWeb, "tab isn't a web page", "tabs aren't web pages")}.` : 'No tabs to send.';
  }
  const parts = [
    received.added && `${received.added} new`,
    received.retried && `${received.retried} that had failed, tried again`,
    received.waiting && `${received.waiting} already waiting`,
    received.known && `${received.known} already archived`,
    received.duplicates && count(received.duplicates, 'duplicate', 'duplicates'),
    received.filtered && `${received.filtered} skipped by your filter`,
    received.not_web && `${received.not_web} not web pages`,
    received.invalid.length && `${received.invalid.length} invalid`,
  ].filter(Boolean);
  const others = notWeb > 0 ? ` ${count(notWeb, "tab isn't a web page", "tabs aren't web pages")}.` : '';
  const queued = received.added + received.retried + received.waiting;
  const later =
    received.tags_later && queued > 0
      ? ` ${count(queued, 'page gets', 'pages get')} a summary only; \`tabkeeper revise-tags\` tags ${queued === 1 ? 'it' : 'them'}.`
      : '';
  return `Sent ${count(sent, 'tab', 'tabs')}: ${parts.join(', ')}.${others}${later}`;
}
