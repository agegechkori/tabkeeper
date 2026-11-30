import '@/assets/style.css';
import { browser, type Browser } from 'wxt/browser';
import { getStatus } from '@/utils/api';
import { CLOSE_WHEN, type CloseWhen, type ReopenTabs, type SendStarted, type SendTabs } from '@/utils/messages';
import { isWebPage } from '@/utils/send';
import {
  closeWhenItem,
  jobItem,
  loadSettings,
  reopenItem,
  tagsLaterItem,
  type ClosedTab,
  type Job,
} from '@/utils/settings';

const statusLine = document.querySelector<HTMLParagraphElement>('#status')!;
const scopes = document.querySelector<HTMLDivElement>('#scopes')!;
const jobLine = document.querySelector<HTMLParagraphElement>('#job')!;
const tagsLater = document.querySelector<HTMLInputElement>('#tags-later')!;
const tagsLaterHint = document.querySelector<HTMLElement>('#tags-later-hint')!;
const closeWhen = document.querySelector<HTMLSelectElement>('#close-when')!;
const reopen = document.querySelector<HTMLButtonElement>('#reopen')!;

/** When the sent tabs close, as saved: every send carries it. */
let chosenClose: CloseWhen = 'never';

closeWhen.addEventListener('change', () => {
  const previous = chosenClose;
  chosenClose = closeWhen.value as CloseWhen;
  closeWhenItem.setValue(chosenClose).catch(() => {
    chosenClose = previous;
    closeWhen.value = previous;
    jobLine.textContent = "Couldn't save that choice, so it's undone. Try again.";
    jobLine.className = 'job error';
  });
});

function showReopen(closed: ClosedTab[]): void {
  reopen.hidden = closed.length === 0;
  reopen.textContent = `Reopen ${plural(closed.length, 'closed tab', 'closed tabs')}`;
}

reopen.addEventListener('click', () => {
  reopen.disabled = true;
  const message: ReopenTabs = { type: 'tabkeeper:reopen' };
  void (browser.runtime.sendMessage(message) as Promise<SendStarted | undefined>)
    // No background to take the message (it's starting, or was just updated): no answer.
    .catch(() => undefined)
    .then((answer) => {
      if (!answer?.started) {
        jobLine.textContent = answer?.reason ?? "The extension's background didn't answer. Try again.";
        jobLine.className = 'job error';
      }
    })
    .finally(() => {
      reopen.disabled = false;
    });
});

/**
 * The person's own choice, which every send carries. While the server decides for them, the box
 * shows the server's setting instead, but that isn't sent: it isn't the person's choice.
 */
let chosenTagsLater = false;
/** What the server last said about tagging (`showTagsOption`). */
let serverTagsAtImport: boolean | undefined | 'unknown' = 'unknown';

tagsLater.addEventListener('change', () => {
  const previous = chosenTagsLater;
  chosenTagsLater = tagsLater.checked;
  tagsLaterItem.setValue(chosenTagsLater).catch(() => {
    // Not saved, it wouldn't hold for the next popup: undo it, and say so.
    // The box shows it again as the server last allowed.
    chosenTagsLater = previous;
    showTagsOption(serverTagsAtImport);
    jobLine.textContent = "Couldn't save that choice, so it's undone. Try again.";
    jobLine.className = 'job error';
  });
});

function code(text: string): HTMLElement {
  const element = document.createElement('code');
  element.textContent = text;
  return element;
}

/**
 * Whether the person can choose, as the server says: `tagsAtImport` from its status, or `'unknown'`
 * until it answers. Until then the box shows the saved choice, which a send uses, but can't change.
 */
function showTagsOption(tagsAtImport: boolean | undefined | 'unknown'): void {
  serverTagsAtImport = tagsAtImport;
  tagsLater.disabled = tagsAtImport !== true;
  if (tagsAtImport === true || tagsAtImport === 'unknown') {
    tagsLater.checked = chosenTagsLater;
    tagsLaterHint.replaceChildren('Quicker: summaries only. ', code('tabkeeper revise-tags'), ' tags these pages later.');
  } else if (tagsAtImport === false) {
    tagsLater.checked = true;
    tagsLaterHint.replaceChildren(
      'The server leaves all tags for later (',
      code('serve --tags-later'),
      ', or ',
      code('tags.at_import = false'),
      ' in its config).',
    );
  } else {
    tagsLater.checked = false;
    tagsLaterHint.replaceChildren('This tabkeeper tags every page. Update it to skip tagging.');
  }
}

