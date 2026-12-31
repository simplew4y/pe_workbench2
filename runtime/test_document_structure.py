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


if __name__ == "__main__":
    unittest.main()
