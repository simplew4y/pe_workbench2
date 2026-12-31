import unittest
from document_structure import Navigation


def norm(s):
    return "".join(s.lower().split())


class NavigationTests(unittest.TestCase):
    def test_printed_pages_are_not_destinations(self):
        nav = Navigation([
            "Contents\nPart I .... 1\nItem 2. Costs .... 3",
            "Part I\nDiscussion", "See Item 2. Costs below.",
            "Table of Contents\nItem 2. Costs\nDetails",
        ], [], norm)
        self.assertEqual(nav.contents, {1})
        self.assertEqual(nav.outline(), [[1, "Part I", 2], [2, "Item 2. Costs", 4]])
        self.assertIsNone(nav.match(3, ["costs"]))
        self.assertEqual(nav.match(4, ["costs"]).line, 1)

    def test_bookmark_requires_matching_physical_line(self):
        nav = Navigation(["资产负债", "风险提示", "风险提示"], [
            [1, "风险提示", 1], [2, "风险提示", 3], [3, "总计", -1]], norm)
        self.assertEqual(nav.outline(), [[1, "风险提示", 3]])

    def test_repeated_body_title_is_ambiguous(self):
        nav = Navigation(["目录\n概览……2\n附录……9", "概览", "概览"], [], norm)
        self.assertEqual(nav.outline(), [])

    def test_body_below_contents_is_kept(self):
        nav = Navigation(["目录\n业务回顾……1\n附注……4\n业务回顾\n相关正文", "附注"], [], norm)
        self.assertNotIn(1, nav.contents)
        self.assertEqual(nav.match(1, ["业务回顾"]).line, 3)

    def test_financial_table_and_running_headers(self):
        nav = Navigation(["Table of Contents\n3、合并利润表\n营业收入     1,000",
                          "Table of Contents\n母公司现金流量表\n经营活动", ""], [], norm)
        self.assertFalse(nav.contents)
        self.assertEqual([r[2] for r in nav.outline()], [1, 2])
        self.assertIsNone(nav.match(2, ["合并"]))

    def test_one_ocr_error_is_confined_between_known_neighbours(self):
        nav = Navigation(["目录\n行业分析……2\n市场价格波动情况……3\n审计报告……5",
                          "市场价格波功情况", "行业分析", "市场价格波功情况", "审计报告"], [], norm)
        self.assertEqual(nav.headings[4][0].source, "fuzzy")
        self.assertEqual(nav.headings[4][0].title, "市场价格波功情况")
        self.assertNotIn(2, nav.headings)

    def test_repeated_titles_can_be_disambiguated_by_order(self):
        nav = Navigation(["Index\nOpening .... 2\nOverview .... 3\nClosing .... 4",
                          "Opening", "Overview", "Closing", "Overview"], [], norm)
        self.assertEqual(nav.headings[3][0].source, "window")
        self.assertNotIn(5, nav.headings)

    def test_nearby_periods_and_ambiguous_edits_are_rejected(self):
        for choices in ["2023年经营成果与管理层分析",
                        "2024年经营成果与管里层分析\n2024年经营成果与管里层分析"]:
            nav = Navigation(["目录\n开篇……2\n2024年经营成果与管理层分析……3\n总结……5",
                              "开篇", choices, "总结"], [], norm)
            self.assertNotIn(3, nav.headings)

    def test_amount_rows_respect_scope_and_page_boundary(self):
        nav = Navigation(["合并利润表", "营业成本    10.5    9.6\n母公司利润表\n营业成本   15   14",
                          "营业成本    12    9"], [], norm)
        self.assertEqual(nav.row_hint(2, "合并营业成本")[-1], 0)
        self.assertEqual(nav.row_hint(2, "母公司营业成本")[-1], 2)
        self.assertIsNone(nav.row_hint(3, "合并营业成本"))
        self.assertIsNone(nav.row_hint(2, "合并营业收入"))

    def test_amount_rows_are_not_bookmark_evidence(self):
        nav = Navigation(["合并利润表", "其他事项", "营业成本    99    12"],
                         [[1, "其他事项", 2]], norm)
        self.assertIsNone(nav.row_hint(3, "合并营业成本"))
        self.assertIsNone(nav.match(3, ["营业成本"]))

    def test_budget_exhaustion_does_not_certify_a_partial_match(self):
        from unittest.mock import patch
        with patch("document_structure._MAX_LINES", 4):
            nav = Navigation(["目录\n经营分析……2\n管理报告……3", "经营分析", "经营分析"], [], norm)
        self.assertEqual(nav.outline(), [])

    def test_row_selection_keeps_explicit_pages_and_line_numbers(self):
        from research_pages import select_pages
        lines = ["合并资产负债表\n存货   300    200", "母公司资产负债表\n存货   200    100"]
        nav = Navigation(lines, [], norm)
        pages = [norm(x) for x in lines]
        parent = select_pages("母公司存货是多少", pages, 1, nav)[0]
        self.assertEqual((parent["page"], parent["focus"]), (2, [1]))
        first = select_pages("第1页的母公司存货是多少", pages, 1, nav)[0]
        self.assertEqual(first["page"], 1)


if __name__ == "__main__":
    unittest.main()
