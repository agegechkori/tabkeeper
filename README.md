# tabkeeper

Declare tab bankruptcy without losing anything. tabkeeper reads every open tab in your browsers, asks an LLM (cloud or local) to summarize and tag each page, and writes one Markdown note per tab, with hierarchical hashtags that stay consistent across thousands of pages.

**Status:** early development. See [docs/PLAN.md](docs/PLAN.md) for the design and roadmap. tabkeeper works from a list of URLs, or from your browser through its extension (see [From the browser](#from-the-browser)); reading tabs straight from browsers' session files is not built yet.

## Usage

tabkeeper talks to any OpenAI-compatible chat server. By default it uses [Ollama](https://ollama.com) at `http://localhost:11434/v1` with the model `llama3.1:8b`, plus the embedding model `nomic-embed-text`, which the tag review uses to group pages and tags:

```sh
ollama pull nomic-embed-text
```

Without it tabkeeper still summarizes and tags pages, but the tag review leaves the tags as they are; it says so when it starts.

```sh
cargo build --release

# urls.txt: one URL per line, optionally followed by a title; # starts a comment.
./target/release/tabkeeper import urls.txt --model qwen3:4b
```

With a thinking model such as `qwen3`, tabkeeper turns thinking off on Ollama (a server at port 11434, on this computer or another) unless `[llm.extra_body]` in the config says how the model thinks (`reasoning_effort` or `reasoning`; `think`, which Ollama's OpenAI-style API ignores, only when it isn't false), or is an empty table (`extra_body = {}`), which lets it think. Otherwise each page could take minutes instead of seconds, and replies would run past the cap below. Some older Ollama versions refuse the switch; tabkeeper then goes on without it and says so. The oldest ignore it, and a thinking model thinks. For another server that understands it, set it yourself in the config file (see `tabkeeper config`):

```toml
[llm.extra_body]
reasoning_effort = "none"
```

Replies are capped at 1,500 tokens (`max_output_tokens` in `[llm]`), three times the longest reply tabkeeper needs, so a reply that runs on ends early instead of holding a request until it times out. If you leave thinking on, raise the cap or set it to 0, since thinking counts toward it; a review model that thinks gets its own cap in `[reconcile]`. A reply cut off at the cap fails with a message saying so.

tabkeeper sends 4 pages at a time (`--concurrency`), but Ollama answers one request at a time unless it is started with more slots. Starting it with 4 slots made imports about 1.3 times faster on an M1 Pro; more slots than that didn't help. 8,192 tokens per slot is plenty for tabkeeper's prompts:

```sh
OLLAMA_NUM_PARALLEL=4 OLLAMA_CONTEXT_LENGTH=8192 ollama serve
```

This writes to `tabkeeper-out/` (change it with `--out`):

- `notes/*.md`: one note per page, with a title, the URL, a short summary and 3–5 tags such as `#technology/programming-languages/rust #technology/memory-safety`. The title is the page's own title (as in the browser tab) followed by the model's in parentheses, e.g. `Saffron - Wikipedia (Saffron: Spice from Saffron Crocus)`; `[notes] title` in the config picks one or the other instead. Pages without a summary still get a short stub note saying why, so no tab is lost: `#status/unreachable` when the page can't be loaded (404, dead domain, timeout, blocked), `#status/failed` when it loads but can't be summarized (a PDF, or the model's reply was unusable).
- `_tags.md`: all tags with page counts
- `_index.md`: all notes, each listed under its most used tag
- `_report.md`: the report of the latest run, including every page that failed or couldn't be loaded, and why
- `tabkeeper.db`: the SQLite database everything is rendered from

Several pages are processed at once (`[run]` in the config). Runs can be interrupted and restarted: finished pages are kept, and URLs already processed are skipped. If the model server stops responding, the run stops after a few retries and leaves the remaining pages for the next run. Other commands:

- `tabkeeper report`: print the report of the latest run again (`--json` for scripts)
- `tabkeeper revise-tags [--yes]`: review the tags (see below), after tagging any pages imported with `--tags-later`; `tabkeeper undo` reverts the last review
- `tabkeeper render`: rewrite the notes from the database
- `tabkeeper config`: show where the config file goes, with an example ([config.example.toml](config.example.toml))

Each run ends with a report: how many tabs were done, unreachable or failed (by cause), languages and domains, the model's token use, speed and cost, Ollama's memory and GPU use, the tags, and warnings about problems it noticed, such as a thinking model or pages cut short.

### From the browser

`tabkeeper serve` runs a server on this computer for the browser extension in [extension/](extension/), which works in Chrome, Edge, Brave and other Chromium browsers, Firefox and Safari. The extension sends the tabs you pick (this tab, the selected tabs, this window or all windows) with each page's HTML as the browser has it, so pages behind a login, and text that JavaScript writes after the page loads, are archived too. tabkeeper then does what `import` does: it extracts the text, cuts it to `max_input_chars`, and writes the summary, tags and note. Tick "Skip tagging for now" in the extension's popup for summaries only: the pages get a title and summary, which is quicker, and `tabkeeper revise-tags` tags them later, as after `import --tags-later`. The popup remembers the choice and shows how many pages wait for tags; `serve --tags-later` skips tagging for every page. The popup can also close the tabs it sends: once the server has them (it keeps the browser's copy of each, so the tab isn't needed any more), or once each page is archived and its note written. Some tabs stay open:
- a pinned tab, unless the settings say otherwise;
- a tab of a page archived before, as the archive keeps that earlier copy, not what the tab shows now;
- a tab you've moved to another page since, or switched to since you sent it, or, waiting for its page to be archived, one playing sound;
- tabs of one page whose addresses differ after `#`, as a web app can show different things there, and the archive keeps one copy of a page;
- a tab in a private window;
- the browser's last tab, as closing it would quit some browsers (one waiting to close once archived waits until there are others);
- a tab whose page asks whether to leave it: it closes only if you leave, and then the browser's own reopen brings it back, not tabkeeper's.

"Reopen" brings back the tabs closed by your last send that closed tabs, where they were. Tabs the browser hasn't loaded (discarded to save memory, or not restored yet) are sent as URLs, and tabkeeper fetches them.

```sh
./target/release/tabkeeper serve --model qwen3:4b
# Listening on http://127.0.0.1:7343 for the tabkeeper browser extension.
# Token for the extension's settings: 3f9c…
```

Build the extension (Node 22 or later):

```sh
cd extension
npm install
npm run build            # Chrome, Edge, Brave: .output/chrome-mv3
npm run build:firefox    # Firefox: .output/firefox-mv2
npm run build:safari     # Safari: .output/safari-mv2
```

- **Chrome, Edge, Brave and other Chromium browsers:** open `chrome://extensions` (`edge://extensions` in Edge), turn on Developer mode, click "Load unpacked" and pick `extension/.output/chrome-mv3`.
- **Firefox:** open `about:debugging#/runtime/this-firefox`, click "Load Temporary Add-on…" and pick `extension/.output/firefox-mv2/manifest.json`. It stays until Firefox restarts; a permanent install needs the add-on signed by Mozilla.
- **Safari:** `xcrun safari-web-extension-converter extension/.output/safari-mv2` makes an Xcode project. Build and run it, then turn the extension on in Safari's settings; an unsigned build needs "Allow unsigned extensions" in the Develop menu first.

Then let the extension find the server by itself, once:

```sh
tabkeeper connect-browsers
```

This tells Chrome, Chromium, Brave, Edge, Vivaldi and Firefox (those installed for you) about `tabkeeper native-host`, which the browser runs for the extension alone (native messaging): it answers with the address and token of the latest `tabkeeper serve`, which `serve` keeps in `connection.json` next to the config file. The extension asks when it has no token, can't reach the server, or has its token refused, so it follows a server restarted on another port too. Settings typed in by hand for another server are kept, as they may be another archive's; "Find automatically" in the settings replaces them. Run it again if the `tabkeeper` program moves. Without it, open the extension's settings and paste the token. Chrome and its kin know the extension by the ID its manifest's key gives it (`nfgbnobdcphlcjklfcppfmeamfdlbmek`), so an extension loaded before that key changes ID once: load it again, and its settings start empty (and fill themselves). On macOS, Brave reads the hosts Chrome's folder lists, so the command tells Brave there too.

The server only listens on 127.0.0.1 and refuses requests without the token, which is kept in `tabkeeper-out/server-token`: web pages in the browser can reach a local server too, but they can't know the token. Pages are processed as they arrive, and their notes appear in `tabkeeper-out/notes/` as with `import`. The browser's copy of a page is kept in `tabkeeper-out/captures/` until the page is done; pages still waiting when the server stops are read from those copies by the next `serve` or `import`.

To try a page that failed or was unreachable again, for instance after changing the config, send its tab again. The server uses the page as the browser has it; if the tab couldn't be read (one the browser hasn't loaded), it uses the copy the browser sent before, or fetches the page itself. A page behind a login is only tried again with the tab loaded, as fetching it would archive its sign-in page; one that wasn't found, or isn't HTML (a PDF, say, which the extension can't read), isn't tried again, as it would fail the same way; the popup says which. Pages tried again go after the new ones waiting with them, and when they fail at the model again they weigh less toward stopping the server's run (20 in a row stop it, against 5 new ones). A page already archived isn't read again.

The server doesn't review the tags: run `tabkeeper revise-tags` for that, as after an import with `--tags-later`. Run `revise-tags` and `import` on the same archive while the server is idle or stopped, since they change the pages it works on. Other programs can use these endpoints, each with the header `Authorization: Bearer <token>`: `POST /api/pages` with `{"pages": [{"url": ..., "title": ..., "html": ...}], "tags_later": false}` (`title`, `html` and `tags_later` optional; `"tags_later": true` asks for summaries only, and the latest request that gives it decides for a page still waiting, unless its summary is being written at that moment; left out or null, a new page gets its tags now and a page already waiting keeps its choice), `GET /api/filter`, which lists the block (`deny`) and allow rules with where each comes from (`config`, `command_line` or `added`), `POST /api/filter` with `{"rule": "domain:example.com", "list": "deny"}` to add one and `POST /api/filter/remove` to remove an added one, and `GET /api/status`, which also says how many archived pages wait for tags (`waiting_for_tags`) and whether the server tags pages as it archives them (`tags_at_import`). The answer to `POST /api/pages` also says what became of each page, in the order sent (`pages`, each with its `outcome`, its `key` in the archive and whether the server has it, `kept`), and `POST /api/pages/status` with `{"keys": [...]}` says where each page is: `waiting`, `archived` (its note written), `failed`, `unreachable` or `unknown`.

The server reads its config file again whenever it's saved: another model, thinking turned off, other block rules. Block and allow rules apply at once; everything else from the next pages, as a run under way finishes with the settings it started with. Command-line options such as `--model` still win over the file. A file it can't use (a typo in a setting's name, a missing API-key variable) is refused with a message, and the server keeps the settings it has; a misspelt model name isn't caught until the model's server refuses it. Without a config file, it watches the one `tabkeeper config` names, so creating that file works too. The port and the archive stay as the server started.

### Tag review

At the end of each import, tabkeeper reviews the tags with the whole archive in view. While pages are processed, each gets a few tags of its own, starting with its broad topic (`bread`, `investing`, `japan`); the model sees only the page, not the existing tags. The review then builds one vocabulary for all pages and retags every page from it:

1. Pages are grouped by what they're about, and the model names each group with one tag that fits most of its pages. Groups of very alike pages are named first, so neighbouring topics (dogs and horses) each get a tag; the pages no name fits yet are then grouped more loosely and named in turn. Tags already on several pages join the vocabulary too, if at least one page has the tag as its broad topic (its first tag); a tag only ever given after the topic, like `history` on a page about the history of coffee, names an aspect and stays out.
2. A one-word tag used for unrelated things is split by meaning, once the model confirms it: the meaning with the most pages keeps the plain word (`python`), and each other meaning gets a qualified tag (`python-snake`).
3. Each page gets 1 to 3 tags from the vocabulary tags nearest to it, or none if it is about none of them: a page on a topic that has no tag, like a single page about penicillin, is left without a topic tag rather than given an unrelated one. Tags that end up on fewer than 3 pages (`min_support`) are dropped, so every tag gathers several pages; a page that loses all its tags this way is tagged again from the tags kept. A one-word tag given to pages of unrelated groups is checked the same way (`rust` on a page about corrosion): a page of another meaning gets that meaning's tag, or is tagged again without the word, and keeps it only if nothing else fits.

You see the vocabulary, each tag with its page count and description, and approve the retag in one step:

```
  15  technology            Technology companies, products and services
   7  python                python: Python, the programming language
   5  python-snake          Pythons, the snakes
   ...
   1. retag  118 of 141 pages from these 32 tags (now 211 tags in use)
Apply them? [Y]es, [n]o, or the numbers to skip (e.g. 2,5):
```

Then it puts tags that aren't in the tag tree yet into it. The model first sorts them into broad domains (technology, science, food, …), then organizes each domain into categories, and you approve the result the same way, one line per category:

```
   1. place  science/chemistry ← rust-corrosion, oxidation (new: science, chemistry)
   2. place  technology/programming-languages ← rust, python, go (new: technology, programming-languages)
```

Notes then carry the tag's whole path (`#science/chemistry/rust-corrosion`), which Obsidian shows as nested tags, `_tags.md` shows the tree, and `_index.md` lists pages by top-level category. Set `style = "flat"` in `[tags]` for plain tags (`#rust-corrosion`) and no tree; switching back and forth is just `tabkeeper render`. The top-level categories come from your pages; to choose them yourself, list them in a file and pass `--taxonomy taxonomy.toml` (or set `taxonomy` in `[tags]`): see [taxonomy.example.toml](taxonomy.example.toml). With `strict = true` only those are allowed.

Words the model found to have one meaning, and placements you decline, are remembered and not asked about again. Locked tags stay on their pages through a retag. A retag that would leave more than half of the pages without topic tags, as in an archive with only a page or two per topic, isn't applied unseen: at the end of an import it isn't proposed, and `tabkeeper revise-tags` shows it with a warning and asks (in a terminal, without `--yes`). A retag you decline or undo, or one skipped for that reason, is proposed again at the end of an import only once the archive has 1.5 times the pages; `tabkeeper revise-tags` proposes it right away. With `vocabulary = false` in `[reconcile]`, the review instead only merges duplicate tags and splits ambiguous ones, pair by pair. `--yes` applies everything without asking; without a terminal nothing is applied. `tabkeeper revise-tags` runs the review on its own, and `tabkeeper undo` reverts the last tag review, its retag and its tree placements together; its changes then count as declined. The review can use its own model (`[reconcile]` in the config).

To see what the model was asked and answered, set `TABKEEPER_TRACE` to a file: each page and review request is appended to it as one JSON line with the prompts and the reply. To import the same pages again without fetching them, set `TABKEEPER_PAGE_CACHE` to a directory: every page fetched is kept there, and later imports read it from there instead of the web.

Before a big run, `--dry-run` shows what would be processed and estimates tokens, cost and time (from your last run, once there is one) without fetching or saving anything. `--max-tokens N` and `--max-cost DOLLARS` stop starting new pages once a limit would be reached; the rest stay pending for the next run. With a limit set, the tag review at the end of the run is skipped; run `tabkeeper revise-tags` when you're ready to spend on it. For cloud models, set `price_input_per_mtok` and `price_output_per_mtok` in `[llm]` to see costs.

Useful `import` options: `--lang de` or `--lang original` for summaries in another language (tags stay English), `--limit N` to process only N pages, `--concurrency N` for how many tabs are processed at once, `--max-tags N` for the most tags a page gets, `--retry-failed` to try failed and unreachable pages again, and `--deny RULE` / `--allow RULE` to skip or limit URLs for one run, e.g. `--deny domain:mail.google.com`. Rules are `domain:` (with subdomains), `page:` (one address, without its `#` part), `glob:`, `regex:` or `prefix:`; permanent ones go in `[filter]` in the config, or are added from the browser extension's settings, which keeps them in the archive, so `import` and `serve` both follow them.

**Summaries now, tags later.** `import --tags-later` (or `at_import = false` in `[tags]`) writes only each page's title and summary, and skips the tag review at the end, so its notes have no tags. Run `tabkeeper revise-tags` when you want them. It first tags those pages from their titles and summaries, as their notes show them, then reviews the tags as usual. An import that tags does the same in the review at its end. This moves the tagging to later rather than saving it: on 28 pages, the import took 1 min 25 s instead of 1 min 54 s, and the tagging later took 43 s. After the review, the tags were about as good as with tags at import on the open test sets, and a little worse on the sealed set (see section 4.1 of [docs/tagging-algorithm.md](docs/tagging-algorithm.md)).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.
