# A sealed test set: the plan

The realistic set (`docs/realistic-test-set.md`) was meant as a test only. It stopped being one on 2026-11-16: two changes to the umbrella step were designed by reading its failures, so its score now says less about archives the review hasn't seen. This set replaces it as the test.

**The seal.** No prompt, threshold or rule is tuned on this set, and its reviews are never read: not by topic, not by page, not through their traces. Only the totals are looked at (the two F1 scores, precision, recall, agreement, lost topics, collisions, pages left without a tag), through `scripts/diagnose.py` without `-v`. If a total is bad, the cause is looked for on the other sets. Once a review of this set has been read in detail, the set is a development set and a new sealed set is needed.

The plan is fixed before any page is gathered.

## Shape

About 500 pages, as one person's tabs might be, built like the realistic set so the two can be compared:

| Part | Pages | What it tests |
|---|---|---|
| 6 big interests | ~190 | topics of 26–40 pages with natural parts; two of them are close relatives of topics the umbrella step was fixed on (a room renovation, learning a language) |
| 9 tools in 3 groups | ~70 | programs of one kind side by side, which must stay apart |
| 2 pairs of related topics | ~35 | neighbouring hobbies, which must stay apart |
| 13 medium topics | ~95 | topics of 6–8 pages |
| Long tail: 20 pairs and 70 single pages | ~110 | pages with no topic to share |
| Ambiguous words | built in | one word for unrelated things, across topics |
| Other languages | ~35 | labeled by topic like the rest |
| Pages that fail or load thin | as they come | marked after the first fetch, as in the realistic set |
| Repeated URLs | ~10 extra lines | tracking parameters, fragments, mobile addresses |

Page sources as in the realistic set: at most 1 page in 4 from Wikipedia; the rest from documentation, blogs and guides, forums, shops, GitHub and news.

## Topics

None of these topics is in the other four sets (`cluster_urls.txt`, `holdout_urls.txt`, `dev_urls.txt`, `realistic_urls.txt`), and none is an example in a prompt.

### Big interests

| Topic | Pages | Inside it | Languages |
|---|---|---|---|
| `vietnam` | 40 | a trip: Hanoi, Ho Chi Minh City, Ha Long Bay, Hoi An, visas, trains and buses, food | 8 in Vietnamese, French or German |
| `bathroom-renovation` | 34 | tiles, waterproofing, vanities, showers, plumbing, extractor fans, budgets, permits; shop pages | 3 in German |
| `learning-german` | 28 | grammar (cases, word order), vocabulary apps, podcasts, the Goethe exams | 6 in German |
| `piano` | 30 | learning to play: scales and technique, sheet music, digital pianos, theory, practice | |
| `vegetable-gardening` | 32 | tomatoes, raised beds, soil, seed starting, pests, greenhouses | 3 in French |
| `home-buying` | 26 | a first home: mortgages, inspections, closing costs, down payments | |

### Tools, in groups that must stay apart

| Group | Topics (pages) |
|---|---|
| `python-web-frameworks` | `django` 10, `flask` 8, `fastapi` 8 |
| `note-taking-apps` | `obsidian` 8, `notion` 7, `logseq` 6 |
| `databases` | `sqlite` 8, `redis` 8, `mongodb` 8 |

### Related topics side by side

| Group | Topics (pages) |
|---|---|
| `endurance-sports` | `swimming` 10, `triathlon` 8 |
| `mind-body` | `yoga` 8, `meditation` 8 |
| `instruments` | `piano` (above), `electric-guitar` 8 |
| `electric-vehicles` | `electric-cars` 8, `e-bikes` 7 |
| `money` | `home-buying` (above), `personal-budgeting` 7 |

### Medium topics

`typescript` 8, `amateur-radio` 7, `podcasting` 7, `candle-making` 6, `genealogy` 8, `electric-guitar` 8, `electric-cars` 8, `e-bikes` 7, `personal-budgeting` 7, `intermittent-fasting` 7, `latex` 7 (the typesetting system), `backyard-chickens` 7, `ski-touring` 7.

### Long tail

**Pairs** (`pair-`): thermos-flasks, latex-gloves, kitchen-scales, tiling-window-managers, pitch-decks, startup-funding, django-reinhardt, bass-fishing, espresso, sourdough-starter, standing-waves, tide-pools, typefaces, crossfit, jet-lag, composting-toilets, sea-kayak-rescue, bullet-journals, wine-tasting, northern-lights.

