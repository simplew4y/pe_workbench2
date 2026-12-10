"""Search and read PDF physical pages. Returned text preserves the original script."""
import json
import re
import sys
from contextlib import redirect_stdout
from functools import lru_cache
import pymupdf
from opencc import OpenCC

converter = OpenCC("t2s")
def normal(text):
    return re.sub(r"\s+", "", converter.convert(text)).casefold()

@lru_cache(maxsize=10)
def document(file):
    return pymupdf.open(file)

@lru_cache(maxsize=12)
def index(file):
    doc = document(file)
    return [normal(p.get_text("text",sort=True)) for p in doc]

def read(req):
    file, mode = req["blob"], req["mode"]
    doc = document(file)
    if mode == "overview":
        return {"pages": len(doc), "title": doc.metadata.get("title"), "outline": doc.get_toc()[:110]}
    if mode == "summary":
        stats = []
        for page in doc:
            length = len(page.get_text("text", sort=True).strip())
            stats.append({"page": page.number + 1, "chars": length, "scanned": length == 0})
        return {"pages": len(doc), "title": doc.metadata.get("title"), "outline": doc.get_toc()[:110],
                "pageStats": stats, "chars": sum(p["chars"] for p in stats),
                "scannedPages": sum(p["scanned"] for p in stats)}
    if mode == "search":
        terms = [normal(t) for t in req.get("terms", []) if t.strip()]
        if not terms: raise ValueError("provide at least one keyword")
        if len(terms)>12: raise ValueError("maximum twelve keywords")
        candidates = []
        for i, text in enumerate(index(file)):
            present = [t for t in terms if t in text]
            if not present: continue
            score = (len(present), sum(min(8,text.count(t)) for t in present))
            candidates.append((score, i, present))
        candidates.sort(key=lambda x: (-x[0][0],-x[0][1],x[1]))
        hits = []
        for _, i, matched in candidates[:10]:
            raw = doc[i].get_text("text",sort=True)
            blocks = [x.strip() for x in raw.splitlines() if any(t in normal(x) for t in matched)]
            hits.append({"page":i+1,"matched":matched,"excerpt":" / ".join(blocks[:5])[:480]})
        return {"pages":len(doc),"hits":hits,"matchCount":len(candidates)}
    page=int(req.get("page",1))
    if not 1<=page<=len(doc): raise ValueError("physical page outside document")
    p=doc[page-1]
    if mode=="page":
        offset=max(0,int(req.get("offset",0)))
        text=p.get_text("text",sort=True)
        end=min(offset+10000,len(text))
        return {"page":page,"pages":len(doc),"text":text[offset:end],"length":len(text),"nextOffset":end if end<len(text) else None,"links":[x["uri"] for x in p.get_links() if x.get("uri")][:20]}
    if mode=="tables":
        tables=p.find_tables().tables
        return {"page":page,"tables":[t.extract()[:80] for t in tables[:5]]}
    raise ValueError("unknown PDF mode")

if __name__=="__main__":
    for line in sys.stdin:
        try:
            with redirect_stdout(sys.stderr):
                result={"ok":True,"value":read(json.loads(line))}
        except Exception as error:
            result={"ok":False,"error":str(error)}
        print(json.dumps(result,ensure_ascii=False),flush=True)
