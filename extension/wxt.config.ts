import { defineConfig } from 'wxt';

// See https://wxt.dev/api/config.html
export default defineConfig({
  manifest: ({ browser }) => ({
    name: 'Tabkeeper',
    description:
      'Sends your open tabs to tabkeeper on this computer, which summarizes and tags them into Markdown notes.',
    // tabs: the tabs' URLs and titles. scripting and every site: reading a
    // tab's page as the browser has it. storage: the settings.
    permissions: ['tabs', 'scripting', 'storage'],
    host_permissions: ['<all_urls>'],
    ...(browser === 'firefox'
      ? { browser_specific_settings: { gecko: { id: 'tabkeeper@tabkeeper', strict_min_version: '115.0' } } }
      : {}),
  }),
});
