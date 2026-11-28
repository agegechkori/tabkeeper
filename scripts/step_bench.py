"""Tests of the tag review's steps, one step at a time, for any model.

    python3 scripts/step_bench.py run --config CONFIG [--bin BIN] [--steps classify,pair] [--out DIR] [--repeats N]
    python3 scripts/step_bench.py score DIR
    python3 scripts/step_bench.py compare DIR...
    python3 scripts/step_bench.py build

A full review takes minutes to hours and only says how good the tags are at
the end. This sends each kind of request the review makes on its own:
recorded requests from reviews of the test sets, sent again with `tabkeeper
replay` (the current prompts, the model of CONFIG), and scored against
answers that follow from the sets' labels. A run takes a few minutes and
shows which step a model or a prompt gets wrong.

The steps, and what is scored:

classify  A page's tags from the 8 nearest (Prompt 4). Is the first tag one
          of the page's own topic, another topic's, or none?
check     One tag, yes or no (Prompt 4b), asked about a tag of the page's
          topic and about the nearest tag of another topic.
pair      Two tags: one interest or two (Prompt 4c)? Each pair is also asked
          the other way round, to see whether the order changes the answer.
broad     The same question about a broad tag, whose pages are on several
          topics (science, programming), and a tag of a topic it isn't mostly
          about: a yes joins different topics. The pair cases leave such tags
          out, and a bigger model's reviews have more of them, so these come
          from reviews by three models (BROAD_SOURCES).
kind      What a tag is about: one program, a field, or anything else
          (Prompt 4e), against scripts/step_cases/kinds.tsv. The kind only
          matters for what it decides: two programs, or a field and a
          program, are kept apart without the pair question. So the score
          is those decisions, over every two tags of a set, against the ones
          the labeled kinds make; a field called a program, which keeps the
          same pairs apart, costs little there.
naming    Naming a cluster (Prompt 2): which pages the name fits, and whether
          an existing tag for the topic is used again.

`run` keeps the Mac awake (caffeinate) while it runs: a Mac that sleeps
mid-run stretches its time and fails requests. It records each request's
time, and prints the median per step, since a run's wall-clock time also
counts other work on the machine. --repeats N runs it N times, into DIR,
DIR-2, ...: `compare DIR DIR-2` then shows how often the model gives the
same reply twice.

`compare` prints each run's scores, failed requests included, and for each
run after the first, case by case against the first: the cases only one of
the two gets right, with an exact two-sided test of that difference (a p
under 0.05 is unlikely to be chance), and the share of identical replies.
The pair and broad cases are each asked both ways round, so their cases
aren't independent and their p is somewhat optimistic.

`build` writes the cases to scripts/step_cases/ from reviews in
target/experiments (SOURCES below); the cases are in the repository, so
`run` needs only the binary and a config."""
import argparse
import collections
import hashlib
import json
import math
import os
import re
import shutil
import statistics
import subprocess
import sys

SCRIPTS = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPTS)
CASES = os.path.join(SCRIPTS, "step_cases")
sys.path.insert(0, SCRIPTS)
import diagnose as d  # noqa: E402

