import { browser, type Browser } from 'wxt/browser';
import { getPageStates, getStatus } from './api';
import {
  closePinnedItem,
  loadSettings,
  reopenItem,
  sessionItem,
  watchedItem,
  type ClosedTab,
  type SendRef,
  type Watched,
} from './settings';

/** The alarm that checks the tabs waiting for their pages to be archived. */
export const WATCH_ALARM = 'tabkeeper:watch';
/** A tab whose page isn't archived after this long stops waiting, and stays open. */
export const WATCH_FOR_MS = 24 * 60 * 60 * 1000;
/** A page seen failed this long stops its tab waiting: the server tries a page again at once if its copy came late. */
export const FAILED_GRACE_MS = 90 * 1000;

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

/**
 * Closes these tabs of `send`, each if it may (`mayClose`) and the person hasn't switched to it
 * since the send started, which is checked again right before it closes. Each is remembered for
 * "Reopen" before any closes, with where it is at the moment it closes, as they close one after
 * another: undoing the closes in reverse puts each back. The tabs of a send newer than the one
 * "Reopen" holds replace it. If they're all the tabs the browser has, a new tab opens first, as
 * closing its last window quits some browsers. Returns how many closed.
 */
export async function closeTabs(sent: { id: number; url: string }[], send: SendRef): Promise<Closed> {
  const none: Closed = { closed: 0, stuck: [] };
  if (sent.length === 0) return none;
  const closePinned = await closePinnedItem.getValue().catch(() => false);
  const closing: Browser.tabs.Tab[] = [];
  for (const { id, url } of sent) {
    const tab = await browser.tabs.get(id).catch(() => undefined);
    if (mayClose(tab, url, closePinned) && !switchedTo(id, send.at)) closing.push(tab);
  }
  if (closing.length === 0) return none;
  const here = await currentSession();
  const all = await browser.tabs.query({});
  const records: ClosedTab[] = closing.map((tab, i) => {
    const earlier = closing.slice(0, i).filter((t) => t.windowId === tab.windowId);
    const before = earlier.filter((t) => t.index < tab.index).length;
    // Firefox only: the tab's container, other than the default one.
    const store = (tab as Browser.tabs.Tab & { cookieStoreId?: string }).cookieStoreId;
    const container = store && store !== 'firefox-default' ? store : undefined;
    return {
      id: crypto.randomUUID(),
      url: tab.url!,
      windowId: tab.windowId,
      index: tab.index - before,
      windowTabs: all.filter((t) => t.windowId === tab.windowId).length - earlier.length,
      pinned: tab.pinned,
      session: here,
      ...(container ? { cookieStoreId: container } : {}),
    };
  });
  await exclusive(async () => {
    const list = await reopenItem.getValue();
    await reopenItem.setValue(
      send.at > list.sentAt
        ? { send: send.id, sentAt: send.at, tabs: records }
        : { ...list, tabs: [...list.tabs, ...records] },
    );
  });
  const ids = new Set(closing.map((tab) => tab.id));
  if (all.every((tab) => ids.has(tab.id))) {
    await browser.tabs.create({ windowId: closing[0]!.windowId, active: true }).catch(() => undefined);
  }
  const failed = new Set<string>();
  const stuck: number[] = [];
  for (const [i, tab] of closing.entries()) {
    // Switched to meanwhile, maybe while the tabs before it closed: in use.
    let stays = switchedTo(tab.id!, send.at);
    if (!stays) {
      // The tab the browser makes active in this one's place isn't one the
      // person switched to, whichever of the two events comes first.
      noteRemoved(tab.windowId);
      try {
        await browser.tabs.remove(tab.id!);
        continue;
      } catch {
        // Closed meanwhile, or refused for now (Chrome, while a tab is dragged).
        stays = await browser.tabs.get(tab.id!).then(() => true, () => false);
        if (stays) stuck.push(tab.id!);
      }
    }
    // Not closed: nothing to reopen.
    failed.add(records[i]!.id);
    if (!stays) continue;
    // Still in its window: the tabs that close after it there are one
    // further along if it's before them, among one more tab.
    for (let j = i + 1; j < closing.length; j++) {
      const after = closing[j]!;
      if (after.windowId !== tab.windowId) continue;
      const record = records[j]!;
      records[j] = {
        ...record,
        index: (record.index ?? 0) + (tab.index < after.index ? 1 : 0),
        windowTabs: (record.windowTabs ?? 0) + 1,
      };
    }
  }
  if (failed.size > 0) {
    const fixed = new Map(records.map((r) => [r.id, r]));
    await exclusive(async () => {
      const list = await reopenItem.getValue();
      const tabs = list.tabs.filter((r) => !failed.has(r.id)).map((r) => fixed.get(r.id) ?? r);
      await reopenItem.setValue({ ...list, tabs });
    });
  }
  return { closed: closing.length - failed.size, stuck };
}

