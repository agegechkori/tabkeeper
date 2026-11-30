import { afterEach, describe, expect, it, vi } from 'vitest';
import { getPageStates, getStatus, postPages, ServerError } from '@/utils/api';

const settings = { server: 'http://127.0.0.1:7343', token: 'secret' };

function answer(status: number, body: unknown) {
  return vi.fn(async (_url: URL, _init?: RequestInit) =>
    new Response(typeof body === 'string' ? body : JSON.stringify(body), { status }),
  );
}

afterEach(() => {
  vi.unstubAllGlobals();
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
    await expect(getStatus({ ...settings, token: '' })).rejects.toThrow(/No token yet/);
    await expect(getStatus({ ...settings, server: 'not an address' })).rejects.toThrow(/isn't a server address/);
    expect(fetch).not.toHaveBeenCalled();
  });
});
