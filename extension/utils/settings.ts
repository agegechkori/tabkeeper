import { storage } from 'wxt/utils/storage';
import type { CloseWhen } from './messages';

/** Where `tabkeeper serve` listens unless told otherwise. */
export const DEFAULT_SERVER = 'http://127.0.0.1:7343';

export interface Settings {
  /** The address of `tabkeeper serve`. */
  server: string;
  /** The token `tabkeeper serve` prints. */
  token: string;
}

export const serverItem = storage.defineItem<string>('local:server', { fallback: DEFAULT_SERVER });
export const tokenItem = storage.defineItem<string>('local:token', { fallback: '' });
/**
 * The settings came from `tabkeeper native-host`, or agreed with it: it may replace them when they
 * stop working. Settings typed in for another server aren't replaced: they may be another archive's.
 */
export const foundItem = storage.defineItem<boolean>('local:settingsFound', { fallback: false });
/** Send pages for summaries only, leaving their tags to `tabkeeper revise-tags`. */
export const tagsLaterItem = storage.defineItem<boolean>('local:tagsLater', { fallback: false });
/** When sent tabs close. */
export const closeWhenItem = storage.defineItem<CloseWhen>('local:closeWhen', { fallback: 'never' });
/** Pinned tabs close too, when sent tabs close. */
export const closePinnedItem = storage.defineItem<boolean>('local:closePinned', { fallback: false });

/** A send that may close tabs: "Reopen" keeps the tabs of the latest one that did. */
export interface SendRef {
  id: string;
  /** When it started, in milliseconds. */
  at: number;
}

/** A sent tab that closes once its page is archived. */
export interface Watched {
  tabId: number;
  /** The address it showed when sent: it closes only if it still shows it. */
  url: string;
  /** Its page as the archive knows it (the server's `key`). */
  key: string;
  /** When it was sent, in milliseconds: its send's `at`. */
  since: number;
  /** Its send's id. */
  send: string;
  /** The browser session it was sent in (`currentSession`): a tab id holds for that session only. */
  session: string;
  /** It was made the active tab after it was sent: someone uses it, so it stays open. */
  used?: boolean;
}
export const watchedItem = storage.defineItem<Watched[]>('local:closeWatch', { fallback: [] });

/** A tab the extension closed, to reopen it where it was. */
export interface ClosedTab {
  /** Tells this record from all others. */
  id: string;
  url: string;
  /** The tab's id in its session: "Reopen" leaves out a tab still open. */
  tabId?: number;
  windowId?: number;
  /** Its position when it closed: undoing the closes in reverse puts it back there. */
  index?: number;
  /** How many tabs its window had when it closed, itself included (`windowOrder`). */
  windowTabs?: number;
  pinned?: boolean;
  /** Firefox's container, so the tab reopens with its logins. */
  cookieStoreId?: string;
  /** The browser session it closed in: its window and position hold for that session only. */
  session: string;
}

/** The tabs closed by the latest send that closed tabs, for the popup's "Reopen", in the order they closed. */
export interface Reopen {
  send: string;
  sentAt: number;
  tabs: ClosedTab[];
}
export const reopenItem = storage.defineItem<Reopen>('local:reopen', { fallback: { send: '', sentAt: 0, tabs: [] } });

/** This browser session's id: kept in memory only while the browser runs and the extension isn't updated. */
export const sessionItem = storage.defineItem<string>('session:id', { fallback: '' });

export async function loadSettings(): Promise<Settings> {
  const [server, token] = await Promise.all([serverItem.getValue(), tokenItem.getValue()]);
  return { server: server.trim() || DEFAULT_SERVER, token: token.trim() };
}

/** Sending tabs, as the background tells the popup. */
export type Job =
  | { state: 'idle' }
  | { state: 'reading'; read: number; total: number }
  | { state: 'sending'; sent: number; total: number }
  | { state: 'done'; message: string; at: number }
  | { state: 'error'; message: string; at: number };

export const jobItem = storage.defineItem<Job>('local:job', { fallback: { state: 'idle' } });
