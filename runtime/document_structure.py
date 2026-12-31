"""Local PDF navigation. Every destination must have a heading in the body.

Page labels in a contents list are hints, never physical addresses. Keep
navigation separate from the page text, table coordinates and fact receipts.
"""
from bisect import bisect_left, bisect_right
from collections import Counter, defaultdict
from dataclasses import dataclass
from difflib import SequenceMatcher
import math
import re

_LIST_TITLE = re.compile(r"^(?:目录|目次|索引|(?:tableof)?contents|index|目录及释义)$")
_ENTRY = re.compile(r"^(.{2,135}?)(?:\s{2,}|[.．…·]{2,}\s*)(\d{1,5})$")
_LABEL = re.compile(r"^(?:第[一二三四五六七八九十百\d]+[章节篇部]|part[ivx\d]+|item\d+[a-z]?[.、]|[一二三四五六七八九十]+、|\d+(?:\.\d+)*[、.])")
_SIMPLE = re.compile(r"^(?:\d+[.、]|[一二三四五六七八九十]+、|[（(][一二三四五六七八九十\d]+[）)])")
_STATEMENT = re.compile(
    r"^(?:合并|母公司|公司|综合|集团|个别|简明)*(?:资产负债表|财务状况表|利润表|损益表|现金流量表|综合收益表|所有者权益变动表)"
    r"(?:[（(]?续[）)]?)?$|^(?:condensed|consolidated|combined|interim|parentcompany)*(?:balancesheets?|statements?of"
    r"(?:operations|income|earnings|cashflows?|financialposition|comprehensiveincome))$"
)


def _key(s):
    return re.sub(r"[\W_]+", "", s)


def _depth(s):
    if re.match(r"^(?:part[ivx\d]+|第.+?[章篇])", s):
        return 1
    if re.match(r"^(?:item\d+|第.+?节)", s):
        return 2
    m = re.match(r"^(\d+(?:\.\d+)+)", s)
    return min(6, 1 + m[1].count(".")) if m else 1



def _grams(text):
    # Character bigrams also work for Chinese and OCR-damaged word breaks.
    return Counter(text[i:i+2] for i in range(len(text)-1))


def _fuzzy(name, candidates):
    """BM25 on the open interval between two confirmed neighbours only."""
    key = _key(name)
    if len(key) < 7 or len(candidates) > 450:
        return None
    query = _grams(key)
    matches = []
    df = Counter()
    for row in candidates:
        body = _key(row[3])
        if abs(len(key)-len(body)) > len(key) * .25:
            continue
        # Do not blur years, section numbers or accounting scopes.
        if re.findall(r"item\d+[a-z]?|part[ivx]+|\d+", name) != re.findall(r"item\d+[a-z]?|part[ivx]+|\d+", row[3]):
            continue
        if any((s in key) != (s in body) for s in ("母公司", "合并", "parentcompany", "consolidated")):
            continue
        doc = _grams(body)
        df.update(doc.keys())
        matches.append((row, body, doc))
    if not matches:
        return None
    n = len(matches)
    avg = sum(len(body)-1 for _, body, _ in matches) / n
    rank = []
    for row, body, doc in matches:
        k = 1.2 * (.25 + .75 * (len(body)-1)/avg)
        score = sum(math.log((n+1)/(df[t]+.5)) * doc[t] * 2.2 / (doc[t]+k)
                    for t in query if t in doc)
        rank.append((score, row, body))
    rank.sort(key=lambda x: -x[0])
    score, row, body = rank[0]
    if len(rank) > 1 and score <= rank[1][0] * 1.25:
        return None
    if score > 0 and SequenceMatcher(None, key, body).ratio() >= .875:
        return row
    return None


@dataclass(frozen=True)
class Heading:
    page: int
    line: int
    title: str
    norm: str
    depth: int
    source: str


# Keep navigation work bounded on oversized or pathological PDFs. Text
# indexing continues for the rest of the document.
_MAX_LINES = 65_000
_MAX_ENTRIES = 1200


