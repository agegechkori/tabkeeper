import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeBrowser } from 'wxt/testing/fake-browser';
import { browser, type Browser } from 'wxt/browser';
import {
  checkWatched,
  closeTabs,
  currentSession,
  forgetSwitches,
  noteActivated,
  noteRemoved,
  REMOVE_WAIT_MS,
  SETTLE_MS,
  reopenClosed,
  resumeWatching,
  watch,
  WATCH_ALARM,
  WATCH_FOR_MS,
  windowOrder,
} from '@/utils/close';
import {
  closePinnedItem,
  reopenItem,
  serverItem,
  tokenItem,
  watchedItem,
  type ClosedTab,
  type Watched,
} from '@/utils/settings';

/**
 * The browser's tabs, in memory: the fake browser's own can't close a tab. As in a browser, a
 * window's tabs move up when one closes and down when one opens before them.
 */
let tabs: Map<number, Browser.tabs.Tab>;
let nextId = 1;
/** The window in front. */
let inFront = 1;

function inWindow(windowId: number): Browser.tabs.Tab[] {
  return [...tabs.values()].filter((t) => t.windowId === windowId).sort((a, b) => a.index - b.index);
}

function openTab(url: string, props: Partial<Browser.tabs.Tab> = {}): number {
  const windowId = props.windowId ?? 1;
  // As in a browser, an index past the end is the end.
  const index = Math.min(props.index ?? Infinity, inWindow(windowId).length);
  for (const t of inWindow(windowId)) if (t.index >= index) t.index += 1;
  const id = nextId++;
  tabs.set(id, { pinned: false, active: false, incognito: false, ...props, id, url, windowId, index } as Browser.tabs.Tab);
  return id;
}

/** Drags a tab to `index` of a window, as the person can. */
function moveTab(id: number, windowId: number, index: number): void {
  const tab = tabs.get(id)!;
  for (const t of inWindow(tab.windowId)) if (t.index > tab.index) t.index -= 1;
  for (const t of inWindow(windowId)) if (t.id !== id && t.index >= index) t.index += 1;
  Object.assign(tab, { windowId, index });
}

const urlsOf = (windowId: number) => inWindow(windowId).map((t) => t.url);
const urls = () => [...tabs.values()].map((t) => t.url).sort();
const sent = (...ids: number[]) => ids.map((id) => ({ id, url: tabs.get(id)!.url! }));
const reopenUrls = async () => (await reopenItem.getValue()).tabs.map((t) => t.url);

