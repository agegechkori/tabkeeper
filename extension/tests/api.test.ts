import { afterEach, describe, expect, it, vi } from 'vitest';
import { fakeBrowser } from 'wxt/testing/fake-browser';
import { browser } from 'wxt/browser';
import { getPageStates, getStatus, postPages, ServerError } from '@/utils/api';
import { resetLookups } from '@/utils/native';
import { foundItem, loadSettings } from '@/utils/settings';

const settings = { server: 'http://127.0.0.1:7343', token: 'secret' };

function answer(status: number, body: unknown) {
  return vi.fn(async (_url: URL, _init?: RequestInit) =>
    new Response(typeof body === 'string' ? body : JSON.stringify(body), { status }),
  );
}

type Native = { sendNativeMessage?: (application: string, message: object) => Promise<unknown> };
const native = (reply: (application: string) => Promise<unknown>) => {
  const send = vi.fn(reply);
  (browser.runtime as unknown as Native).sendNativeMessage = send;
  return send;
};

afterEach(() => {
  vi.unstubAllGlobals();
  delete (browser.runtime as unknown as Native).sendNativeMessage;
  resetLookups();
  fakeBrowser.reset();
});

describe('the server API', () => {
  it('sends the token and the pages', async () => {
    const fetch = answer(200, { added: 1 });
    vi.stubGlobal('fetch', fetch);
    const received = await postPages(settings, [{ url: 'https://a.example/', html: '<p>A</p>' }]);
    expect(received.added).toBe(1);
    const [url, init] = fetch.mock.calls[0]!;
    expect(String(url)).toBe('http://127.0.0.1:7343/api/pages');
    expect(init?.method).toBe('POST');
    expect((init?.headers as Record<string, string>).Authorization).toBe('Bearer secret');
    expect(JSON.parse(String(init?.body))).toEqual({
      pages: [{ url: 'https://a.example/', html: '<p>A</p>' }],
      tags_later: false,
    });
  });

  it('can ask for summaries only, the tags coming later', async () => {
    const fetch = answer(200, { added: 1, tags_later: true });
    vi.stubGlobal('fetch', fetch);
    const received = await postPages(settings, [{ url: 'https://a.example/' }], true);
    expect(JSON.parse(String(fetch.mock.calls[0]![1]?.body)).tags_later).toBe(true);
    expect(received.tags_later).toBe(true);
  });

  it("takes an older tabkeeper's silence to mean it tagged the pages", async () => {
    vi.stubGlobal('fetch', answer(200, { added: 1 }));
    const received = await postPages(settings, [{ url: 'https://a.example/' }], true);
    expect(received.tags_later).toBe(false);
    expect(received.pages).toBeUndefined();
  });

  it('passes on what became of each tab', async () => {
    const pages = [{ outcome: 'added', key: 'https://a.example/', kept: true }];
    vi.stubGlobal('fetch', answer(200, { added: 1, pages }));
    expect((await postPages(settings, [{ url: 'https://a.example/', html: '<p>A</p>' }])).pages).toEqual(pages);
  });

  it('asks where pages are by their keys', async () => {
    const fetch = answer(200, { pages: [{ key: 'https://a.example/', state: 'archived' }] });
    vi.stubGlobal('fetch', fetch);
    expect(await getPageStates(settings, ['https://a.example/'])).toEqual([{ key: 'https://a.example/', state: 'archived' }]);
    const [url, init] = fetch.mock.calls[0]!;
    expect(String(url)).toBe('http://127.0.0.1:7343/api/pages/status');
    expect(JSON.parse(String(init?.body))).toEqual({ keys: ['https://a.example/'] });
  });

  it('reads the status', async () => {
    vi.stubGlobal('fetch', answer(200, { version: '0.1.0', done: 3, pending: 1 }));
    expect((await getStatus(settings)).done).toBe(3);
  });

  it('explains each way it can fail', async () => {
    const cases: [ReturnType<typeof vi.fn>, RegExp][] = [
      [vi.fn(async () => { throw new TypeError('Failed to fetch'); }), /Can't reach tabkeeper at http:\/\/127\.0\.0\.1:7343/],
      [answer(401, 'wrong or missing token'), /refused the token/],
      [answer(403, 'requests must be addressed to 127.0.0.1'), /127\.0\.0\.1 or localhost/],
      [answer(500, 'database is locked'), /answered 500: database is locked/],
    ];
    for (const [fetch, message] of cases) {
      vi.stubGlobal('fetch', fetch);
      const error = await getStatus(settings).catch((err: unknown) => err);
      expect(error).toBeInstanceOf(ServerError);
      expect((error as Error).message).toMatch(message);
    }
  });

  it("doesn't call the server without a token or with a bad address", async () => {
    const fetch = answer(200, {});
    vi.stubGlobal('fetch', fetch);
    await expect(getStatus({ ...settings, token: '' })).rejects.toThrow(/isn't set up yet.*connect-browsers/);
    await expect(getStatus({ ...settings, server: 'not an address' })).rejects.toThrow(/isn't a server address/);
    expect(fetch).not.toHaveBeenCalled();
  });

  /** A server at 7400 that takes only the token 'fresh'; tabkeeper says so. */
  function freshServer() {
    const send = native(async () => ({ server: 'http://127.0.0.1:7400', token: 'fresh' }));
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: URL, init?: RequestInit) => {
        const token = (init?.headers as Record<string, string>).Authorization;
        return String(url).startsWith('http://127.0.0.1:7400') && token === 'Bearer fresh'
          ? new Response(JSON.stringify({ done: 5 }), { status: 200 })
          : new Response('wrong or missing token', { status: 401 });
      }),
    );
    return send;
  }

  it('asks tabkeeper where it is when it has no settings, keeps the answer, and sends again', async () => {
    const send = freshServer();
    expect((await getStatus({ ...settings, token: '' })).done).toBe(5);
    expect(send).toHaveBeenCalledWith('tabkeeper', { type: 'connection' });
    expect(await loadSettings()).toEqual({ server: 'http://127.0.0.1:7400', token: 'fresh' });
    expect(await foundItem.getValue()).toBe(true);
  });

  it('follows tabkeeper to another server when the settings came from it', async () => {
    freshServer();
    await foundItem.setValue(true);
    expect((await getStatus(settings)).done).toBe(5);
    expect(await loadSettings()).toEqual({ server: 'http://127.0.0.1:7400', token: 'fresh' });
  });

  it("doesn't trade settings typed in for another server's, which may be another archive", async () => {
    const send = freshServer();
    await expect(getStatus(settings)).rejects.toThrow(/refused the token/);
    expect(send).toHaveBeenCalledTimes(1);
    expect((await loadSettings()).token).toBe('');
    // The same server with a wrong token: tabkeeper knows the right one.
    resetLookups();
    expect((await getStatus({ server: 'http://127.0.0.1:7400', token: 'typo' })).done).toBe(5);
  });

  it('lets tabkeeper replace typed settings once they agree with it', async () => {
    // The server is down, and tabkeeper names the same one: they agree.
    native(async () => settings);
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch'); }));
    await expect(getStatus(settings)).rejects.toThrow(/Can't reach/);
    expect(await foundItem.getValue()).toBe(true);
    // It comes back on another port.
    resetLookups();
    freshServer();
    expect((await getStatus(settings)).done).toBe(5);
  });

  it("says what went wrong when tabkeeper can't help, and doesn't ask again at once", async () => {
    vi.stubGlobal('fetch', answer(401, 'wrong or missing token'));
    const send = native(async () => {
      throw new Error('Specified native messaging host not found.');
    });
    await expect(getStatus(settings)).rejects.toThrow(/refused the token.*connect-browsers/);
    await expect(getStatus(settings)).rejects.toThrow(/refused the token/);
    expect(send).toHaveBeenCalledTimes(1);
    resetLookups();
    // The same settings again: nothing better to try.
    native(async () => settings);
    await expect(getStatus(settings)).rejects.toThrow(/refused the token/);
  });

  it("doesn't ask tabkeeper when the server answered with another error", async () => {
    vi.stubGlobal('fetch', answer(500, 'database is locked'));
    const send = native(async () => ({ server: 'http://127.0.0.1:7400', token: 'fresh' }));
    await expect(getStatus(settings)).rejects.toThrow(/answered 500/);
    expect(send).not.toHaveBeenCalled();
  });
});
