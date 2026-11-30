import '@/assets/style.css';
import { getStatus } from '@/utils/api';
import { closePinnedItem, DEFAULT_SERVER, serverItem, tokenItem, type Settings } from '@/utils/settings';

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
}

form.addEventListener('submit', (event) => {
  event.preventDefault();
  const settings = entered();
  void Promise.all([serverItem.setValue(settings.server), tokenItem.setValue(settings.token)]).then(test);
});
document.querySelector('#test')!.addEventListener('click', () => void test());

void Promise.all([serverItem.getValue(), tokenItem.getValue()]).then(([s, t]) => {
  server.value = s;
  token.value = t;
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
