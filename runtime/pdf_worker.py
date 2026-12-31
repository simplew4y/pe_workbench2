"""Search and read PDF physical pages. Returned text preserves the original script."""
import json
import re
import sys
from contextlib import redirect_stdout
from functools import lru_cache
import pymupdf
from opencc import OpenCC
from table_cells import bind_table, report_identity
from research_pages import period_cues, select_pages
from document_structure import Navigation

converter = OpenCC("t2s")
@lru_cache(maxsize=1)
def traditional():
    return OpenCC("s2t")

def normal(text):
    return re.sub(r"\s+", "", converter.convert(text)).casefold()

@lru_cache(maxsize=10)
def document(file):
    return pymupdf.open(file)

def native_outline(doc):
    try:
        return doc.get_toc()
    except (RuntimeError, ValueError, TypeError, IndexError):
        return []


@lru_cache(maxsize=12)
def catalog(file):
    """Extract text once on first retrieval. Direct page reads remain lazy."""
    doc = document(file)
    bookmarks = native_outline(doc)
    pages = []

    def source():
        for page in doc:
            raw = page.get_text("text", sort=True)
            pages.append(normal(raw))
            yield raw

    stream = source()
    try:
        nav = Navigation(stream, bookmarks, normal)
    except (RuntimeError, ValueError, TypeError, IndexError):
        # Broken outlines cannot block ordinary keyword retrieval.
        for _ in stream:
            pass
        if len(pages) != len(doc):
            raise
        nav = Navigation([], [], normal)
    return pages, nav


def index(file):
    return catalog(file)[0]

def wrapped_rows(text, tables):
    """Map a wrapped row to its ORIGINAL physical lines, never infer a name
    from the closest preceding text. Require the table cells and raw lines
    to agree on every fragment and every numeric token, in order."""
    lines = [line.split() for line in text.split("\n")]
    numeric = {}
    for i, tokens in enumerate(lines):
        if len(tokens) >= 2:
            numeric.setdefault(tuple(tokens), []).append((i, False))
            numeric.setdefault(tuple(tokens[1:]), []).append((i, True))
    spans = []
    for table in tables:
        for cells in table:
            if not cells or not cells[0] or "\n" not in cells[0]:
                continue
            label = [w.strip() for w in cells[0].splitlines() if w.strip()]
            amounts = tuple(w.strip() for w in cells[1:] if w and w.strip())
            if len(label) < 2 or len(amounts) < 2 or not any(re.search(r"[\u3400-\u9fff]", w) for w in label):
                continue
            if not all(re.fullmatch(r"[+−－(（-]?\d[\d,.]*[%％)）]?", w) for w in amounts):
                continue
            candidates = []
            for middle, named in numeric.get(amounts, []):
                # A value may sit on one label line or between two of them.
                for pos in range(len(label)) if named else range(1, len(label)):
                    start = middle - pos
                    end = start + len(label) + int(not named)
                    if start < 0 or end > len(lines):
                        continue
                    actual = lines[start:middle] + ([[lines[middle][0]]] if named else []) + lines[middle+1:end]
                    if actual == [[w] for w in label]:
                        candidates.append([start, middle, end, named])
            if len(candidates) == 1:
                spans.append(candidates[0])
    spans.sort()
    if any(left[2] > right[0] for left, right in zip(spans, spans[1:])):
        return []
    return spans

def page_layout(page, text, number, include_tables):
    identity = report_identity(text)
    if not include_tables and not identity and not re.search(r"\d[\d,.]*[%％]?\s+\d", text):
        return {}
    geometry = page.find_tables().tables[:5]
    tables = [t.extract()[:80] for t in geometry]
    details = {"tables": tables} if include_tables else {}
    spans = wrapped_rows(text, tables)
    if spans:
        details["wrapped_rows"] = spans
    cells = []
    for ordinal, (table, rows) in enumerate(zip(geometry, tables), 1):
        cells.extend(bind_table(page, table, rows, ordinal, identity, number))
    if cells:
        details["table_cells"] = cells
    return details

