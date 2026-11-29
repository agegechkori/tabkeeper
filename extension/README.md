# tabkeeper browser extension

Sends your open tabs to `tabkeeper serve`, which summarizes and tags them into Markdown notes. Built with [WXT](https://wxt.dev) in TypeScript, for Chrome, Edge, Brave and other Chromium browsers, Firefox and Safari. See the main [README](../README.md#from-the-browser) for installing it.

```sh
npm install
npm run build              # Chromium browsers: .output/chrome-mv3 (build:edge, build:firefox, build:safari for the others)
npm run zip                # a .zip for a store (zip:firefox for Firefox)
npm run dev                # a browser with the extension, reloaded as you edit (needs web-ext)
npm test                   # unit tests (Vitest)
npm run compile            # type check
```

## How it works

- **Popup** (`entrypoints/popup`): the server's status, and buttons for this tab, the selected tabs, this window and all windows. The counts are web pages only: browser pages, files and extension pages can't be archived. "Skip tagging for now" sends the pages for summaries only (`"tags_later": true`), which is quicker; `tabkeeper revise-tags` tags them later. The choice is kept in `storage.local`. The box is greyed out until the server answers, and when the server decides: it skips tagging for every page (`serve --tags-later`, or `tags.at_import = false` in its config), or it's an older tabkeeper that always tags.
- **Background** (`entrypoints/background.ts`): reads each tab's HTML as the browser has it (`document.documentElement.outerHTML`, 4 tabs at a time), then posts the pages to `POST /api/pages` in batches of at most 20 pages and 12 million characters. A tab it can't read is sent as a URL, and tabkeeper fetches it: a tab the browser hasn't loaded, or a page browsers keep extensions out of (their own pages, extension stores, PDFs). Progress and the result are kept in `storage.local`, so the popup can close and open again meanwhile.
- **Settings** (`entrypoints/options`): the server address (default `http://127.0.0.1:7343`) and the token `tabkeeper serve` prints.

## Permissions

- `tabs`: the URLs and titles of your tabs.
- `scripting` and access to every site: reading a page as the browser has it. It's only read when you send that tab.
- `storage`: the settings.

The extension only talks to the server address in its settings.

Firefox asks new add-ons on addons.mozilla.org to declare what data they collect (`data_collection_permissions` in `wxt.config.ts`); that only matters for publishing there.