beforeEach(async () => {
  fakeBrowser.reset();
  // Closing tabs marks their windows: a switch in one within a second
  // would be taken for the browser's in the next test.
  forgetSwitches();
  tabs = new Map();
  inFront = 1;
  vi.spyOn(browser.tabs, 'get').mockImplementation(async (id: number) => {
    const tab = tabs.get(id);
    if (!tab) throw new Error(`No tab with id: ${id}`);
    return { ...tab };
  });
  vi.spyOn(browser.tabs, 'query').mockImplementation(async (info: Browser.tabs.QueryInfo) =>
    [...tabs.values()].filter((t) => info.windowId === undefined || t.windowId === info.windowId).map((t) => ({ ...t })),
  );
  vi.spyOn(browser.tabs, 'remove').mockImplementation(async (ids: number | number[]) => {
    for (const id of [ids].flat()) {
      const tab = tabs.get(id);
      if (!tab) throw new Error(`No tab with id: ${id}`);
      tabs.delete(id);
      for (const t of inWindow(tab.windowId)) if (t.index > tab.index) t.index -= 1;
    }
  });
  vi.spyOn(browser.tabs, 'create').mockImplementation(async (props: Browser.tabs.CreateProperties) => {
    const id = openTab(props.url ?? 'about:newtab', { windowId: props.windowId, index: props.index, pinned: props.pinned });
    return { ...tabs.get(id)! };
  });
  vi.spyOn(browser.tabs, 'update').mockImplementation(
    async (id: number | undefined, props: Browser.tabs.UpdateProperties) => {
      Object.assign(tabs.get(id!)!, props);
      return { ...tabs.get(id!)! };
    },
  );
  vi.spyOn(browser.windows, 'get').mockImplementation(
    async (id: number) => ({ id, focused: id === inFront }) as Browser.windows.Window,
  );
  vi.spyOn(browser.windows, 'getAll').mockImplementation(
    async () => [...new Set([...tabs.values()].map((t) => t.windowId))].map((id) => ({ id }) as Browser.windows.Window),
  );
  vi.spyOn(browser.windows, 'create').mockImplementation(async (props?: Browser.windows.CreateData) => {
    const windowId = Math.max(0, ...[...tabs.values()].map((t) => t.windowId)) + 10;
    const ids = [props?.url ?? []].flat().map((url) => openTab(url, { windowId }));
    return { id: windowId, tabs: ids.map((id) => ({ ...tabs.get(id)! })) } as Browser.windows.Window;
  });
  await serverItem.setValue('http://127.0.0.1:7343');
  await tokenItem.setValue('secret');
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const send = (at = Date.now()) => ({ id: `send-${at}-${Math.random()}`, at });

describe('closing sent tabs', () => {
  it('closes a tab only if it still shows the address sent, isn\'t private, and is pinned only if allowed', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    const c = openTab('https://c.example/', { pinned: true });
    const d = openTab('https://d.example/', { incognito: true });
    const moved = [{ id: b, url: 'https://b.example/before' }];
    expect((await closeTabs([...sent(a, c, d), ...moved], send())).closed).toBe(1);
    expect(urls()).toEqual(['https://b.example/', 'https://c.example/', 'https://d.example/', 'https://keep.example/']);
    await closePinnedItem.setValue(true);
    const later = send(Date.now() + 1);
    expect((await closeTabs(sent(c), later)).closed).toBe(1);
    expect(await reopenUrls()).toEqual(['https://c.example/']);
  });

  it('leaves a tab on its way to another page open, as after a link was clicked in it', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/', { pendingUrl: 'https://a.example/next' });
    expect((await closeTabs(sent(a), send())).closed).toBe(0);
  });

  it('leaves a tab switched to since the send started, but not the one the browser makes active as a tab closes', async () => {
    openTab('https://keep.example/');
    const started = send();
    const a = openTab('https://a.example/', { active: true });
    const b = openTab('https://b.example/');
    const c = openTab('https://c.example/');
    const d = openTab('https://d.example/', { windowId: 2 });
    openTab('https://other.example/', { windowId: 2 });
    // Switched to while the tabs were read and sent.
    await noteActivated(b, 1);
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce((async (ids: number | number[]) => {
      await original(ids);
      // The browser makes the next tab active, before saying the tab
      // closed, and the person switches to a tab in another window.
      await noteActivated(c, 1);
      await noteActivated(d, 2);
    }) as never);
    expect(await closeTabs(sent(a, b, c, d), started)).toEqual({ closed: 2, asks: [], last: [], stays: 0, stuck: [], used: 2 });
    expect(urls()).toEqual(['https://b.example/', 'https://d.example/', 'https://keep.example/', 'https://other.example/']);
    expect(await reopenUrls()).toEqual(['https://a.example/', 'https://c.example/']);
  });

  it('reopens tabs where they were when a tab between them stayed open', async () => {
    openTab('https://keep.example/');
    const [a, b, c] = ['a', 'b', 'c'].map((name) => openTab(`https://${name}.example/`));
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce(original as never).mockImplementationOnce(async () => {
      throw new Error('Tabs cannot be edited right now (user may be dragging a tab).');
    });
    expect(await closeTabs(sent(a!, b!, c!), send())).toEqual({ closed: 2, asks: [], last: [], stays: 0, stuck: [b], used: 0 });
    expect(urlsOf(1)).toEqual(['https://keep.example/', 'https://b.example/']);
    await reopenClosed();
    expect(urlsOf(1)).toEqual(['https://keep.example/', 'https://a.example/', 'https://b.example/', 'https://c.example/']);
  });

  it('leaves a tab that went to another page while the tabs before it closed, with no extra new tab', async () => {
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce((async (ids: number | number[]) => {
      await original(ids);
      tabs.get(b)!.url = 'https://b.example/next';
    }) as never);
    expect(await closeTabs(sent(a, b), send())).toEqual({ closed: 1, asks: [], last: [], stays: 0, stuck: [], used: 0 });
    expect(urls()).toEqual(['https://b.example/next']);
  });

  it("leaves the browser's last tab open, though the person closed the other one meanwhile", async () => {
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    const query = vi.mocked(browser.tabs.query);
    const original = query.getMockImplementation() as (info: Browser.tabs.QueryInfo) => Promise<Browser.tabs.Tab[]>;
    query.mockImplementation((async (info: Browser.tabs.QueryInfo) => {
      if (info.windowId === undefined) tabs.delete(b);
      return original(info);
    }) as never);
    expect(await closeTabs(sent(a, b), send())).toEqual({ closed: 0, asks: [], last: [a], stays: 0, stuck: [], used: 0 });
    expect(urls()).toEqual(['https://a.example/']);
  });

  it("leaves the browser's last tab open when two closes at once would take its last tabs", async () => {
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    const closed = await Promise.all([closeTabs(sent(a), send()), closeTabs(sent(b), send())]);
    expect(closed.map((c) => [c.closed, c.last])).toEqual([
      [1, []],
      [0, [b]],
    ]);
    expect(urls()).toEqual(['https://b.example/']);
  });

  it('gives up on a close its page holds up, as when it asks whether to leave, so later closes go on', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      openTab('https://keep.example/');
      const a = openTab('https://a.example/');
      const b = openTab('https://b.example/');
      // The page asks whether to leave it, and the person doesn't answer.
      vi.mocked(browser.tabs.remove).mockImplementationOnce((() => new Promise<void>(() => undefined)) as never);
      const first = closeTabs(sent(a), send());
      const second = closeTabs(sent(b), send());
      await vi.advanceTimersByTimeAsync(REMOVE_WAIT_MS + SETTLE_MS);
      expect(await first).toEqual({ closed: 0, asks: [a], last: [], stays: 0, stuck: [], used: 0 });
      expect((await second).closed).toBe(1);
      expect(urls()).toEqual(['https://a.example/', 'https://keep.example/']);
      // a is the person's to close: the browser's own reopen brings it back.
      expect(await reopenUrls()).toEqual(['https://b.example/']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('closes the other tabs while one waits for the person to answer whether to leave its page', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const a = openTab('https://a.example/');
      const b = openTab('https://b.example/');
      vi.mocked(browser.tabs.remove).mockImplementationOnce((() => new Promise<void>(() => undefined)) as never);
      const closing = closeTabs(sent(a, b), send());
      await vi.advanceTimersByTimeAsync(REMOVE_WAIT_MS + SETTLE_MS);
      expect(await closing).toEqual({ closed: 1, asks: [a], last: [], stays: 0, stuck: [], used: 0 });
      expect(urls()).toEqual(['https://a.example/']);
      expect(await reopenUrls()).toEqual(['https://b.example/']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('counts a tab as closed when the browser says so a moment before it is gone, as Firefox does', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce((async (ids: number | number[]) => {
      setTimeout(() => void original(ids), 200);
    }) as never);
    expect(await closeTabs(sent(a), send())).toEqual({ closed: 1, asks: [], last: [], stays: 0, stuck: [], used: 0 });
    expect(await reopenUrls()).toEqual(['https://a.example/']);
  });

  it("doesn't try again a tab the browser won't close for a reason other than a drag", async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    vi.mocked(browser.tabs.remove).mockRejectedValueOnce(new Error('Tab is a devtools window'));
    expect(await closeTabs(sent(a), send())).toEqual({ closed: 0, asks: [], last: [], stays: 1, stuck: [], used: 0 });
  });

  it('counts a tab still open after the browser said it closed as one asking whether to leave, as Firefox does', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    vi.mocked(browser.tabs.remove).mockResolvedValueOnce(undefined);
    expect(await closeTabs(sent(a), send())).toEqual({ closed: 0, asks: [a], last: [], stays: 0, stuck: [], used: 0 });
    expect(await reopenUrls()).toEqual([]);
  });

  it('keeps "Reopen" for the send before when the only tab of a newer send asks whether to leave its page', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      openTab('https://keep.example/');
      const a = openTab('https://a.example/');
      const b = openTab('https://b.example/');
      await closeTabs(sent(a), send());
      vi.mocked(browser.tabs.remove).mockImplementationOnce((() => new Promise<void>(() => undefined)) as never);
      const closing = closeTabs(sent(b), send(Date.now() + 1));
      await vi.advanceTimersByTimeAsync(REMOVE_WAIT_MS + SETTLE_MS);
      expect((await closing).asks).toEqual([b]);
      expect(await reopenUrls()).toEqual(['https://a.example/']);
    } finally {
      vi.useRealTimers();
    }
  });

  it('keeps "Reopen" for the send before when a newer one closes nothing', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    await closeTabs(sent(a), send());
    vi.mocked(browser.tabs.remove).mockRejectedValueOnce(new Error('Tabs cannot be edited right now (user may be dragging a tab).'));
    expect(await closeTabs(sent(b), send(Date.now() + 1))).toEqual({ closed: 0, asks: [], last: [], stays: 0, stuck: [b], used: 0 });
    expect(await reopenUrls()).toEqual(['https://a.example/']);
  });

  it('reopens only once the closing before it is done', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/', { windowId: 2 });
    openTab('https://other.example/', { windowId: 2 });
    let go!: () => void;
    const gate = new Promise<void>((resolve) => {
      go = resolve;
    });
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce((async (ids: number | number[]) => {
      await gate;
      await original(ids);
    }) as never);
    const closing = closeTabs(sent(a, b), send());
    const reopening = reopenClosed();
    // While a closes, the person switches to b: it stays open.
    await noteActivated(b, 2);
    go();
    await Promise.all([closing, reopening]);
    expect(urls().filter((url) => url === 'https://b.example/')).toHaveLength(1);
    expect(urls()).toContain('https://a.example/');
  });

  it('reopens a tab pinned as it was when it closed', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    await closePinnedItem.setValue(true);
    const get = vi.mocked(browser.tabs.get);
    const original = get.getMockImplementation() as (id: number) => Promise<Browser.tabs.Tab>;
    get.mockImplementationOnce((async (id: number) => {
      const listed = await original(id);
      tabs.get(a)!.pinned = true;
      return listed;
    }) as never);
    expect((await closeTabs(sent(a), send())).closed).toBe(1);
    expect((await reopenItem.getValue()).tabs.map((t) => t.pinned)).toEqual([true]);
  });

  it('reopens a tab where it was when it closed, though it was moved after it was sent', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    openTab('https://other.example/', { windowId: 2 });
    const get = vi.mocked(browser.tabs.get);
    const original = get.getMockImplementation() as (id: number) => Promise<Browser.tabs.Tab>;
    get.mockImplementationOnce((async (id: number) => {
      const listed = await original(id);
      moveTab(a, 2, 0);
      return listed;
    }) as never);
    expect((await closeTabs(sent(a), send())).closed).toBe(1);
    await reopenClosed();
    expect([urlsOf(1), urlsOf(2)]).toEqual([
      ['https://keep.example/'],
      ['https://a.example/', 'https://other.example/'],
    ]);
  });

  it("leaves the browser's last tab open, as closing it would quit some browsers", async () => {
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    expect(await closeTabs(sent(a, b), send())).toEqual({ closed: 1, asks: [], last: [b], stays: 0, stuck: [], used: 0 });
    expect(urls()).toEqual(['https://b.example/']);
  });

  it('reopens tabs where they were, undoing the closes in reverse, or in a new window if theirs closed', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    openTab('https://middle.example/');
    const c = openTab('https://c.example/');
    const d = openTab('https://d.example/', { windowId: 3 }); // the only tab of window 3
    const e = openTab('https://e.example/', { windowId: 3, pinned: true });
    await closePinnedItem.setValue(true);
    const first = send();
    await closeTabs(sent(b, d), first);
    // Later, as tabs that waited for their pages close: the same send.
    await closeTabs(sent(c, a, e), first);
    expect(urlsOf(1)).toEqual(['https://keep.example/', 'https://middle.example/']);
    expect(await reopenClosed()).toBe(5);
    expect(urlsOf(1)).toEqual([
      'https://keep.example/',
      'https://a.example/',
      'https://b.example/',
      'https://middle.example/',
      'https://c.example/',
    ]);
    const window3 = [...tabs.values()].find((t) => t.url === 'https://d.example/')!.windowId;
    expect(window3).not.toBe(1);
    expect(urlsOf(window3)).toEqual(['https://d.example/', 'https://e.example/']);
    expect([...tabs.values()].find((t) => t.url === 'https://e.example/')!.pinned).toBe(true);
    expect((await reopenItem.getValue()).tabs).toEqual([]);
  });

  it('keeps for "Reopen" the tabs of the latest send that closed tabs', async () => {
    openTab('https://keep.example/');
    const [a, b, c] = ['a', 'b', 'c'].map((name) => openTab(`https://${name}.example/`));
    const older = send(1000);
    const newer = send(2000);
    await closeTabs(sent(a!), older);
    await closeTabs(sent(b!), newer);
    expect(await reopenUrls()).toEqual(['https://b.example/']);
    // A tab of the older send that closes later can still be reopened.
    await closeTabs(sent(c!), older);
    expect(await reopenUrls()).toEqual(['https://b.example/', 'https://c.example/']);
  });

  it('keeps the tabs it couldn\'t reopen, to try again', async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/', { windowId: 3 });
    await closeTabs(sent(a), send());
    vi.spyOn(browser.windows, 'create').mockRejectedValue(new Error('no windows here'));
    await expect(reopenClosed()).rejects.toThrow(/no windows/);
    expect(await reopenUrls()).toEqual(['https://a.example/']);
  });

  it('reopens a Firefox container tab in its container, or without it if Firefox refuses', async () => {
    openTab('https://keep.example/');
    const plain = openTab('https://a.example/', { cookieStoreId: 'firefox-default' } as Partial<Browser.tabs.Tab>);
    const work = openTab('https://b.example/', { cookieStoreId: 'firefox-container-1' } as Partial<Browser.tabs.Tab>);
    await closeTabs(sent(plain, work), send());
    const records = (await reopenItem.getValue()).tabs;
    expect(records.map((r) => r.cookieStoreId)).toEqual([undefined, 'firefox-container-1']);
    const create = vi.mocked(browser.tabs.create);
    const original = create.getMockImplementation() as (props: Browser.tabs.CreateProperties) => Promise<Browser.tabs.Tab>;
    create.mockImplementation(async (props: Browser.tabs.CreateProperties) => {
      if ('cookieStoreId' in props) throw new Error('No permission for cookieStoreId: firefox-container-1');
      return original(props);
    });
    expect(await reopenClosed()).toBe(2);
    expect(urls()).toEqual(['https://a.example/', 'https://b.example/', 'https://keep.example/']);
  });

  it('reopens tabs closed in an earlier browser session in a window of their own', async () => {
    openTab('https://keep.example/');
    await reopenItem.setValue({
      send: 'old',
      sentAt: 1,
      tabs: [{ id: 'r1', url: 'https://a.example/', windowId: 1, index: 0, session: 'an earlier one' }],
    });
    expect(await reopenClosed()).toBe(1);
    expect(urlsOf(1)).toEqual(['https://keep.example/']);
  });

  it("puts a window's closed tabs back in their order, whatever order they closed in", () => {
    const closed = (name: string, index: number, windowTabs: number): ClosedTab => ({
      id: name,
      url: `https://${name}.example/`,
      index,
      windowTabs,
      session: 's',
    });
    const names = (list: ClosedTab[]) => list.map((t) => t.id);
    // [x, a, y, b]: a, then b, closed at once.
    expect(names(windowOrder([closed('a', 1, 4), closed('b', 2, 3)]))).toEqual(['a', 'b']);
    // [a, b, c]: b, then a, then c, one check after another.
    expect(names(windowOrder([closed('b', 1, 3), closed('a', 0, 2), closed('c', 0, 1)]))).toEqual(['a', 'b', 'c']);
    // [x, a, b, c, y]: c, then a, then b.
    expect(names(windowOrder([closed('c', 3, 5), closed('a', 1, 4), closed('b', 1, 3)]))).toEqual(['a', 'b', 'c']);
  });

  it("reopens the closed tabs of a window that's gone in a new window, in their order", async () => {
    openTab('https://keep.example/');
    const x = openTab('https://x.example/', { windowId: 2 });
    const a = openTab('https://a.example/', { windowId: 2 });
    const y = openTab('https://y.example/', { windowId: 2 });
    const b = openTab('https://b.example/', { windowId: 2 });
    await closeTabs(sent(a, b), send());
    // The person closes the rest, and the window with them.
    await browser.tabs.remove([x, y]);
    expect(await reopenClosed()).toBe(2);
    const window = [...tabs.values()].find((t) => t.url === 'https://a.example/')!.windowId;
    expect(urlsOf(window)).toEqual(['https://a.example/', 'https://b.example/']);
  });

  it("reopens a closed window's tabs in a new window, in their order", async () => {
    openTab('https://keep.example/');
    const a = openTab('https://a.example/', { windowId: 2 });
    const b = openTab('https://b.example/', { windowId: 2 });
    const c = openTab('https://c.example/', { windowId: 2 });
    // One check after another: b, then a, then c, and their window with them.
    const one = send();
    for (const id of [b, a, c]) await closeTabs(sent(id), one);
    expect(urlsOf(2)).toEqual([]);
    expect(await reopenClosed()).toBe(3);
    const window = [...tabs.values()].find((t) => t.url === 'https://a.example/')!.windowId;
    expect(urlsOf(window)).toEqual(['https://a.example/', 'https://b.example/', 'https://c.example/']);
  });
});

