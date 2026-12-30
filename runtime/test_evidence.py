"""Engineering regressions for classification and physical coordinates."""
import unittest
from decimal import Decimal
from types import SimpleNamespace
from unittest.mock import patch

import pymupdf
from pdf_worker import read
from research_pages import select_pages
from table_cells import amount_unit, bind_table, header_period, parse_number, report_identity


def grid(page, rows, y=100, lines=True):
    cols = len(rows[0])
    if lines:
        for i in range(len(rows)+1):
            page.draw_line((30, y+i*26), (30+cols*115, y+i*26))
        for j in range(cols+1):
            page.draw_line((30+j*115, y), (30+j*115, y+len(rows)*26))
    for i, row in enumerate(rows):
        for j, text in enumerate(row):
            page.insert_text((34+115*j, y+i*26+17), text, fontsize=10)


class PageEvidence(unittest.TestCase):
    def setUp(self):
        self.pdf = pymupdf.open()
        self.addCleanup(self.pdf.close)
        self.pdf.new_page()
        self.page = self.pdf.new_page()
        self.page.insert_text((40, 44), "Entity: Orchard Group")

    def read(self, mode="page", **kwargs):
        with patch("pdf_worker.document", return_value=self.pdf):
            return read(dict(blob="synthetic", mode=mode, page=2, **kwargs))

    def test_worker_binds_multiple_tables_and_checks_yoy(self):
        self.page.insert_text((40, 90), "Unit: USD millions")
        grid(self.page, [["Item", "FY2025", "FY2024", "YoY"],
                         ["Sales", "105", "100", "5%"], ["Cost", "(81)", "(70)", "16%"],
                         ["Margin", "12%", "10%", "20%"]])
        grid(self.page, [["Item", "FY2024", "FY2023"], ["Rate", "14%", "12%"]], 230)
        actual = self.read()
        self.assertEqual(actual['text'], self.page.get_text("text", sort=True))
        cells = actual["table_cells"]
        self.assertEqual(self.read("tables")["table_cells"], cells)
        self.assertEqual({c["table"] for c in cells}, {"T1", "T2"})
        self.assertTrue(all(c["page"] == 2 and len(c["bbox"]) == 4 for c in cells))
        change, = [c for c in cells if c["measure"] == "YoY"]
        self.assertEqual((change["row"], change["col"], change["headers"]), (2, 4, ["FY2025", "FY2024", "YoY"]))
        self.assertEqual(change["period"], {"Annual": 2025})
        self.assertEqual(cells[0]["currency"], "Usd")
        self.assertEqual(cells[0]["unit"], "BaiWanYuan")
        self.assertIn(("(81)", "-81"), [(c["raw_text"], c["value"]) for c in cells])
        self.assertNotIn("table_cells", self.read(offset=10))
        self.assertNotIn("table_cells", self.read("tables", offset=10))

    def test_layout_failure_does_not_lose_verbatim_text(self):
        self.page.insert_text((40, 70), "Read the physical page.")
        with patch.object(pymupdf.Page, "find_tables", side_effect=RuntimeError("layout")):
            result = self.read()
        self.assertEqual(result["layout_error"], "RuntimeError")
        self.assertNotIn("table_cells", result)
        self.assertNotIn("text_unavailable", result)
        self.assertIn("Read the physical page.", result["text"])

    def test_no_text_different_from_an_unlined_table(self):
        with patch("pdf_worker.document", return_value=self.pdf):
            scan = read(dict(blob="scan", mode="page", page=1))
        self.assertTrue(scan["text_unavailable"])
        self.assertEqual(select_pages("查看第2页", ["摘要", ""], 1)[0]["page"], 2)
        with patch("pdf_worker.document", return_value=self.pdf), patch("pdf_worker.index", return_value=["", ""]):
            locate = read(dict(blob="blank", mode="locate", question="读取文件", count=2))
            self.assertEqual([item["page"] for item in locate["selection"]], [1])
        self.assertNotIn("table_cells", scan)
        grid(self.page, [["Item", "2025", "2024"], ["Ratio", "14%", "9%"]], lines=False)
        page = self.read()
        self.assertNotIn("table_cells", page)
        self.assertNotIn("text_unavailable", page)
        self.assertIn("14%", page["text"])

    def test_ambiguous_headers_and_continuations_fall_back(self):
        for rows in [
            [["Name", "FY2023", "FY2024"], ["Cost", "3%", "4%"]],
            [["Item", "FY2023", "FY2023"], ["Cost", "3%", "4%"]],
            [["Item", "FY2023", "FY2024"], ["Type", "Net", "Net"], ["Value", "4%", "5%"]],
            [["Item", "FY2023", "FY2024"], ["Gap", "", "4%"]],
            [["Other", "11%", "12%"], ["Item", "4%", "3%"]],
        ]:
            with self.subTest(rows=rows):
                with pymupdf.open() as doc:
                    doc.new_page()
                    page = doc.new_page()
                    page.insert_text((40, 44), "Entity: Orchard Group")
                    grid(page, rows)
                    with patch("pdf_worker.document", return_value=doc):
                        result = read(dict(blob="grid", page=2, mode="page"))
                    self.assertNotIn("table_cells", result)
                    self.assertTrue(result["text"].strip())

    def test_merged_head_wrapped_label_and_missing_units(self):
        def bind(data, merged=False, external=False):
            rects = [(0, 0, 20, 10), (20, 0, 40, 10), (40, 0, 60, 10)]
            rows = [SimpleNamespace(cells=rects) for _ in data]
            if merged:
                rows[0].cells = [rects[0], (20, 0, 60, 10), None]
            table = SimpleNamespace(rows=rows, bbox=(0, 140, 100, 250),
                                    header=SimpleNamespace(external=external, names=["Subgroup", "Reference"]))
            return bind_table(self.page, table, data, 1, ("Orchard", (2026, False)), 2)
        a = [["项目", "2026年", "2025年"], ["指标", "20%", "15%"]]
        self.assertEqual(len(bind(a)), 2)
        relative = bind([["项目", "本报告期", "上年同期"], a[1]])
        self.assertEqual([r["report_period"] for r in relative], [{"Annual": 2026}] * 2)
        self.assertEqual([r["period"] for r in relative], [{"Annual": 2026}, {"Annual": 2025}])
        self.assertFalse(bind(a, merged=True))
        self.assertFalse(bind(a, external=True))
        for row in [["无单位", "125", "330"], ["分\n区", "1%", "2%"], ["列折行", "1\n0%", "2%"]]:
            self.assertFalse(bind([a[0], row]))
        self.assertFalse(bind([["项目", "本年\n2025", "去年"], a[1]]))

    def test_period_scale_and_sign_are_explicit(self):
        self.assertEqual(report_identity("南风公司2025年半年度报告全文"), ("南风公司", (2025, True)))
        self.assertEqual(header_period("本报告期", (2025, True)), {"Half": [2025, 1]})
        self.assertEqual(header_period("上年同期", (2025, True)), {"Half": [2024, 1]})
        self.assertIsNone(header_period("2024年", (2025, True)))
        self.assertIsNone(header_period("上年同期", None))
        self.assertEqual(header_period("第四季度", (2025, False)), {"Quarter": [2025, 4]})
        self.assertEqual(header_period("2024年第四季", None), {"Quarter": [2024, 4]})
        self.assertEqual(header_period("2024年12月31日", None), {"Date": "2024-12-31"})
        self.assertIsNone(header_period("2024-02-31", None))
        self.assertEqual(amount_unit("單位：人民幣百萬元"), ("BaiWanYuan", "Cny"))
        self.assertIsNone(amount_unit("人民币"))
        self.assertIsNone(parse_number("10 20"))
        self.assertEqual(parse_number("（8.6%）"), (Decimal("-8.6"), "Percent"))
        self.assertEqual(parse_number("−2.1个百分点"), (Decimal("-2.1"), "PercentagePoints"))
        self.assertIsNone(report_identity("Entity: Alpha\nIssuer: Bravo"))


if __name__ == "__main__":
    unittest.main()
