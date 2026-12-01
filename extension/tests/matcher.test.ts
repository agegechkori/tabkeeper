import { readFileSync } from 'node:fs';
import { beforeAll, describe, expect, it } from 'vitest';
import type { FilterRule } from '@/utils/filter';
import { allowedBy, useMatcher } from '@/utils/matcher';

// tabkeeper's own rules, built as WebAssembly by `npm run wasm` (run before the tests).
beforeAll(() => useMatcher(readFileSync(new URL('../public/filter.wasm', import.meta.url))));

/** Tabs in no group. */
const tabs = (...urls: string[]) => urls.map((url) => ({ url }));

const block = (...rules: string[]): FilterRule[] => rules.map((rule) => ({ rule, list: 'deny', from: 'added' }));

describe("the lists, decided by tabkeeper's own rules in the extension", () => {
  it('blocks by each kind of rule, as the server does', async () => {
    const rules = block('domain:bank.example.com', 'glob:https://*.corp.internal/*', 'regex:^https://mail\\.google\\.com/', 'prefix:http://localhost');
    expect(
      await allowedBy(rules, tabs(
        'https://bank.example.com/login',
        'https://www.bank.example.com/',
        'https://notbank.example.com/',
        'https://wiki.corp.internal/page',
        'https://mail.google.com/mail/u/0/',
        'http://localhost:3000/',
        'https://en.wikipedia.org/wiki/Rust',
        'chrome://settings',
      )),
    ).toEqual([false, false, true, false, false, false, true, true]);
  });

  it('reads regexes, globs, pages and domains as the server does, where a JavaScript copy went wrong', async () => {
    const rules = block(
      'regex:\\Ahttps://a\\.example/',
      'glob:https://b.example/**/private/*',
      // As the browser writes the address, as tabs picked in the settings are.
      'page:https://c.example/a%5Eb',
      'domain:bücher.de',
      'domain:d.example',
    );
    expect(
      await allowedBy(rules, tabs(
        'https://a.example/x',
        'https://b.example/private/x',
        'https://c.example/a%5Eb',
        'https://xn--bcher-kva.de/',
        'https://d.example./',
        'https://e.example/',
      )),
    ).toEqual([false, false, false, false, false, true]);
  });

  it('allows only what an allow rule matches, once there is one, and blocking wins', async () => {
    const rules: FilterRule[] = [
      { rule: 'domain:wikipedia.org', list: 'allow', from: 'added' },
      { rule: 'prefix:https://en.wikipedia.org/wiki/Special:', list: 'deny', from: 'config' },
    ];
    expect(
      await allowedBy(rules, tabs('https://en.wikipedia.org/wiki/Rust', 'https://en.wikipedia.org/wiki/Special:Random', 'https://github.com/')),
    ).toEqual([true, false, false]);
  });

  it('reads addresses and prefixes as the server writes them: who signs in, case, ports and trailing dots aside', async () => {
    const rules = block('prefix:HTTPS://Bank.Example.com:443/', 'page:https://c.example/x');
    expect(
      await allowedBy(rules, tabs('https://u@bank.example.com./a', 'https://c.example./x', 'https://other.example/')),
    ).toEqual([false, false, true]);
  });

  it("asks group rules about the tab's group, by its name, case aside", async () => {
    const rules: FilterRule[] = [
      { rule: 'group:Reading', list: 'allow', from: 'added' },
      { rule: 'domain:docs.example', list: 'allow', from: 'added' },
      { rule: 'group:Bank', list: 'deny', from: 'added' },
    ];
    expect(
      await allowedBy(rules, [
        { url: 'https://a.example/', group: 'reading' },
        { url: 'https://a.example/' },
        { url: 'https://a.example/', group: 'Work' },
        { url: 'https://docs.example/x' },
        { url: 'https://docs.example/x', group: 'BANK' },
      ]),
    ).toEqual([true, false, false, true, false]);
  });

  it("leaves out a tab whose group isn't known while there are group rules", async () => {
    const unknown = { url: 'https://a.example/', groupUnknown: true };
    expect(await allowedBy(block('group:Bank'), [unknown, { url: 'https://a.example/' }])).toEqual([false, true]);
    expect(await allowedBy(block('domain:b.example'), [unknown]), 'no group rules: no matter').toEqual([true]);
  });

  it("won't guess about a rule it can't read: it stops the send", async () => {
    await expect(allowedBy(block('future:x'), tabs('https://example.com/'))).rejects.toThrow(/can't read future:x/);
  });
});

