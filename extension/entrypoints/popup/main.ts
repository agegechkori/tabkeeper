import '@/assets/style.css';
import { browser, type Browser } from 'wxt/browser';
import { getStatus } from '@/utils/api';
import type { SendStarted, SendTabs } from '@/utils/messages';
import { isWebPage } from '@/utils/send';
import { jobItem, loadSettings, type Job } from '@/utils/settings';

const statusLine = document.querySelector<HTMLParagraphElement>('#status')!;
const scopes = document.querySelector<HTMLDivElement>('#scopes')!;
const jobLine = document.querySelector<HTMLParagraphElement>('#job')!;

document.querySelector('#settings')!.addEventListener('click', () => {
  void browser.runtime.openOptionsPage();
  window.close();
});

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

async function showStatus(): Promise<void> {
  try {
    const status = await getStatus(await loadSettings());
    const waiting = status.pending > 0 ? ` · ${status.pending} waiting` : '';
    const working = status.working ? ' · archiving…' : '';
    statusLine.textContent = `${plural(status.done, 'page', 'pages')} archived${waiting}${working}`;
    statusLine.className = 'status ok';
    if (status.error) {
      statusLine.textContent += ` · stopped: ${status.error}`;
      statusLine.className = 'status problem';
    }
  } catch (err) {
    statusLine.textContent = err instanceof Error ? err.message : String(err);
    statusLine.className = 'status problem';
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
  for (const button of scopes.querySelectorAll('button')) button.disabled = busy;
}

async function send(tabs: Browser.tabs.Tab[]): Promise<void> {
  const message: SendTabs = {
    type: 'tabkeeper:send',
    tabIds: tabs.flatMap((tab) => (tab.id === undefined ? [] : [tab.id])),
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
  button.disabled = web === 0;
  button.addEventListener('click', () => void send(tabs));
  scopes.append(button);
}

async function main(): Promise<void> {
  const [active, selected, window, all] = await Promise.all([
    browser.tabs.query({ active: true, currentWindow: true }),
    browser.tabs.query({ highlighted: true, currentWindow: true }),
    browser.tabs.query({ currentWindow: true }),
    browser.tabs.query({}),
  ]);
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
