"""End-to-end worker checks using generated PDFs. No network or model needed."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
import unittest

import pymupdf
import pdf_worker


class WorkerNavigationTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.file = str(Path(tmp.name) / "report.pdf")
        self.addCleanup(pdf_worker.catalog.cache_clear)
        self.addCleanup(pdf_worker.document.cache_clear)
        with pymupdf.open() as doc:
            for text in ["Index\nMarket update .... 8\nDebt maturities .... 19",
                         "See Debt maturities later in this document.",
                         "Market update\nCosts decreased.",
                         "Table of Contents\nDebt maturities\nLoans due in 2027."]:
                doc.new_page().insert_text((40, 60), text)
            doc.save(self.file)

    def read(self, mode, **kw):
        return pdf_worker.read(dict(mode=mode, blob=self.file, **kw))

    def test_search_and_locate_use_the_body(self):
        self.assertEqual(self.read("overview")["outline"][-1], [1, "Debt maturities", 4])
        hits = self.read("search", terms=["Debt maturities"])["hits"]
        self.assertEqual([h["page"] for h in hits], [4, 2, 1])
        self.assertEqual(hits[-1]["role"], "contents")
        located = self.read("locate", question="Debt maturities", count=1)["selection"]
        self.assertEqual([s["page"] for s in located], [4])
        self.assertEqual(self.read("locate", question="第1页 Debt maturities",
                                   count=1)["selection"][0]["page"], 1)
        self.assertEqual(pdf_worker.catalog.cache_info().misses, 1)

    def test_direct_read_is_lazy_and_offsets_are_unchanged(self):
        with patch.object(pdf_worker, "catalog", side_effect=AssertionError):
            got = self.read("page", page=4, offset=5)
        with pymupdf.open(self.file) as doc:
            original = doc[3].get_text("text", sort=True)
        self.assertEqual(got["text"], original[5:])
        self.assertEqual(got["length"], len(original))
        self.assertNotIn("heading", got)
        self.assertNotIn("table_cells", got)

    def test_malformed_outline_leaves_text_search_available(self):
        with patch.object(pymupdf.Document, "get_toc", side_effect=ValueError("invalid")):
            self.assertEqual(self.read("search", terms=["decreased"])["hits"][0]["page"], 3)


if __name__ == "__main__":
    unittest.main()
