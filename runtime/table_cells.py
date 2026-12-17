"""Bind only explicit columns in rectangular, single-header financial tables.

The full page remains the source of truth. A missing/ambiguous cell is deliberately
absent from this index, never inferred from the closest year or adjacent text.
"""
from decimal import Decimal
from datetime import date
import re

MONEY = {"元": "Yuan", "千元": "QianYuan", "万元": "WanYuan",
         "百万元": "BaiWanYuan", "亿元": "YiYuan", "万亿元": "WanYiYuan"}
RATE = {"%": "Percent", "％": "Percent", "个百分点": "PercentagePoints"}
QUARTERS = {"第" + label + "季度": i for i, label in enumerate("一二三四", 1)}
NUMBER = re.compile(r"([+−－-]?(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?)(%|％|个百分点)?")
YOY = {"同比增减", "同比增长", "本年比上年增减", "本期比上年同期增减", "yoy"}


def compact(value):
    return "".join(value.split())


def report_identity(text):
    """Require the issuer on the page. Do not use a user-supplied filename."""
    names = set()
    years = set()
    for line in text.strip().splitlines()[:6]:
        title = compact(line).replace("報", "报")
        match = re.fullmatch(r"(.{2,64}公司)(20\d\d)年(半年度|年?度)报告(?:全文)?", title)
        if match:
            names.add(match[1])
            years.add((int(match[2]), match[3] == "半年度"))
        named = re.fullmatch(r"(?:主体|主體|公司名称|公司名稱|Issuer|Entity)\s*[：:]\s*(.{2,90})",
                             line.strip(), flags=re.I)
        if named:
            names.add(named[1].strip())
    if len(names) == 1 and len(years) <= 1:
        return names.pop(), next(iter(years), None)
    return None


def header_period(header, report):
    s = compact(header).upper()
    at = re.fullmatch(r"(20\d{2})[年-](\d{1,2})[月-](\d{1,2})日?", s)
    if at:
        try:
            return {"Date": date(*map(int, at.groups())).isoformat()}
        except ValueError:
            return None
    absolute = re.fullmatch(r"(?:FY)?((?:19|20|21)\d{2})(?:年度?|全年)?(Q[1-4]|H[12]|上半年|下半年|半年度|第[一二三四]季度?)?", s)
    if absolute:
        year, suffix = int(absolute[1]), absolute[2]
        if not suffix:
            if report and report[1]:
                return None
            return {"Annual": year}
        if suffix.endswith("季"):
            suffix += "度"
        if suffix in QUARTERS or suffix.startswith("Q"):
            return {"Quarter": [year, QUARTERS[suffix] if suffix in QUARTERS else int(suffix[-1])]}
        if suffix in ("上半年", "H1", "半年度", "下半年", "H2"):
            return {"Half": [year, 1 if suffix in ("上半年", "H1", "半年度") else 2]}
    if report:
        year, half = report
        if s in ("本报告期", "上年同期"):
            y = year - int(s == "上年同期")
            return {"Half": [y, 1]} if half else {"Annual": y}
        if not half and s in QUARTERS:
            return {"Quarter": [year, QUARTERS[s]]}
    return None


def amount_unit(label):
    # Only literal declarations. Never read "元" out of an arbitrary sentence.
    s = compact(label).translate(str.maketrans("單萬幣圓", "单万币元"))
    english = re.fullmatch(r"(?:Units?:)?(RMB|CNY|HKD|USD)(millions?|thousands?)", s, re.I)
    if english:
        return ("BaiWanYuan" if english[2].lower().startswith("m") else "QianYuan",
                {"HKD": "Hkd", "USD": "Usd"}.get(english[1].upper(), "Cny"))
    match = re.fullmatch(r"(?:单位[：:]?|[（(])?(人民币|港币|港元|美元|RMB|CNY)?(万亿元|亿元|百万元|万元|千元|元)?[)）]?", s)
    if not match or not (match[2] or match[1] in ("美元", "港元")):
        return None
    currency = {"港币": "Hkd", "港元": "Hkd", "美元": "Usd", None: "Unknown"}.get(match[1], "Cny")
    return MONEY[match[2] or "元"], currency


def parse_number(raw):
    s = raw.strip()
    if any(x.isspace() for x in s):
        return None
    negative = s.startswith(("(", "（")) and s.endswith((")", "）"))
    match = NUMBER.fullmatch(s[1:-1] if negative else s)
    if not match:
        return None
    num = match[1].replace(",", "").replace("−", "-").replace("－", "-")
    if len(num) > 26 or negative and num.startswith(("-", "+")):
        return None
    return Decimal(num) * (-1 if negative else 1), RATE.get(match[2])


def extracted(row, rects):
    return [(value.strip(), box) for value, box in zip(row, rects, strict=True)
            if value and value.strip() and box]


def aligned(cell, header):
    # PyMuPDF may split a narrow blank gutter before a numeric column.
    # A single cell must still cover exactly one header centre and vice versa.
    return cell[0] < (header[0] + header[2])/2 < cell[2] and header[0] < (cell[0] + cell[2])/2 < header[2]


