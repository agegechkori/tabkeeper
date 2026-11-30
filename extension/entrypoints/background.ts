import { browser, type Browser } from 'wxt/browser';
import { defineBackground } from 'wxt/utils/define-background';
import { postPages } from '@/utils/api';
import {
  checkWatched,
  closeTabs,
  currentSession,
  forgetWatched,
  newSend,
  noteActivated,
  noteRemoved,
  reopenClosed,
  resumeWatching,
  watch,
  WATCH_ALARM,
} from '@/utils/close';
import { isReopenTabs, isSendTabs, type CloseWhen, type SendStarted } from '@/utils/messages';
import { describe, describeClosing, planClosing, readTabs, sendPages } from '@/utils/send';
import { closePinnedItem, jobItem, loadSettings } from '@/utils/settings';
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

  // Tabs that close once archived are checked by an alarm, which wakes the
  // background even after the browser stopped it. Waiting tabs of an earlier
  // browser session are forgotten, and the alarm set again if any wait (an
  // update of the extension clears alarms).
  const resumed = resumeWatching().catch(() => undefined);
  browser.alarms.onAlarm.addListener((alarm) => {
    if (alarm.name === WATCH_ALARM) void resumed.then(() => checkWatched());
  });
  // A waiting tab someone switches to is in use: it stays open. The tab the
  // browser makes active itself, when the one in front closes, isn't.
  browser.tabs.onActivated.addListener(({ tabId, windowId }) => {
    void noteActivated(tabId, windowId);
  });
  browser.tabs.onRemoved.addListener((_tabId, { windowId }) => {
    noteRemoved(windowId);
  });

  browser.runtime.onMessage.addListener((message: unknown, _sender, sendResponse: (answer: SendStarted) => void) => {
    if (isReopenTabs(message)) {
      void reopenClosed().then(
        () => sendResponse({ started: true }),
        (err: unknown) => sendResponse({ started: false, reason: err instanceof Error ? err.message : String(err) }),
      );
      return true;
    }
    if (!isSendTabs(message)) return;
    void ready.then(() => {
      if (running) {
        sendResponse({ started: false, reason: 'Already sending tabs: wait for it to finish.' });
        return;
      }
      running = true;
      sendResponse({ started: true });
      void send(message.tabIds, message.tagsLater, message.close).finally(() => {
        running = false;
      });
    });
    // The answer comes after this returns.
    return true;
  });
});

async function send(tabIds: number[], tagsLater: boolean, close: CloseWhen): Promise<void> {
  try {
    const sendRef = newSend();
    const settings = await loadSettings();
    const found = await Promise.all(tabIds.map((id) => browser.tabs.get(id).catch(() => undefined)));
    const tabs = found.filter((tab): tab is Browser.tabs.Tab => tab !== undefined);
    const { pages, tabs: sent, notWeb } = await readTabs(tabs, readTab, (read, total) =>
      jobItem.setValue({ state: 'reading', read, total }),
    );
    const received = await sendPages(
      pages,
      (batch) => postPages(settings, batch, tagsLater),
      (done, total) => jobItem.setValue({ state: 'sending', sent: done, total }),
    );
    let closing = '';
    if (close !== 'never' && pages.length > 0) {
      const closePinned = await closePinnedItem.getValue().catch(() => false);
      const plan = planClosing(sent, received.pages, close, closePinned);
      const { closed, asks, last, stays, stuck, used } = await closeTabs(
        plan.now.map(({ tab }) => ({ id: tab.id!, url: tab.url! })),
        sendRef,
      );
      // A page that asked whether to leave it is the person's: no earlier
      // send closes its tab either.
      await forgetWatched(asks);
      // A tab the browser wouldn't close for now (one being dragged) closes
      // once its page is archived instead.
      const retry = plan.now.filter(({ tab }) => stuck.includes(tab.id!));
      const session = await currentSession();
      const waiting = [...plan.later, ...retry];
      const later = await watch(
        waiting.map(({ tab, key }) => ({
          tabId: tab.id!,
          url: tab.url!,
          key,
          since: sendRef.at,
          send: sendRef.id,
          session,
        })),
      );
      closing = describeClosing(
        {
          closed,
          later,
          // Switched to: left open now, or not waiting.
          inUse: used + waiting.length - later,
          asks: asks.length,
          last: last.length,
          refused: stays,
          archived: plan.archived,
          fetched: plan.fetched,
          views: plan.views,
        },
        received.pages !== undefined,
      );
    }
    await jobItem.setValue({
      state: 'done',
      message: describe(received, notWeb, pages.length) + closing,
      at: Date.now(),
    });
  } catch (err) {
    await jobItem.setValue({
      state: 'error',
      message: err instanceof Error ? err.message : String(err),
      at: Date.now(),
    });
  }
}
