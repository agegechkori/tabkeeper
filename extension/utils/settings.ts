import { storage } from 'wxt/utils/storage';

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
/** Send pages for summaries only, leaving their tags to `tabkeeper revise-tags`. */
export const tagsLaterItem = storage.defineItem<boolean>('local:tagsLater', { fallback: false });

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
