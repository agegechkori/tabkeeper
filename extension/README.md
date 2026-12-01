# tabkeeper browser extension

Sends your open tabs to `tabkeeper serve`, which summarizes and tags them into Markdown notes. Built with [WXT](https://wxt.dev) in TypeScript, for Chrome, Edge, Brave and other Chromium browsers, Firefox and Safari. See the main [README](../README.md#from-the-browser) for installing it.

Building needs Rust with its WebAssembly target (`rustup target add wasm32-unknown-unknown`): every build compiles tabkeeper's URL rules, the `../filter` crate, into `public/filter.wasm`, so the extension matches the block and allow lists exactly as the server does. With Binaryen's `wasm-opt` installed (`brew install binaryen`), the module is shrunk from 1.3 to 1.1 MB; without it, the build says so and goes on.

```sh
npm install
npm run wasm               # just the WebAssembly rules (builds and tests run it themselves)
npm run build              # Chromium browsers: .output/chrome-mv3 (build:edge, build:firefox, build:safari for the others)
npm run zip                # a .zip for a store (zip:firefox for Firefox)
npm run dev                # a browser with the extension, reloaded as you edit (needs web-ext)
npm test                   # unit tests (Vitest)
npm run compile            # type check
```

## How it works

- **Popup** (`entrypoints/popup`): the server's status, and buttons for this tab, the selected tabs, this window and all windows. The counts are web pages only: browser pages, files and extension pages can't be archived. "Skip tagging for now" sends the pages for summaries only (`"tags_later": true`), which is quicker; `tabkeeper revise-tags` tags them later. The choice is kept in `storage.local`. The box is greyed out until the server answers, and when the server decides: it skips tagging for every page (`serve --tags-later`, or `tags.at_import = false` in its config), or it's an older tabkeeper that always tags. "Close sent tabs" closes the tabs a send took: never (the default), once the server has them (it kept the browser's copy, or had the page archived already), or once each page is archived and its note written. A tab stays open if its page was filtered, failed, archived before (the archive keeps that earlier copy) or, with "once the server has them", tried again without the tab's copy (the tab may be needed should it fail again), if it's pinned (unless the settings allow it), in a private window, or shows another page now, and, waiting to close once archived, if it's been used since it was sent. The browser's last tab stays open, as closing it would quit some browsers. "Reopen N closed tabs" brings back the tabs closed by the last send that closed tabs, where they were, and Firefox container tabs in their container.
- **Background** (`entrypoints/background.ts`): reads each tab's HTML as the browser has it (`document.documentElement.outerHTML`, 4 tabs at a time), then posts the pages to `POST /api/pages` in batches of at most 20 pages and 12 million characters. A tab still loading gets up to 10 seconds to finish, and is then read if the browser has read all of its HTML (an image or a frame can keep a tab loading for good). A tab it can't read is sent as a URL, and tabkeeper fetches it: a tab the browser hasn't loaded, one still reading its HTML, one that went on to another page while the tabs were read, or a page browsers keep extensions out of (their own pages, extension stores, PDFs). Progress and the result are kept in `storage.local`, so the popup can close and open again meanwhile. Tabs that close once archived are kept in `storage.local` and checked every 30 seconds with an alarm, which wakes the background after the browser stops it (`POST /api/pages/status`). A tab stops waiting, and stays open, if its page fails or isn't archived within a day; tabs from before the browser started again, or before the extension was updated, are forgotten, as tab ids start again. A tab you switch to after sending it stays open, whichever the choice, and so does a waiting tab playing sound; a tab whose page asks whether to leave it is yours to decide: it closes only if you leave, and the browser's own reopen brings it back; one that's the active tab of the window in front when its page is archived waits for the next check, as does one the browser won't close for now (while a tab is dragged), which with "Once the server has them" waits for its page to be archived. Reopened in a new window, as their own window is gone, tabs come back in the order they had.
- **Settings** (`entrypoints/options`): the server address (default `http://127.0.0.1:7343`) and the token `tabkeeper serve` prints. "Close pinned tabs too", off by default. It also shows tabkeeper's block and allow lists: rules from its config file read-only, and rules added here, which can be removed. Add one by hand (a domain, a page, an address prefix, a glob, a regular expression or a tab group's name), or find a tab group, an open tab or a domain of one by typing part of its name, title or address, and block or allow it. A tab group rule covers the tabs in the group of that name (case aside) when they're sent; the server keeps each waiting page's group, so a rule added later still applies to it. Group rules leave imports be, as those aren't in tabs: an allow list of group rules alone doesn't hold back an import. Tab group names need the `tabGroups` permission; a browser without tab groups has none, so group rules match no tab there. Before each send, and again right before posting, the extension fetches the lists and checks the tabs itself, with tabkeeper's own rule matching built as WebAssembly (`public/filter.wasm`, from `../filter`; `npm run wasm` builds it, and every build does): the tabs the lists leave out aren't read, and nothing of them is sent, not even their address.

## Permissions

- `tabs`: the URLs and titles of your tabs.
- `scripting` and access to every site: reading a page as the browser has it. It's only read when you send that tab.
- `storage`: the settings.
- `alarms`: checking, while tabs wait to close, whether their pages are archived.

The extension only talks to the server address in its settings.

Firefox asks new add-ons on addons.mozilla.org to declare what data they collect (`data_collection_permissions` in `wxt.config.ts`); that only matters for publishing there.