STEPS = ["classify", "check", "pair", "broad", "kind", "naming"]
E = os.path.join(ROOT, "target", "experiments")
# (set, archive): the review's trace is ARCHIVE.jsonl. The first two of each
# set give the cases of every step; the others add pair questions only.
SOURCES = [
    ("old", "5a/m3i1um14"), ("old", "5a/m3i2um14"),
    ("holdout", "h/m3i1um14"), ("holdout", "h/m3i2um14"),
    ("dev", "dev/d1uum14"), ("dev", "dev/d2uum14"),
    ("realistic", "r500/r1um14"), ("realistic", "r500/r2um14"),
]
PAIR_SOURCES = [
    ("dev", "dev/d1uum11"), ("dev", "dev/d2uum11"), ("dev", "dev/d1uum13"), ("dev", "dev/d2uum13"),
    ("realistic", "r500/r1um11"), ("realistic", "r500/r2um11"), ("realistic", "r500/r1um13"), ("realistic", "r500/r2um13"),
]
# Reviews whose pair questions with a broad tag are the broad cases: qwen3:4b
# of its own imports (SOURCES), qwen3.5:9b (m9) and qwen3.5:4b (m4) of theirs,
# and qwen3:4b of theirs (x3). n9 and s9 are the 9B with both_ways,name_again
# and with the siblings wording too.
BROAD_SOURCES = SOURCES + [
    (label, f"{d}/{i}{s}")
    for label, d in [("old", "5a"), ("holdout", "h"), ("realistic", "r500")]
    for i in ["m9i1", "m9i2", "m4i1", "m4i2"]
    for s in ["own", "x3"]
] + [("old", "5a/m9i1n9"), ("old", "5a/m9i1s9"), ("holdout", "h/m9i1n9"), ("realistic", "r500/m9i1n9")]
# Traces that record each request's reply schema (written since `replay`).
SCHEMA_TRACES = ["dev/d1urp.jsonl", "5a/m3i1rp.jsonl"]
PURE = 0.8  # a tag stands for a topic if this share of its labeled pages are on it
PER_ARCHIVE = {"classify": (45, 15), "naming": 20}


def order(text):
    return hashlib.sha1(text.encode()).hexdigest()


class Archive:
    """A reviewed archive with its labels: each page's topic, and the topic
    each tag stands for."""

    def __init__(self, label, path):
        self.label, self.path = label, os.path.join(E, path)
        labels = os.path.join(SCRIPTS, d.LABELS[label])
        clusters, self.meta = d.read_labels(labels), d.read_meta(labels)
        self.tags, pages = d.read_archive(self.path)
        stored = {o: u for o, (u, _, _) in d.read_status(self.path).items()}
        self.topic_of = {stored.get(u, u): c for c, us in clusters.items() for u in us}
        self.size = collections.Counter(self.topic_of.values())
        self.by_text = {(title, summary[:120]): url for url, title, summary in pages}
        self.by_title = {title: url for url, title, _ in pages}
        self.group_of = {t: g for g, ts in self.meta["groups"].items() for t in ts}
        counts = collections.defaultdict(collections.Counter)
        for url, tags in self.tags.items():
            if url in self.topic_of:
                for tag in tags:
                    counts[tag][self.topic_of[url]] += 1
        self.tag_topic = {}
        for tag, c in counts.items():
            topic, n = c.most_common(1)[0]
            if n >= 2 and n / sum(c.values()) >= PURE:
                self.tag_topic[tag] = topic
        self.mixed = set(counts) - set(self.tag_topic)
        # A broad tag: 3 or more labeled pages, on several topics; the topic
        # most of them are on.
        self.broad = {t: counts[t].most_common(1)[0][0] for t in self.mixed if sum(counts[t].values()) >= 3}

    def records(self, name):
        for line in open(self.path + ".jsonl"):
            record = json.loads(line)
            if record.get("name") == name:
                yield record


def classify_cases(archive):
    """The first classification of each labeled page, with the offered tags
    of its own topic (right) and of other topics (wrong)."""
    seen, cases = set(), []
    for record in archive.records("page_tags"):
        m = re.match(r"Page: (.*)\n(.*?)\n\nTags to choose from:\n(.*)", record["user"], re.S)
        url = m and archive.by_text.get((m.group(1), m.group(2)[:120]))
        if not url or url in seen or url not in archive.topic_of:
            continue
        seen.add(url)
        topic = archive.topic_of[url]
        offered = [(l[2:].split(":")[0], l[2:].partition(": ")[2]) for l in m.group(3).splitlines() if l.startswith("- ")]
        names = [n for n, _ in offered if n != "none"]
        right = [n for n in names if archive.tag_topic.get(n) == topic]
        wrong = [n for n in names if n in archive.tag_topic and archive.tag_topic[n] != topic]
        cases.append({
            "step": "classify", "set": archive.label, "name": "page_tags", "user": record["user"],
            "gold": {"right": right, "wrong": wrong, "topic": topic},
            "page": {"title": m.group(1), "summary": m.group(2), "offered": offered},
        })
    cases.sort(key=lambda c: order(c["user"]))
    with_right, without = PER_ARCHIVE["classify"]
    return [c for c in cases if c["gold"]["right"]][:with_right] + [c for c in cases if not c["gold"]["right"]][:without]


