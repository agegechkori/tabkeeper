import '@/assets/style.css';
import { browser, type Browser } from 'wxt/browser';
import { addFilterRule, getFilter, getStatus, removeFilterRule } from '@/utils/api';
import { domainsOf, isGroupRule, normalizeUrl, type FilterRule, type RuleList } from '@/utils/filter';
import { fuzzyFind } from '@/utils/fuzzy';
import { findServer, keepFound } from '@/utils/native';
import { openGroups } from '@/utils/groups';
import { closePinnedItem, DEFAULT_SERVER, foundItem, loadSettings, serverItem, tokenItem, type Settings } from '@/utils/settings';

const form = document.querySelector<HTMLFormElement>('#form')!;
const server = document.querySelector<HTMLInputElement>('#server')!;
const token = document.querySelector<HTMLInputElement>('#token')!;
const result = document.querySelector<HTMLParagraphElement>('#result')!;

function entered(): Settings {
  return { server: server.value.trim() || DEFAULT_SERVER, token: token.value.trim() };
}

function say(text: string, ok: boolean): void {
  result.textContent = text;
  result.className = `job ${ok ? 'done' : 'error'}`;
}

async function test(): Promise<void> {
  say('Connecting…', true);
  try {
    const status = await getStatus(entered());
    say(`Connected to tabkeeper ${status.version}: ${status.done} pages archived, ${status.pending} waiting.`, true);
  } catch (err) {
    say(err instanceof Error ? err.message : String(err), false);
  }
  // The request may have found and kept other settings (`tabkeeper native-host`).
  await showSaved();
}

async function showSaved(): Promise<void> {
  const [s, t] = await Promise.all([serverItem.getValue(), tokenItem.getValue()]);
  server.value = s;
  token.value = t;
}

/** Asks tabkeeper where it is, and keeps the answer. */
async function discover(): Promise<boolean> {
  say('Asking tabkeeper…', true);
  const found = await findServer();
  if ('problem' in found) {
    say(`tabkeeper can't say where it is: ${found.problem}.`, false);
    return false;
  }
  await keepFound(found.settings);
  await showSaved();
  await test();
  return true;
}

form.addEventListener('submit', (event) => {
  event.preventDefault();
  const settings = entered();
  void Promise.all([
    serverItem.setValue(settings.server),
    tokenItem.setValue(settings.token),
    foundItem.setValue(false),
  ])
    .then(test)
    .then(loadRules);
});
document.querySelector('#test')!.addEventListener('click', () => void test());

document.querySelector('#discover')!.addEventListener('click', () => void discover().then(loadRules));
// Not set up yet: tabkeeper may say where it is.
void showSaved().then(async () => {
  if (!token.value && (await discover())) await loadRules();
});

// Saved as it changes: it isn't part of the connection.
const closePinned = document.querySelector<HTMLInputElement>('#close-pinned')!;
void closePinnedItem.getValue().then((value) => {
  closePinned.checked = value;
});
closePinned.addEventListener('change', () => {
  closePinnedItem.setValue(closePinned.checked).catch(() => {
    closePinned.checked = !closePinned.checked;
    say("Couldn't save that setting. Try again.", false);
  });
});

// The block and allow lists, as the server keeps them.
const listsStatus = document.querySelector<HTMLParagraphElement>('#lists-status')!;
const lists = { allow: document.querySelector<HTMLUListElement>('#allow')!, deny: document.querySelector<HTMLUListElement>('#deny')! };
const find = document.querySelector<HTMLInputElement>('#find')!;
const found = document.querySelector<HTMLUListElement>('#found')!;
const addForm = document.querySelector<HTMLFormElement>('#add')!;
const kind = document.querySelector<HTMLSelectElement>('#kind')!;
const value = document.querySelector<HTMLInputElement>('#value')!;
const list = document.querySelector<HTMLSelectElement>('#list')!;
let rules: FilterRule[] = [];

function listsSay(text: string, ok: boolean): void {
  listsStatus.textContent = text;
  listsStatus.className = text ? `job ${ok ? 'done' : 'error'}` : 'job';
}

const FROM: Record<FilterRule['from'], string> = {
  config: 'config file',
  command_line: 'command line',
  added: 'added here',
};

function item(what: string, detail: string | undefined, ...buttons: [string, () => void][]): HTMLLIElement {
  const li = document.createElement('li');
  const text = document.createElement('span');
  text.className = 'what';
  text.textContent = what;
  if (detail) {
    const small = document.createElement('small');
    small.textContent = detail;
    text.append(small);
  }
  li.append(text);
  for (const [label, act] of buttons) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'secondary';
    button.textContent = label;
    button.addEventListener('click', act);
    li.append(button);
  }
  return li;
}

function showRules(): void {
  for (const name of ['allow', 'deny'] as const) {
    const mine = rules.filter((r) => r.list === name);
    const items = mine.map((r) => {
      if (r.from !== 'added') {
        const li = item(r.rule, undefined);
        const from = document.createElement('span');
        from.className = 'from';
        from.textContent = FROM[r.from];
        li.append(from);
        return li;
      }
      return item(r.rule, undefined, ['Remove', () => void change(r.rule, name, false)]);
    });
    if (items.length === 0) {
      const empty = document.createElement('li');
      empty.className = 'empty';
      empty.textContent = name === 'allow' ? 'None: every page not blocked is sent.' : 'None.';
      items.push(empty);
    }
    lists[name].replaceChildren(...items);
  }
}

