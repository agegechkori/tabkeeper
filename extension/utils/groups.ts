/**
 * The browser's tab groups, by name, for the block and allow lists' `group:` rules. A browser
 * without tab groups has none. One whose groups can't be named (no API, as in some Firefox
 * versions, or a call that fails) gets tabs whose group isn't known, and those the lists leave out
 * while they have group rules (`allowedBy`): a block rule must not let a tab through because its
 * group's name couldn't be read.
 */
import { browser } from 'wxt/browser';
import type { TabPlace } from './matcher';

/** A tab group as the settings page offers it. */
export interface TabGroup {
  name: string;
  color?: string;
}

interface GroupsApi {
  query(info: object): Promise<{ id: number; title?: string; color?: string }[]>;
}

async function query(): Promise<{ id: number; title?: string; color?: string }[] | undefined> {
  const api = (browser as unknown as { tabGroups?: GroupsApi }).tabGroups;
  if (!api) return undefined;
  try {
    return await api.query({});
  } catch {
    return undefined;
  }
}

/**
 * Each tab group's name by its id, trimmed ('' for a group without one); undefined if the
 * browser's groups can't be read.
 */
export async function groupNames(): Promise<Map<number, string> | undefined> {
  const groups = await query();
  return groups && new Map(groups.map((group) => [group.id, group.title?.trim() ?? '']));
}

/** The named tab groups open now, one per name, case aside. */
export async function openGroups(): Promise<TabGroup[]> {
  const byName = new Map<string, TabGroup>();
  for (const group of (await query()) ?? []) {
    const name = group.title?.trim();
    if (name && !byName.has(name.toLowerCase())) byName.set(name.toLowerCase(), { name, color: group.color });
  }
  return [...byName.values()];
}

/**
 * A tab as the lists ask about it: its address, and its group's name if it's in a named one. A tab
 * in a group whose name isn't known (`names` couldn't be read, or lacks the group, as one made
 * since) is marked so.
 */
export function placeOf(url: string, tab: { groupId?: number }, names: Map<number, string> | undefined): TabPlace {
  if (tab.groupId === undefined || tab.groupId < 0) return { url };
  const name = names?.get(tab.groupId);
  if (name === undefined) return { url, groupUnknown: true };
  return name ? { url, group: name } : { url };
}
