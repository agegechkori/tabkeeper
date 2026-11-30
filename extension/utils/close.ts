import { browser, type Browser } from 'wxt/browser';
import { getPageStates } from './api';
import {
  closePinnedItem,
  loadSettings,
  reopenItem,
  sessionItem,
  watchedItem,
  type ClosedTab,
  type Reopen,
  type SendRef,
  type Watched,
} from './settings';

/** The alarm that checks the tabs waiting for their pages to be archived. */
export const WATCH_ALARM = 'tabkeeper:watch';
/** A tab whose page isn't archived after this long stops waiting, and stays open. */
export const WATCH_FOR_MS = 24 * 60 * 60 * 1000;

let queue: Promise<unknown> = Promise.resolve();

/** Runs `update` after the ones before it, so two changes to the same list can't undo each other. */
function exclusive<T>(update: () => Promise<T>): Promise<T> {
  const run = queue.then(update, update);
  queue = run.catch(() => undefined);
  return run;
}

let session: Promise<string> | undefined;

/**
 * This browser session's id, made at its first use. It lives in `storage.session`, which the
 * browser empties when it starts again (tab and window ids start again too) and when the extension
 * is updated, so a tab or window id kept with another session's id can't be trusted.
 */
export function currentSession(): Promise<string> {
  session ??= (async () => {
    const saved = await sessionItem.getValue();
    if (saved) return saved;
    const id = crypto.randomUUID();
    await sessionItem.setValue(id);
    return id;
  })().catch((err: unknown) => {
    // Asked again next time.
    session = undefined;
    throw err;
  });
  return session;
}

/** A new send, for "Reopen". */
export function newSend(): SendRef {
  return { id: crypto.randomUUID(), at: Date.now() };
}

/**
 * Whether a sent tab may close: it still shows the address that was sent and isn't on its way to
 * another (Chrome's `pendingUrl`: a link just clicked), it isn't in a private window (closing and
 * reopening it would put its address in the normal history), and it isn't pinned unless pinned
 * tabs may close.
 */
function mayClose(tab: Browser.tabs.Tab | undefined, url: string, closePinned: boolean): tab is Browser.tabs.Tab {
  return (
    tab !== undefined &&
    tab.url === url &&
    (tab.pendingUrl === undefined || tab.pendingUrl === url) &&
    !tab.incognito &&
    (closePinned || !tab.pinned)
  );
}

let closingQueue: Promise<unknown> = Promise.resolve();

/** Runs `job` once the closings and reopenings before it are done, so they run one at a time. */
function inTurn<T>(job: () => Promise<T>): Promise<T> {
  const run = closingQueue.then(job, job);
  closingQueue = run.catch(() => undefined);
  return run;
}

/**
 * Why a tab about to close doesn't: `later`, to be tried again (`Closed.stuck`), or `stays`, for
 * good. Asked right before each tab closes.
 */
export type Keep = 'later' | 'stays' | undefined;

/**
 * Closes these tabs of `send`, each if it may (`mayClose`), the person hasn't switched to it since
 * the send started, and `keep` doesn't keep it, all checked again right before it closes. The
 * browser's last tab stays open, as closing it would quit some browsers. A tab whose page asks
 * whether to leave it is left to the person: it closes only if they leave, and then the browser's
 * own reopen brings it back. Each tab is remembered for "Reopen" right before it closes, with
 * where it is then, as they close one after another: undoing the closes in reverse puts each
 * back. The first tab to close of a send newer than the one "Reopen" holds replaces it. Closings
 * and reopenings run one at a time, so two can't close the last tabs between them, and "Reopen"
 * doesn't reopen a tab that hasn't closed yet.
 */
export function closeTabs(
  sent: { id: number; url: string }[],
  send: SendRef,
  keep: (tab: Browser.tabs.Tab) => Keep | Promise<Keep> = () => undefined,
): Promise<Closed> {
  return inTurn(() => closeNow(sent, send, keep));
}

/**
 * How long closing a tab may take before the next one goes on: its page can ask whether to leave
 * it, and the person may not answer for a while, or at all.
 */
export const REMOVE_WAIT_MS = 5000;
/** How long a tab may take to be gone once its close is over, or waited for. */
export const SETTLE_MS = 2000;
/** Whether the browser edits no tabs for now, as Chrome while a tab is dragged. */
const refusedForNow = (err: unknown) => /cannot be edited/i.test(err instanceof Error ? err.message : String(err));

const isOpen = (id: number) =>
  browser.tabs.get(id).then(
    () => true,
    () => false,
  );

