import type { PageOutcome, Received, SentPage } from './api';
import type { CloseWhen } from './messages';

/** What the extension needs to know of a tab. */
export interface TabInfo {
  id?: number;
  url?: string;
  title?: string;
  pinned?: boolean;
  incognito?: boolean;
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
 * server fetches the page. `tabs` are the tabs the pages came from, in the
 * same order.
 */
export async function readTabs<T extends TabInfo>(
  tabs: T[],
  read: (tab: T) => Promise<string | undefined>,
  progress: (read: number, total: number) => void | Promise<void> = () => {},
): Promise<{ pages: SentPage[]; tabs: T[]; notWeb: number }> {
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
  return { pages, tabs: web, notWeb: tabs.length - web.length };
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
  return {
    added: 0,
    retried: 0,
    waiting: 0,
    known: 0,
    duplicates: 0,
    filtered: 0,
    not_web: 0,
    invalid: [],
    tags_later: false,
    pages: [],
  };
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
    // Tab by tab only if every answer says it, so they stay in the order sent.
    // A repeat's tab is counted within its own request: after a's.
    pages:
      a.pages && b.pages
        ? [
            ...a.pages,
            ...b.pages.map((p) => (p.same_as !== undefined ? { ...p, same_as: p.same_as + a.pages!.length } : p)),
          ]
        : undefined,
  };
}

/** Outcomes of a page that waits to be archived. */
const WAITS = ['added', 'retried', 'waiting', 'duplicate'];

/** Which sent tabs close now, which once their pages are archived, and how many stay as archived before. */
export interface ClosingPlan<T> {
  now: { tab: T; key: string }[];
  later: { tab: T; key: string }[];
  /** Tabs of pages archived before: they stay open, as the archive keeps its earlier copy. */
  archived: number;
  /**
   * Tabs that close once the server has them, but whose pages the browser couldn't give (not
   * loaded, or kept from extensions): the server fetches those pages itself, so they stay open.
   */
  fetched: number;
  /**
   * Tabs that close once the server has them, of pages that failed and are tried again from a copy
   * kept before: they stay open, as they may be needed should the page fail again.
   */
  retried: number;
  /**
   * Tabs of one page whose addresses differ after '#': they can show different things (a web
   * app's views), and the archive keeps one copy of a page, so they stay open.
   */
  views: number;
}

/** What comes after '#' in an address. */
const fragment = (url: string) => (url.includes('#') ? url.slice(url.indexOf('#') + 1) : '');

/**
 * Which sent tabs close. `pages` is the server's answer for `tabs`, tab by tab; without it (an
 * older tabkeeper), none close. A repeat of a page goes with the tab its page was taken from. A
 * pinned tab stays unless `closePinned`, and a private tab always does. So does a tab whose page
 * was archived before: what it shows now isn't what the archive keeps. A page this send queued
 * may be archived by the time a later request sends another tab of it: that tab goes with it. Tabs
 * of one page whose addresses differ after '#' stay (`ClosingPlan.views`). A tab whose page is
 * filtered, invalid, not a web page or failed before stays open too.
 */
export function planClosing<T extends TabInfo>(
  tabs: T[],
  pages: PageOutcome[] | undefined,
  close: CloseWhen,
  closePinned: boolean,
): ClosingPlan<T> {
  const plan: ClosingPlan<T> = { now: [], later: [], archived: 0, fetched: 0, retried: 0, views: 0 };
  if (close === 'never' || !pages || pages.length !== tabs.length) return plan;
  // A page another tab gave its copy of, maybe in another request, is kept.
  const keptKeys = new Set(pages.filter((p) => p.kept && p.key).map((p) => p.key));
  // Each tab's page as answered: a repeat's is the tab's its page was taken from.
  const answers = pages.map((sent) => (sent.same_as !== undefined ? (pages[sent.same_as] ?? sent) : sent));
  // Pages this send queued.
  const queued = new Set(answers.filter((p) => p.key && WAITS.includes(p.outcome)).map((p) => p.key));
  const fragments = new Map<string, Set<string>>();
  tabs.forEach((tab, i) => {
    const key = pages[i]!.key;
    if (key && tab.url) fragments.set(key, (fragments.get(key) ?? new Set()).add(fragment(tab.url)));
  });
  tabs.forEach((tab, i) => {
    const sent = pages[i]!;
    const page = answers[i]!;
    if (tab.id === undefined || tab.url === undefined || tab.incognito || (tab.pinned && !closePinned)) return;
    const archivedHere = page.outcome === 'archived' && queued.has(sent.key);
    if (page.outcome === 'archived' && !archivedHere) {
      plan.archived += 1;
    } else if (!sent.key || !(WAITS.includes(page.outcome) || archivedHere)) {
      // Filtered, invalid, failed before: it stays open.
    } else if ((fragments.get(sent.key)?.size ?? 0) > 1) {
      plan.views += 1;
    } else if (close === 'kept') {
      if (page.kept || keptKeys.has(sent.key)) plan.now.push({ tab, key: sent.key });
      // Archived from the web while this send went on: the archive keeps that copy.
      else if (archivedHere) plan.archived += 1;
      else if (page.outcome === 'retried') plan.retried += 1;
      else plan.fetched += 1;
    } else {
      plan.later.push({ tab, key: sent.key });
    }
  });
  return plan;
}

