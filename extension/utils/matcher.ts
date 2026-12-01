/**
 * tabkeeper's URL rules, as the server runs them: its tabkeeper-filter crate built as WebAssembly
 * (public/filter.wasm, `npm run wasm`), so the extension decides which tabs the block and allow
 * lists let through exactly as the server would, before any tab is read.
 */
import { browser } from 'wxt/browser';
import type { FilterRule } from './filter';

interface Exports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  dealloc(ptr: number, len: number): void;
  check(ptr: number, len: number): bigint;
}

let loading: Promise<Exports> | undefined;

/** Uses this module, as a test does; else it's fetched from the extension's files. */
export function useMatcher(bytes: BufferSource): void {
  loading = WebAssembly.instantiate(bytes as ArrayBuffer).then(({ instance }) => instance.exports as unknown as Exports);
}

function matcher(): Promise<Exports> {
  // Built, not checked in, so WXT's list of the extension's files may not have it yet.
  const url = (browser.runtime.getURL as (path: string) => string)('/filter.wasm');
  loading ??= fetch(url)
    .then((response) => response.arrayBuffer())
    .then((bytes) => WebAssembly.instantiate(bytes))
    .then(({ instance }) => instance.exports as unknown as Exports);
  // Tried again next time if it failed.
  loading.catch(() => {
    loading = undefined;
  });
  return loading;
}

/** A tab as the rules ask about it: its address, and the name of its group if it's in one. */
export interface TabPlace {
  url: string;
  group?: string;
  /** In a group whose name couldn't be read (`placeOf`). */
  groupUnknown?: boolean;
}

/**
 * Whether the rules let each tab through, in order. A tab that isn't on a web page passes. One in
 * a group whose name isn't known doesn't while there are group rules: which they'd decide isn't
 * known either.
 */
export async function allowedBy(rules: FilterRule[], tabs: TabPlace[]): Promise<boolean[]> {
  if (tabs.length === 0) return [];
  const groupRules = rules.some(({ rule }) => /^\s*group\s*:/.test(rule));
  const wasm = await matcher();
  const input = new TextEncoder().encode(JSON.stringify({
      rules: rules.map(({ rule, list }) => ({ rule, list })),
      tabs: tabs.map(({ url, group }) => ({ url, group: group ?? null })),
    }));
  // Unsigned: past 2 GiB of memory, JavaScript would read them as negative.
  const ptr = wasm.alloc(input.length) >>> 0;
  new Uint8Array(wasm.memory.buffer, ptr, input.length).set(input);
  const packed = BigInt.asUintN(64, wasm.check(ptr, input.length));
  const out = Number(packed >> 32n);
  const len = Number(packed & 0xffffffffn);
  const reply = JSON.parse(new TextDecoder().decode(new Uint8Array(wasm.memory.buffer, out, len))) as {
    allowed?: boolean[];
    unread?: string[];
    error?: string;
  };
  wasm.dealloc(out, len);
  if (!reply.allowed) throw new Error(`Couldn't check the block and allow lists: ${reply.error ?? 'no answer'}`);
  // A rule from a newer or older tabkeeper: not sending beats guessing.
  if (reply.unread?.length) {
    throw new Error(
      `This extension can't read ${reply.unread.join(', ')} from tabkeeper's lists: update the extension and tabkeeper to the same version.`,
    );
  }
  return reply.allowed.map((allowed, i) => allowed && !(groupRules && tabs[i]!.groupUnknown));
}
