//! Find the public filing for an attached annual report only on request.
//! Never send filenames, passages or other local data as search queries.
mod catalog;
use crate::{llm::Call, research, tools::Scope};
use pe_verify::Receipt;
use regex::Regex;
use reqwest::Url;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::LazyLock};

static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:19|20)\d{2}").unwrap());

#[derive(Debug)]
pub(crate) struct Filing {
    issuer: String,
    year: String,
    file: String,
    digest: String,
}

pub(crate) fn requested(q: &str) -> bool {
    [
        "官方链接",
        "官方来源",
        "年报链接",
        "原件链接",
        "官方出处",
        "官方网址",
        "官网链接",
        "原文链接",
        "公告链接",
        "原始链接",
    ]
    .iter()
    .any(|k| q.contains(k))
        && ![
            "只看附件",
            "仅用附件",
            "只用附件",
            "仅限附件",
            "仅根据附件",
            "无需链接",
            "不要链接",
            "不要官方链接",
            "不附链接",
            "无需官方链接",
            "不用官方链接",
            "不用链接",
            "不提供链接",
            "不要搜索",
            "仅依据附件",
        ]
        .iter()
        .any(|k| q.contains(k))
}

pub(crate) fn filings(scope: &Scope, q: &str) -> Vec<Filing> {
    if !scope.schemas.iter().any(|s| {
        matches!(
            s["function"]["name"].as_str(),
            Some("deepseek_search" | "anysearch_search")
        )
    }) || !requested(q)
        || !["年报", "年度报告"].iter().any(|k| q.contains(k))
    {
        return vec![];
    }
    scope
        .assets
        .values()
        .filter_map(|asset| {
            let name = &asset.display_name;
            if asset.kind != "pdf"
                || !["年报", "年度报告", "年報"]
                    .iter()
                    .any(|k| name.contains(k))
                || ["半年度", "中期", "摘要", "半年报"]
                    .iter()
                    .any(|k| name.contains(k))
            {
                return None;
            }
            let year = YEAR.find(name)?;
            let issuer = name[..year.start()]
                .trim_matches(|c: char| c.is_whitespace() || "_—-【】《》".contains(c));
            if !(2..=28).contains(&issuer.chars().count())
                || !q.contains(issuer)
                || !q.contains(year.as_str())
            {
                return None;
            }
            Some(Filing {
                issuer: issuer.into(),
                year: year.as_str().into(),
                file: asset.name.clone(),
                digest: asset.material.sha256.clone(),
            })
        })
        .take(3)
        .collect()
}

pub(crate) fn exchange(url: &Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|host| {
            [
                "hkexnews.hk",
                "cninfo.com.cn",
                "sse.com.cn",
                "szse.cn",
                "bse.cn",
                "sec.gov",
            ]
            .iter()
            .any(|d| host == *d || host.strip_suffix(d).is_some_and(|s| s.ends_with('.')))
        })
}

// Some exchange search hits still advertise HTTP. Only try the HTTPS
// equivalent. The same host, port, redirect and content checks still apply.
fn exchange_pdf(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    if url.scheme() == "http" && url.port().is_none() {
        url.set_scheme("https").ok()?;
    }
    if !exchange(&url) || !url.path().to_ascii_lowercase().ends_with(".pdf") {
        return None;
    }
    // Search results use both HKEX publication hosts. Use the live listing
    // host for the same disclosure path. Identity is still checked on bytes.
    if url.host_str() == Some("www.hkexnews.hk") && url.path().starts_with("/listedco/listconews/")
    {
        url.set_host(Some("www1.hkexnews.hk")).ok()?;
    }
    url.set_fragment(None);
    Some(url.to_string())
}

fn other_document(text: &str) -> bool {
    [
        "半年度报告",
        "半年度報告",
        "中期报告",
        "中期報告",
        "年度报告摘要",
        "年报摘要",
        "年度報告摘要",
        "季度报告",
        "季度報告",
        "业绩快报",
        "业绩预告",
        "年度業績公佈",
        "年度業績公告",
        "全年業績公佈",
        "全年業績公告",
        "年度业绩公布",
        "年度业绩公告",
        "全年业绩公布",
        "全年业绩公告",
        "interimreport",
        "quarterlyreport",
        "resultsannouncement",
        "announcementofannualresults",
    ]
    .iter()
    .any(|s| text.contains(s))
}

fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

fn chinese_year(year: &str) -> String {
    year.chars()
        .filter_map(|c| "零一二三四五六七八九".chars().nth(c.to_digit(10)? as usize))
        .collect()
}

impl Filing {
    fn traditional<'a>(&self, local: &'a [Receipt]) -> Option<&'a str> {
        local
            .iter()
            .find(|r| {
                r.name == "pdf_read"
                    && r.ok
                    && !r.partial
                    && r.args["mode"] == "locate"
                    && r.result["file"] == self.file
                    && r.result["sha256"] == self.digest
            })
            .and_then(|r| r.result["issuer_traditional"].as_str())
            .filter(|s| !s.is_empty() && s.chars().count() <= 28)
    }
    pub fn search(&self, tool: &str) -> Call {
        research::call(
            tool,
            json!({"query":format!("{} {}年 年度报告 全文 官方 PDF",self.issuer,self.year),"filing_probe":true}),
        )
    }

    // One targeted retry when general search returned only leads, summaries
    // or unrelated issuers. Query terms come exclusively from the question.
    pub fn targeted_search(&self, result: &Receipt, local: &[Receipt], tool: &str) -> Option<Call> {
        if !result.ok || result.partial || result.result["results"].as_array()?.is_empty() {
            return None;
        }
        let hk = local.iter().any(|r| {
            research::read(r)
                && r.result["file"] == self.file
                && r.result["text"].as_str().is_some_and(|t| {
                    [
                        "本集團",
                        "本公司擁有人",
                        "聯交所",
                        "港元",
                        "人民幣",
                        "股東應佔",
                        "董事會報告",
                    ]
                    .iter()
                    .any(|s| t.contains(s))
                })
        });
        let query = if hk {
            format!(
                "site:hkexnews.hk {} {} 年報 Annual Report PDF",
                self.issuer, self.year
            )
        } else {
            format!(
                "site:static.cninfo.com.cn \"{}\" \"{}年年度报告\" PDF",
                self.issuer, self.year
            )
        };
        Some(research::call(
            tool,
            json!({"query":query,"filing_probe":true}),
        ))
    }
    fn score(&self, content: &str, traditional: Option<&str>) -> (bool, bool, bool) {
        let name = content.contains(&compact(&self.issuer))
            || traditional.is_some_and(|s| !s.is_empty() && content.contains(&compact(s)));
        let han = chinese_year(&self.year);
        let mut normalized = content.replace(['〇', '○'], "零");
        for marker in [&self.year, &han] {
            normalized = normalized.replace(marker, "{period}");
        }
        let annual = ["年报", "年報", "年度报告", "年度報告", "annualreport"]
            .iter()
            .any(|w| content.contains(w));
        let year = [
            "{period}年报",
            "{period}年報",
            "{period}年年报",
            "{period}年年報",
            "{period}年度报告",
            "{period}年年度报告",
            "{period}年年度報告",
            "{period}年度報告",
            "annualreport{period}",
            "{period}annualreport",
        ]
        .iter()
        .any(|s| normalized.contains(s));
        (name, year, annual)
    }
    pub fn candidates(&self, receipt: &Receipt) -> Vec<String> {
        if !receipt.ok || receipt.partial {
            return vec![];
        }
        let mut documents: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for (rank, row) in receipt.result["results"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(url) = row["url"].as_str().and_then(exchange_pdf) else {
                continue;
            };
            // Search providers frequently index the same PDF by chapter. A
            // fragment from page 8 mustn't hide a disqualifying cover title.
            let (_, text) = documents
                .entry(url)
                .or_insert_with(|| (rank, String::new()));
            for field in ["title", "snippet"] {
                text.push_str(&compact(row[field].as_str().unwrap_or_default()));
                text.push(' ');
            }
        }
        let mut ranked = documents
            .into_iter()
            .filter_map(|(url, (rank, text))| {
                let (name, year, annual) = self.score(&text, None);
                let contents = (text.contains("目錄") || text.contains("目录"))
                    && [
                        "核數師報告",
                        "审计报告",
                        "財務報表附註",
                        "财务报表附注",
                        "auditor’sreport",
                    ]
                    .iter()
                    .any(|term| text.contains(term));
                if other_document(&text) || !((annual && year) || contents) {
                    return None;
                }
                let rank_score = u8::from(name) * 8
                    + u8::from(year) * 4
                    + u8::from(contents) * 2
                    + u8::from(url.starts_with("https://static.cninfo.com.cn/"));
                Some((rank_score, std::cmp::Reverse(rank), url))
            })
            .collect::<Vec<_>>();
        ranked.sort_unstable_by(|a, b| b.cmp(a));
        // Prefer a different exchange mirror on retry. A second public HTTP
        // request does not trigger a second paid provider fetch.
        let mut urls = ranked
            .into_iter()
            .map(|(_, _, url)| url)
            .collect::<Vec<_>>();
        let host = |s: &str| {
            Url::parse(s)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
        };
        if let Some(first) = urls.first().and_then(|s| host(s)) {
            if let Some(i) = urls.iter().position(|u| host(u).as_ref() != Some(&first)) {
                urls.swap(1, i);
            }
        }
        urls.truncate(2);
        urls
    }

    pub fn mark_unread(&self, r: &mut Receipt, urls: &[String]) {
        if !r.ok && r.result.is_object() && !urls.is_empty() {
            r.result["unread_filing"] = json!({"issuer":self.issuer,"year":self.year,"urls":urls});
        }
    }

    // A matching file digest establishes identical bytes. A provider text view
    // can only establish a matching issuer, report period and document type.
    pub fn verify(&self, receipt: &mut Receipt, local: &[Receipt]) -> bool {
        if !research::read(receipt) {
            return false;
        }
        let v = &mut receipt.result;
        let exact = v["document_sha256"] == self.digest;
        let trad = self.traditional(local);
        let body = compact(v["text"].as_str().unwrap_or_default());
        let header = body.chars().take(1200).collect::<String>();
        let matching = self.score(&header, trad) == (true, true, true) && !other_document(&header);
        if !v["url"]
            .as_str()
            .and_then(|s| Url::parse(s).ok())
            .is_some_and(|u| exchange(&u))
            || !(exact || matching)
        {
            receipt.partial = true;
            v["partial"] = json!(true);
            v["note"] = json!("候选文档的主体、期间或文档类型未核准，不可作为官方年报引用。");
            return false;
        }
        v["official_filing"] = json!({"issuer":self.issuer,"year":self.year,"local":self.file,"localSha256":self.digest,"sameBytes":exact});
        true
    }
}