document.querySelector('#settings')!.addEventListener('click', () => {
  void browser.runtime.openOptionsPage();
  window.close();
});

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** A status call still running: the next poll is skipped, so answers can't arrive out of order. */
let polling = false;

async function showStatus(): Promise<void> {
  if (polling) return;
  polling = true;
  try {
    await pollStatus();
  } finally {
    polling = false;
  }
}

async function pollStatus(): Promise<void> {
  try {
    const status = await getStatus(await loadSettings());
    const waiting = status.pending > 0 ? ` · ${status.pending} waiting` : '';
    const toTag = status.waiting_for_tags ? ` · ${status.waiting_for_tags} to tag` : '';
    const working = status.working ? ' · archiving…' : '';
    statusLine.textContent = `${plural(status.done, 'page', 'pages')} archived${waiting}${toTag}${working}`;
    statusLine.title = toTag ? 'Archived with a summary only: tabkeeper revise-tags tags them.' : '';
    statusLine.className = 'status ok';
    showTagsOption(status.tags_at_import);
    if (status.error) {
      statusLine.textContent += ` · stopped: ${status.error}`;
      statusLine.className = 'status problem';
    }
  } catch (err) {
    statusLine.textContent = err instanceof Error ? err.message : String(err);
    statusLine.title = '';
    statusLine.className = 'status problem';
    // Without an answer, the box can't say what the server does.
    showTagsOption('unknown');
  }
}

function showJob(job: Job): void {
  switch (job.state) {
    case 'idle':
      jobLine.textContent = '';
      break;
    case 'reading':
      jobLine.textContent = `Reading tab ${job.read} of ${job.total}…`;
      break;
    case 'sending':
      jobLine.textContent = `Sending: ${job.sent} of ${job.total} tabs sent…`;
      break;
    case 'done':
    case 'error':
      jobLine.textContent = job.message;
      break;
  }
  jobLine.className = `job ${job.state}`;
  const busy = job.state === 'reading' || job.state === 'sending';
  for (const button of scopes.querySelectorAll('button')) button.disabled = busy || button.dataset.empty === 'true';
}

async function send(tabs: Browser.tabs.Tab[]): Promise<void> {
  const message: SendTabs = {
    type: 'tabkeeper:send',
    tabIds: tabs.flatMap((tab) => (tab.id === undefined ? [] : [tab.id])),
    tagsLater: chosenTagsLater,
    close: chosenClose,
  };
  const answer = (await browser.runtime.sendMessage(message)) as SendStarted | undefined;
  if (!answer?.started) {
    jobLine.textContent = answer?.reason ?? "The extension's background didn't answer. Try again.";
    jobLine.className = 'job error';
  }
}

function addScope(label: string, tabs: Browser.tabs.Tab[]): void {
  const web = tabs.filter((tab) => isWebPage(tab.url)).length;
  const button = document.createElement('button');
  button.type = 'button';
  button.textContent = label;
  const count = document.createElement('span');
  count.className = 'count';
  count.textContent = tabs.length === 1 ? (web === 1 ? '' : 'not a web page') : plural(web, 'page', 'pages');
  button.append(count);
  // A scope with no web pages stays off, whatever the job.
  button.dataset.empty = String(web === 0);
  button.disabled = web === 0;
  button.addEventListener('click', () => void send(tabs));
  scopes.append(button);
}

async function main(): Promise<void> {
  // The saved choices come before any button, so a send at once uses them.
  const [active, selected, window, all, saved, close, closed] = await Promise.all([
    browser.tabs.query({ active: true, currentWindow: true }),
    browser.tabs.query({ highlighted: true, currentWindow: true }),
    browser.tabs.query({ currentWindow: true }),
    browser.tabs.query({}),
    // Without the saved choices, the popup still works: tags now, no tab closed.
    tagsLaterItem.getValue().catch(() => false),
    closeWhenItem.getValue().catch((): CloseWhen => 'never'),
    reopenItem.getValue().then((list) => list.tabs).catch((): ClosedTab[] => []),
  ]);
  chosenTagsLater = saved;
  showTagsOption('unknown');
  chosenClose = CLOSE_WHEN.includes(close) ? close : 'never';
  closeWhen.value = chosenClose;
  closeWhen.disabled = false;
  showReopen(closed);
  reopenItem.watch((list) => showReopen(list?.tabs ?? []));
  addScope('This tab', active);
  if (selected.length > 1) addScope('Selected tabs', selected);
  addScope('This window', window);
  if (all.length > window.length) addScope('All windows', all);

  showJob(await jobItem.getValue());
  jobItem.watch((job) => showJob(job));
  await showStatus();
  setInterval(() => void showStatus(), 2000);
}

void main();