**Single pages** (`one-`), 70, across the same nine areas as the realistic set (cooking, science and health, tech, history and culture, practical, news, entertainment, places, shopping), with different subjects from it. They are chosen while gathering: the first fitting result for a subject outside every topic above.

Some sit near a topic on purpose: fish scales near piano scales, a Vietnamese pho recipe near the Vietnam trip, a kitchen tile backsplash near the bathroom tiles, a MIDI keyboard review near piano.

### Ambiguous words

| Word | Meanings, by topic |
|---|---|
| flask | `flask`, `pair-thermos-flasks` |
| django | `django`, `pair-django-reinhardt` |
| latex | `latex`, `pair-latex-gloves` |
| scales | `piano`, `pair-kitchen-scales`, a single page on fish scales |
| tile | `bathroom-renovation`, `pair-tiling-window-managers` |
| pitch | `piano`, `pair-pitch-decks` |
| seed | `vegetable-gardening`, `pair-startup-funding` |
| bass | `electric-guitar`, `pair-bass-fishing` |

## File format and scoring

`scripts/sealed_urls.txt`, in the format of `realistic_urls.txt` (`# cluster:`, `# group:`, `# ambiguous:`, `# fails:`, `# thin:`, `# repeats:`), scored with `scripts/diagnose.py --labels sealed` and never with `-v`.

## How the pages are gathered

As for the realistic set: web searches and the sites' own indexes, no URL typed from memory, the first result that fits the plan, every page fetched once with tabkeeper's own fetcher into a page cache (`target/experiments/s1/pages`) and checked that it loads and is about its topic. Pages that fail to load stay in the set, marked `# fails:`, when real tabs would fail the same way.

The labels are checked against the pages' titles and text before the first review, and not changed after it.

## As gathered

`scripts/sealed_urls.txt`, gathered and fetched on 2026-11-16, has 498 pages in 125 topics:
- 32 topics of 6–40 pages (385 pages, 339 of which load);
- 20 pairs;
- 73 single pages;
- 10 repeated URLs.

The pages come from 348 domains: 82 are Wikipedia pages (16%), 14 are GitHub repositories, and the rest are documentation, guides, blogs, shops and news. 21 pages are in German, Vietnamese, French or Italian.

Where the result differs from the plan:
- **56 pages don't load** with tabkeeper's fetcher and are marked `# fails:`: 18 are blocked (HTTP 403), 17 are gone (404 or 410), and the rest time out, fail to connect or are PDFs and plain-text files. They stay in the set, since real tabs fail the same way; they are left out of the scores. After them, the smallest scored topic has 4 loaded pages (`logseq`), and `redis`, `podcasting` and `intermittent-fasting` have 5.
- **13 pages load thin**, with under 500 characters of text, and are marked `# thin:`.
- **Three pages loaded as something else** (a parked domain, an error page, a site's home page) and were moved to single-page topics of their own before any review.
- **`bathroom-renovation` has 32 pages**, not 34, and fewer pages are in other languages than planned (21, not about 35).
- **The pair `sea-kayak-rescue` found no pages** and was replaced by `lock-picking`. Three single pages planned to sit near a topic (a kitchen tile backsplash, tape measures, changing a flat tire) found no fitting result and were left out.
- **The import folds 5 of the 10 repeated URLs** (tracking parameters and fragments) and keeps the other 5 as pages of their own (mobile Wikipedia, `http://`, a missing or added trailing slash, an unknown query parameter).

The labels were checked against the titles of the loaded pages. No review of the set had been run or read when the labels were fixed.

## Scores

Totals only, from `target/experiments/score_sets.py --sets s1`, over three imports by `qwen3:4b` (`s1/i1`–`i3`), each reviewed by `qwen3:4b`:

| Review | F1 (range) | Page-weighted F1 | Precision | Recall | Topics lost, all imports |
|---|---|---|---|---|---|
| 1313f33, before the review of 2026-11-16 | 0.778 (0.72–0.82) | 0.823 | 0.95 | 0.66 | 7 |
| Asking both ways and naming again (`docs/tagging-algorithm.md` 11.12) | 0.810 (0.76–0.85) | 0.841 | 0.95 | 0.71 | 7 |

Every import scored higher with the second review. No review of this set has been read beyond these totals.
