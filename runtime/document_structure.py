"""Local PDF navigation. Every destination must have a heading in the body.

Page labels in a contents list are hints, never physical addresses. Keep
navigation separate from the page text, table coordinates and fact receipts.
"""
from collections import defaultdict
from dataclasses import dataclass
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


@dataclass(frozen=True)
class Heading:
    page: int
    line: int
    title: str
    norm: str
    depth: int
    source: str


class Navigation:
    def __init__(self, pages, bookmarks, normalize):
        # Index only short lines. The PDF text is already in reading order.
        self.headings = defaultdict(list)
        self.contents = set()
        self.entries = set()
        self._body = defaultdict(list)
        self._listed = []
        self._norm = normalize
        for p, raw in enumerate(pages, 1):
            self._scan(p, raw)
        self._align(bookmarks)
        self._body.clear()
        self._listed.clear()

    def _scan(self, page, raw):
        lines = []
        rows = []
        label = False
        for i, line in enumerate(raw.splitlines()):
            line = line.strip()
            if not line or len(line) > 512:
                continue
            title = " ".join(line.split())
            if len(title) > 140:
                continue
            norm = self._norm(title)
            if _LIST_TITLE.fullmatch(norm):
                label = True
                continue
            if not re.search(r"[a-z\u3400-\u9fff]", norm):
                continue
            row = _ENTRY.fullmatch(line)
            if row:
                name = self._norm(row[1])
                if (not re.search(r"\d[,，]\d{3}|[％%]|[。；;]", name)
                        and re.search(r"[a-z\u3400-\u9fff]{2}", name)):
                    rows.append((i, name))
            lines.append((i, title, norm))
        # A repeated "Table of Contents" link alone is a running header.
        if len(rows) >= 2 and (label or sum(bool(_LABEL.match(s)) for _, s in rows) >= 3):
            self.entries.update((page, i) for i, _ in rows)
            self._listed.extend((page, s) for _, s in rows)
            if len(rows) * 2 >= len(lines) and not any(len(l.strip()) > 140 for l in raw.splitlines() if len(l.split()) > 3):
                self.contents.add(page)
        for i, title, norm in lines:
            if (page, i) in self.entries or len(norm) < 2:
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
            if page <= 0 or not title or len(title) > 180:
                continue
            key = _key(self._norm(title))
            # A stale or off-by-one bookmark must not confer credibility.
            hits = [r for r in self._body.get(key, ()) if r[0] == page]
            if len(hits) == 1:
                add(hits[0], max(1, min(level, 8)), "bookmark")

        for origin, name in self._listed:
            hits = [r for r in self._body.get(_key(name), ()) if r[0] >= origin]
            if len(hits) == 1:
                add(hits[0], _depth(name), "contents")

        for group in self._body.values():
            for row in group:
                norm = _SIMPLE.sub("", row[3])
                if _STATEMENT.fullmatch(norm):
                    add(row, 1, "statement")
        for key in sorted(used):
            h = used[key]
            self.headings[h.page].append(h)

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