def check_cases(classified):
    """For each page offered a tag of its topic: that tag (yes), and the
    nearest offered tag of another topic (no)."""
    cases = []
    for c in classified:
        gold, page = c["gold"], c["page"]
        if not gold["right"]:
            continue
        descriptions = dict(page["offered"])
        picks = [(gold["right"][0], True)] + [(n, False) for n in gold["wrong"][:1]]
        for name, fits in picks:
            tag = f"{name}: {descriptions[name]}" if descriptions[name].strip() else name
            cases.append({
                "step": "check", "set": c["set"], "name": "tag_check",
                "user": f"Tag: {tag}\n\nPage: {page['title']}\n{page['summary']}", "gold": {"fits": fits},
            })
    return cases


def pair_cases(archive):
    """Each recorded pair of tags that both stand for a topic: one interest
    if it is the same topic. Also the pair the other way round."""
    cases = []
    for record in archive.records("tag_umbrella_pair"):
        lines = re.findall(r"^Tag [12]: (([a-z0-9-]+) \(\d+ pages\).*)$", record["user"], re.M)
        if len(lines) != 2:
            continue
        (first, a), (second, b) = lines
        if a not in archive.tag_topic or b not in archive.tag_topic:
            continue
        ta, tb = archive.tag_topic[a], archive.tag_topic[b]
        gold = {"one_interest": ta == tb, "topics": [ta, tb],
                "same_group": ta != tb and archive.group_of.get(ta) is not None and archive.group_of.get(ta) == archive.group_of.get(tb)}
        pair = order("\n".join(sorted([first, second])))
        for swapped, (x, y) in enumerate([(first, second), (second, first)]):
            cases.append({"step": "pair", "set": archive.label, "name": "tag_umbrella_pair",
                          "user": f"Tag 1: {x}\nTag 2: {y}\n", "gold": gold, "pair": pair, "swapped": bool(swapped)})
    return cases


def broad_cases(archive):
    """Each recorded pair of a broad tag and a tag of a topic other than the
    one most of the broad tag's pages are on: two interests. Both ways round;
    a pair of tags is kept once per set, from whichever review asked it first."""
    cases = []
    for record in archive.records("tag_umbrella_pair"):
        lines = re.findall(r"^Tag [12]: (([a-z0-9-]+) \(\d+ pages\).*)$", record["user"], re.M)
        if len(lines) != 2:
            continue
        (first, a), (second, b) = lines
        if (a in archive.broad) == (b in archive.broad):
            continue
        wide, narrow = (a, b) if a in archive.broad else (b, a)
        if narrow not in archive.tag_topic or archive.tag_topic[narrow] == archive.broad[wide]:
            continue
        gold = {"one_interest": False, "broad": wide, "topics": [archive.broad[wide], archive.tag_topic[narrow]]}
        pair = order(archive.label + "\n" + "\n".join(sorted([a, b])))
        for swapped, (x, y) in enumerate([(first, second), (second, first)]):
            cases.append({"step": "broad", "set": archive.label, "name": "tag_umbrella_pair", "source": os.path.relpath(archive.path, E),
                          "user": f"Tag 1: {x}\nTag 2: {y}\n", "gold": gold, "pair": pair, "swapped": bool(swapped),
                          "key": f"{pair} {swapped}"})
    return cases


def kind_cases(archive, kinds):
    cases = []
    for record in archive.records("tag_kind"):
        m = re.match(r"Tag: ([a-z0-9-]+) \(", record["user"])
        if m and m.group(1) in kinds:
            cases.append({"step": "kind", "set": archive.label, "name": "tag_kind", "user": record["user"],
                          "gold": {"kind": kinds[m.group(1)][0], "program": kinds[m.group(1)][1]}, "tag": m.group(1)})
    return cases