async function loadRules(): Promise<void> {
  try {
    const got = await getFilter(await loadSettings());
    if (!got) {
      listsSay('This tabkeeper keeps no lists: update it to use them.', false);
      return;
    }
    rules = got;
    listsSay('', true);
    showRules();
  } catch (err) {
    listsSay(err instanceof Error ? err.message : String(err), false);
  }
}

/**
 * What a new allow rule starts to limit, as a question, if it does: the first allow rule limits
 * the tabs sent, and the first that isn't on a tab group limits imports too, which group rules
 * leave be.
 */
function limits(rule: string): string | undefined {
  const allows = rules.filter((r) => r.list === 'allow');
  const after = 'Blocking still wins over allowing.';
  if (isGroupRule(rule)) {
    if (allows.length > 0) return undefined;
    return `Allow only the tabs of the group ${rule.replace(/^\s*group\s*:\s*/, '')}? With an allow rule, only tabs matching an allow rule are sent. Group rules don't limit what's imported. ${after}`;
  }
  if (allows.some((r) => !isGroupRule(r.rule))) return undefined;
  if (allows.length > 0) {
    return `Allow ${rule}? Your allow list has only tab group rules, which leave imports be: with this rule, only pages matching it are imported. ${after}`;
  }
  return `Allow only ${rule}? With an allow rule, only pages matching an allow rule are sent or imported. ${after}`;
}

/** Changes the lists; says whether it did. The first allow rule asks first: it limits what's sent. */
async function change(rule: string, to: RuleList, add: boolean): Promise<boolean> {
  const ask = add && to === 'allow' ? limits(rule) : undefined;
  if (ask && !confirm(ask)) return false;
  try {
    const settings = await loadSettings();
    rules = await (add ? addFilterRule(settings, rule, to) : removeFilterRule(settings, rule, to));
    listsSay(`${add ? 'Added' : 'Removed'} ${rule} ${add ? 'to' : 'from'} the ${to === 'deny' ? 'block' : 'allow'} list.`, true);
    showRules();
    return true;
  } catch (err) {
    listsSay(err instanceof Error ? err.message : String(err), false);
    return false;
  }
}

addForm.addEventListener('submit', (event) => {
  event.preventDefault();
  const text = value.value.trim();
  if (!text) return;
  void change(`${kind.value}:${text}`, list.value as RuleList, true).then((done) => {
    if (done) value.value = '';
  });
});

// The tab groups, open tabs and their domains, to find one to add.
interface Candidate {
  label: string;
  detail?: string;
  rule: string;
  key: string;
}
let candidates: Candidate[] = [];

async function loadCandidates(): Promise<void> {
  const [tabs, groups] = await Promise.all([browser.tabs.query({}).catch((): Browser.tabs.Tab[] => []), openGroups()]);
  const grouped = groups.map(
    ({ name, color }): Candidate => ({
      label: name,
      detail: color ? `Tab group (${color}): the tabs in it` : 'Tab group: the tabs in it',
      rule: `group:${name}`,
      key: name,
    }),
  );
  const pages = new Map<string, Candidate>();
  const domains = new Map<string, Candidate>();
  for (const tab of tabs) {
    const url = tab.url ? normalizeUrl(tab.url) : undefined;
    if (!url) continue;
    const title = tab.title?.trim() || url;
    pages.set(url, { label: title, detail: url, rule: `page:${url}`, key: `${title} ${url}` });
    for (const domain of domainsOf(new URL(url).hostname)) {
      domains.set(domain, { label: domain, detail: 'Domain, with its subdomains', rule: `domain:${domain}`, key: domain });
    }
  }
  candidates = [...grouped, ...domains.values(), ...pages.values()];
}

function showFound(): void {
  const query = find.value.trim();
  if (!query) {
    found.replaceChildren();
    return;
  }
  const best = fuzzyFind(query, candidates, (c) => c.key, 12);
  found.replaceChildren(
    ...best.map((c) =>
      item(
        c.label,
        c.detail,
        ['Block', () => void change(c.rule, 'deny', true)],
        ['Allow', () => void change(c.rule, 'allow', true)],
      ),
    ),
  );
  if (best.length === 0) {
    const none = document.createElement('li');
    none.className = 'empty';
    none.textContent = 'No tab group, open tab or domain matches.';
    found.replaceChildren(none);
  }
}

find.addEventListener('focus', () => void loadCandidates().then(showFound));
find.addEventListener('input', showFound);
kind.addEventListener('change', () => {
  value.placeholder = { domain: 'example.com', page: 'https://example.com/a/page', prefix: 'https://example.com/docs/', glob: 'https://*.example.com/*', regex: '^https://example\\.com/', group: 'Work' }[kind.value] ?? '';
});
void loadRules();
