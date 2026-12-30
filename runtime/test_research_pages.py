"""Local, synthetic tests for document ranking. No model or issuer data."""
import unittest
from research_pages import period_cues, period_weight, select_pages

class Ranking(unittest.TestCase):
    def pages(self,q,docs,n=1):
        return [m['page'] for m in select_pages(q,docs,n)]

    def test_annual_reconciliation(self):
        labels = "非国际财务报告准则已报告股份酬金调整经营盈利1,200"
        quarterly = "截至九月三十日止三个月"+labels
        annual = "截至十二月三十一日止年度"+labels
        blank = [""]*14
        for docs,expected in [([quarterly,annual],2),([annual,quarterly],1)]:
            self.assertEqual(self.pages("2021年非ifrs利润与股权激励", docs+blank),[expected])

    def test_explicit_page_precedes_keyword_and_blank_pages_are_not_read(self):
        docs = ["营业收入营业成本毛利率", "   ", "摘要", "其他"]
        self.assertEqual(self.pages("请查第4页的毛利率",docs),[4])
        self.assertEqual(self.pages("分析营收",["",""]),[])

    def test_original_denomination_and_product_tables(self):
        docs = ["风险提示 经营情况 业绩回顾 收入构成"]*16 + ["每10股派息5元，利润分配预案", "按品牌收入 20% 30% 40% 10%"]
        matched = self.pages("品牌依赖风险和分红",docs,3)
        self.assertTrue({17,18}.issubset(set(matched)))

    def test_short_quarter_labels_and_mixed_pages(self):
        annual = "截至十二月三十一日止年度收入同比增长9%存款期限三个月"
        for cue in ("第四季", "第3季度", "q4", "4q2023", "止三个月"):
            quarterly = "2024年年报管理层讨论" + cue + "收入同比增长15%"
            self.assertLess(period_weight("2024年年报", quarterly), 1)
            self.assertEqual(period_weight("第4季收入", quarterly), 1)
            self.assertEqual(self.pages("2024年年报收入", [quarterly,annual]+[""]*13), [2])
            self.assertEqual(period_weight("2024年年报", quarterly+annual), 1)
        self.assertGreater(period_weight("年报", annual), 1)
        self.assertEqual(period_cues("止年度"+annual+"第四季第四季"), ["止年度","第四季"])

    def test_annual_cash_and_margin_statements_beat_quarterly_discussion(self):
        docs = ["年报第四季收入增长20%毛利率自由现金流资本开支经营活动所得",
                "综合现金流量表截至十二月三十一日止年度经营活动所得现金1,250",
                "止年度按分部划分的毛利率20%10%25%26%30%"] + [""]*14
        self.assertEqual(set(self.pages("按年报评估价值驱动与经营改善", docs,2)),{2,3})
        self.assertEqual(self.pages("按年报查第1页经营改善", docs),[1])

    def test_management_letter_requires_a_matching_subject(self):
        pages = ["董事长致辞"] + [""] * 15 + ["收入构成 分产品收入"]
        self.assertEqual(self.pages("请核对股东信中的表述", pages), [1])
        self.assertEqual(self.pages("企业的投资框架", pages, 2), [17])

    def test_ranking_does_not_depend_on_issuer_or_position(self):
        for issuer in ["远方航运", "北山实业"]:
            current = issuer + " 截至六月三十日止年度 按业务列示毛利率 31% 27%"
            other = issuer + " 第二季 按业务列示毛利率 32% 22%"
            for position in [0, 8, 16]:
                pages = [other] * 17
                pages[position] = current
                self.assertEqual(self.pages("核对年报分部毛利率", pages), [position + 1])

    def test_diversity(self):
        docs = ["收入构成营业收入销售成本"]*14 + ["客户逾期应收账款账龄"]
        selected = self.pages("比较营业收入与应收回款",docs,3)
        self.assertEqual(len(set(selected)),3)
        self.assertIn(15,selected)

if __name__ == '__main__':
    unittest.main()
