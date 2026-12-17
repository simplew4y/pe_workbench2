import unittest
from unittest.mock import Mock, patch
from pdf_worker import read, wrapped_rows


class Geometry(unittest.TestCase):
    def test_failed_geometry_preserves_text_and_reports_error(self):
        text = "蓝色车厢\n易耗部件 1250 987 21.04%"
        page = Mock()
        page.get_text.return_value = text
        page.get_links.return_value = []
        page.find_tables.side_effect = RuntimeError("bad paths")
        with patch("pdf_worker.document", return_value=[page]):
            result = read({"blob": "example", "mode": "page"})
        self.assertEqual(result["text"], text)
        self.assertEqual(result["layout_error"], "RuntimeError")
        self.assertNotIn("wrapped_rows", result)

    def test_wrap_at_the_number_line_or_between_lines(self):
        cost = ["1,250", "1,000", "20.00%", "0.00%", "1.25%", "−2.90%"]
        first = ["欧洲（含\n北欧地\n区）", None] + cost
        second = ["城际运输\n客运服务"] + cost
        line = '  '.join(cost)
        text = f"分区域\n欧洲（含\n北欧地 {line}\n区）\n城际运输\n{line}\n客运服务"
        self.assertEqual(wrapped_rows(text, [[first, second]]), [[1, 2, 4, True], [4, 5, 7, False]])

    def test_preserve_uncertain_layout(self):
        table = [["工业设\n备服务", "600", "450", "25%"]]
        line = "工业设\n备服务 600 450 25%"
        self.assertEqual(wrapped_rows(line, [table]), [[0, 1, 2, True]])
        for text in [
            line+"\n"+line, line.replace("600", "601"), line.replace("备服务", "备租赁"),
            "备服务 600 450 25%", "工业设\n分行业\n备服务 600 450 25%",
            "工业设\n备服务 600 450 25% 26%", "工业设\n注：合并\n备服务 600 450 25%",
        ]:
            self.assertEqual(wrapped_rows(text, [table]), [], text)
        self.assertEqual(wrapped_rows(line, [table, table]), [])

    def test_multiple_column_widths_and_unfamiliar_labels(self):
        for index in range(2, 14):
            amounts = [str(709 * (amount+1)) for amount in range(index)]
            line = "  ".join(amounts)
            for label in ["港口设备", "第三方仓储（含冷链）", "软件许可与维护"]:
                for cut in range(1, len(label)):
                    before, after = label[:cut], label[cut:]
                    rows = [[before + "\n" + after] + amounts]
                    self.assertEqual(wrapped_rows(before+"\n"+after+" "+line, [rows]), [[0,1,2,True]])
                    self.assertEqual(wrapped_rows(before+" "+line+"\n"+after, [rows]), [[0,0,2,True]])
                    self.assertEqual(wrapped_rows(before+"\n"+line+"\n"+after, [rows]), [[0,1,3,False]])


if __name__ == "__main__":
    unittest.main()
