import { defineConfig } from 'wxt';
// @ts-expect-error: a plain JavaScript script, without types.
import { buildFilterWasm } from './scripts/build-wasm.mjs';

// The public key that fixes the extension's ID in Chrome and its kin
// (nfgbnobdcphlcjklfcppfmeamfdlbmek), which tabkeeper's native host lets in
// (src/native.rs). Firefox has its ID from browser_specific_settings.
const CHROME_KEY =
  'MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEA1snZEMJdqr8zJu4Ola8D5019E0xgBPmkD5gKm7hQrazJUFTJxftC+jWlYSONv8zxIutQC1NX35TKmMJ5oZUl2sU9fcVgsKGiWGiCZPYLX8ecY5d8lFW9n+kw/KXh5IcEsFpcHXnWMj/8Aw/gNS42ThZ75usCKW4v1HJ6qjIwlrCYVPA/vOb8mZ0HXPPDn3Of6IF+VBZQYd0WatHR37HDhTS1mAgIOs78Qb2ap7hYa93o14JUhVzLUlsw25JEkY2eNwK+fWObAeD0TlELko0esRbbRCHep81rIqTNyX2gzoyQ5/6tRv4M9Hjc2dP7uIlPUjY5pusCT8pOA8W+XVR2CwIDAQAB';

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
    // nativeMessaging: asking `tabkeeper native-host` where the server is.
    permissions: ['tabs', 'scripting', 'storage', 'alarms', 'tabGroups', 'nativeMessaging'],
    host_permissions: ['<all_urls>'],
    content_security_policy: manifestVersion === 3 ? { extension_pages: CSP } : CSP,
    ...(browser === 'firefox'
      ? { browser_specific_settings: { gecko: { id: 'tabkeeper@tabkeeper', strict_min_version: '115.0' } } }
      : { key: CHROME_KEY }),
  }),
});
