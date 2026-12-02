/**
 * The server's block and allow lists, as the settings page shows them. The server decides which
 * tabs they let through (`checkUrls`), so its rules are matched in one place only.
 */

export type RuleList = 'allow' | 'deny';

/** Whether a rule is on a tab group (`group:`). */
export const isGroupRule = (rule: string) => /^\s*group\s*:/.test(rule);

/** One rule, as the server lists it. */
export interface FilterRule {
  rule: string;
  list: RuleList;
  /** Its config file, its command line, or added from here: only those can be removed here. */
  from: 'config' | 'command_line' | 'added';
}

/** Query parameters that only track where a click came from (`urls.rs`). */
const TRACKING_PARAMS = [
  'fbclid',
  'gclid',
  'dclid',
  'gbraid',
  'wbraid',
  'msclkid',
  'yclid',
  'twclid',
  'igshid',
  'mc_cid',
  'mc_eid',
  '_hsenc',
  '_hsmi',
];

const tracking = (key: string) => key.startsWith('utm_') || TRACKING_PARAMS.includes(key);

/**
 * A web address as tabkeeper writes it: no `#` part, no tracking parameters. Undefined if it
 * isn't a web address.
 */
export function normalizeUrl(raw: string): string | undefined {
  let url: URL;
  try {
    url = new URL(raw.trim());
  } catch {
    return undefined;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return undefined;
  url.hash = '';
  const params = [...url.searchParams];
  const kept = params.filter(([key]) => !tracking(key));
  if (kept.length === 0) url.search = '';
  else if (kept.length !== params.length) url.search = new URLSearchParams(kept).toString();
  return url.href;
}

/**
 * A domain and the domains above it, down to two labels: `mail.google.com` gives itself and
 * `google.com`.
 */
export function domainsOf(host: string): string[] {
  // Not an address in brackets (IPv6), which isn't a domain.
  if (host.startsWith('[')) return [];
  const name = host.toLowerCase().replace(/\.+$/, '');
  const labels = name.split('.');
  if (labels.length < 2 || /^[\d.]+$/.test(name)) return [name];
  const out: string[] = [];
  for (let i = 0; i <= labels.length - 2; i++) out.push(labels.slice(i).join('.'));
  return out;
}