def naming_cases(archive):
    """A cluster most of whose labeled pages are on one topic: the name
    should fit those pages, and reuse an existing tag of the topic."""
    cases = []
    for record in archive.records("cluster_tag"):
        existing = re.match(r"Existing tags: (.*)", record["user"])
        existing = [] if not existing or existing.group(1).startswith("(") else existing.group(1).split(", ")
        topics = {}
        for number, title in re.findall(r"^(\d+)\. (.*?)(?: \(topics: [^)]*\))?$", record["user"], re.M):
            url = archive.by_title.get(title)
            if url in archive.topic_of:
                topics[int(number)] = archive.topic_of[url]
        if len(topics) < 3:
            continue
        topic, n = collections.Counter(topics.values()).most_common(1)[0]
        if n < 3 or n / len(topics) <= 0.5:
            continue
        cases.append({
            "step": "naming", "set": archive.label, "name": "cluster_tag", "user": record["user"],
            "gold": {"topic": topic, "fits": sorted(k for k, t in topics.items() if t == topic),
                     "others": sorted(k for k, t in topics.items() if t != topic),
                     "reuse": [t for t in existing if archive.tag_topic.get(t) == topic]},
        })
    cases.sort(key=lambda c: order(c["user"]))
    return cases[:PER_ARCHIVE["naming"]]


def read_kinds():
    kinds = {}
    path = os.path.join(CASES, "kinds.tsv")
    if os.path.exists(path):
        for line in open(path):
            if line.strip() and not line.startswith("#"):
                name, kind, *program = line.split()
                kinds[name] = (kind, program[0] if program else None)
    return kinds


def build(args):
    schemas = {}
    for trace in SCHEMA_TRACES:
        for line in open(os.path.join(E, trace)):
            record = json.loads(line)
            if isinstance(record.get("schema"), dict):
                schemas.setdefault(record["name"], record["schema"])
    kinds = read_kinds()
    by_step = collections.defaultdict(list)
    unlabeled = collections.Counter()
    for label, path in SOURCES + PAIR_SOURCES:
        archive = Archive(label, path)
        by_step["pair"] += pair_cases(archive)
        if (label, path) in PAIR_SOURCES:
            continue
        classified = classify_cases(archive)
        by_step["classify"] += classified
        by_step["check"] += check_cases(classified)
        by_step["kind"] += kind_cases(archive, kinds)
        by_step["naming"] += naming_cases(archive)
        for record in archive.records("tag_kind"):
            m = re.match(r"Tag: ([a-z0-9-]+) \(", record["user"])
            if m and m.group(1) not in kinds:
                unlabeled[m.group(1)] += 1
    for label, path in BROAD_SOURCES:
        if not os.path.exists(os.path.join(E, path + ".jsonl")):
            print(f"left out, no trace: {path}")
            continue
        by_step["broad"] += broad_cases(Archive(label, path))
    os.makedirs(CASES, exist_ok=True)
    for step in STEPS:
        seen, cases = set(), []
        for case in by_step[step]:
            key = (case["set"], case.pop("key", case["user"]))
            if key not in seen:
                seen.add(key)
                case.pop("page", None)
                case["schema"] = schemas[case["name"]]
                cases.append(case)
        with open(os.path.join(CASES, f"{step}.jsonl"), "w") as out:
            for case in cases:
                out.write(json.dumps(case, ensure_ascii=False) + "\n")
        print(f"{step}: {len(cases)} cases ({dict(collections.Counter(c['set'] for c in cases))})")
    if unlabeled:
        print(f"tags without a kind in kinds.tsv: {' '.join(sorted(unlabeled))}")


def first_tag(reply, case):
    offered = {l[2:].split(":")[0] for l in case["user"].split("Tags to choose from:\n")[1].splitlines() if l.startswith("- ")}
    for tag in (reply or {}).get("tags") or []:
        tag = str(tag).split(":")[0].strip()
        if tag in offered and tag != "none":
            return tag
    return None


def pct(n, of):
    return f"{100 * n / of:.0f}% ({n}/{of})" if of else "-"


def normalized_name(name):
    name = re.sub(r"[^a-z0-9]+", "-", str(name or "").lower()).strip("-")
    return name or None


