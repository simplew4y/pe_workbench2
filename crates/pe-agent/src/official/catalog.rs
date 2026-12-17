//! Read-only public announcement directories. The result is a lead, never
//! source evidence. Only the host constructs lookups from an opted-in filing.
use super::{compact, exchange_pdf, Filing};
use crate::{research, web, EventSink, StreamEvent};
use anyhow::{ensure, Context, Result};
use pe_verify::Receipt;
use regex::Regex;
use reqwest::Url;
use serde_json::{json, Value};
use std::{sync::LazyLock, time::Duration};

static CN_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^finalpage/[0-9]{4}-[0-9]{2}-[0-9]{2}/[0-9]+\.pdf$").unwrap()
});
static HK_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^/listedco/listconews/(?:sehk|gem)/[0-9]{4}/[0-9]{4}/[0-9]+(?:_c)?\.pdf$")
        .unwrap()
});

fn is_title(text: &str, issuer: &str, year: &str) -> bool {
    let title = compact(&text.replace("<em>", "").replace("</em>", ""));
    let issuer = compact(issuer);
    let title = title
        .strip_prefix(&issuer)
        .unwrap_or(&title)
        .trim_start_matches([':', '：']);
    let title = title.strip_prefix(&issuer).unwrap_or(title);
    let normalized = title.replace(['〇', '○'], "零");
    let Some(suffix) = normalized
        .strip_prefix(year)
        .or_else(|| normalized.strip_prefix(&super::chinese_year(year)))
    else {
        return false;
    };
    matches!(
        suffix,
        "年报"
            | "年年报"
            | "年報"
            | "年年報"
            | "年度报告"
            | "年年度报告"
            | "年度報告"
            | "年年度報告"
    )
}

fn spaced_name<'a>(data: &'a Value, name: &str) -> Option<&'a str> {
    data["announcements"]
        .as_array()?
        .iter()
        .filter_map(|r| r["secName"].as_str())
        .find(|s| s.len() <= 128 && *s != name && s.replace(' ', "") == name.replace(' ', ""))
}

fn mainland_candidates(data: &Value, name: &str, year: &str) -> Option<String> {
    let mut urls = data["announcements"].as_array()?.iter().filter_map(|r| {
        let path = r["adjunctUrl"].as_str()?;
        if compact(r["secName"].as_str()?) != compact(name)
            || !is_title(r["announcementTitle"].as_str()?, name, year)
            || !CN_PATH.is_match(path)
        {
            return None;
        }
        exchange_pdf(&format!("https://static.cninfo.com.cn/{path}"))
    });
    let url = urls.next()?;
    urls.all(|s| s == url).then_some(url)
}

// Treat the public prefix service as data, never evaluate the JSONP wrapper.
fn stock_id(raw: &str, name: &str) -> Option<u64> {
    let text = raw.trim().strip_prefix("callback(")?.strip_suffix(");")?;
    let v: Value = serde_json::from_str(text).ok()?;
    let mut matched = v["stockInfo"].as_array()?.iter().filter(|x| {
        x["name"]
            .as_str()
            .is_some_and(|n| compact(n) == compact(name))
    });
    let id = matched.next()?["stockId"].as_u64()?;
    (id > 0 && matched.next().is_none()).then_some(id)
}

fn hong_kong_candidates(data: &Value, name: &str, year: &str) -> Option<String> {
    let rows: Vec<Value> = serde_json::from_str(data["result"].as_str()?).ok()?;
    let mut urls = rows.iter().filter_map(|r| {
        let path = r["FILE_LINK"].as_str()?;
        if !r["STOCK_NAME"]
            .as_str()?
            .split("<br/>")
            .any(|n| compact(n) == compact(name))
            || !is_title(r["TITLE"].as_str()?, name, year)
            || !HK_PATH.is_match(path)
        {
            return None;
        }
        exchange_pdf(&format!("https://www1.hkexnews.hk{path}"))
    });
    let url = urls.next()?;
    urls.all(|s| s == url).then_some(url)
}

pub(crate) struct Query<'a> {
    name: &'a str,
    year: &'a str,
    hk: bool,
}