pub(crate) fn links(records: &[Receipt]) -> Vec<Value> {
    records
        .iter()
        .filter(|r| {
            research::read(r)
                && r.result["official_filing"].is_object()
                && r.result["url"]
                    .as_str()
                    .and_then(|s| Url::parse(s).ok())
                    .is_some_and(|u| exchange(&u))
        })
        .map(|r| json!({"核对范围":r.result["official_filing"],"链接":r.result["url"]}))
        .collect()
}

// A verified byte-for-byte copy can be linked mechanically. Always do so
// before local verification and independent review, never after approval.
pub(crate) fn cite_copies(req: &pe_verify::VerifyRequest, mut body: String) -> String {
    if req.report || !pe_verify::readable_body(&body) || !requested(&req.question) {
        return body;
    }
    let mut cited = pe_verify::markdown::parse(&body).urls;
    let mut additional = Vec::new();
    for r in req.evidence.iter().chain(&req.previous_evidence) {
        let v = &r.result;
        let f = &v["official_filing"];
        let (Some(local), Some(issuer), Some(year), Some(url)) = (
            f["local"].as_str(),
            f["issuer"].as_str(),
            f["year"].as_str(),
            v["url"].as_str(),
        ) else {
            continue;
        };
        if r.name != "web_fetch"
            || !research::read(r)
            || f["sameBytes"] != true
            || !req
                .materials
                .get(local)
                .is_some_and(|m| v["document_sha256"] == m.sha256 && f["localSha256"] == m.sha256)
            || !req.question.contains(issuer) && !body.contains(issuer)
            || issuer.contains(['[', ']', '\n', '\r'])
            || year.len() != 4
            || !YEAR.is_match(year)
            || !Url::parse(url).is_ok_and(|u| exchange(&u))
            || url.contains(['(', ')', '\n', '\r', ' '])
            || cited.iter().any(|old| old == url)
        {
            continue;
        }
        additional.push(format!("[{issuer}{year}年报]({url})"));
        cited.push(url.to_owned());
    }
    if !additional.is_empty() {
        body.push_str("\n\n");
        body.push_str(&additional.join(" · "));
    }
    body
}

