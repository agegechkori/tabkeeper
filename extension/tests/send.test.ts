import { describe as group, expect, it } from 'vitest';
import type { PageOutcome, Received, SentPage } from '@/utils/api';
import { isReopenTabs, isSendTabs } from '@/utils/messages';
import {
  MAX_HTML_CHARS,
  addReceived,
  batches,
  describe,
  describeBlocked,
  describeClosing,
  emptyReceived,
  isWebPage,
  planClosing,
  readTabs,
  sendPages,
  type TabInfo,
} from '@/utils/send';

const tab = (id: number, url: string, title = `Tab ${id}`): TabInfo => ({ id, url, title });

group('readTabs', () => {
  it('reads the web pages, in tab order, and counts the others', async () => {
    const tabs = [
      tab(1, 'https://a.example/'),
      tab(2, 'chrome://settings/'),
      tab(3, 'http://b.example/x'),
      tab(4, 'about:blank'),
      tab(5, 'https://c.example/'),
    ];
    const seen: number[] = [];
    const progress: string[] = [];
    const { pages, notWeb } = await readTabs(
      tabs,
      async (t) => {
        seen.push(t.id!);
        // Out of order on purpose: the pages still come back in tab order.
        await new Promise((resolve) => setTimeout(resolve, t.id === 1 ? 20 : 0));
        return t.id === 3 ? undefined : `<html>${t.id}</html>`;
      },
      (read, total) => {
        progress.push(`${read}/${total}`);
      },
    );
    expect(notWeb).toBe(2);
    expect(pages).toEqual([
      { url: 'https://a.example/', title: 'Tab 1', html: '<html>1</html>' },
      { url: 'http://b.example/x', title: 'Tab 3' },
      { url: 'https://c.example/', title: 'Tab 5', html: '<html>5</html>' },
    ]);
    expect(seen.sort()).toEqual([1, 3, 5]);
    expect(progress[0]).toBe('0/3');
    expect(progress.at(-1)).toBe('3/3');
  });

  it("sends a page it couldn't read without HTML, and cuts a huge one", async () => {
    const { pages } = await readTabs([tab(1, 'https://a.example/'), tab(2, 'https://b.example/')], async (t) => {
      if (t.id === 1) throw new Error('Cannot access contents of the page');
      return 'x'.repeat(MAX_HTML_CHARS + 10);
    });
    expect(pages[0]).toEqual({ url: 'https://a.example/', title: 'Tab 1' });
    expect(pages[1]!.html!.length).toBe(MAX_HTML_CHARS);
  });

  it('reads nothing from no tabs', async () => {
    expect(await readTabs([], async () => 'never')).toEqual({ pages: [], tabs: [], notWeb: 0 });
  });
});

group('batches', () => {
  const page = (n: number, size = 0): SentPage => ({ url: `https://${n}.example/`, html: 'x'.repeat(size) });

  it('keeps requests under the size and page limits', () => {
    const pages = [page(1, 4), page(2, 4), page(3, 4), page(4, 1)];
    expect(batches(pages, 8, 10).map((b) => b.length)).toEqual([2, 2]);
    expect(batches(pages, 100, 3).map((b) => b.length)).toEqual([3, 1]);
  });

  it('sends a page bigger than the limit on its own', () => {
    expect(batches([page(1, 2), page(2, 50), page(3, 2)], 10, 10).map((b) => b.length)).toEqual([1, 1, 1]);
  });

  it('makes no requests for no pages', () => {
    expect(batches([])).toEqual([]);
  });
});

group('sendPages', () => {
  it('posts each batch and adds up the answers', async () => {
    const pages = Array.from({ length: 45 }, (_, i) => ({ url: `https://${i}.example/` }));
    const sizes: number[] = [];
    const received = await sendPages(pages, async (batch) => {
      sizes.push(batch.length);
      return { ...emptyReceived(), added: batch.length - 1, known: 1 };
    });
    expect(sizes).toEqual([20, 20, 5]);
    expect(received.added).toBe(42);
    expect(received.known).toBe(3);
  });

  it('stops at the first request that fails', async () => {
    let calls = 0;
    const pages = Array.from({ length: 30 }, (_, i) => ({ url: `https://${i}.example/` }));
    await expect(
      sendPages(pages, async () => {
        calls += 1;
        throw new Error("Can't reach tabkeeper");
      }),
    ).rejects.toThrow("Can't reach tabkeeper");
    expect(calls).toBe(1);
  });
});

