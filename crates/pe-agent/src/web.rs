//! Optional public web tools. Disabled unless the host and the turn both allow them.
mod resolve;
use crate::{tools::field, Runtime};
use anyhow::{bail, ensure, Context, Result};
use futures_util::StreamExt;
use regex::Regex;
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{io::Write, net::Ipv4Addr, sync::LazyLock, time::Duration};

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_documentation()
        || a == 0
        || a >= 224
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && matches!(b, 18 | 19))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99))
}
fn address(raw: &str) -> Result<Url> {
    let url = Url::parse(raw)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(url.port_or_known_default(), Some(80 | 443)),
        "需要公开 HTTP(S) 网址"
    );
    let host = url.host_str().context("网址缺少主机名")?;
    ensure!(resolve::allowed_host(host), "需要公开域名或公网 IP 地址");
    Ok(url)
}

static SCRIPTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<script\b.*?</script>|<style\b.*?</style>|<!--.*?-->").unwrap()
});
static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
fn text_window(s: &str, offset: u64) -> String {
    s.chars().skip(offset as usize).take(9000).collect()
}
// Exchange covers are sometimes graphical. When locating a report, try
// two more physical pages from those same bytes. Never substitute a page
// for one explicitly requested by the caller.
fn read_web_pdf(
    page: u64,
    offset: u64,
    probe: bool,
    mut read: impl FnMut(&Value) -> Result<Value>,
) -> Result<Value> {
    let mut result = read(&json!({"mode":"page","page":page,"offset":offset}))?;
    if probe && page == 1 && offset == 0 {
        for next in 2..=result["pages"].as_u64().unwrap_or(1).min(3) {
            if result["text"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            {
                break;
            }
            result = read(&json!({"mode":"page","page":next,"offset":0}))?;
        }
    }
    Ok(result)
}
enum Download {
    Redirect(Url),
    Document(String, Vec<u8>),
}

fn public_client(url: &Url, destinations: &[std::net::SocketAddr], seconds: u64) -> Result<Client> {
    let host = url.host_str().context("缺少主机名")?;
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(seconds))
        .resolve_to_addrs(host, destinations)
        .build()?)
}

/// Only fetch public search records from the two fixed, read-only catalogues.
/// No redirects, model key, cookies, file names or attachment contents.
pub(crate) async fn directory_get(url: Url, allow_recheck: bool) -> Result<String> {
    ensure!(
        crate::official::exchange(&url)
            && matches!(
                (url.host_str(), url.path()),
                (Some("www.cninfo.com.cn"), "/new/fulltextSearch/full")
                    | (
                        Some("www1.hkexnews.hk"),
                        "/search/prefix.do" | "/search/titleSearchServlet.do"
                    )
            ),
        "非公开公告目录"
    );
    let (ips, _) = resolve::destination(&url, allow_recheck).await?;
    let mut response = public_client(&url, &ips, 10)?
        .get(url)
        .header("User-Agent", "PE-Workbench/1.0 (public filing reader)")
        .send()
        .await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "公告目录没有返回完整结果"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 512 * 1024,
            "公告目录超出大小限制"
        );
        bytes.extend(chunk);
    }
    Ok(String::from_utf8(bytes)?)
}

async fn download(
    url: &Url,
    destinations: &[std::net::SocketAddr],
    filing: bool,
) -> Result<Download> {
    let client = public_client(url, destinations, if filing { 35 } else { 30 })?;
    let response = client
        .get(url.clone())
        .header("User-Agent", "PE-Workbench/1.0 (public filing reader)")
        .send()
        .await?;
    if response.status().is_redirection() {
        let next = address(
            url.join(
                response
                    .headers()
                    .get("location")
                    .context("重定向缺少网址")?
                    .to_str()?,
            )?
            .as_str(),
        )?;
        ensure!(
            url.scheme() != "https" || next.scheme() == "https",
            "拒绝跳转到非加密连接"
        );
        if filing {
            ensure!(
                crate::official::exchange(&next),
                "披露文件跳转到非交易所站点"
            );
        }
        return Ok(Download::Redirect(next));
    }
    let response = response.error_for_status()?;
    ensure!(
        response.status() != reqwest::StatusCode::PARTIAL_CONTENT,
        "网页只返回了部分内容"
    );
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        ensure!(
            body.len() + chunk.len() <= 32 * 1024 * 1024,
            "网页文件超过 32 MiB"
        );
        body.extend(chunk);
    }
    Ok(Download::Document(content_type, body))
}