/// Recheck both sides of an archived byte match. Do not depend on the
/// verdict about the model's interpretation of those documents.
pub fn verified_filing_url<'a>(record: &'a Value, sources: &[Value]) -> Option<&'a str> {
    let doc = &record["result"];
    let copy = &doc["official_filing"];
    let name = copy["local"].as_str()?;
    let sha = doc["document_sha256"].as_str()?;
    let url = doc["url"].as_str()?;
    let valid = |r: &Value| {
        let v = &r["result"];
        r["ok"] == true
            && r["partial"] != true
            && v["partial"] != true
            && v["ok"] != false
            && !v["error"].is_string()
            && !matches!(v["status"].as_str(), Some("failed" | "partial"))
            && v["text"].as_str().is_some_and(|t| !t.trim().is_empty())
    };
    if record["name"] != "web_fetch"
        || !valid(record)
        || doc["kind"] != "web_document"
        || copy["sameBytes"] != true
        || sha.len() != 64
        || !sha.bytes().all(|c| c.is_ascii_hexdigit())
        || copy["localSha256"] != sha
        || !Url::parse(url).is_ok_and(|u| exchange(&u))
    {
        return None;
    }
    sources
        .iter()
        .any(|r| {
            let v = &r["result"];
            r["name"] == "pdf_read"
                && valid(r)
                && r["args"]["file"] == name
                && v["file"] == name
                && matches!(r["args"]["mode"].as_str(), Some("page" | "tables"))
                && v["page"].as_u64().is_some_and(|p| p > 0)
                && v["page"] == r["args"]["page"]
                && v["version"].as_u64().is_some_and(|v| v > 0)
                && v["sha256"] == sha
        })
        .then_some(url)
}