def kind_of(kind, name):
    """A kind as the review uses it (vocab::kind_from): ("program", name),
    ("field",) or ("other",)."""
    if kind == "software":
        name = normalized_name(name)
        if name is None:
            return ("other",)
        if any(w in ("vs", "versus") for w in name.split("-")):
            return ("field",)
        return ("program", name)
    return ("field",) if kind == "field" else ("other",)


def kept_apart(a, b):
    """vocab::two_programs without the page titles: two different programs,
    or a field and a program, are kept apart."""
    if a[0] == b[0] == "program":
        x, y = set(a[1].split("-")), set(b[1].split("-"))
        return not (x <= y or y <= x)
    return {a[0], b[0]} == {"field", "program"}


def kind_decisions(cases):
    """For every two cases of one set about different tags: kept apart by the
    replies' kinds, against kept apart by the labeled kinds. Returns the
    share kept apart among the pairs the labels keep apart, and among the
    pairs they leave to the pair question."""
    keep = keep_of = let = let_of = 0
    by_set = collections.defaultdict(list)
    for c in cases:
        gold = kind_of(c["gold"]["kind"], c["gold"].get("program"))
        reply = c.get("reply") or {}
        by_set[c["set"]].append((c["tag"], gold, kind_of(reply.get("kind"), reply.get("name"))))
    for items in by_set.values():
        for (ta, ga, pa), (tb, gb, pb) in zip_pairs(items):
            if ta == tb:
                continue
            if kept_apart(ga, gb):
                keep_of += 1
                keep += kept_apart(pa, pb)
            else:
                let_of += 1
                let += kept_apart(pa, pb)
    return pct(keep, keep_of), pct(let, let_of)


def zip_pairs(items):
    for i, a in enumerate(items):
        for b in items[i + 1:]:
            yield a, b


def right(step, c):
    """Whether a case's reply is right; None when the case can't be judged."""
    reply = c.get("reply") or {}
    gold = c["gold"]
    if step == "classify":
        tag = first_tag(c.get("reply"), c)
        return tag in gold["right"] if gold["right"] else tag is None
    if step == "check":
        return bool(reply.get("fits")) == gold["fits"]
    if step in ("pair", "broad"):
        return bool(reply.get("one_interest")) == gold["one_interest"]
    if step == "kind":
        return {"software": "software", "field": "field"}.get(reply.get("kind"), "other") == gold["kind"]
    if step == "naming":
        tag = str(reply.get("tag") or "").strip()
        fits = set(reply.get("fits") or []) if tag else set()
        ok = bool(tag) and set(gold["fits"]) <= fits and not fits & set(gold["others"])
        return ok and (tag in gold["reuse"] if gold["reuse"] else True)
    return None


def exact_p(b, c):
    """Two-sided exact test that b and c (cases only one run gets right) differ."""
    n = b + c
    if not n:
        return 1.0
    return min(1.0, 2 * sum(math.comb(n, i) for i in range(min(b, c) + 1)) / 2 ** n)


def paired(step, base, other):
    """Case by case: right only in other, right only in base, the test, and
    the share of identical replies."""
    key = lambda c: (c["set"], c["user"])  # noqa: E731
    first = {key(c): c for c in base}
    gain = loss = same = n = 0
    for c in other:
        b = first.get(key(c))
        if b is None:
            continue
        n += 1
        same += json.dumps(c.get("reply", c.get("error")), sort_keys=True) == json.dumps(b.get("reply", b.get("error")), sort_keys=True)
        x, y = right(step, b), right(step, c)
        if x is None or y is None:
            continue
        gain += y and not x
        loss += x and not y
    return (f"against the first: right only here {gain}, only there {loss}, p {exact_p(gain, loss):.3f}; "
            f"same reply {pct(same, n)}")


def timing(cases):
    seconds = sorted(c["seconds"] for c in cases if "seconds" in c)
    if not seconds:
        return None
    return f"request time: median {statistics.median(seconds):.1f} s, slowest {seconds[-1]:.0f} s"


