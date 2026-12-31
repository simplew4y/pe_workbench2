"""Pick physical PDF pages for an initial read. Never treat a ranking as evidence."""
import math
import re
from collections import Counter

# Each group represents one information need. Giving a new group priority
# prevents common headings (e.g. revenue) crowding out a single disclosure.
TOPICS = [
    ("营收|收入|规模", "营业收入|主营业务收入|收入分|总收入|revenue"),
    ("业务|产品|分部|竞争|可比", "分产品|分业务|按产品|业务分部|业务回顾|分部资料|经营分部|分部报告|segments"),
    ("盈利|毛利|成本|回报", "毛利率|营业成本|销售成本|分产品|gross margin"),
    ("净利|利润|盈利|现金转化", "归母净利润|股东应占|公司拥有人应占|归属于|经营盈利|净利润"),
    ("现金|回款|收现|资金", "经营活动产生的现金流量净额|经营活动所得|经营现金流|自由现金流|经营活动现金"),
    ("回款|应收|信用", "应收账款|应收款项|合同资产|账龄|逾期|receivables"),
    ("资本|现金转化|投资强度", "购建固定资产|资本开支|资本性支出|资本支出|capex"),
    ("库存|存货|周转", "存货周转|库存周转|存货跌价|存货|inventories"),
    ("分红|派息|股息|回购", "每10股|每股股息|利润分配预案|现金分红|购回股份|股息"),
    ("财务|债务|杠杆|偿债", "资产负债率|短期借款|一年内到期|长期借款|有息负债|借贷"),
    ("复购|留存|会员|流失", "复购率|复购|留存率|续约率|净留存|retention|repurchase rate"),
    ("海外|出海|区域|地区", "海外|境外|国际市场|按地区|分地区|overseas"),
    ("渠道|销售模式|定价", "直销|经销|批发|渠道|销售模式"),
    ("研发|技术|制程", "研发投入|研究及开发|研发费用|分产品|制程|工艺|技术进展|research and development"),
    ("非国际|ifrs|股权激励|股份报酬|股权支付", "非国际财务报告|股份酬金|股份支付|调节表|非公认会计|share-based"),
    ("股权结构|持股|控制权|股东", "持股比例|控股股东|实际控制人|表决权"),
    ("竞争|市占|产能|出货", "市占率|市场份额|装机|产销量|销量|产能利用率"),
    ("年报|财报|框架|业绩", "主要会计数据|财务摘要|财务概要|业绩摘要|主要财务数据|业绩回顾|财务回顾|财务表现"),
    ("致辞|致股东|股东信|董事长|主席报告|管理层观点", "主席报告|董事长致辞|致股东|致投资者|董事长报告|chairman’sstatement"),
    ("投资框架|投资研究|价值驱动|商业模式", "收入占|收入按|业务收入|收入构成|分部收入|分产品|分部毛利|按业务|收入分析|分部业绩"),
    ("产品|驱动|盈利|价值|竞争", "分部利润|毛利率|收入增长|毛利增加|同比增长|分行业"),
    ("经营改善|现金|价值驱动", "经营活动产生的现金|经营活动所产生的现金|经营活动所得|自由现金流|资本开支|经营活动现金流"),
    ("品牌|ip|矩阵|爆款|集中度|依赖", "按品牌|按ip|艺术家ip|授权ip|ip收入|品牌收入|自有品牌|proprietaryproducts|licensedip"),
    ("复购|客户|集中|依赖|产品", "收入占比|前五大|收入比例|占总收入|产品组合|收入构成|按产品"),
    ("非国际|ifrs|股份支付|股权激励", "股份酬金|股份报酬|股权激励|股份支付|股份薪酬|以股份为基础|share-based|非国际财务报告准则调整"),
    ("可比|分部|竞争|对比", "分部资料|分部信息|报告分部|经营分部|分部报告|分部收入|对外交易收入|外部客户|分产品|分业务"),
    ("关联|交易|公告|公开核验", "关联交易|关联方|交易类别|关联人|特别提示|交易金额"),
    ("应收|回款|现金转化", "应收账款|应收票据|合同资产|信用减值损失|资产构成"),
    ("关联|交易|公告|可核验", "关联交易|预计金额|实际发生|交易对方|协议主要|预计额度|实际交易"),
    ("风险|限制|监管|管制", "重大风险|风险因素|风险提示|管制|restrictions|controls|effective date"),
]