// Recheck URLs at the presentation boundary as saved deliveries can be
// imported. A lead must never be counted as a citation or as a successful read.
pub fn unread_filings(record: &Value) -> Vec<Value> {
    if record["name"] != "deepseek_fetch" || record["ok"] != false {
        return vec![];
    }
    let lead = &record["result"]["unread_filing"];
    let (Some(issuer), Some(year)) = (lead["issuer"].as_str(), lead["year"].as_str()) else {
        return vec![];
    };
    if !(2..=28).contains(&issuer.chars().count()) || year.len() != 4 || !YEAR.is_match(year) {
        return vec![];
    }
    lead["urls"]
        .as_array()
        .into_iter()
        .flatten()
        .take(2)
        .filter_map(|v| exchange_pdf(v.as_str()?))
        .map(|url| json!({"kind":"url","issuer":issuer,"year":year,"url":url}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn filing() -> Filing {
        Filing {
            issuer: "远洋科技".into(),
            year: "2021".into(),
            file: "远洋科技_2021年报.pdf".into(),
            digest: "saved".into(),
        }
    }
    #[test]
    fn only_a_verified_current_copy_can_supply_a_missing_link_before_review() {
        let f = filing();
        let url = "https://static.cninfo.com.cn/document.pdf";
        let original = "远洋科技收入见年报。";
        let mut receipt = Receipt {
            name: "web_fetch".into(),
            ok: true,
            result: json!({"kind":"web_document","url":url,"text":"远洋科技 2021年报","document_sha256":"saved"}),
            ..Default::default()
        };
        assert!(f.verify(&mut receipt, &[]));
        let mut r = pe_verify::VerifyRequest {
            question: "请附远洋科技年报官方链接".into(),
            evidence: vec![receipt],
            ..Default::default()
        };
        r.materials.insert(
            f.file.clone(),
            pe_verify::Material {
                version: 1,
                sha256: "saved".into(),
            },
        );
        let cited = cite_copies(&r, original.into());
        assert!(cited.contains(url));
        assert_eq!(cite_copies(&r, cited.clone()), cited);
        r.draft = cited.clone();
        let report = pe_verify::verify_draft(&r);
        assert!(report.blocking_issues.is_empty());
        assert_eq!(
            report.draft_sha256,
            pe_verify::publish::hash(cited.as_bytes())
        );
        r.previous_evidence = std::mem::take(&mut r.evidence);
        assert_eq!(cite_copies(&r, original.into()), cited);
        r.question = "不要官方链接".into();
        assert_eq!(cite_copies(&r, original.into()), original);
        r.question = "官方链接".into();
        r.previous_evidence[0].partial = true;
        assert_eq!(cite_copies(&r, original.into()), original);
        r.previous_evidence[0].partial = false;
        r.materials.get_mut(&f.file).unwrap().sha256 = "changed".into();
        assert_eq!(cite_copies(&r, original.into()), original);
    }

    #[test]
    fn provider_leads_are_never_evidence_and_domains_are_exact() {
        let f = filing();
        let row = |url: &str| json!({"title":"远洋科技 2021 年度报告","url":url});
        let r = Receipt {
            ok: true,
            result: json!({"results":[row("https://cninfo.com.cn.invalid/a.pdf"),row("https://evilcninfo.com.cn/a.pdf"),row("https://www.hkexnews.hk/a.pdf#15#2")]}),
            ..Default::default()
        };
        assert_eq!(f.candidates(&r)[0], "https://www.hkexnews.hk/a.pdf");
        assert!(!research::read(&r));
    }
    #[test]
    fn filing_identity_requires_body_not_a_plausible_title() {
        let f = filing();
        for (body, ok) in [
            ("远洋科技 二零二一年年報", true),
            ("远洋科技 2021半年度报告", false),
            ("别家公司 2021年报", false),
            ("远洋科技 2022年度报告", false),
            ("远洋科技 2022年度报告，对比2021年净利润", false),
        ] {
            let mut result = Receipt {
                name: "deepseek_fetch".into(),
                ok: true,
                result: json!({"title":"远洋科技 2021 年报","url":"https://static.cninfo.com.cn/b.pdf","text":body}),
                ..Default::default()
            };
            assert_eq!(f.verify(&mut result, &[]), ok);
            assert_eq!(research::read(&result), ok);
        }
    }

    #[test]
    fn announcement_is_not_an_annual_report_even_if_it_matches_issuer_and_period() {
        let f = filing();
        let announcement = "远洋科技 截至二零二一年十二月三十一日止年度全年業績公佈";
        let full = "https://www.hkexnews.hk/f.pdf";
        let a = "https://www.hkexnews.hk/a.pdf";
        let mut r = Receipt {
            name: "deepseek_search".into(),
            ok: true,
            result: json!({"results":[
                {"url":format!("{a}#2"),"snippet":"远洋科技 2021 年报"},
                {"url":format!("{a}#1"),"snippet":announcement},
                {"url":format!("{full}#3"),"snippet":"目錄 管理層討論及分析 獨立核數師報告"}
            ]}),
            ..Default::default()
        };
        assert_eq!(f.candidates(&r).first().map(String::as_str), Some(full));
        r.result["results"].as_array_mut().unwrap().pop();
        assert!(f.candidates(&r).is_empty());
        r.name = "deepseek_fetch".into();
        r.result = json!({"url":a,"text":format!("{announcement} 年報將於稍後寄發")});
        assert!(!f.verify(&mut r, &[]));
        assert!(r.partial && links(&[r]).is_empty());
    }

    #[test]
    fn exchange_leads_allow_only_https_without_credentials_or_nonstandard_ports() {
        assert_eq!(
            exchange_pdf("http://static.cninfo.com.cn/n.PDF#2").as_deref(),
            Some("https://static.cninfo.com.cn/n.PDF")
        );
        for bad in [
            "http://static.cninfo.com.cn:81/n.pdf",
            "https://x:y@www.hkexnews.hk/r.pdf",
            "https://static.sse.com.cn.evil/r.pdf",
            "ftp://www.hkexnews.hk/a.pdf",
            "https://www.szse.cn/index.html",
        ] {
            assert_eq!(exchange_pdf(bad), None);
        }
    }
}