/**
 * Closes a tab, and says what came of it: `closed`; `asks`, still open as its page asks whether
 * to leave it (Chrome waits for the answer, Firefox says the tab closed); `stuck`, refused for now
 * (Chrome, while a tab is dragged); `stays`, refused otherwise; `gone`, closed meanwhile by
 * someone else.
 */
async function removeTab(id: number): Promise<'closed' | 'asks' | 'stuck' | 'stays' | 'gone'> {
  let refusal: unknown;
  const removal = browser.tabs.remove(id).then(
    () => true,
    (err: unknown) => {
      refusal = err;
      return false;
    },
  );
  let timer: ReturnType<typeof setTimeout> | undefined;
  const waited = new Promise<undefined>((resolve) => {
    timer = setTimeout(() => resolve(undefined), REMOVE_WAIT_MS);
  });
  const done = await Promise.race([removal, waited]);
  clearTimeout(timer);
  if (done === false) {
    if (!(await isOpen(id))) return 'gone';
    return refusedForNow(refusal) ? 'stuck' : 'stays';
  }
  // A moment more: Firefox says it closed before the window whose last
  // tab this was has, and a page can be slow to close without asking.
  for (let tries = 0; tries < SETTLE_MS / 100 && (await isOpen(id)); tries++) {
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  return (await isOpen(id)) ? 'asks' : 'closed';
}

/** Whether this is the only tab the browser has, as far as this extension can see: undefined if it can't tell. */
async function lastTab(tab: Browser.tabs.Tab): Promise<boolean | undefined> {
  const all = await browser.tabs.query({}).catch(() => undefined);
  return all?.every((t) => t.id === tab.id);
}

/** Firefox only: a tab's container, other than the default one. */
function containerOf(tab: Browser.tabs.Tab): string | undefined {
  const store = (tab as Browser.tabs.Tab & { cookieStoreId?: string }).cookieStoreId;
  return store && store !== 'firefox-default' ? store : undefined;
}

async function closeNow(
  sent: { id: number; url: string }[],
  send: SendRef,
  keep: (tab: Browser.tabs.Tab) => Keep | Promise<Keep>,
): Promise<Closed> {
  const result: Closed = { closed: 0, asks: [], last: [], stays: 0, stuck: [], used: 0 };
  if (sent.length === 0) return result;
  const closePinned = await closePinnedItem.getValue().catch(() => false);
  const closing: Browser.tabs.Tab[] = [];
  for (const { id, url } of sent) {
    const tab = await browser.tabs.get(id).catch(() => undefined);
    if (!mayClose(tab, url, closePinned)) continue;
    if (switchedTo(id, send.at)) result.used += 1;
    else closing.push(tab);
  }
  if (closing.length === 0) return result;
  const here = await currentSession();
  // The list this send's first close replaced, as it's newer: back if none
  // of its tabs closes.
  let replaced: Reopen | undefined;
  const written: ClosedTab[] = [];
  const closed = new Set<string>();
  try {
    for (const tab of closing) {
      const id = tab.id!;
      // As it is now: not if it's gone, switched to meanwhile (maybe while
      // the tabs before it closed), gone to another page, or kept.
      const current = await browser.tabs.get(id).catch(() => undefined);
      if (!mayClose(current, tab.url!, closePinned)) continue;
      if (switchedTo(id, send.at)) {
        result.used += 1;
        continue;
      }
      const why = await keep(current);
      if (why === 'later') result.stuck.push(id);
      if (why !== undefined) continue;
      const last = await lastTab(current);
      if (last !== false) {
        // The browser's last tab, or it can't tell: it stays.
        if (last) result.last.push(id);
        else result.stays += 1;
        continue;
      }
      const inWindow = await browser.tabs.query({ windowId: current.windowId }).catch(() => undefined);
      // The latest read of where it is.
      const at = inWindow?.find((t) => t.id === id) ?? current;
      const store = containerOf(at);
      const record: ClosedTab = {
        id: crypto.randomUUID(),
        url: tab.url!,
        tabId: id,
        windowId: at.windowId,
        index: at.index,
        windowTabs: inWindow?.length ?? at.index + 1,
        pinned: at.pinned,
        session: here,
        ...(store ? { cookieStoreId: store } : {}),
      };
      // Kept before it closes, in case the closing stops part way:
      // "Reopen" leaves out a tab that's still open.
      await exclusive(async () => {
        const list = await reopenItem.getValue();
        if (list.send !== send.id && send.at > list.sentAt) {
          replaced = list;
          await reopenItem.setValue({ send: send.id, sentAt: send.at, tabs: [record] });
        } else {
          await reopenItem.setValue({ ...list, tabs: [...list.tabs, record] });
        }
      });
      written.push(record);
      // The tab the browser makes active in this one's place isn't one the
      // person switched to, whichever of the two events comes first.
      noteRemoved(at.windowId);
      const outcome = await removeTab(id);
      if (outcome === 'closed') {
        result.closed += 1;
        closed.add(record.id);
      }
      if (outcome === 'asks') result.asks.push(id);
      if (outcome === 'stays') result.stays += 1;
      if (outcome === 'stuck') result.stuck.push(id);
    }
  } finally {
    // A tab that didn't close has nothing to reopen; a send that closed
    // none leaves "Reopen" to the one before.
    const dropped = new Set(written.filter((r) => !closed.has(r.id)).map((r) => r.id));
    const before = result.closed === 0 ? replaced : undefined;
    if (dropped.size > 0 || before !== undefined) {
      await exclusive(async () => {
        const list = await reopenItem.getValue();
        if (before !== undefined && list.send === send.id) {
          await reopenItem.setValue(before);
        } else {
          await reopenItem.setValue({ ...list, tabs: list.tabs.filter((r) => !dropped.has(r.id)) });
        }
      });
    }
  }
  return result;
}

/** What `closeTabs` did. */
export interface Closed {
  /** How many tabs it closed. */
  closed: number;
  /**
   * The tabs left open as their pages ask whether to leave them: the person decides, so none of
   * them should be closed again for an earlier send (`forgetWatched`).
   */
  asks: number[];
  /** The tab it left open as the browser's last, if any: a check keeps a waiting one waiting. */
  last: number[];
  /** How many the browser wouldn't close, for a reason other than a drag, or that it couldn't check. */
  stays: number;
  /** The tabs to try again later: refused for now (while a tab is dragged), or kept `later`. */
  stuck: number[];
  /** How many it left open as the person switched to them. */
  used: number;
}

/**
 * The order one window's closed tabs were in, from the order they closed (`tabs`), where each was
 * then, and how many tabs the window had then. Played back from the last one closed, each goes
 * back where it was among the window's tabs, with stand-ins for the tabs that didn't close.
 */
export function windowOrder(tabs: ClosedTab[]): ClosedTab[] {
  const slots: (ClosedTab | undefined)[] = [];
  for (const tab of [...tabs].reverse()) {
    const others = (tab.windowTabs ?? slots.length + 1) - 1;
    // Tabs opened or closed meanwhile, but not by tabkeeper: stand-ins added or taken away.
    while (slots.length < others) slots.push(undefined);
    for (let i = slots.length - 1; i >= 0 && slots.length > others; i--) {
      if (slots[i] === undefined) slots.splice(i, 1);
    }
    slots.splice(Math.min(tab.index ?? slots.length, slots.length), 0, tab);
  }
  return slots.filter((t): t is ClosedTab => t !== undefined);
}

const container = (tab: ClosedTab) => (tab.cookieStoreId ? { cookieStoreId: tab.cookieStoreId } : {});

/**
 * Firefox opens a tab in a container only for an extension with the "cookies" permission, which
 * this one doesn't ask for: refused, the tab opens without it.
 */
async function inContainer<T>(tab: ClosedTab, open: (props: { cookieStoreId?: string }) => Promise<T>): Promise<T> {
  if (!tab.cookieStoreId) return open({});
  try {
    return await open(container(tab));
  } catch {
    return open({});
  }
}

/**
 * Reopens the tabs "Reopen" holds, undoing the closes in reverse so each goes back where it was.
 * A tab whose window is gone, or closed in an earlier browser session, goes to a new window with
 * the others of its window. A tab that can't be reopened stays on the list. Returns how many
 * reopened.
 */
export function reopenClosed(): Promise<number> {
  return inTurn(reopenNow);
}

async function reopenNow(): Promise<number> {
  const list = await exclusive(async () => {
    const taken = await reopenItem.getValue();
    await reopenItem.setValue({ ...taken, tabs: [] });
    return taken;
  });
  const reopened = new Set<string>();
  // Still open, as the closing stopped before it: nothing to reopen.
  const open = new Set<string>();
  try {
    const here = await currentSession();
    const windows = new Set((await browser.windows.getAll()).map((w) => w.id));
    const homeless = new Map<string, ClosedTab[]>();
    for (const tab of [...list.tabs].reverse()) {
      if (tab.session === here && tab.tabId !== undefined && (await isOpen(tab.tabId))) {
        open.add(tab.id);
        continue;
      }
      if (tab.session === here && tab.windowId !== undefined && windows.has(tab.windowId)) {
        try {
          await inContainer(tab, (props) =>
            browser.tabs.create({
              url: tab.url,
              windowId: tab.windowId,
              index: tab.index,
              pinned: tab.pinned,
              active: false,
              ...props,
            }),
          );
          reopened.add(tab.id);
          continue;
        } catch {
          // Its window can't take it: a new one.
        }
      }
      const group = `${tab.session} ${tab.windowId}`;
      homeless.set(group, [tab, ...(homeless.get(group) ?? [])]);
    }
    for (const tabs of homeless.values()) {
      // `tabs` are in the order they closed: they come back in the order they
      // were in their window.
      const [first, ...rest] = windowOrder(tabs);
      const window = await inContainer(first!, (props) => browser.windows.create({ url: first!.url, ...props }));
      reopened.add(first!.id);
      const firstTab = window?.tabs?.[0]?.id;
      if (first!.pinned && firstTab !== undefined) await browser.tabs.update(firstTab, { pinned: true }).catch(() => undefined);
      for (const tab of rest) {
        await inContainer(tab, (props) =>
          browser.tabs.create({ url: tab.url, windowId: window?.id, pinned: tab.pinned, active: false, ...props }),
        );
        reopened.add(tab.id);
      }
    }
  } finally {
    // What wasn't reopened, whatever stopped it, stays on the list.
    const left = list.tabs.filter((tab) => !reopened.has(tab.id) && !open.has(tab.id));
    if (left.length > 0) {
      await exclusive(async () => {
        const now = await reopenItem.getValue();
        await reopenItem.setValue({ ...now, tabs: [...left, ...now.tabs] });
      });
    }
  }
  return reopened.size;
}

/** When each tab was last made the active tab by the person, while the background runs. */
const activated = new Map<number, number>();
/** When a tab of each window last closed: the browser then makes another tab active itself. */
const removed = new Map<number, number>();
/** An activation this soon after a close in its window is the browser's, not the person's. */
const AFTER_CLOSE_MS = 1000;

/**
 * Waits for these tabs' pages to be archived, to close them then. A tab switched to since it was
 * sent is in use: it doesn't wait. Returns how many wait.
 */
export function watch(entries: Watched[]): Promise<number> {
  const waiting = entries.filter((w) => !usedSince(w));
  if (waiting.length === 0) return Promise.resolve(0);
  return exclusive(async () => {
    await watchedItem.setValue([...(await watchedItem.getValue()), ...waiting]);
    // Set again, the alarm would start its half minute over: sends in a row
    // would put off every check.
    if (!(await browser.alarms.get(WATCH_ALARM))) await browser.alarms.create(WATCH_ALARM, { periodInMinutes: 0.5 });
    return waiting.length;
  });
}

/** Stops these tabs waiting, whatever sent them: their pages asked whether to leave them, and the person decides. */
export function forgetWatched(tabIds: number[]): Promise<void> {
  if (tabIds.length === 0) return Promise.resolve();
  return exclusive(async () => {
    const list = await watchedItem.getValue();
    const rest = list.filter((w) => !tabIds.includes(w.tabId));
    if (rest.length !== list.length) await watchedItem.setValue(rest);
  });
}

/** Whether the person switched to the tab at or after `since`, as far as this background knows. */
const switchedTo = (tabId: number, since: number) => (activated.get(tabId) ?? 0) >= since;

/** Whether the person switched to the tab since it was sent. */
const usedSince = (w: Watched) => switchedTo(w.tabId, w.since);

/** Forgets the switches and closes seen so far, as a background that starts anew does (tests). */
export function forgetSwitches(): void {
  activated.clear();
  removed.clear();
}

/** A tab of this window closed: the next activation in it may be the browser's. */
export function noteRemoved(windowId: number): void {
  removed.set(windowId, Date.now());
}

/** A tab made the active tab after it was sent is in use: if it waits, it stays open. */
export function noteActivated(tabId: number, windowId: number): Promise<void> {
  const now = Date.now();
  if (now - (removed.get(windowId) ?? 0) < AFTER_CLOSE_MS) return Promise.resolve();
  activated.set(tabId, now);
  return exclusive(async () => {
    const list = await watchedItem.getValue();
    if (!list.some((w) => w.tabId === tabId && !w.used)) return;
    await watchedItem.setValue(list.map((w) => (w.tabId === tabId ? { ...w, used: true } : w)));
  });
}

/**
 * When the background starts: forgets waiting tabs of another browser session (their ids may
 * stand for other tabs now), and makes sure the check runs while any wait.
 */
export async function resumeWatching(): Promise<void> {
  const here = await currentSession();
  await exclusive(async () => {
    const all = await watchedItem.getValue();
    const live = all.filter((w) => w.session === here);
    if (live.length !== all.length) await watchedItem.setValue(live);
    const set = Boolean(await browser.alarms.get(WATCH_ALARM));
    if (live.length > 0 && !set) await browser.alarms.create(WATCH_ALARM, { periodInMinutes: 0.5 });
    if (live.length === 0 && set) await browser.alarms.clear(WATCH_ALARM);
  });
}

const watchedId = (w: Watched) => `${w.tabId} ${w.since} ${w.key}`;

/** Whether the window is the one in front, as far as the browser says. */
async function focused(windowId: number): Promise<boolean> {
  const window = await browser.windows.get(windowId).catch(() => undefined);
  return window?.focused ?? true;
}

let checking = false;

/**
 * Asks the server about the waiting tabs' pages, and closes the tabs whose pages are archived.
 * Before asking, a tab stops waiting if it has waited `WATCH_FOR_MS`, was sent in another browser
 * session, or has been used since it was sent. A tab whose page is archived stays open if it was
 * used meanwhile or plays sound, and waits for the next check if it's the tab in front. A tab
 * the browser won't close for now (a tab being dragged) waits for the next check too. A tab whose
 * page failed, or isn't in the archive, stops waiting and stays open: only another send can try
 * the page again. If the server can't be reached, every tab waits for the next check.
 */
export async function checkWatched(now = Date.now()): Promise<void> {
  if (checking) return;
  checking = true;
  try {
    await check(now);
  } finally {
    checking = false;
  }
}

async function check(now: number): Promise<void> {
  const here = await currentSession();
  const watched = await exclusive(async () => {
    const all = await watchedItem.getValue();
    const live = all.filter((w) => w.session === here && !w.used && now - w.since <= WATCH_FOR_MS);
    if (live.length !== all.length) await watchedItem.setValue(live);
    if (live.length === 0) await browser.alarms.clear(WATCH_ALARM);
    return live;
  });
  if (watched.length === 0) return;
  let states: Map<string, string>;
  try {
    const keys = [...new Set(watched.map((w) => w.key))];
    states = new Map((await getPageStates(await loadSettings(), keys)).map((s) => [s.key, s.state]));
  } catch {
    return;
  }
  const done = new Set<string>();
  const closing = new Map<string, Watched[]>();
  for (const w of watched) {
    const state = states.get(w.key);
    if (state === 'waiting') continue;
    // Archived, it closes; failed, unreachable or not in the archive, it
    // stays open. Either way it stops waiting, unless it's to be tried again.
    done.add(watchedId(w));
    if (state === 'archived') closing.set(w.send, [...(closing.get(w.send) ?? []), w]);
  }
  // The tabs in front of the person as the check starts: a page that asks
  // whether to leave it is brought to the front while it asks, and the tab
  // they were reading is still theirs.
  const front = new Set<number>();
  for (const tabs of closing.values()) {
    for (const w of tabs) {
      const tab = await browser.tabs.get(w.tabId).catch(() => undefined);
      if (tab?.active && (await focused(tab.windowId))) front.add(w.tabId);
    }
  }
  // Decided right before each tab closes, as a close of another send may
  // go first: switched to since it was sent or playing sound, a tab is in
  // use and stays open; the tab in front of the person waits for the next
  // check.
  const inUse = async (tab: Browser.tabs.Tab): Promise<Keep> => {
    if (tab.audible) return 'stays';
    if (front.has(tab.id!)) return 'later';
    return tab.active && (await focused(tab.windowId)) ? 'later' : undefined;
  };
  // Their pages asked whether to leave them: the person decides.
  const asked = new Set<number>();
  for (const group of closing.values()) {
    // Not asked again for another send in this check either.
    const tabs = group.filter((w) => !asked.has(w.tabId));
    if (tabs.length === 0) continue;
    const { stuck, last, asks } = await closeTabs(
      tabs.map((w) => ({ id: w.tabId, url: w.url })),
      { id: tabs[0]!.send, at: tabs[0]!.since },
      inUse,
    );
    for (const id of asks) asked.add(id);
    // The browser's last tab waits, as the person may open others.
    for (const w of tabs) if (stuck.includes(w.tabId) || last.includes(w.tabId)) done.delete(watchedId(w));
  }
  // Read again: a send may have added tabs meanwhile.
  await exclusive(async () => {
    const rest = (await watchedItem.getValue()).filter((w) => !done.has(watchedId(w)) && !asked.has(w.tabId));
    await watchedItem.setValue(rest);
    if (rest.length === 0) await browser.alarms.clear(WATCH_ALARM);
  });
}