def score_step(step, cases):
    """One line of results per step; a failed request counts as a wrong answer."""
    ok = [c for c in cases if "reply" in c]
    failed = len(cases) - len(ok)
    out = []
    if step == "classify":
        with_right = [c for c in cases if c["gold"]["right"]]
        picks = [(c, first_tag(c.get("reply"), c)) for c in with_right]
        right = sum(1 for c, t in picks if t in c["gold"]["right"])
        none = sum(1 for c, t in picks if t is None)
        wrong = sum(1 for c, t in picks if t in c["gold"]["wrong"])
        without = [c for c in cases if not c["gold"]["right"]]
        none_ok = sum(1 for c in without if first_tag(c.get("reply"), c) is None)
        wrong_2 = sum(1 for c in without if first_tag(c.get("reply"), c) in c["gold"]["wrong"])
        out.append(f"a tag of its topic offered: that tag first {pct(right, len(with_right))}, none {pct(none, len(with_right))}, "
                   f"another topic's tag {pct(wrong, len(with_right))}")
        out.append(f"no tag of its topic offered: none {pct(none_ok, len(without))}, another topic's tag {pct(wrong_2, len(without))}")
    elif step == "check":
        yes = [c for c in cases if c["gold"]["fits"]]
        no = [c for c in cases if not c["gold"]["fits"]]
        fits = lambda c: bool((c.get("reply") or {}).get("fits"))  # noqa: E731
        out.append(f"yes to a tag of the page's topic {pct(sum(map(fits, yes)), len(yes))}, "
                   f"yes to another topic's tag {pct(sum(map(fits, no)), len(no))}")
    elif step == "pair":
        said = lambda c: bool((c.get("reply") or {}).get("one_interest"))  # noqa: E731
        one = [c for c in cases if c["gold"]["one_interest"]]
        two = [c for c in cases if not c["gold"]["one_interest"]]
        near = [c for c in two if c["gold"]["same_group"]]
        by_pair = collections.defaultdict(list)
        for c in cases:
            by_pair[c["pair"]].append(said(c))
        both = [v for v in by_pair.values() if len(v) == 2]
        either = sum(1 for c in one if not c["swapped"] and any(by_pair[c["pair"]]))
        out.append(f"yes to one interest {pct(sum(map(said, one)), len(one))}, yes to two interests {pct(sum(map(said, two)), len(two))}"
                   f" (two of one group: {pct(sum(map(said, near)), len(near))})")
        out.append(f"same answer both ways round {pct(sum(1 for v in both if v[0] == v[1]), len(both))}; "
                   f"one interest, yes at least one way {pct(either, sum(1 for c in one if not c['swapped']))}")
    elif step == "broad":
        said = lambda c: bool((c.get("reply") or {}).get("one_interest"))  # noqa: E731
        by_pair = collections.defaultdict(list)
        for c in cases:
            by_pair[c["pair"]].append(said(c))
        out.append(f"yes to a broad tag and a topic outside it {pct(sum(map(said, cases)), len(cases))}; "
                   f"yes at least one way round {pct(sum(1 for v in by_pair.values() if any(v)), len(by_pair))}")
    elif step == "kind":
        got = lambda c: {"software": "software", "field": "field"}.get((c.get("reply") or {}).get("kind"), "other")  # noqa: E731
        keep, let = kind_decisions(cases)
        out.append(f"pairs of tags kept apart by kind: of those the labels keep apart {keep}; "
                   f"of those the labels leave to the pair question {let}")
        parts = []
        for kind in ("software", "field", "other"):
            of = [c for c in cases if c["gold"]["kind"] == kind]
            parts.append(f"{kind} {pct(sum(1 for c in of if got(c) == kind), len(of))}")
        named = [c for c in cases if c["gold"].get("program") and got(c) == "software"]
        hit = sum(1 for c in named if c["gold"]["program"] in str((c.get("reply") or {}).get("name") or "").lower())
        out.append("right kind: " + ", ".join(parts) + f"; the program named {pct(hit, len(named))}")
        slips = collections.Counter((c["gold"]["kind"], got(c)) for c in cases if got(c) != c["gold"]["kind"])
        out.append("slips: " + (", ".join(f"{a} called {b} {n}" for (a, b), n in slips.most_common()) or "none"))
    elif step == "naming":
        tp = fp = fn = empty = reuse = reusable = 0
        for c in cases:
            reply = c.get("reply") or {}
            tag = str(reply.get("tag") or "").strip()
            fits = set(reply.get("fits") or []) if tag else set()
            empty += not tag
            tp += len(fits & set(c["gold"]["fits"]))
            fp += len(fits & set(c["gold"]["others"]))
            fn += len(set(c["gold"]["fits"]) - fits)
            if c["gold"]["reuse"]:
                reusable += 1
                reuse += tag in c["gold"]["reuse"]
        out.append(f"pages of the cluster's topic the name fits {pct(tp, tp + fn)}, pages of other topics it fits {pct(fp, tp + fp)} of its fits; "
                   f"no name {pct(empty, len(cases))}")
        out.append(f"an existing tag of the topic used again {pct(reuse, reusable)}")
    if failed:
        errors = collections.Counter(re.sub(r"\d+", "N", str(c.get("error", "")))[:80] for c in cases if "reply" not in c)
        out.append(f"failed requests: {failed} (" + "; ".join(f"{n}× {e}" for e, n in errors.most_common(3)) + ")")
    if timing(cases):
        out.append(timing(cases))
    return out