def read(req):
    file, mode = req["blob"], req["mode"]
    doc = document(file)
    if mode == "overview":
        outline = catalog(file)[1].outline()
        if not outline:
            # Retain navigation for scans and bookmarks that paraphrase the
            # title. Unconfirmed targets never influence search or ranking.
            return {"pages": len(doc), "title": doc.metadata.get("title"),
                    "outline": native_outline(doc)[:110], "outline_source": "native_unchecked"}
        return {"pages": len(doc), "title": doc.metadata.get("title"),
                "outline": outline, "outline_source": "body_headings"}
    if mode == "summary":
        stats = []
        for page in doc:
            length = len(page.get_text("text", sort=True).strip())
            stats.append({"page": page.number + 1, "chars": length, "scanned": length == 0})
        return {"pages": len(doc), "title": doc.metadata.get("title"), "outline": native_outline(doc)[:110],
                "pageStats": stats, "chars": sum(p["chars"] for p in stats),
                "scannedPages": sum(p["scanned"] for p in stats)}
    if mode == "locate":
        indexed = index(file)
        nav = catalog(file)[1]
        selection = select_pages(normal(req["question"]), indexed, req["count"], nav)
        if not selection and indexed and not any(indexed):
            # No ranked hit exists. Read a physical page solely to diagnose
            # the lack of extractable text before answering the user.
            selection = [{"page": 1, "terms": []}]
        for item in selection:
            # Carry line numbers, never search snippets, into the subsequent
            # physical-page read. Preserve the original script for quotations.
            raw = doc[item["page"] - 1].get_text("text", sort=True)
            lines = [normal(x) for x in raw.splitlines()]
            heading = nav.match(item["page"], item["terms"])
            focus = item.get("focus", [])
            if heading and heading.line not in focus:
                focus.append(heading.line)
            for term in item["terms"]:
                line = next((i for i,s in enumerate(lines) if term in s), None)
                if line is not None and line not in focus:
                    focus.append(line)
            item["focus"] = focus[:6]
        issuer = re.split(r"(?:19|20)\d{2}",req.get("file",""),maxsplit=1)[0].strip(" _—-【】《》")
        return {"pages":len(doc),"selection":selection,
                "issuer_traditional":traditional().convert(issuer) if issuer and issuer in req["question"] else None}
    if mode == "search":
        terms = [normal(t) for t in req.get("terms", []) if t.strip()]
        if not terms: raise ValueError("provide at least one keyword")
        if len(terms)>12: raise ValueError("maximum twelve keywords")
        candidates = []
        texts, nav = catalog(file)
        wants_toc = any(t in ("目录", "索引", "contents", "tableofcontents", "index") for t in terms)
        for i, text in enumerate(texts):
            present = [t for t in terms if t in text]
            if not present: continue
            score = (wants_toc or i+1 not in nav.contents, len(present),
                     nav.match(i+1, present) is not None, sum(min(8,text.count(t)) for t in present))
            candidates.append((score, i, present))
        candidates.sort(key=lambda x: x[0], reverse=True)
        hits = []
        for _, i, matched in candidates[:10]:
            raw = doc[i].get_text("text",sort=True)
            heading = nav.match(i+1, matched)
            blocks = [x.strip() for x in raw.splitlines() if any(t in normal(x) for t in matched)]
            hit = {"page":i+1,"matched":matched,"excerpt":" / ".join(blocks[:5])[:480]}
            if heading:
                hit["heading"] = heading.title
            elif i+1 in nav.contents:
                hit["role"] = "contents"
            hits.append(hit)
        return {"pages":len(doc),"hits":hits,"matchCount":len(candidates)}
    page=int(req.get("page",1))
    if not 1<=page<=len(doc): raise ValueError("physical page outside document")
    p=doc[page-1]
    if mode in ("page", "tables"):
        offset=max(0,int(req.get("offset",0)))
        text=p.get_text("text",sort=True)
        end=min(offset+10000,len(text))
        result = {"page":page,"pages":len(doc),"text":text[offset:end],"period_cues":period_cues(normal(text[offset:end])),"length":len(text),"nextOffset":end if end<len(text) else None,"links":[x["uri"] for x in p.get_links() if x.get("uri")][:20]}
        if not text.strip():
            result["text_unavailable"] = True
        elif mode == "tables" or offset == 0 and end == len(text):
            try:
                layout = page_layout(p, text, page, mode == "tables")
                if offset or end < len(text):
                    layout.pop("table_cells", None)
                    layout.pop("wrapped_rows", None)
                result.update(layout)
            except (RuntimeError, ValueError, LookupError, TypeError, AttributeError, ArithmeticError) as error:
                # A layout failure does not invalidate the physical page text.
                result["layout_error"] = type(error).__name__
        return result
    raise ValueError("unknown PDF mode")

if __name__=="__main__":
    for line in sys.stdin:
        try:
            with redirect_stdout(sys.stderr):
                result={"ok":True,"value":read(json.loads(line))}
        except Exception as error:
            result={"ok":False,"error":str(error)}
        print(json.dumps(result,ensure_ascii=False),flush=True)