def _features(query, pages):
    # Match novel Chinese product names, business segments and acronyms, without
    # a tokenizer or an external vector index. Drop ubiquitous boilerplate.
    query = re.sub(r"年报|年度报告|假设|投资框架|投资研究|核心|驱动|建议|建立|投资|风险|关键|事实|条件|披露|公告|判断|依据|官方|链接|支持|反驳|提供|列出|数据|估计|判断|假设|原始|不要|不使用|分别|检验|指标|说明|结论|公司|持有|证据|未知|限制|区分|截至|期间|推断|来源|不为|没有|重点|[^a-z0-9\u3400-\u9fff]|[及和与的为以按从而但]", " ", query)
    grams = set(re.findall(r"[a-z][a-z0-9.-]{1,22}", query))
    for part in re.findall(r"[\u3400-\u9fff]{2,}", query):
        for size in (2, 3, 4, 5):
            grams.update(part[i:i+size] for i in range(len(part)-size+1))
    hits = {g: sum(g in p for p in pages) for g in grams}
    for g in sorted(grams, key=lambda x: (-len(x), x)):
        if not hits[g] or hits[g] > max(2, len(pages)*.55):
            continue
        if any(g in h and hits[h] >= hits[g]*.65 for h in grams if len(h) > len(g)):
            continue
        yield g, min(3.8, math.log1p(len(pages)/hits[g])) * min(1.65, len(g)/2.5)

# A report header is not the period of every table on the page. In
# particular a deposit "with a term of three months" is not a Q4 heading.
ANNUAL = re.compile(r"止年度|全年(?:业绩|收入|盈利|利润|毛利|现金流)|本年比上年|主要会计数据和财务指标|yearended|twelvemonthsended")
INTERIM = re.compile(r"第[一二三四1234]季(?:度)?|[一二三四1234]季度|[一二三]季报|[上下]半年|止[三六九369]个月|(?:three|six|nine)monthsended|quarterended|q[1-4](?!\d)|[1-4]q(?:\d{2,4})?(?![a-z])")
ANNUAL_QUERY = re.compile(r"年报|年度|全年|20\d\d年|annual")

def period_cues(text):
    """Only literal timing cues from the read chunk. Never label a whole page."""
    return list(dict.fromkeys(m.group() for kind in (ANNUAL, INTERIM)
                             for m in kind.finditer(text)))[:8]

def period_weight(query, text):
    """Differentiate annual and interim rows even when all carry a report header."""
    if INTERIM.search(query) or re.search("季度|季报|中期|半年|个月|interim|quarter", query):
        return 1
    if not ANNUAL_QUERY.search(query):
        return 1
    annual = ANNUAL.search(text)
    interim = INTERIM.search(text) or re.search("分季度|季度业绩|季度报告", text)
    if annual and not interim:
        return 1.23
    if interim and not annual:
        return .5
    return 1

