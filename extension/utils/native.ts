/**
 * Finding `tabkeeper serve` without its token pasted into the settings: the browser runs
 * `tabkeeper native-host` (native messaging), which answers with where the latest `serve` listens
 * and its token. It's there once `tabkeeper connect-browsers` has run; else the settings are
 * pasted as before.
 */
import { browser } from 'wxt/browser';
import { serverItem, tokenItem, type Settings } from './settings';

/** The host's name, as `connect-browsers` registers it. */
export const HOST_NAME = 'tabkeeper';

/** What the host said: where the server is, or why it can't say. */
export type Found = { settings: Settings } | { problem: string };

/** Asks the host where `tabkeeper serve` is. */
export async function findServer(): Promise<Found> {
  const runtime = browser.runtime as unknown as {
    sendNativeMessage?(application: string, message: object): Promise<unknown>;
  };
  if (!runtime.sendNativeMessage) return { problem: "this browser doesn't let extensions ask tabkeeper" };
  let answer: unknown;
  try {
    answer = await runtime.sendNativeMessage(HOST_NAME, { type: 'connection' });
  } catch {
    return { problem: 'run `tabkeeper connect-browsers` once to let the extension find it by itself' };
  }
  const reply = answer as { server?: unknown; token?: unknown; error?: unknown } | undefined;
  if (typeof reply?.server === 'string' && typeof reply.token === 'string' && reply.token) {
    return { settings: { server: reply.server, token: reply.token } };
  }
  return { problem: typeof reply?.error === 'string' ? reply.error : "tabkeeper's answer had no token" };
}

/** When the host was last asked in vain, in this page or background: it isn't asked again soon after. */
let lastMiss = 0;
const ASK_AGAIN_MS = 5_000;

/**
 * Settings to try instead of `used`, which didn't work: those the host gives, saved, if they
 * differ. Undefined if there are none.
 */
export async function betterSettings(used: Settings): Promise<Settings | undefined> {
  if (Date.now() - lastMiss < ASK_AGAIN_MS) return undefined;
  const found = await findServer();
  if ('problem' in found || (found.settings.server === used.server && found.settings.token === used.token)) {
    lastMiss = Date.now();
    return undefined;
  }
  await Promise.all([serverItem.setValue(found.settings.server), tokenItem.setValue(found.settings.token)]);
  return found.settings;
}

/** Forgets a lookup in vain, so the next one asks (tests). */
export function resetLookups(): void {
  lastMiss = 0;
}