impl Filing {
    pub(crate) fn directory<'a>(&'a self, local: &'a [Receipt]) -> Option<Query<'a>> {
        let mut hk = false;
        let mut mainland = false;
        for r in local.iter().filter(|r| {
            r.name == "pdf_read"
                && r.result["file"] == self.file
                && r.result["sha256"] == self.digest
                && research::read(r)
        }) {
            let text = r.result["text"].as_str().unwrap_or_default();
            hk |= [
                "本集團",
                "本公司擁有人",
                "聯交所",
                "港元",
                "人民幣",
                "股東應佔",
                "董事會報告",
                "管理層討論",
            ]
            .iter()
            .any(|w| text.contains(w));
            let header = compact(&text.chars().take(220).collect::<String>());
            mainland |= header.contains(&format!("{}年年度报告", self.year))
                || header.contains(&format!("{}年度报告", self.year));
        }
        if !hk && !mainland {
            return None;
        }
        let name = if hk {
            self.traditional(local).unwrap_or(&self.issuer)
        } else {
            &self.issuer
        };
        Some(Query {
            name,
            year: &self.year,
            hk,
        })
    }
}

impl Query<'_> {
    async fn fetch(&self, allow_recheck: bool) -> Result<Option<String>> {
        let publication = self.year.parse::<u32>()? + 1;
        if self.hk {
            let mut prefix = Url::parse("https://www1.hkexnews.hk/search/prefix.do")?;
            prefix.query_pairs_mut().extend_pairs([
                ("callback", "callback"),
                ("lang", "ZH"),
                ("type", "A"),
                ("name", self.name),
                ("market", "SEHK"),
            ]);
            let raw = web::directory_get(prefix, allow_recheck).await?;
            let Some(stock) = stock_id(&raw, self.name) else {
                return Ok(None);
            };
            let mut url = Url::parse("https://www1.hkexnews.hk/search/titleSearchServlet.do")?;
            url.query_pairs_mut().extend_pairs([
                ("sortDir", "0"),
                ("sortByOptions", "DateTime"),
                ("category", "0"),
                ("market", "SEHK"),
                ("stockId", &stock.to_string()),
                ("documentType", "-1"),
                ("fromDate", &format!("{publication}0101")),
                ("toDate", &format!("{publication}1231")),
                ("title", "年報"),
                ("searchType", "0"),
                ("lang", "zh"),
                ("rowRange", "30"),
            ]);
            let data = serde_json::from_str(&web::directory_get(url, allow_recheck).await?)?;
            return Ok(hong_kong_candidates(&data, self.name, self.year));
        }
        let data = self
            .mainland_search(
                &format!("{} {}年年度报告", self.name, self.year),
                publication,
                allow_recheck,
            )
            .await?;
        if let Some(url) = mainland_candidates(&data, self.name, self.year) {
            return Ok(Some(url));
        }
        // Some abbreviations are indexed with spaces. Otherwise search the
        // publication window by report type; still require an exact title year.
        let terms = match spaced_name(&data, self.name) {
            Some(alias) => format!("{alias} {}年年度报告", self.year),
            None => format!("{} 年度报告", self.name),
        };
        let data = self
            .mainland_search(&terms, publication, allow_recheck)
            .await?;
        Ok(mainland_candidates(&data, self.name, self.year))
    }

    async fn mainland_search(
        &self,
        terms: &str,
        publication: u32,
        allow_recheck: bool,
    ) -> Result<Value> {
        let mut url = Url::parse("https://www.cninfo.com.cn/new/fulltextSearch/full")?;
        url.query_pairs_mut()
            .append_pair("searchkey", terms)
            .append_pair("sdate", &format!("{publication}-01-01"))
            .append_pair("edate", &format!("{publication}-12-31"))
            .append_pair("pageNum", "1")
            .append_pair("pageSize", "20");
        let data: Value = serde_json::from_str(&web::directory_get(url, allow_recheck).await?)?;
        ensure!(
            data["announcements"].is_array() || data["totalAnnouncement"] == 0,
            "公告目录格式不正确"
        );
        Ok(data)
    }
    pub(crate) async fn read(self, allow_recheck: bool, events: &EventSink) -> Receipt {
        let name = "filing_search".to_string();
        let id = crate::turn_id();
        let args = json!({"issuer":self.name,"year":self.year,"directory":if self.hk{"HKEX"}else{"CNINFO"}});
        (events)(StreamEvent::ToolStart {
            id: id.clone(),
            name: name.clone(),
        });
        let answer = tokio::time::timeout(Duration::from_secs(22), self.fetch(allow_recheck))
            .await
            .context("公告目录超时")
            .and_then(|v| v);
        let ok = answer.is_ok();
        let result = match answer {
            Ok(url) => {
                let leads = url
                    .into_iter()
                    .map(|u| json!({"url":u}))
                    .collect::<Vec<_>>();
                json!({"kind":"search_leads","results":leads})
            }
            Err(_) => json!({"kind":"search_leads","error":"公告目录暂不可用，改查其他公开来源。"}),
        };
        (events)(StreamEvent::ToolEnd {
            id: id.clone(),
            name: name.clone(),
            ok,
        });
        Receipt {
            id,
            name,
            args,
            ok,
            result,
            partial: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_directory_lead_matches_only_the_exact_issuer_full_title_and_public_path() {
        let base = json!({"secName":"远 洋 科 技","announcementTitle":"<em>远洋科技</em>：远洋科技<em>2022年</em><em>年度报告</em>","adjunctUrl":"finalpage/2023-04-24/123.PDF"});
        let pick =
            |r: Value| mainland_candidates(&json!({"announcements":[r]}), "远洋科技", "2022");
        assert_eq!(
            pick(base.clone()).as_deref(),
            Some("https://static.cninfo.com.cn/finalpage/2023-04-24/123.PDF")
        );
        for (key, value) in [
            ("secName", "其他公司"),
            ("announcementTitle", "2022年年度报告摘要"),
            ("announcementTitle", "2022年年度报告（英文简版）"),
            ("announcementTitle", "2021年年度报告"),
            ("announcementTitle", "关于审议2022年年报的议案"),
            ("adjunctUrl", "//example.org/x.pdf"),
            ("adjunctUrl", "finalpage/2023-04-24/123.PDF?next=other"),
        ] {
            let mut r = base.clone();
            r[key] = json!(value);
            assert_eq!(pick(r), None, "{key}:{value}");
        }
        let mut other = base.clone();
        other["adjunctUrl"] = json!("finalpage/2023-04-24/124.PDF");
        assert!(
            mainland_candidates(&json!({"announcements":[base,other]}), "远洋科技", "2022")
                .is_none()
        );
    }
    #[test]
    fn only_exchange_spacing_can_change_in_the_fallback_query() {
        let data = json!({"announcements":[{"secName":"远洋科技A"},{"secName":"远 洋 科 技"}]});
        assert_eq!(spaced_name(&data, "远洋科技"), Some("远 洋 科 技"));
        assert!(spaced_name(&data, "远洋").is_none());
    }

    #[test]
    fn stock_lookup_uses_exact_unique_name_and_treats_jsonp_as_data() {
        let row = json!({"stockId":77,"name":"遠洋科技"});
        let cb = |rows: Value| format!("callback({});", json!({"stockInfo":rows}));
        let raw = cb(json!([row,{"stockId":88,"name":"遠洋科技甲"}]));
        assert_eq!(stock_id(&raw, "遠洋科技"), Some(77));
        assert_eq!(stock_id(&raw, "遠洋"), None);
        assert_eq!(stock_id(&cb(json!([row, row])), "遠洋科技"), None);
        assert_eq!(stock_id(&format!("{raw}unexpected();"), "遠洋科技"), None);
        let mut r = json!({"STOCK_NAME":"遠洋科技<br/>遠洋科技－Ｒ","TITLE":"二〇二二年年報","FILE_LINK":"/listedco/listconews/sehk/2023/0424/2023042400001_c.pdf"});
        let pick = |row: &Value| {
            hong_kong_candidates(
                &json!({"result":json!([row]).to_string()}),
                "遠洋科技",
                "2022",
            )
        };
        assert!(pick(&r).is_some());
        r["TITLE"] = json!("二零二二年年度業績公佈");
        assert!(pick(&r).is_none());
        r["TITLE"] = json!("2022 年報");
        r["FILE_LINK"] = json!("https://unrelated.example/q.pdf");
        assert!(pick(&r).is_none());
    }
    #[test]
    fn directory_requires_a_real_read_of_the_bound_document() {
        let f = Filing {
            issuer: "远洋科技".into(),
            year: "2022".into(),
            file: "内部.pdf".into(),
            digest: "hash".into(),
        };
        let mut r = Receipt {
            name: "pdf_read".into(),
            ok: true,
            result: json!({"file":"内部.pdf","text":"2022 年年度报告全文","sha256":"hash"}),
            ..Default::default()
        };
        let v = [r.clone()];
        let q = f.directory(&v).unwrap();
        assert_eq!(q.name, "远洋科技");
        assert!(!q.hk);
        r.partial = true;
        assert!(f.directory(&[r.clone()]).is_none());
        r.partial = false;
        r.result["sha256"] = json!("old");
        assert!(f.directory(&[r]).is_none());
    }
}