describe('closing tabs once their pages are archived', () => {
  const states = (map: Record<string, string>) =>
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({ pages: Object.entries(map).map(([name, state]) => ({ key: `https://${name}.example/`, state })) }),
          ),
      ),
    );
  const entry = async (tabId: number, name: string, since: number, extra: Partial<Watched> = {}): Promise<Watched> => ({
    tabId,
    url: `https://${name}.example/`,
    key: `https://${name}.example/`,
    since,
    send: 'the send',
    session: await currentSession(),
    ...extra,
  });

  it('closes waiting tabs once their pages are archived, and stops waiting for the others', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const [a, b, c] = ['a', 'b', 'c'].map((name) => openTab(`https://${name}.example/`));
    await watch([await entry(a!, 'a', now), await entry(b!, 'b', now), await entry(c!, 'c', now)]);
    states({ a: 'archived', b: 'waiting', c: 'unknown' });
    await checkWatched(now);
    expect(urls()).toEqual(['https://b.example/', 'https://c.example/', 'https://keep.example/']);
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([b]);
    expect(await reopenUrls()).toEqual(['https://a.example/']);
  });

  it('stops waiting for a page that failed, and leaves its tab open', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const a = openTab('https://a.example/');
    await watch([await entry(a, 'a', now)]);
    states({ a: 'failed' });
    await checkWatched(now);
    expect(await watchedItem.getValue()).toEqual([]);
    expect(urls()).toContain('https://a.example/');
  });

  it('waits while the tab is active, and leaves a tab used since it was sent', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const looked = openTab('https://a.example/', { active: true });
    const used = openTab('https://b.example/');
    await watch([await entry(looked, 'a', now), await entry(used, 'b', now)]);
    await noteActivated(used, 1);
    states({ a: 'archived', b: 'archived' });
    await checkWatched(now);
    expect(urls()).toEqual(['https://a.example/', 'https://b.example/', 'https://keep.example/']);
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([looked]);
  });

  it('counts a switch to a tab while it was being sent as use, but not one the browser made after a close', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const switched = openTab('https://a.example/');
    const after = openTab('https://b.example/');
    await noteActivated(switched, 1);
    noteRemoved(1);
    await noteActivated(after, 1);
    await watch([await entry(switched, 'a', now - 10), await entry(after, 'b', now - 10)]);
    states({ a: 'archived', b: 'archived' });
    await checkWatched(now);
    expect(urls()).toEqual(['https://a.example/', 'https://keep.example/']);
  });

  it('closes the tab in front of a window the person isn\'t in', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const a = openTab('https://a.example/', { windowId: 2, active: true });
    openTab('https://other.example/', { windowId: 2 });
    await watch([await entry(a, 'a', now)]);
    states({ a: 'archived' });
    await checkWatched(now);
    expect(urls()).not.toContain('https://a.example/');
  });

  it('keeps open a tab switched to while the check waited for the server, or one playing sound', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    // A window of their own: no close in it just before, which would make the switch the browser's.
    const switched = openTab('https://a.example/', { windowId: 7 });
    const playing = openTab('https://b.example/', { windowId: 7, audible: true });
    const closes = openTab('https://c.example/', { windowId: 7 });
    await watch([await entry(switched, 'a', now - 10), await entry(playing, 'b', now - 10), await entry(closes, 'c', now - 10)]);
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        // The person switches to the tab and away while the server answers.
        await noteActivated(switched, 7);
        return new Response(
          JSON.stringify({ pages: ['a', 'b', 'c'].map((n) => ({ key: `https://${n}.example/`, state: 'archived' })) }),
        );
      }),
    );
    await checkWatched(now);
    expect(urls()).toEqual(['https://a.example/', 'https://b.example/', 'https://keep.example/']);
    expect(await watchedItem.getValue()).toEqual([]);
  });

  it('tries again next time to close a tab the browser wouldn\'t close for now', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const a = openTab('https://a.example/');
    await watch([await entry(a, 'a', now)]);
    states({ a: 'archived' });
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce(async () => {
      throw new Error('Tabs cannot be edited right now (user may be dragging a tab).');
    });
    await checkWatched(now);
    expect(urls()).toContain('https://a.example/');
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a]);
    expect(await reopenUrls()).toEqual([]);
    remove.mockImplementation(original);
    await checkWatched(now + 30_000);
    expect(urls()).not.toContain('https://a.example/');
    expect(await reopenUrls()).toEqual(['https://a.example/']);
  });

  it('leaves "Reopen" alone while a waiting tab is the one in front', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const a = openTab('https://a.example/', { active: true });
    await watch([await entry(a, 'a', now)]);
    states({ a: 'archived' });
    const writes = vi.spyOn(reopenItem, 'setValue');
    await checkWatched(now);
    expect(writes).not.toHaveBeenCalled();
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a]);
  });

  it('decides whether a waiting tab is in use right before closing it, as a close of another send may go first', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const a = openTab('https://a.example/');
    const other = openTab('https://other.example/');
    await watch([await entry(a, 'a', now)]);
    states({ a: 'archived' });
    let go!: () => void;
    const gate = new Promise<void>((resolve) => {
      go = resolve;
    });
    const remove = vi.mocked(browser.tabs.remove);
    const original = remove.getMockImplementation() as (ids: number | number[]) => Promise<void>;
    remove.mockImplementationOnce((async (ids: number | number[]) => {
      await gate;
      await original(ids);
    }) as never);
    const sending = closeTabs(sent(other), send());
    const checking = checkWatched(now);
    // The check waits for its turn; meanwhile a becomes the tab in front.
    await new Promise((resolve) => setTimeout(resolve, 20));
    tabs.get(a)!.active = true;
    go();
    await Promise.all([sending, checking]);
    expect(urls()).toContain('https://a.example/');
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a]);
  });

  it("keeps a waiting tab waiting while it's the browser's last tab, and closes it once there are others", async () => {
    const now = Date.now();
    const a = openTab('https://a.example/');
    // The person is in another app: the window isn't in front.
    inFront = 2;
    await watch([await entry(a, 'a', now)]);
    states({ a: 'archived' });
    await checkWatched(now);
    expect(urls()).toEqual(['https://a.example/']);
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a]);
    openTab('https://new.example/');
    await checkWatched(now + 30_000);
    expect(urls()).toEqual(['https://new.example/']);
  });

  it("keeps the tab the person reads waiting while another tab's page asks whether to leave it", async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      openTab('https://keep.example/');
      const now = Date.now();
      const a = openTab('https://a.example/');
      const c = openTab('https://c.example/', { active: true });
      await watch([await entry(a, 'a', now), await entry(c, 'c', now)]);
      states({ a: 'archived', c: 'archived' });
      // a's page asks whether to leave it, and the browser brings a to the
      // front to ask.
      vi.mocked(browser.tabs.remove).mockImplementationOnce((async () => {
        tabs.get(a)!.active = true;
        tabs.get(c)!.active = false;
        return new Promise<void>(() => undefined);
      }) as never);
      const checking = checkWatched(now);
      await vi.advanceTimersByTimeAsync(REMOVE_WAIT_MS + SETTLE_MS);
      await checking;
      expect(urls()).toContain('https://c.example/');
      expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([c]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops every wait for a tab whose page asked whether to leave it, so it isn't asked again", async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      openTab('https://keep.example/');
      const now = Date.now();
      const x = openTab('https://x.example/');
      await watch([await entry(x, 'x', now, { send: 'first' }), await entry(x, 'x', now + 1, { send: 'second' })]);
      states({ x: 'archived' });
      const remove = vi.mocked(browser.tabs.remove);
      remove.mockImplementationOnce((() => new Promise<void>(() => undefined)) as never);
      const checking = checkWatched(now + 2);
      await vi.advanceTimersByTimeAsync(REMOVE_WAIT_MS + SETTLE_MS);
      await checking;
      expect(remove).toHaveBeenCalledTimes(1);
      expect(await watchedItem.getValue()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('counts only the tabs that wait: one switched to since it was sent is in use', async () => {
    const now = Date.now();
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    await noteActivated(b, 1);
    expect(await watch([await entry(a, 'a', now - 10), await entry(b, 'b', now - 10)])).toBe(1);
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a]);
  });

  it("doesn't put off the next check when more tabs start waiting", async () => {
    const now = Date.now();
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    const create = vi.spyOn(browser.alarms, 'create');
    await watch([await entry(a, 'a', now)]);
    await watch([await entry(b, 'b', now)]);
    expect(create).toHaveBeenCalledTimes(1);
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a, b]);
  });

  it('stops waiting after a day or in another browser session, whether or not the server answers', async () => {
    openTab('https://keep.example/');
    const now = Date.now();
    const [a, b, c] = ['a', 'b', 'c'].map((name) => openTab(`https://${name}.example/`));
    await watch([
      await entry(a!, 'a', now - WATCH_FOR_MS - 1),
      await entry(b!, 'b', now, { session: 'an earlier one' }),
      await entry(c!, 'c', now),
    ]);
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => {
        throw new TypeError('Failed to fetch');
      }),
    );
    await checkWatched(now);
    expect(urls()).toEqual(['https://a.example/', 'https://b.example/', 'https://c.example/', 'https://keep.example/']);
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([c]);
  });

  it('when the background starts, forgets other sessions\' tabs and checks again if any wait', async () => {
    const now = Date.now();
    const a = openTab('https://a.example/');
    const b = openTab('https://b.example/');
    await watchedItem.setValue([await entry(a, 'a', now), await entry(b, 'b', now, { session: 'an earlier one' })]);
    await resumeWatching();
    expect((await watchedItem.getValue()).map((w) => w.tabId)).toEqual([a]);
    expect(await browser.alarms.get(WATCH_ALARM)).toBeDefined();
    await watchedItem.setValue([]);
    await resumeWatching();
    expect(await browser.alarms.get(WATCH_ALARM)).toBeUndefined();
  });
});
