import { browser, type Browser } from 'wxt/browser';

/** Runs in the tab: the page as the browser has it now. */
function pageHtml(): string {
  return document.documentElement.outerHTML;
}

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
  try {
    if (browser.scripting?.executeScript) {
      const [result] = await browser.scripting.executeScript({ target: { tabId: tab.id }, func: pageHtml });
      return typeof result?.result === 'string' ? result.result : undefined;
    }
    // Browsers without the scripting API (older Safari, Manifest V2).
    const tabs = browser.tabs as unknown as {
      executeScript(tabId: number, details: { code: string }): Promise<unknown[]>;
    };
    const [html] = await tabs.executeScript(tab.id, { code: 'document.documentElement.outerHTML' });
    return typeof html === 'string' ? html : undefined;
  } catch {
    return undefined;
  }
}
