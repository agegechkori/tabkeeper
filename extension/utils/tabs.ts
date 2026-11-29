import { browser, type Browser } from 'wxt/browser';

/** How long a tab still loading may take before it's sent without its page. */
export const LOAD_WAIT_MS = 10_000;

/** Whether the tab finishes loading within `LOAD_WAIT_MS`. */
async function loaded(id: number): Promise<boolean> {
  const end = Date.now() + LOAD_WAIT_MS;
  while (Date.now() < end) {
    const tab = await browser.tabs.get(id).catch(() => undefined);
    if (!tab) return false;
    if (tab.status === 'complete') return true;
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  return false;
}

/** A page as read in its tab: its address then, its HTML, and how far the browser has read it. */
interface ReadPage {
  url: string;
  html: string;
  /** `document.readyState`: 'loading' until the browser has read all of the page's HTML. */
  ready: string;
}

/** Runs in the tab: the page as the browser has it now, with its address. */
function pageInTab(): ReadPage {
  return { url: location.href, html: document.documentElement.outerHTML, ready: document.readyState };
}

/** The same, for `tabs.executeScript`. */
const PAGE_IN_TAB_CODE =
  '({ url: location.href, html: document.documentElement.outerHTML, ready: document.readyState })';

function isReadPage(value: unknown): value is ReadPage {
  const page = value as Partial<ReadPage> | null | undefined;
  return typeof page?.url === 'string' && typeof page.html === 'string' && typeof page.ready === 'string';
}

/** The address without its fragment: the archive keeps one page for both. */
const withoutFragment = (url: string) => url.split('#')[0];

/**
 * A tab's HTML as the browser has it, or nothing if it can't be read: a tab
 * that isn't loaded (discarded to save memory, or not yet restored), or a
 * page the browser keeps extensions out of (its own pages, extension stores,
 * PDFs). The server fetches such pages itself.
 */
export async function readTab(tab: Browser.tabs.Tab): Promise<string | undefined> {
  if (tab.id === undefined || tab.discarded || (tab.status as string | undefined) === 'unloaded') {
    return undefined;
  }
  // A tab still loading may not show all of its page yet: it gets a few
  // seconds to finish. An image or a frame can keep a tab loading for good,
  // so then the page is read anyway, if the browser has read all its HTML.
  if (tab.status === 'loading') await loaded(tab.id);
  let page: unknown;
  try {
    if (browser.scripting?.executeScript) {
      const [result] = await browser.scripting.executeScript({ target: { tabId: tab.id }, func: pageInTab });
      page = result?.result;
    } else {
      // Browsers without the scripting API (older Safari, Manifest V2).
      const tabs = browser.tabs as unknown as {
        executeScript(tabId: number, details: { code: string }): Promise<unknown[]>;
      };
      [page] = await tabs.executeScript(tab.id, { code: PAGE_IN_TAB_CODE });
    }
  } catch {
    return undefined;
  }
  // A tab that went on to another page since it was listed isn't read: that
  // page would be archived as the address the tab is sent with. Nor is a
  // page the browser hasn't read all of: the server fetches those itself.
  if (!isReadPage(page) || page.ready === 'loading') return undefined;
  if (tab.url === undefined || withoutFragment(page.url) !== withoutFragment(tab.url)) return undefined;
  return page.html;
}
