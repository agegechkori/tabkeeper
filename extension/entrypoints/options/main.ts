import '@/assets/style.css';
import { getStatus } from '@/utils/api';
import { DEFAULT_SERVER, serverItem, tokenItem, type Settings } from '@/utils/settings';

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
