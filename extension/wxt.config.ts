import { defineConfig } from 'wxt';
// @ts-expect-error: a plain JavaScript script, without types.
import { buildFilterWasm } from './scripts/build-wasm.mjs';

// WebAssembly needs this source, and nothing more, in the extension's pages.
const CSP = "script-src 'self' 'wasm-unsafe-eval'; object-src 'self';";

// See https://wxt.dev/api/config.html
export default defineConfig({
  hooks: { 'build:before': buildFilterWasm },
  manifest: ({ browser, manifestVersion }) => ({
    name: 'Tabkeeper',
    description:
      'Sends your open tabs to tabkeeper on this computer, which summarizes and tags them into Markdown notes.',
    // tabs: the tabs' URLs and titles. scripting and every site: reading a
    // tab's page as the browser has it. storage: the settings. alarms:
    // checking, while tabs wait to close, whether their pages are archived.
    // tabGroups: the names of tab groups, for the lists' group rules.
    permissions: ['tabs', 'scripting', 'storage', 'alarms', 'tabGroups'],
    host_permissions: ['<all_urls>'],
    content_security_policy: manifestVersion === 3 ? { extension_pages: CSP } : CSP,
    ...(browser === 'firefox'
      ? { browser_specific_settings: { gecko: { id: 'tabkeeper@tabkeeper', strict_min_version: '115.0' } } }
      : {}),
  }),
});
