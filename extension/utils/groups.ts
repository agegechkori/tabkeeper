/**
 * The browser's tab groups, by name, for the block and allow lists' `group:` rules. A browser
 * without tab groups (or without the API, as Safari) has none, so group rules match no tab there.
 */
import { browser } from 'wxt/browser';

/** A tab group as the settings page offers it. */
export interface TabGroup {
  name: string;
  color?: string;
}

interface GroupsApi {
  query(info: object): Promise<{ id: number; title?: string; color?: string }[]>;
}

/** The browser's tab groups API, if it has one. */
function api(): GroupsApi | undefined {
  return (browser as unknown as { tabGroups?: GroupsApi }).tabGroups;
}

/** Each tab group's name, by its id: groups without a name are left out. */
export async function groupNames(): Promise<Map<number, string>> {
  const groups = await api()
    ?.query({})
    .catch(() => []);
  const names = new Map<number, string>();
  for (const group of groups ?? []) {
    const name = group.title?.trim();
    if (name) names.set(group.id, name);
  }
  return names;
}

/** The named tab groups open now, one per name. */
export async function openGroups(): Promise<TabGroup[]> {
  const groups = await api()
    ?.query({})
    .catch(() => []);
  const byName = new Map<string, TabGroup>();
  for (const group of groups ?? []) {
    const name = group.title?.trim();
    if (name && !byName.has(name.toLowerCase())) byName.set(name.toLowerCase(), { name, color: group.color });
  }
  return [...byName.values()];
}

/** The name of a tab's group, if it's in one with a name. */
export function groupOf(tab: { groupId?: number }, names: Map<number, string>): string | undefined {
  return tab.groupId !== undefined && tab.groupId >= 0 ? names.get(tab.groupId) : undefined;
}