class Navigation:
    def __init__(self, pages, bookmarks, normalize):
        # Index only short lines. The PDF text is already in reading order.
        self.headings = defaultdict(list)
        self.contents = set()
        self.rows = defaultdict(list)
        self._body = defaultdict(list)
        self._listed = []
        self._norm = normalize
        remaining = _MAX_LINES
        for p, raw in enumerate(pages, 1):
            if remaining < 0:
                continue
            remaining -= raw.count("\n") + 1
            if remaining >= 0:
                self._scan(p, raw)
        # Never infer that a heading is unique from a truncated search.
        if remaining < 0:
            self._listed.clear()
        self._align(bookmarks[:2000])
        self._body.clear()
        self._listed.clear()

    def _scan(self, page, raw):
        lines = []
        entries = set()
        long_body = False
        rows = []
        label = False
        for i, line in enumerate(raw.splitlines()):
            line = line.strip()
            if len(line) > 512:
                long_body = True
                continue
            if not line:
                continue
            title = " ".join(line.split())
            if len(title) > 140:
                long_body = True
                continue
            if not re.search(r"[A-Za-z\u3400-\u9fff]", title):
                continue
            norm = self._norm(title)
            if _LIST_TITLE.fullmatch(norm):
                label = True
                continue
            # Numeric rows are retrieval cues only. Never synthesize a cell
            # or carry financial scope into any verification receipt.
            label_row = re.match(r"(.{2,48}?)\s+[-+(（−]?\d[\d,，.]*%?\s+[-+(（−]?\d", title)
            if label_row and len(self.rows[page]) < 100:
                self.rows[page].append((i, self._norm(label_row[1])))
            row = _ENTRY.fullmatch(line)
            if row:
                name = self._norm(row[1])
                if (not re.search(r"\d[,，]\d{3}|[％%]|[。；;]", name)
                        and re.search(r"[a-z\u3400-\u9fff]{2}", name)):
                    rows.append((i, name))
            lines.append((i, title, norm))
        # A repeated "Table of Contents" link alone is a running header.
        if len(rows) >= 2 and (label or sum(bool(_LABEL.match(s)) for _, s in rows) >= 3):
            entries.update(i for i, _ in rows)
            room = _MAX_ENTRIES - len(self._listed)
            self._listed.extend((page, s) for _, s in rows[:room])
            if len(rows) * 2 >= len(lines) and not long_body and not self.rows.get(page):
                self.contents.add(page)
        for i, title, norm in lines:
            if i in entries or len(norm) < 2:
                continue
            key = _key(norm)
            if key:
                self._body[key].append((page, i, title, norm))

    def _align(self, bookmarks):
        used = {}
        def add(row, level, source):
            p, i, title, norm = row
            used.setdefault((p, i), Heading(p, i, title, norm, level, source))
            self.contents.discard(p)

        for level, title, page in bookmarks:
            if not isinstance(page, int) or not isinstance(level, int) or page <= 0:
                continue
            if not isinstance(title, str) or not title or len(title) > 180:
                continue
            key = _key(self._norm(title))
            # A stale or off-by-one bookmark must not confer credibility.
            hits = [r for r in self._body.get(key, ()) if r[0] == page]
            if len(hits) == 1 and page not in self.contents:
                add(hits[0], max(1, min(level, 8)), "bookmark")

        # Preserve the identity of repeated titles, e.g. "Overview" in two
        # different chapters. Resolve them only inside *their own* interval.
        exact = {}
        for j, (origin, name) in enumerate(self._listed):
            hits = [r for r in self._body.get(_key(name), ()) if r[0] >= origin]
            if len(hits) == 1 and (hits[0][0] == origin or hits[0][0] not in self.contents):
                exact[j] = hits[0]
                add(hits[0], _depth(name), "contents")

        if 2 <= len(exact) < len(self._listed):
            ordered = sorted(row for group in self._body.values() for row in group)
            positions = [r[:2] for r in ordered]
            indices = list(exact)
            for left, right in zip(indices, indices[1:]):
                if right-left < 2 or right-left > 20:
                    continue
                lower, upper = exact[left][:2], exact[right][:2]
                if lower >= upper or upper[0] - lower[0] > 40:
                    continue
                start, stop = bisect_right(positions, lower), bisect_left(positions, upper)
                if stop-start > 1600:
                    continue
                for j in range(left+1, right):
                    origin, name = self._listed[j]
                    window = [r for r in ordered[start:stop] if r[0] >= origin
                              and r[0] not in self.contents and r[:2] not in used]
                    same = [r for r in window if _key(name) == _key(r[3])]
                    if len(same) == 1:
                        hit = same[0]
                    elif not same:
                        hit = _fuzzy(name, window)
                    else:
                        hit = None
                    if hit:
                        add(hit, _depth(name), "window" if same else "fuzzy")
                        start = bisect_right(positions, hit[:2])
        for group in self._body.values():
            for row in group:
                norm = _SIMPLE.sub("", row[3])
                if _STATEMENT.fullmatch(norm):
                    add(row, 1, "statement")
        for key in sorted(used):
            h = used[key]
            self.headings[h.page].append(h)

    def row_hint(self, page, query):
        """Rank actual rows above incidental mentions; permit short continuations."""
        if not self.rows.get(page) or page in self.contents:
            return None
        # A column heading at the foot of the previous page can be followed
        # by amounts on the next one. Reset at a different section.
        statement = None
        for prior in (page-2, page-1):
            if self.headings.get(prior):
                statement = self.headings[prior][-1]
        here = iter(self.headings.get(page, ()))
        nxt = next(here, None)
        best = None
        for line, label in self.rows[page]:
            while nxt and nxt.line < line:
                statement = nxt
                nxt = next(here, None)
            if not statement or not _STATEMENT.fullmatch(_SIMPLE.sub("", statement.norm)):
                continue
            term = re.sub(r"^(?:[（(]?\d+[）).、]|[一二三四五六七八九十]+、|其中[:：]|加[:：]|减[:：])+", "", label)
            if not (2 <= len(term) <= 40 and term in query and re.search(r"[a-z\u3400-\u9fff]", term)):
                continue
            parent = re.search(r"母公司|个别|parentcompany", statement.norm)
            group = re.search(r"合并|综合|consolidated", statement.norm)
            ask_parent = re.search(r"母公司(?!股东|所有者)|个别|parentcompany", query)
            ask_group = re.search(r"合并|综合|consolidated", query)
            if (ask_group and not ask_parent and parent) or (ask_parent and not ask_group and group):
                continue
            # No forced default scope. Reward an explicit request more.
            multiplier = 1.85 if (ask_group and group) or (ask_parent and parent) else 1.35
            hint = (multiplier, len(term), term, line)
            if not best or hint[:2] > best[:2]:
                best = hint
        return best

    def outline(self):
        result = []
        for headings in self.headings.values():
            for h in headings:
                depth = min(h.depth, result[-1][0]+1 if result else 1)
                result.append([depth, h.title, h.page])
                if len(result) >= 110:
                    return result
        return result

    def match(self, page, terms):
        """Return a matched *body* line, never a synthetic heading."""
        for h in self.headings.get(page, ()):
            if any(len(t) >= 2 and t in h.norm for t in terms):
                return h
        return None