fn transient(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(|e| e.is_connect() || e.is_timeout() || e.is_body() || e.is_decode())
}
async fn fetch(rt: &Runtime, mut url: Url, a: &Value) -> Result<Value> {
    let filing = a["filing_probe"] == true;
    let mut resolved_publicly = false;
    let mut retried = false;
    for _ in 0..5 {
        let (mut ips, checked) = resolve::destination(&url, rt.config.public_dns_fallback).await?;
        resolved_publicly |= checked;
        // Retry once per original request, including interrupted body reads.
        // Never reuse bytes, switch to a new host or bypass TLS on a retry.
        let result = match download(&url, &ips, filing).await {
            Err(e) if !retried && transient(&e) && (ips.len() > 1 || filing) => {
                retried = true;
                ips.rotate_left(1);
                download(&url, &ips, filing).await?
            }
            result => result?,
        };
        let (content_type, body) = match result {
            Download::Redirect(next) => {
                url = next;
                continue;
            }
            Download::Document(ty, data) => (ty, data),
        };
        let offset = a["offset"].as_u64().unwrap_or(0);
        if body.starts_with(b"%PDF-") {
            let tools = rt.tools.clone();
            let page = a["page"].as_u64().unwrap_or(1);
            let filing_probe = a["filing_probe"] == true && a["page"].is_null() && offset == 0;
            let mut v = tokio::task::spawn_blocking(move || -> Result<Value> {
                let digest = pe_verify::publish::hash(&body);
                let mut tmp = tempfile::NamedTempFile::new_in(&tools.root)?;
                tmp.write_all(&body)?;
                tmp.flush()?;
                let mut pdf = tools.pdf.lock().unwrap();
                let mut result = read_web_pdf(page, offset, filing_probe, |req| {
                    pdf.read(&digest, 1, tmp.path(), req)
                })?;
                result["document_sha256"] = json!(digest);
                Ok(result)
            })
            .await??;
            v["url"] = json!(url.as_str());
            v["kind"] = json!("web_document");
            v["public_dns_recheck"] = json!(resolved_publicly);
            v["retried"] = json!(retried);
            return Ok(v);
        }
        ensure!(
            !filing && !url.path().to_ascii_lowercase().ends_with(".pdf"),
            "披露链接未返回 PDF 原件"
        );
        let raw = std::str::from_utf8(&body).context("网页非 UTF-8 文本")?;
        let s = if content_type.contains("html") {
            TAGS.replace_all(&SCRIPTS.replace_all(raw, " "), " ")
                .replace("&nbsp;", " ")
                .replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            raw.into()
        };
        ensure!(!s.trim().is_empty(), "网页没有可读正文");
        return Ok(
            json!({"kind":"web_document","public_dns_recheck":resolved_publicly,"retried":retried,"url":url.as_str(),"text":text_window(&s,offset),"length":s.chars().count()}),
        );
    }
    bail!("重定向过多")
}
pub(crate) async fn execute(rt: &Runtime, name: &str, a: &Value) -> Result<Value> {
    if name == "web_fetch" {
        return fetch(rt, address(field(a, "url")?)?, a).await;
    }
    if name.starts_with("deepseek_") {
        ensure!(
            rt.config.wire_style() == crate::ApiStyle::DeepSeek,
            "当前模型服务未启用 DeepSeek 联网接口"
        );
    }
    let endpoint = Url::parse(&rt.config.endpoint)?;
    let req = match name {
        "deepseek_fetch" => rt
            .client
            .post(endpoint.join("/v1/tools/fetch")?)
            .json(&json!({"url":address(field(a,"url")?)?.as_str()})),
        "deepseek_search" | "anysearch_search" => {
            let q = field(a, "query")?.trim();
            ensure!(
                !q.is_empty() && q.chars().count() <= 128,
                "搜索词需 1–128 字"
            );
            if name == "deepseek_search" {
                let count = if a["filing_probe"] == true { 12 } else { 6 };
                rt.client
                    .post(endpoint.join("/v1/tools/search")?)
                    .json(&json!({"query":q,"count":count,"need_content":false}))
            } else {
                rt.client
                    .post("https://api.anysearch.com/v1/search")
                    .json(&json!({"query":q,"max_results":6,"format":"markdown"}))
            }
        }
        _ => bail!("未知联网工具"),
    };
    let req = if name.starts_with("deepseek_") {
        if let Some(key) = &rt.config.api_key {
            req.bearer_auth(key)
        } else {
            req
        }
    } else {
        req
    };
    let v: Value = req.send().await?.error_for_status()?.json().await?;
    if name == "deepseek_fetch" {
        let s = field(&v, "content")?;
        ensure!(!s.trim().is_empty(), "网页正文为空");
        return Ok(
            json!({"kind":"web_document","url":a["url"],"title":v["title"],"text":text_window(s,a["offset"].as_u64().unwrap_or(0))}),
        );
    }
    search_result(name, &v)
}
fn search_result(name: &str, v: &Value) -> Result<Value> {
    let rows = if name == "anysearch_search" {
        ensure!(v["code"] == 0, "搜索服务错误：{}", v["code"]);
        &v["data"]["results"]
    } else {
        &v["results"]
    };
    let mut results = Vec::new();
    for row in rows.as_array().context("搜索结果格式无效")? {
        let url = row.get("url").or(row.get("link"));
        let snippet = ["snippet", "summary", "content"]
            .iter()
            .find_map(|key| row[key].as_str())
            .unwrap_or("")
            .chars()
            .take(460)
            .collect::<String>();
        results.push(json!({"title":row["title"],"url":url,"snippet":snippet}));
    }
    Ok(json!({"kind":"search_leads","results":results}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_search_adapters_return_leads_and_reject_invalid_responses() {
        let items =
            json!([{"title":"披露首页","link":"https://example.org/report","summary":"搜索摘要"}]);
        for (name, v) in [
            ("deepseek_search", json!({"results":items})),
            (
                "anysearch_search",
                json!({"code":0,"data":{"results":items}}),
            ),
        ] {
            let lead = search_result(name, &v).unwrap();
            assert_eq!(lead["kind"], "search_leads");
            assert_eq!(lead["results"][0]["url"], "https://example.org/report");
            assert!(lead.get("text").is_none());
        }
        assert!(search_result("anysearch_search", &json!({"code":111})).is_err());
        assert!(search_result("deepseek_search", &json!({})).is_err());
    }
    #[test]
    fn public_web_reader_refuses_local_sources_before_http() {
        for url in [
            "file:///etc/passwd",
            "http://localhost/a",
            "http://127.0.0.1/a",
            "https://169.254.169.254/a",
            "https://192.168.3.4/a",
            "http://user@example.org",
            "https://[::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[fc00::2]/",
            "https://[2001:db8::2]/",
            "https://198.18.0.1/",
            "https://reports.internal/",
        ] {
            assert!(address(url).is_err(), "{url}");
        }
        assert!(address("https://example.org/annual.pdf").is_ok());
        assert!(address("https://[2606:4700:4700::1111]/").is_ok());
    }

    #[test]
    fn only_an_automatic_cover_probe_can_move_to_a_later_page() {
        for (start, offset, probe, first_text, expected) in [
            (1, 0, true, 1, 1),
            (1, 0, true, 2, 2),
            (1, 0, true, 3, 3),
            (1, 0, true, 4, 3),
            (1, 0, false, 2, 1),
            (2, 0, true, 3, 2),
            (1, 15, true, 2, 1),
        ] {
            let result=read_web_pdf(start,offset,probe,|r| {
                let p=r["page"].as_u64().unwrap();
                Ok(json!({"page":p,"pages":4,"text":if p>=first_text {"original text"} else {"  "}}))
            }).unwrap();
            assert_eq!(result["page"], expected);
        }
    }
}
