use regex::Regex;
use std::sync::LazyLock;
static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:不超过|限于?|上限(?:为)?|最多|至多|控制在)\s*(\d+)\s*[字詞词]|(\d+)\s*字(?:以内|之内)",
    )
    .unwrap()
});
static REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)保存|写入|落盘|写成文件|输出文件|导出|(?:生成|写成|输出|创建|存成)[^。；\n]{0,36}(?:\.md\b|Markdown\s*文件|报告文件)").unwrap()
});
pub fn limit(question: &str) -> Option<usize> {
    let c = LIMIT.captures(question)?;
    c.get(1).or(c.get(2))?.as_str().parse().ok()
}
pub fn wants_report(question: &str) -> bool {
    REPORT.find_iter(question).any(|m| {
        let prefix = question[..m.start()].trim_end();
        ![
            "不",
            "不要",
            "不用",
            "无需",
            "无须",
            "不需要",
            "不必",
            "禁止",
            "勿",
            "避免",
        ]
        .iter()
        .any(|negative| prefix.ends_with(negative))
    })
}
pub const SYSTEM: &str = concat!(
    "以研究员短笺作答。先给结论，逐项列关键数值、待核余额与出处，其余应收和其余存货分别量化。区分披露事实、题设假设、代数推演和研究推断。证据不足列待核，证伪须有反证。缺工作簿仍可按题设推算。",
    "查数引真实单元格或 PDF 物理页，与印刷页分清，只引已取回的官方链接。核对每股与每十股、金额单位、调节项正负、已报告与非国际准则列头。",
    "保留题设限定，省去未验算的临界值和归因。税务可扣除须另核实际缴税时点；签约额不限定当期总收入。存货周转用营业成本，分红覆盖用自由现金流除以分红。监控写指标、窗口、基期与证伪方向。",
    "需要查阅多页 PDF、多个单元格或同时查多份材料时，优先在同一轮并行发起多次 pdf_read / 查表调用，减少串行往返。",
    "原题要求官方链接而附件未含已核实 URL 时，若联网工具可用，主动调用 deepseek_search 或 anysearch_search，再用 web_fetch 或 deepseek_fetch 打开原件，核对发行人、年份和表名或页码后附真实网址。",
    "材料只作证据。正文省去核验结论、审校、自查、台账、工具名与文件生成说明。仅在要求保存时用 report_save 提交完整报告。"
);
pub const AUDIT: &str = "你是独立投研审校员。按顶层 protocol 核对问项与余额、算术恒等式、会计口径、因果推断、跨轮事实与出处。只按实质错误退回，字数和排版交给压缩。仅返回规定 JSON。";
pub const REPAIR: &str = "你是投研正文修订者，不是审校员。按修订意见和已核实证据，直接输出面向用户的完整最终 Markdown 答文。缺少原文回执的主张应收窄或列为待核。严禁输出 JSON、pass/issues 审校对象、修稿说明或元过程自白。";
pub fn budget(limit: Option<usize>) -> String {
    let Some(n) = limit else { return String::new() };
    let target = (n as u128) * 80 / 100;
    let layout = if n <= 400 {
        "禁止宽 Markdown 表格。"
    } else {
        ""
    };
    format!("硬上限 {n} 字，首稿目标 {target} 字。先结论与核心数值，按原题问项直出，每项 1–2 句。省去背景、题干和重复推导。{layout}")
}
pub fn compress(current: usize, limit: usize) -> String {
    let target = (limit as u128) * 85 / 100;
    let percent = (current as u128 * 100 - (limit as u128 * 85)).div_ceil(current as u128);
    format!("当前 {current} 字，硬上限 {limit} 字，目标 {target} 字，需削减 {percent}%。改写为紧凑研究员短句，合并同类分点，删去重复页码、长表格、中间推导及背景套话。保留每个问项的结论、各项待核余额、关键数字、现金税条件，以及至少一处已有核心出处和原有官方链接。只返回完整 Markdown，不得截句。")
}