/** What `closeTabs` did: how many tabs it closed, and the tabs the browser wouldn't close for now. */
export interface Closed {
  closed: number;
  stuck: number[];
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
export async function reopenClosed(): Promise<number> {
  const list = await exclusive(async () => {
    const taken = await reopenItem.getValue();
    await reopenItem.setValue({ ...taken, tabs: [] });
    return taken;
  });
  const reopened = new Set<string>();
  try {
    const here = await currentSession();
    const windows = new Set((await browser.windows.getAll()).map((w) => w.id));
    const homeless = new Map<string, ClosedTab[]>();
    for (const tab of [...list.tabs].reverse()) {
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
    const left = list.tabs.filter((tab) => !reopened.has(tab.id));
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
 * page failed waits `FAILED_GRACE_MS`, as the server may try it again. If the server can't be
 * reached, the rest waits for the next check.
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
  // While the server works, a failed page may still be tried again with a
  // copy that came late: its grace runs only once the server is idle.
  const failedNow = watched.some((w) => ['failed', 'unreachable'].includes(states.get(w.key) ?? ''));
  const serverWorks = failedNow && (await getStatus(await loadSettings()).then((s) => s.working, () => true));
  const done = new Set<string>();
  const failing = new Set<string>();
  const recovered = new Set<string>();
  const closing = new Map<string, Watched[]>();
  for (const w of watched) {
    const state = states.get(w.key);
    if (state === 'waiting' || ((state === 'failed' || state === 'unreachable') && serverWorks)) {
      // Waiting, or tried again: its grace starts afresh if it fails again.
      if (w.failedAt !== undefined) recovered.add(watchedId(w));
    } else if (state === 'archived') {
      const tab = await browser.tabs.get(w.tabId).catch(() => undefined);
      // Switched to since it was sent, maybe while this check waited for the
      // server, or playing sound: in use, it stays open.
      if (usedSince(w) || tab?.audible) {
        done.add(watchedId(w));
        continue;
      }
      // The tab in front of the person: the next check.
      if (tab?.active && (await focused(tab.windowId))) continue;
      done.add(watchedId(w));
      closing.set(w.send, [...(closing.get(w.send) ?? []), w]);
    } else if (state === 'failed' || state === 'unreachable') {
      if (w.failedAt === undefined) failing.add(watchedId(w));
      else if (now - w.failedAt > FAILED_GRACE_MS) done.add(watchedId(w));
    } else {
      done.add(watchedId(w));
    }
  }
  // A tab switched to meanwhile stays open: closeTabs checks right before
  // each close.
  for (const tabs of closing.values()) {
    const { stuck } = await closeTabs(
      tabs.map((w) => ({ id: w.tabId, url: w.url })),
      { id: tabs[0]!.send, at: tabs[0]!.since },
    );
    for (const w of tabs) if (stuck.includes(w.tabId)) done.delete(watchedId(w));
  }
  // Read again: a send may have added tabs meanwhile.
  await exclusive(async () => {
    const rest = (await watchedItem.getValue())
      .filter((w) => !done.has(watchedId(w)))
      .map((w) => {
        if (failing.has(watchedId(w))) return { ...w, failedAt: now };
        if (!recovered.has(watchedId(w))) return w;
        const { failedAt: _, ...again } = w;
        return again;
      });
    await watchedItem.setValue(rest);
    if (rest.length === 0) await browser.alarms.clear(WATCH_ALARM);
  });
}