group('describe', () => {
  const received = (fields: Partial<Received>): Received => ({ ...emptyReceived(), ...fields });

  it("doesn't count pages that failed and weren't tried again as archived", () => {
    const page = (outcome: string) => ({ outcome, key: 'https://a.example/', kept: false });
    const pages = [page('archived'), page('failed_before'), page('failed_before')];
    expect(describe(received({ known: 3, pages }), 0, 3)).toBe(
      'Sent 3 tabs: 1 already archived, 2 that had failed, not tried again without the page (send them again with the tabs loaded).',
    );
    expect(describe(received({ retried: 2 }), 0, 2)).toBe('Sent 2 tabs: 2 that had failed, tried again.');
    const why = (reason: string) => ({ outcome: 'failed_before', key: 'https://a.example/', kept: false, reason });
    expect(describe(received({ known: 3, pages: [why('blocked'), why('not_found'), why('unsupported_type')] }), 0, 3)).toBe(
      "Sent 3 tabs: 1 behind a login, not tried again without the page (send it again with the tab loaded), 1 not found before, not tried again, 1 page tabkeeper can't read, such as a PDF.",
    );
  });

  it('says what happened to the tabs', () => {
    expect(describe(received({ added: 12, known: 2 }), 1, 14)).toBe(
      "Sent 14 tabs: 12 new, 2 already archived. 1 tab isn't a web page.",
    );
    expect(describe(received({ retried: 1 }), 0, 1)).toBe('Sent 1 tab: 1 that had failed, tried again.');
    expect(describe(received({ added: 1, duplicates: 1, filtered: 2, invalid: ['x'] }), 0, 5)).toBe(
      'Sent 5 tabs: 1 new, 1 duplicate, 2 skipped by your filter, 1 invalid.',
    );
  });

  it('says when there was nothing to send', () => {
    expect(describe(emptyReceived(), 3, 0)).toBe("Nothing to send: 3 tabs aren't web pages.");
    expect(describe(emptyReceived(), 0, 0)).toBe('No tabs to send.');
  });

  it('says which pages get a summary only', () => {
    expect(describe(received({ added: 2, waiting: 1, known: 1, tags_later: true }), 0, 4)).toBe(
      'Sent 4 tabs: 2 new, 1 already waiting, 1 already archived. 3 pages get a summary only; `tabkeeper revise-tags` tags them.',
    );
    expect(describe(received({ added: 1, tags_later: true }), 0, 1)).toBe(
      'Sent 1 tab: 1 new. 1 page gets a summary only; `tabkeeper revise-tags` tags it.',
    );
    expect(describe(received({ known: 2, tags_later: true }), 0, 2)).toBe('Sent 2 tabs: 2 already archived.');
  });

  it('adds answers up', () => {
    expect(addReceived(received({ added: 1, invalid: ['a'] }), received({ added: 2, invalid: ['b'] }))).toEqual(
      received({ added: 3, invalid: ['a', 'b'] }),
    );
    expect(addReceived(received({ tags_later: true }), received({})).tags_later).toBe(true);
  });
});

it('only web pages can be archived', () => {
  expect(isWebPage('https://a.example/')).toBe(true);
  expect(isWebPage('HTTP://a.example/')).toBe(true);
  for (const url of ['chrome://newtab/', 'about:blank', 'file:///tmp/a.html', 'moz-extension://x/popup.html', undefined]) {
    expect(isWebPage(url)).toBe(false);
  }
});

it('the background only acts on its own message', () => {
  expect(isSendTabs({ type: 'tabkeeper:send', tabIds: [1, 2], tagsLater: false, close: 'never' })).toBe(true);
  expect(isSendTabs({ type: 'tabkeeper:send', tabIds: [1], tagsLater: true, close: 'archived' })).toBe(true);
  for (const message of [
    null,
    'send',
    { type: 'tabkeeper:send', tagsLater: false, close: 'never' },
    { type: 'other', tabIds: [], tagsLater: false, close: 'never' },
    { type: 'tabkeeper:send', tabIds: ['1'], tagsLater: false, close: 'never' },
    { type: 'tabkeeper:send', tabIds: [1], close: 'never' },
    { type: 'tabkeeper:send', tabIds: [1], tagsLater: false },
    { type: 'tabkeeper:send', tabIds: [1], tagsLater: false, close: 'soon' },
  ]) {
    expect(isSendTabs(message)).toBe(false);
  }
  expect(isReopenTabs({ type: 'tabkeeper:reopen' })).toBe(true);
  expect(isReopenTabs({ type: 'tabkeeper:send' })).toBe(false);
});

