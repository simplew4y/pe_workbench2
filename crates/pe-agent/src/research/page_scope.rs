//! A page mentioned as a lead must not exclude other evidence. Only a
//! restrictive instruction, a single PDF and one unambiguous physical page
//! or contiguous range narrow the capabilities for this turn.
use crate::tools::Assets;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PageScope {
    pub first: u64,
    pub last: u64,
}

impl PageScope {
    pub fn requested(question: &str, assets: &Assets) -> Option<Self> {
        if assets.len() != 1 || assets.values().next()?.kind != "pdf" {
            return None;
        }
        Self::parse(question.rsplit("\n\n用户本次问题\n").next()?)
    }

    fn parse(q: &str) -> Option<Self> {
        static ONLY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"(?:(?:仅|只)(?:允许|可以|能|需要|需|可)?",
                r"(?:限|依|据|根据|基于|以|用|使用|取|查|看|读|阅|参考|采|引用|从|按|在|核对)",
                r"|限定(?:在|为|于)).{0,80}$",
            ))
            .unwrap()
        });
        // Only qualifiers attached to the page reference can make it a hint.
        // The same words elsewhere can govern a different task or the length.
        static SOFT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:不|并非|别|不要|无需|不能|不可|不得|禁止)\s*(?:仅|只|限定)|优先|建议|视情况|必要时|例如|比如|不限于|包括但不|先查|先读|先看").unwrap()
        });
        static PRESENTATION: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"[0-9一二三四五六七八九十两百]+个?(?:句|段|字|条|行|点|张)",
                r"|格式|形式|概括|介绍|总结|解释|回答|描述|呈现|输出",
            ))
            .unwrap()
        });
        static BROADER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"(?:^|[，,。！？；\n])\s*(?:如有必要|必要时|同时|然后|并|还|可以?|再|另|也|请|须)*",
                r"(?:补查|另查|查阅?|看|结合|参考|阅读|搜索|检索|核对)\s*(?:报告|附件)?",
                r"(?:全文|全篇|整份|其[他它](?:页|资料|文件|来源)|其余页|相邻页|外部资料|官网)",
            )).unwrap()
        });
        static PAGE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"(?i)(?P<marker>物理页(?:码)?|PDF\s*(?:p\.?)?|p\.|第)\s*",
                r"(?P<first>[0-9]{1,5})",
                r"(?:\s*页?\s*(?:[-－–—~～]|至|到)\s*(?:第|p\.)?\s*(?P<last>[0-9]{1,5}))?",
                r"(?P<suffix>\s*页)?"
            ))
            .unwrap()
        });
        static SERIES: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:第|物理页|(?i:PDF))\s*[0-9]+\s*页?\s*[，,、和与及]\s*(?:第\s*)?[0-9]+\s*(?:页|[。！？；，,、]|$)")
                .unwrap()
        });
        let q = q.replace('頁', "页");
        if BROADER.is_match(&q) || SERIES.is_match(&q) {
            return None;
        }
        let mut selected = None;
        for c in PAGE.captures_iter(&q) {
            let hit = c.get(0)?;
            let prefix = q[..hit.start()].trim_end();
            if prefix.ends_with("印刷") || prefix.ends_with("印刷页") || prefix.ends_with("印刷版")
            {
                continue;
            }
            if c.name("suffix").is_none()
                && (&c["marker"] == "第" || q[hit.end()..].trim_start().starts_with('年'))
            {
                continue;
            }
            let clause = prefix
                .rsplit(['。', '！', '？', '；', '，', ',', '\n'])
                .next()?;
            let instruction = ONLY.find(clause)?.as_str();
            let after = q[hit.end()..].trim_start();
            if selected.is_some()
                || SOFT.is_match(clause)
                || PRESENTATION.is_match(instruction)
                || after.starts_with("附近")
                || after.starts_with("左右")
            {
                return None;
            }
            let first = c["first"].parse().ok()?;
            let last = c
                .name("last")
                .map_or(Some(first), |v| v.as_str().parse().ok())?;
            if first == 0 || first > last {
                return None;
            }
            selected = Some(Self { first, last });
        }
        selected
    }

    pub fn contains(self, page: u64) -> bool {
        (self.first..=self.last).contains(&page)
    }

    pub fn allows(self, args: &Value) -> bool {
        matches!(args["mode"].as_str(), Some("page" | "tables"))
            && args["page"].as_u64().is_some_and(|p| self.contains(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn physical_page_constraint_is_not_a_search_hint() {
        for q in [
            "仅用附件第6页表格",
            "只读PDF物理页6（印刷页5）",
            "仅根据该年报 PDF 第 6 页（印刷第5页）",
            "只查原始资料 p.6 对应段落",
            "请核对，只能依据原文第6页。",
            "只看附件第6页，不要提供投资建议。",
            "仅依附件第6页，优先核对收入，不限字数。",
            "只看第6页，2022年经营开支有变动吗？",
            "只查这份摘要第6页，按表格格式呈现。",
            "只查第6页，80字以内写给管理层。",
            "只读第6页，不要再查全文。",
        ] {
            assert_eq!(
                PageScope::parse(q),
                Some(PageScope { first: 6, last: 6 }),
                "{q}"
            );
        }
        for q in [
            "核对第6页",
            "仅用附件，优先查第6页",
            "不只看第6页",
            "查找原件，参考第6页附近",
            "只看印刷第6页",
            "只看印刷页6",
            "只查PDF 2024年年报",
            "只看第6页和第9页",
            "只用一句话介绍第3页提到的项目，再查全文找最新进展。",
            "请只用一段话概括第5页。",
            "只按表格形式输出第7页涉及的项目。",
            "只看第7页，必要时查阅其他页补充。",
            "请仅根据PDF第3页，另查官网核对。",
            "只用第7页和9页",
            "只按PDF第6页左右的内容分析",
            "仅用第6、9页",
            "只看第9至6页",
            "只看第1季度",
            "第6页只给了一部分数据",
        ] {
            assert_eq!(PageScope::parse(q), None, "{q}");
        }
    }

    #[test]
    fn continuous_ranges_allow_table_and_text_reads_only_within_bounds() {
        for q in [
            "只查附件第3页到第7页",
            "数据限定于物理页3–7",
            "仅限PDF第3至7页",
        ] {
            let scope = PageScope::parse(q).unwrap();
            assert_eq!((scope.first, scope.last), (3, 7));
            for mode in ["page", "tables"] {
                for n in 1..=9 {
                    assert_eq!(
                        scope.allows(&json!({"mode":mode,"page":n})),
                        (3..=7).contains(&n)
                    );
                }
            }
            for mode in ["search", "locate", "overview"] {
                assert!(!scope.allows(&json!({"mode":mode,"page":4})));
            }
            assert!(!scope.allows(&json!({"mode":"page"})));
        }
    }
}
