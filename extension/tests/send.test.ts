import { describe as group, expect, it } from 'vitest';
import type { Received, SentPage } from '@/utils/api';
import { isSendTabs } from '@/utils/messages';
import {
  MAX_HTML_CHARS,
  addReceived,
  batches,
  describe,
  emptyReceived,
  isWebPage,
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
    expect(await readTabs([], async () => 'never')).toEqual({ pages: [], notWeb: 0 });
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
  expect(isSendTabs({ type: 'tabkeeper:send', tabIds: [1, 2], tagsLater: false })).toBe(true);
  expect(isSendTabs({ type: 'tabkeeper:send', tabIds: [1], tagsLater: true })).toBe(true);
  for (const message of [
    null,
    'send',
    { type: 'tabkeeper:send', tagsLater: false },
    { type: 'other', tabIds: [], tagsLater: false },
    { type: 'tabkeeper:send', tabIds: ['1'], tagsLater: false },
    { type: 'tabkeeper:send', tabIds: [1] },
  ]) {
    expect(isSendTabs(message)).toBe(false);
  }
});