def year_pair(a, b):
    if "Annual" in a and "Annual" in b:
        return a["Annual"] == b["Annual"] + 1
    for key in ("Half", "Quarter"):
        if key in a and key in b:
            return a[key][0] == b[key][0] + 1 and a[key][1] == b[key][1]
    return False


def bind_table(page, table, rows, ordinal, identity, page_number):
    if len(rows) < 2 or not identity:
        return []
    if table.header.external:
        # A one-line unit declaration may be classified as an extra title.
        external = [name for name in table.header.names if name and name.strip()]
        if len(external) != 1 or not amount_unit(external[0]):
            return []
    entity, report = identity
    if len(rows) != len(table.rows) or any(len(data) != len(geo.cells) for data, geo in zip(rows, table.rows)):
        return []
    body = [extracted(r, geo.cells) for r, geo in zip(rows, table.rows)]
    if not body:
        return []
    heads = body[0]
    if any("\n" in h for h, _ in heads):
        return []
    # The row-label column can have a blank or explicitly named header.
    if heads and compact(heads[0][0]).casefold() in ("项目", "指标", "科目", "項目", "指標", "item", "metric"):
        heads = heads[1:]
    headers = [h for h, _ in heads]
    periods = [header_period(h, report) for h in headers]
    if not periods or not periods[0]:
        return []
    known = [p for p in periods if p]
    if (any(p in known[:i] for i, p in enumerate(known))
            or sum(compact(h).casefold() in YOY for h in headers) > 1):
        return []
    # Restrict the schema to periods, a change column and an optional explanation.
    if any(not p and compact(h).casefold() not in YOY | {"变动原因", "原因"} for p, h in zip(periods, headers)):
        return []
    top = table.bbox[1]
    prior = page.get_text("text", sort=True, clip=(0, max(0, top-36), page.rect.width, top))
    declarations = {amount_unit(line) for line in prior.splitlines() if compact(line).casefold().startswith(("单位", "單位", "unit"))}
    common = next(iter(declarations)) if len(declarations) == 1 else None
    output = []
    for index, cells in enumerate(body[1:], 2):
        if not cells:
            continue
        if len(cells) == 1:
            # A repeated header, a section or an orphan line breaks this block.
            break
        label, first = cells[0]
        if "\n" in label or first[2] > heads[0][1][0] + 1 or parse_number(label):
            continue
        if index < len(body) and len(body[index]) == 1 and body[index][0][1][0] < heads[0][1][0]:
            continue
        if any("\n" in v for v, _ in cells[1:]):
            continue
        data = {}
        for value, box in cells[1:]:
            at = [i for i, (_, header) in enumerate(heads) if aligned(box, header)]
            if len(at) != 1 or at[0] in data:
                data.clear()
                break
            data[at[0]] = (value, box)
        if not data or any(i not in data for i, p in enumerate(periods) if p):
            continue
        amounts = {i: parse_number(value) for i, (value, _) in data.items()}
        if any(amounts[i] is None for i, p in enumerate(periods) if p):
            # A second header is not a data row. Do not borrow the first row's axes.
            if index == 2 and all(amount is None for amount in amounts.values()):
                return []
            continue
        if len({amounts[i][1] for i, p in enumerate(periods) if p}) != 1:
            continue
        suffix = re.search(r"[（(]([^()（）]+)[)）]$", label)
        declared = amount_unit(suffix[1]) if suffix else None
        metric = label[:suffix.start()].strip() if declared else label
        if not metric:
            continue
        if declared and common and "Unknown" not in (declared[1], common[1]) and declared[1] != common[1]:
            continue
        for i, (raw, box) in data.items():
            if amounts[i] is None:
                continue
            number, unit = amounts[i]
            period = periods[i]
            currency = "Unknown"
            kind = "Ratio" if unit == "Percent" else "Points"
            axes = [headers[i]]
            if not period:
                if (compact(headers[i]).casefold() not in YOY or unit != "Percent" or i < 2
                        or not periods[1] or not year_pair(periods[0], periods[1])):
                    continue
                (now, u), (old, v) = amounts[0], amounts[1]
                if u or v or old <= 0 or not (declared or common):
                    continue
                calculated = (now-old)*100/old
                if abs(calculated-number) > Decimal('0.5').scaleb(number.as_tuple().exponent):
                    continue
                period, kind = periods[0], "YoY"
                axes = [headers[0], headers[1], headers[i]]
            elif not unit:
                if (suffix and not declared) or not (declared or common):
                    continue
                unit, currency = declared or common
                if currency == "Unknown" and common:
                    currency = common[1]
                kind = "Amount"
            output.append(dict(entity=entity, page=page_number, table=f"T{ordinal}",
                               row=index, col=i+2, row_label=label, headers=axes,
                               bbox=[round(v*10) for v in box], raw_text=raw,
                               metric=metric, period=period, measure=kind,
                               value=str(number), unit=unit, currency=currency))
            if report and compact(axes[0]) in ("本报告期", "上年同期", *QUARTERS):
                year, half = report
                output[-1]["report_period"] = {"Half": [year, 1]} if half else {"Annual": year}
    return output