/** What closing did: tabs closed, and the counts of `ClosingPlan`. */
export interface ClosingCounts {
  closed: number;
  later: number;
  /** Tabs left open as the person switched to them after sending them. */
  inUse: number;
  /** Tabs left open as their pages ask whether to leave them: they close only if the person leaves. */
  asks: number;
  /** The browser's last tab, left open: closing it would quit some browsers. */
  last: number;
  /** Tabs the browser wouldn't close. */
  refused: number;
  archived: number;
  fetched: number;
  retried: number;
  views: number;
}

/** What closing did, to follow `describe`. */
export function describeClosing(
  { closed, later, inUse, asks, last, refused, archived, fetched, retried, views }: ClosingCounts,
  told: boolean,
): string {
  if (!told) return " This tabkeeper doesn't say which tabs it has, so none were closed: update it to close tabs.";
  const them = (n: number) => (n === 1 ? 'it' : 'them');
  const parts = [
    closed > 0 && `Closed ${count(closed, 'tab', 'tabs')}.`,
    later > 0 && `${count(later, 'tab closes', 'tabs close')} once archived.`,
    inUse > 0 && `${count(inUse, 'tab stays', 'tabs stay')} open: you switched to ${them(inUse)} after sending ${them(inUse)}.`,
    asks > 0 &&
      `${count(asks, "tab's page asks", "tabs' pages ask")} whether to leave: ${asks === 1 ? 'it closes' : 'they close'} only if you leave.`,
    last > 0 && `${count(last, 'tab stays', 'tabs stay')} open: closing the browser's last tab would close the browser.`,
    refused > 0 && `${count(refused, 'tab stays', 'tabs stay')} open: the browser wouldn't close ${them(refused)}.`,
    archived > 0 &&
      `${count(archived, 'tab stays', 'tabs stay')} open: ${archived === 1 ? 'its page was' : 'their pages were'} already archived, and the archive keeps that copy.`,
    fetched > 0 &&
      `${count(fetched, 'tab stays', 'tabs stay')} open: the browser couldn't give ${fetched === 1 ? 'its page' : 'their pages'}, so tabkeeper fetches ${fetched === 1 ? 'it' : 'them'} itself.`,
    retried > 0 &&
      `${count(retried, 'tab stays', 'tabs stay')} open: ${retried === 1 ? 'its page is' : 'their pages are'} tried again without ${retried === 1 ? 'it' : 'them'}, and ${retried === 1 ? 'it' : 'they'} may be needed should ${retried === 1 ? 'it' : 'they'} fail again.`,
    views > 0 &&
      `${count(views, 'tab stays', 'tabs stay')} open: tabs of one page whose addresses differ after # can show different things, and the archive keeps one copy of a page.`,
  ].filter(Boolean);
  return parts.length > 0 ? ` ${parts.join(' ')}` : '';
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

/**
 * What `describe` said, and how many tabs the block and allow lists kept from being read or sent:
 * by their rules (`blocked`), or as tabs in groups the browser doesn't name while the lists have
 * group rules (`unnamed`).
 */
export function describeBlocked(said: string, blocked: number, sent: number, unnamed = 0): string {
  const skipped = [
    ...(blocked > 0 ? [`${count(blocked, 'tab', 'tabs')} left out by your block and allow lists, not read or sent`] : []),
    ...(unnamed > 0
      ? [`${count(unnamed, 'tab', 'tabs')} in tab groups this browser doesn't name, left out while your lists have group rules`]
      : []),
  ];
  if (skipped.length === 0) return said;
  if (sent === 0) return `Nothing sent: ${skipped.join('; ')}.`;
  return `${said} ${skipped.map((s) => `${s.charAt(0).toUpperCase()}${s.slice(1)}.`).join(' ')}`;
}

/** What happened to the tabs, in a sentence. */
export function describe(received: Received, notWeb: number, sent: number): string {
  if (sent === 0) {
    return notWeb > 0 ? `Nothing to send: ${count(notWeb, "tab isn't a web page", "tabs aren't web pages")}.` : 'No tabs to send.';
  }
  // Pages that failed, and weren't tried again for want of the browser's copy
  // (a page not found, behind a login or not HTML; with an older tabkeeper,
  // any), are counted as known; they aren't archived.
  const failed = received.pages?.filter((page) => page.outcome === 'failed_before') ?? [];
  const because = (reason?: string) => failed.filter((page) => page.reason === reason).length;
  const archived = received.known - failed.length;
  const login = because('blocked');
  const missing = because('not_found');
  const notHtml = because('unsupported_type');
  const other = failed.length - login - missing - notHtml;
  const them = (n: number) => (n === 1 ? 'it' : 'them');
  const parts = [
    received.added && `${received.added} new`,
    received.retried && `${received.retried} that had failed, tried again`,
    received.waiting && `${received.waiting} already waiting`,
    archived && `${archived} already archived`,
    login && `${login} behind a login, not tried again without the page (send ${them(login)} again with the ${login === 1 ? 'tab' : 'tabs'} loaded)`,
    missing && `${missing} not found before, not tried again`,
    notHtml && count(notHtml, 'page tabkeeper can\'t read, such as a PDF', 'pages tabkeeper can\'t read, such as PDFs'),
    other && `${other} that had failed, not tried again without the page (send ${them(other)} again with the ${other === 1 ? 'tab' : 'tabs'} loaded)`,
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