def score(directory, steps=STEPS):
    for step in steps:
        path = os.path.join(directory, f"{step}.jsonl")
        if not os.path.exists(path):
            continue
        cases = [json.loads(line) for line in open(path)]
        print(f"{step} ({len(cases)} cases)")
        for line in score_step(step, cases):
            print(f"  {line}")
        sets = sorted({c["set"] for c in cases})
        if len(sets) > 1:
            for name in sets:
                print(f"    {name}: {score_step(step, [c for c in cases if c['set'] == name])[0]}")


def compare(directories):
    """Each step's scores for several runs (models) side by side, failed
    requests included, and each run case by case against the first."""
    for step in STEPS:
        print(step)
        base = None
        for directory in directories:
            path = os.path.join(directory, f"{step}.jsonl")
            if not os.path.exists(path):
                continue
            cases = [json.loads(line) for line in open(path)]
            lines = [line for line in score_step(step, cases) if not line.startswith("slips")]
            if base is None:
                base = cases
            else:
                lines.append(paired(step, base, cases))
            for n, line in enumerate(lines):
                print(f"  {os.path.basename(directory.rstrip('/')) if n == 0 else '':14} {line}")


def run(args):
    # Keeps the Mac awake until this process ends: from idle sleep, and on
    # AC power from system sleep, which -i alone doesn't stop once the Mac
    # has dozed off into its short maintenance wakes.
    if shutil.which("caffeinate"):
        subprocess.Popen(["caffeinate", "-is", "-w", str(os.getpid())])
    steps = args.steps.split(",") if args.steps else STEPS
    outs = [args.out] + [f"{args.out.rstrip('/')}-{n}" for n in range(2, args.repeats + 1)]
    for out_dir in outs:
        os.makedirs(out_dir, exist_ok=True)
        for step in steps:
            out = os.path.join(out_dir, f"{step}.jsonl")
            with open(out, "w") as replies:
                done = subprocess.run([args.bin, "--config", args.config, "replay", os.path.join(CASES, f"{step}.jsonl")], stdout=replies)
            if done.returncode:
                sys.exit(f"replay failed for {step}")
        score(out_dir, steps)
    if len(outs) > 1:
        compare(outs)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("build")
    r = sub.add_parser("run")
    r.add_argument("--config", required=True)
    r.add_argument("--bin", default=os.path.join(ROOT, "target", "release", "tabkeeper"))
    r.add_argument("--steps")
    r.add_argument("--out", default=os.path.join(ROOT, "target", "step-bench"))
    r.add_argument("--repeats", type=int, default=1, help="runs, into DIR, DIR-2, ...")
    s = sub.add_parser("score")
    s.add_argument("directory")
    c = sub.add_parser("compare")
    c.add_argument("directories", nargs="+")
    args = parser.parse_args()
    if args.command == "build":
        build(args)
    elif args.command == "run":
        run(args)
    elif args.command == "compare":
        compare(args.directories)
    else:
        score(args.directory)


if __name__ == "__main__":
    main()
