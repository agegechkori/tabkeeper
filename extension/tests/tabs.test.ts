import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeBrowser } from 'wxt/testing/fake-browser';
import { browser, type Browser } from 'wxt/browser';
import { LOAD_WAIT_MS, readTab } from '@/utils/tabs';

const tab = { id: 1, url: 'https://a.example/page#intro', status: 'complete' } as Browser.tabs.Tab;

/** The tab's page, as the script run in the tab reads it. */
function inTab(url: string, ready = 'complete'): void {
  vi.spyOn(browser.scripting, 'executeScript').mockResolvedValue([
    { frameId: 0, result: { url, html: '<html><body>The page</body></html>', ready } },
  ] as never);
}

beforeEach(() => fakeBrowser.reset());
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe('reading a tab', () => {
  it('gives the page as its tab has it, wherever in the page the tab is', async () => {
    inTab('https://a.example/page#comments');
    expect(await readTab(tab)).toContain('The page');
  });

  it('gives nothing for a tab that went on to another page since it was listed', async () => {
    inTab('https://a.example/elsewhere');
    expect(await readTab(tab)).toBeUndefined();
  });

  it('reads a tab still loading after the wait, if the browser has read all its page', async () => {
    vi.useFakeTimers();
    const loading = { ...tab, status: 'loading' } as Browser.tabs.Tab;
    vi.spyOn(browser.tabs, 'get').mockResolvedValue(loading as never);
    inTab('https://a.example/page', 'interactive');
    const read = readTab(loading);
    await vi.advanceTimersByTimeAsync(LOAD_WAIT_MS + 1000);
    expect(await read).toContain('The page');
  });

  it("gives nothing for a page the browser hasn't read all of", async () => {
    inTab('https://a.example/page', 'loading');
    expect(await readTab(tab)).toBeUndefined();
  });

  it("gives nothing for a page it can't read", async () => {
    vi.spyOn(browser.scripting, 'executeScript').mockRejectedValue(new Error('Cannot access contents of the page'));
    expect(await readTab(tab)).toBeUndefined();
  });
});
