import { browser, type Browser } from 'wxt/browser';
import { defineBackground } from 'wxt/utils/define-background';
import { getFilter, postPages } from '@/utils/api';
import { placesNow, withPlace } from '@/utils/groups';
import { allowedBy, type TabPlace } from '@/utils/matcher';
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
import { describe, describeBlocked, describeClosing, isWebPage, planClosing, readTabs, sendPages } from '@/utils/send';
import { closePinnedItem, jobItem, loadSettings, type Settings } from '@/utils/settings';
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
    const open = found.filter((tab): tab is Browser.tabs.Tab => tab !== undefined);
    // The lists as they are now, checked here before any tab is read: a page
    // they leave out isn't read, and nothing of it is sent. Without lists (an
    // older tabkeeper), the server checks what it gets.
    const web = open.filter((tab) => isWebPage(tab.url));
    // Group rules ask about each tab's group, by its name.
    const placed = await placesNow(
      web,
      web.map((tab) => tab.url!),
    );
    const passing = await checkTabs(settings, placed);
    const left = new Set(passing ? web.filter((_, i) => !passing[i]) : []);
    // Left out as their groups have no name the browser shares.
    let unnamed = passing ? placed.filter((place, i) => !passing[i] && place.groupUnknown).length : 0;
    const tabs = open.filter((tab) => !left.has(tab));
    const read = await readTabs(tabs, readTab, (done, total) => jobItem.setValue({ state: 'reading', read: done, total }));
    // Asked again before anything is sent: a rule may have come while the
    // tabs were read, or a tab moved to another group. Each page goes with
    // its tab's group as it is now.
    const places = await placesNow(
      read.tabs,
      read.pages.map((page) => page.url),
    );
    const again = await checkTabs(settings, places);
    const pages = read.pages.map((page, i) => withPlace(page, places[i]!)).filter((_, i) => !again || again[i]);
    const sent = read.tabs.filter((_, i) => !again || again[i]);
    const { notWeb } = read;
    if (again) unnamed += places.filter((place, i) => !again[i] && place.groupUnknown).length;
    const blocked = left.size + read.pages.length - pages.length - unnamed;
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
          retried: plan.retried,
          views: plan.views,
        },
        received.pages !== undefined,
      );
    }
    await jobItem.setValue({
      state: 'done',
      message: describeBlocked(describe(received, notWeb, pages.length), blocked, pages.length, unnamed) + closing,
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

/** Whether the server's lists, as they are now, let each tab through; undefined without lists. */
async function checkTabs(settings: Settings, tabs: TabPlace[]): Promise<boolean[] | undefined> {
  const rules = await getFilter(settings);
  return rules && allowedBy(rules, tabs);
}