group('planClosing', () => {
  const tab = (id: number, url: string, pinned = false): TabInfo => ({ id, url, pinned });
  const page = (outcome: string, key: string | null, kept: boolean, same_as?: number): PageOutcome => ({
    outcome,
    key,
    kept,
    ...(same_as !== undefined ? { same_as } : {}),
  });
  const tabs = [
    tab(1, 'https://a.example/'),
    tab(2, 'https://b.example/'),
    tab(3, 'https://c.example/'),
    tab(4, 'https://d.example/', true),
    tab(5, 'https://e.example/'),
    tab(6, 'https://f.example/'),
    tab(7, 'https://c.example/#again'),
    tab(8, 'https://a.example/'),
  ];
  const pages = [
    page('added', 'https://a.example/', true), // sent with its copy
    page('added', 'https://b.example/', false), // to be fetched
    page('archived', 'https://c.example/', false), // archived before
    page('waiting', 'https://d.example/', true), // pinned
    page('filtered', null, false),
    page('failed_before', 'https://f.example/', false),
    page('duplicate', 'https://c.example/', false, 2), // another tab of c
    page('duplicate', 'https://a.example/', true, 0), // another tab of a
  ];
  const ids = (list: { tab: TabInfo }[]) => list.map(({ tab }) => tab.id);

  it('closes nothing when told never, or without the answer tab by tab', () => {
    const nothing = { now: [], later: [], archived: 0, fetched: 0, retried: 0, views: 0 };
    expect(planClosing(tabs, pages, 'never', true)).toEqual(nothing);
    expect(planClosing(tabs, undefined, 'kept', true)).toEqual(nothing);
    expect(planClosing(tabs, pages.slice(1), 'kept', true)).toEqual(nothing);
  });

  it('closes the tabs the server has, at once, and says why the others stay', () => {
    const plan = planClosing(tabs, pages, 'kept', false);
    expect(ids(plan.now)).toEqual([1, 8]);
    expect([plan.later, plan.archived, plan.fetched]).toEqual([[], 2, 1]);
    expect(ids(planClosing(tabs, pages, 'kept', true).now)).toEqual([1, 4, 8]);
  });

  it('waits for pages to be archived', () => {
    const plan = planClosing(tabs, pages, 'archived', false);
    expect(plan.now).toEqual([]);
    expect(plan.later.map(({ tab, key }) => [tab.id, key])).toEqual([
      [1, 'https://a.example/'],
      [2, 'https://b.example/'],
      [8, 'https://a.example/'],
    ]);
    expect(plan.archived).toBe(2);
    expect(planClosing(tabs, pages, 'archived', true).later.map(({ tab }) => tab.id)).toEqual([1, 2, 4, 8]);
  });

  it('leaves every tab of a page archived before open', () => {
    // c's two tabs: the second, a repeat, goes with the first.
    for (const close of ['kept', 'archived'] as const) {
      const plan = planClosing(tabs, pages, close, false);
      expect([...ids(plan.now), ...plan.later.map(({ tab }) => tab.id)]).not.toContain(7);
    }
  });

  it('says what closing did', () => {
    const none = { closed: 0, later: 0, inUse: 0, asks: 0, last: 0, refused: 0, archived: 0, fetched: 0, retried: 0, views: 0 };
    expect(describeClosing({ ...none, closed: 2 }, true)).toBe(' Closed 2 tabs.');
    expect(describeClosing({ ...none, closed: 1, later: 3 }, true)).toBe(' Closed 1 tab. 3 tabs close once archived.');
    expect(describeClosing({ ...none, inUse: 1 }, true)).toBe(' 1 tab stays open: you switched to it after sending it.');
    expect(describeClosing({ ...none, refused: 1 }, true)).toBe(" 1 tab stays open: the browser wouldn't close it.");
    expect(describeClosing({ ...none, closed: 2, last: 1 }, true)).toBe(
      " Closed 2 tabs. 1 tab stays open: closing the browser's last tab would close the browser.",
    );
    expect(describeClosing({ ...none, closed: 1, asks: 1 }, true)).toBe(
      " Closed 1 tab. 1 tab's page asks whether to leave: it closes only if you leave.",
    );
    expect(describeClosing({ ...none, archived: 2 }, true)).toBe(
      ' 2 tabs stay open: their pages were already archived, and the archive keeps that copy.',
    );
    expect(describeClosing({ ...none, fetched: 1 }, true)).toBe(
      " 1 tab stays open: the browser couldn't give its page, so tabkeeper fetches it itself.",
    );
    expect(describeClosing({ ...none, retried: 2 }, true)).toBe(
      ' 2 tabs stay open: their pages are tried again without them, and they may be needed should they fail again.',
    );
    expect(describeClosing({ ...none, views: 2 }, true)).toBe(
      ' 2 tabs stay open: tabs of one page whose addresses differ after # can show different things, and the archive keeps one copy of a page.',
    );
    expect(describeClosing(none, true)).toBe('');
    expect(describeClosing(none, false)).toMatch(/update it to close tabs/);
  });

  it('never closes a private tab, nor says it will', () => {
    const two = [tab(1, 'https://a.example/'), { ...tab(2, 'https://b.example/'), incognito: true }];
    const answers = [page('added', 'https://a.example/', true), page('added', 'https://b.example/', true)];
    expect(ids(planClosing(two, answers, 'kept', false).now)).toEqual([1]);
    expect(planClosing(two, answers, 'archived', false).later.map((l) => l.tab.id)).toEqual([1]);
  });

  it('closes a tab the server fetches if another tab of its page gave the copy, in any batch', () => {
    const two = [tab(1, 'https://a.example/'), tab(2, 'https://a.example/')];
    // As answered for two requests: the first tab's page before its copy came.
    const answers = [page('added', 'https://a.example/', false), page('waiting', 'https://a.example/', true)];
    expect(ids(planClosing(two, answers, 'kept', false).now)).toEqual([1, 2]);
  });

  it('leaves tabs of one page open if their addresses differ after #, as they can show different things', () => {
    const mail = [
      tab(1, 'https://mail.example/u/0/#inbox'),
      tab(2, 'https://mail.example/u/0/#inbox/a-message'),
      tab(3, 'https://b.example/'),
    ];
    const answers = [
      page('added', 'https://mail.example/u/0', true),
      page('duplicate', 'https://mail.example/u/0', true, 0),
      page('added', 'https://b.example/', true),
    ];
    for (const close of ['kept', 'archived'] as const) {
      const plan = planClosing(mail, answers, close, false);
      expect([...ids(plan.now), ...plan.later.map(({ tab }) => tab.id)]).toEqual([3]);
      expect(plan.views).toBe(2);
    }
  });

  it('closes a tab whose page this send queued, though a later request found it archived', () => {
    const two = [tab(1, 'https://a.example/'), tab(2, 'https://a.example/')];
    const answers = [page('added', 'https://a.example/', true), page('archived', 'https://a.example/', false)];
    expect(ids(planClosing(two, answers, 'kept', false).now)).toEqual([1, 2]);
    expect(planClosing(two, answers, 'archived', false).later.map(({ tab }) => tab.id)).toEqual([1, 2]);
    const before = [page('archived', 'https://a.example/', false), page('archived', 'https://a.example/', false)];
    expect(planClosing(two, before, 'kept', false).archived).toBe(2);
    // Archived from the web, as the first tab gave no copy: the second tab's
    // stays open as one of a page archived before, not as one to fetch.
    const fetched = [page('added', 'https://a.example/', false), page('archived', 'https://a.example/', false)];
    const plan = planClosing(two, fetched, 'kept', false);
    expect([plan.now, plan.fetched, plan.archived]).toEqual([[], 1, 1]);
  });

  it('keeps answers tab by tab only if every batch gave them, with repeats pointing across batches', () => {
    const one = { ...emptyReceived(), pages: [page('added', 'https://a.example/', true)] };
    const two = { ...emptyReceived(), pages: [page('added', 'https://b.example/', true), page('duplicate', 'https://b.example/', true, 0)] };
    const both = addReceived(one, two).pages!;
    expect(both).toHaveLength(3);
    expect(both[2]!.same_as).toBe(1);
    expect(addReceived(one, { ...emptyReceived(), pages: undefined }).pages).toBeUndefined();
  });
});

group('describeBlocked', () => {
  it('says why tabs were left out: by the rules, or in groups the browser doesn\'t name', () => {
    expect(describeBlocked('Sent 1 tab.', 0, 1)).toBe('Sent 1 tab.');
    expect(describeBlocked('Sent 1 tab.', 2, 1)).toBe('Sent 1 tab. 2 tabs left out by your block and allow lists, not read or sent.');
    expect(describeBlocked('Sent 1 tab.', 2, 1, 1)).toBe(
      "Sent 1 tab. 2 tabs left out by your block and allow lists, not read or sent. 1 tab in tab groups this browser doesn't name, left out while your lists have group rules.",
    );
    expect(describeBlocked('', 0, 0, 3)).toBe(
      "Nothing sent: 3 tabs in tab groups this browser doesn't name, left out while your lists have group rules.",
    );
  });
});