def select_pages(query, pages, limit, nav=None):
    """Return a short, diverse queue. The caller must still read these pages."""
    limit = min(10, max(1, int(limit)))
    query = query[:600]
    explicit = [int(a or b) for a, b in re.findall(
        r"(?:物理页|p\.?|页码)(\d{1,5})|第(\d{1,5})页",query)]
    topics = [terms.replace(" ", "").split("|") for trigger, terms in TOPICS if re.search(trigger,query)]
    if not topics:
        topics = [["经营情况","业务回顾","主要会计数据","业绩摘要","财务摘要","financialhighlights"]]
    grams = sorted(_features(query, pages), key=lambda g: -g[1])[:36]
    candidates = {}
    row_lines = {}
    # Early sections of long filings typically discuss operations, whereas
    # the notes are useful for reconciliations and transaction details.
    broad = re.search("框架|概述|概括|总结|驱动|业务|经营情况",query)
    annual = ANNUAL_QUERY.search(query) and not (INTERIM.search(query) or re.search("季度|中期|半年",query))
    for page, text in enumerate(pages, 1):
        if not text.strip() and page not in explicit:
            continue
        matches = {}
        for i, terms in enumerate(topics):
            found = [t for t in terms if t in text]
            if found:
                matches[i] = (max(found,key=len), 5.5+min(3,len(found))+.8*min(4,sum(text.count(t) for t in found)))
        for term,w in grams:
            if term in text:
                matches[term] = (term,w*(1+.20*min(3,text.count(term)-1)))
        if page==1 and len(pages)<=12:
            matches["cover"]=("首页",20.)
        if page==2 and len(pages)<=6 and re.search("交易|公告|原文|核验",query):
            matches["details"]=("事项明细",7.)
        # A user naming the whole section should land on the actual heading.
        # Bookmarks, page labels and cross-references alone are insufficient.
        if nav:
            for h in nav.headings.get(page, ()):
                title = re.sub(r"^\d+[、.]", "", h.norm)
                if len(title) >= 4 and (title in query or (len(query) >= 4 and query in title)):
                    matches[("heading", title)] = (h.norm, 55.)
        hint = nav.row_hint(page, query) if nav else None
        if hint:
            factor, _, term, line = hint
            matches[("row", term)] = (term, 10.)
            row_lines[page] = line
        if not matches and page not in explicit:
            continue
        weight = .48 if "目录" in text[:100] or text.count("....")>8 else 1
        if re.search(r"\d[\d,.]{1,}%|\d{1,3},\d{3}",text):
            weight *= 1.28
        if re.search(r"单位[:：]|人民币百万元|人民币千元|分产品|收入占比|经营情况讨论|管理层讨论",text):
            weight *= 1.13
        if broad and page <= max(20, len(pages)*.24):
            weight *= 1.35
        weight *= period_weight(query,text)
        if hint:
            weight *= factor
        if re.search("品牌|矩阵|爆款|ip|依赖",query) and re.search("按品牌|按ip|艺术家ip|品牌收入|ip收入|授权ip|licensedip",text) and text.count("%")>=4:
            matches["brand_breakdown"]=("收入",13.)
        if re.search("分红|派息|股息|股利",query) and re.search(r"每(?:10|十)股派|每股派息",text):
            matches["dividend_basis"]=("每10股",14.)
            if re.search("利润分配预案|分配的预案|拟向|拟派发",text):
                matches["dividend_proposal"]=("利润分配预案",8.)
        if annual and ANNUAL.search(text):
            # Prefer relevant full-year tables to passing mentions. Use one
            # bonus per type of evidence so a single table cannot dominate.
            table_bonus = 12.
            if re.search("现金|经营改善|价值驱动|资本开支", query) and re.search(
                "(?:综合|合并)现金流量表(?!附注)", text[:70]
            ) and "经营活动" in text:
                matches["annual_cash"] = ("经营活动", table_bonus)
            profit = re.search("归属于上市公司股东|归母净利润|股东应占利润|公司拥有人应占盈利", text)
            if profit and re.search("现金转化|归母|净利润", query) and re.search(
                "经营活动产生的现金流|经营活动所得现金|经营现金流", text
            ):
                matches["cash_and_earnings"] = (profit.group(), table_bonus)
            if (broad or re.search("分部|毛利", query)) and "毛利率" in text and re.search(
                "按分部|分业务|分产品|分行业|按业务|按产品", text
            ) and text.count("%") >= 2:
                matches["annual_margins"] = ("毛利率", table_bonus)
        if re.search("价值驱动|资本开支|现金流|经营改善",query) and "自由现金流" in text:
            matches["fcf"]=("自由现金流",8.)
        if re.search("研发|制程|技术|同行|同业",query) and re.search("研发投入|研发费用",text) and re.search("分产品|营业成本|主营业务|营业收入",text):
            matches["research_spend"]=("研发投入",10.)
        if re.search("对比|比较|分部|可比|业务边界",query) and re.search("报告分部|经营分部|经营性分部|分部信息|业务分部|operatingsegments",text):
            weight *= 2.1
            if re.search("划分|分别如下|分部包括|划分为|识别|组成",text):
                matches["segment_definition"]=("经营分部",11.)
        if re.search("交易|公告|公开核验",query) and "关联交易" in text and re.search("实际发生|预计额度|交易金额|预计上限",text) and re.search(r"\d[,，]\d{3}",text):
            weight *= 1.5
        if re.search("利润|ifrs|调整|股权激励",query) and "非国际财务" in text and ("股份" in text or "调节" in text):
            weight *= 1.8
            if "已报告" in text and "调整" in text:
                matches["reconciliation"]=("已报告",12.)
        if nav and page in nav.contents and not re.search(r"目录|索引|contents|index", query):
            weight *= .07
        candidates[page] = (matches,weight)
    seen = Counter()
    selected = []
    while candidates and len(selected)<limit:
        def score(p):
            matches, weight = candidates[p]
            return (p in explicit, weight*sum(w/(1+seen[k]*1.65) for k,(_,w) in matches.items()),-p)
        best = max(candidates,key=score)
        matches,_ = candidates.pop(best)
        seen.update(matches.keys())
        cues = [t for t,_ in sorted(matches.values(),key=lambda x:-x[1])]
        item = {"page":best,"terms":list(dict.fromkeys(cues))[:8]}
        if best in row_lines:
            item["focus"] = [row_lines[best]]
        selected.append(item)
    if not selected and any(pages):
        selected=[{"page":next(i for i,p in enumerate(pages,1) if p),"terms":[]}]
    return selected
