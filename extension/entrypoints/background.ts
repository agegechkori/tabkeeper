import { browser, type Browser } from 'wxt/browser';
import { defineBackground } from 'wxt/utils/define-background';
import { postPages } from '@/utils/api';
import { isSendTabs, type SendStarted } from '@/utils/messages';
import { describe, readTabs, sendPages } from '@/utils/send';
import { jobItem, loadSettings } from '@/utils/settings';
import { readTab } from '@/utils/tabs';

export default defineBackground(() => {
  // A send can't outlive the background (browsers stop an idle one), so one
  // still shown as running when the background starts was interrupted.
  const ready = jobItem.getValue().then(async (job) => {
    if (job.state === 'reading' || job.state === 'sending') {
      await jobItem.setValue({ state: 'error', message: 'Sending was interrupted. Send the tabs again.', at: Date.now() });
    }
  });
  let running = false;

  browser.runtime.onMessage.addListener((message: unknown, _sender, sendResponse: (answer: SendStarted) => void) => {
    if (!isSendTabs(message)) return;
    void ready.then(() => {
      if (running) {
        sendResponse({ started: false, reason: 'Already sending tabs: wait for it to finish.' });
        return;
      }
      running = true;
      sendResponse({ started: true });
      void send(message.tabIds, message.tagsLater).finally(() => {
        running = false;
      });
    });
    // The answer comes after this returns.
    return true;
  });
});

async function send(tabIds: number[], tagsLater: boolean): Promise<void> {
  try {
    const settings = await loadSettings();
    const found = await Promise.all(tabIds.map((id) => browser.tabs.get(id).catch(() => undefined)));
    const tabs = found.filter((tab): tab is Browser.tabs.Tab => tab !== undefined);
    const { pages, notWeb } = await readTabs(tabs, readTab, (read, total) =>
      jobItem.setValue({ state: 'reading', read, total }),
    );
    const received = await sendPages(
      pages,
      (batch) => postPages(settings, batch, tagsLater),
      (sent, total) => jobItem.setValue({ state: 'sending', sent, total }),
    );
    await jobItem.setValue({ state: 'done', message: describe(received, notWeb, pages.length), at: Date.now() });
  } catch (err) {
    await jobItem.setValue({
      state: 'error',
      message: err instanceof Error ? err.message : String(err),
      at: Date.now(),
    });
  }
}
