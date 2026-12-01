import { fakeBrowser } from 'wxt/testing/fake-browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { browser } from 'wxt/browser';
import { groupNames, openGroups, placeOf, placesNow, withPlace } from '@/utils/groups';

type Api = { tabGroups?: { query(info: object): Promise<{ id: number; title?: string; color?: string }[]> } };
const withGroups = (query: Api['tabGroups']) => {
  (browser as unknown as Api).tabGroups = query;
};

afterEach(() => {
  vi.restoreAllMocks();
  delete (browser as unknown as Api).tabGroups;
  fakeBrowser.reset();
});

describe('tab groups, as the lists ask about them', () => {
  it('names each group, trimmed, and an unnamed one as none', async () => {
    withGroups({ query: async () => [{ id: 1, title: ' Bank ' }, { id: 2, title: '' }, { id: 3 }] });
    const names = await groupNames();
    expect(placeOf('https://a/', { groupId: 1 }, names)).toEqual({ url: 'https://a/', group: 'Bank' });
    expect(placeOf('https://a/', { groupId: 2 }, names)).toEqual({ url: 'https://a/' });
    expect(placeOf('https://a/', { groupId: 3 }, names)).toEqual({ url: 'https://a/' });
    expect(placeOf('https://a/', { groupId: -1 }, names)).toEqual({ url: 'https://a/' });
    expect(placeOf('https://a/', {}, names)).toEqual({ url: 'https://a/' });
    expect(placeOf('https://a/', { groupId: 9 }, names), 'a group made since').toEqual({ url: 'https://a/', groupUnknown: true });
  });

  it("marks a grouped tab's group unknown when the browser's groups can't be read", async () => {
    expect(await groupNames(), 'no API').toBeUndefined();
    expect(placeOf('https://a/', { groupId: 1 }, undefined)).toEqual({ url: 'https://a/', groupUnknown: true });
    expect(placeOf('https://a/', { groupId: -1 }, undefined), 'a tab in no group is known').toEqual({ url: 'https://a/' });
    withGroups({
      query: async () => {
        throw new Error('no permission');
      },
    });
    expect(await groupNames(), 'a call that fails').toBeUndefined();
    expect(await openGroups()).toEqual([]);
  });

  it('offers each named group once, case aside', async () => {
    withGroups({
      query: async () => [
        { id: 1, title: 'Bank', color: 'red' },
        { id: 2, title: 'bank ' },
        { id: 3, title: '' },
        { id: 4, title: 'Reading' },
      ],
    });
    expect(await openGroups()).toEqual([{ name: 'Bank', color: 'red' }, { name: 'Reading', color: undefined }]);
  });

  it("reads each tab's group again, as it is now, and keeps a closed tab as it was", async () => {
    withGroups({ query: async () => [{ id: 1, title: 'Bank' }] });
    vi.spyOn(browser.tabs, 'get').mockImplementation(async (id: number) => {
      if (id === 2) throw new Error('closed');
      return { id, groupId: 1 } as never;
    });
    const tabs = [{ id: 1, groupId: -1 }, { id: 2, groupId: 7 }] as never[];
    expect(await placesNow(tabs, ['https://a/', 'https://b/'])).toEqual([
      { url: 'https://a/', group: 'Bank' },
      { url: 'https://b/', groupUnknown: true },
    ]);
  });

  it('sends a page with its group as placed, and nothing of an older one', () => {
    const page = { url: 'https://a/', title: 'A', group: 'Old' };
    expect(withPlace(page, { url: 'https://a/', group: 'Bank' })).toEqual({ url: 'https://a/', title: 'A', group: 'Bank' });
    expect(withPlace(page, { url: 'https://a/' })).toEqual({ url: 'https://a/', title: 'A' });
    expect(withPlace(page, { url: 'https://a/', groupUnknown: true })).toEqual({ url: 'https://a/', title: 'A', group_unknown: true });
  });
});
