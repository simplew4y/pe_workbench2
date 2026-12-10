//! Optional public web tools. Disabled unless the host and the turn both allow them.
use crate::{tools::field, Runtime};
use anyhow::{bail, ensure, Context, Result};
use futures_util::StreamExt;
use regex::Regex;
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{
    io::Write,
    net::{IpAddr, Ipv4Addr},
    sync::LazyLock,
    time::Duration,
};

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
    ensure!(
        !host.eq_ignore_ascii_case("localhost")
            && !host.ends_with(".localhost")
            && !host.contains(':')
            && host.parse::<Ipv4Addr>().map_or(true, public_v4),
        "需要公网 IPv4 地址"
    );
    Ok(url)
}
static SCRIPTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<script\b.*?</script>|<style\b.*?</style>|<!--.*?-->").unwrap()
});
static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
fn text_window(s: &str, offset: u64) -> String {
    s.chars().skip(offset as usize).take(9000).collect()
}
async fn fetch(rt: &Runtime, mut url: Url, a: &Value) -> Result<Value> {
    for _ in 0..5 {
        let host = url.host_str().context("缺少主机名")?;
        let ips = tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::lookup_host((host, url.port_or_known_default().unwrap())),
        )
        .await??
        .filter(|a| a.is_ipv4())
        .collect::<Vec<_>>();
        ensure!(
            !ips.is_empty()
                && ips
                    .iter()
                    .all(|a| matches!(a.ip(),IpAddr::V4(ip) if public_v4(ip))),
            "仅可读取公网地址"
        );
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .resolve_to_addrs(host, &ips)
            .build()?;
        let response = client.get(url.clone()).send().await?;
        if response.status().is_redirection() {
            url = address(
                url.join(
                    response
                        .headers()
                        .get("location")
                        .context("重定向缺少网址")?
                        .to_str()?,
                )?
                .as_str(),
            )?;
            continue;
        }
        let response = response.error_for_status()?;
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
        let offset = a["offset"].as_u64().unwrap_or(0);
        if body.starts_with(b"%PDF-") {
            let tools = rt.tools.clone();
            let page = a["page"].as_u64().unwrap_or(1);
            let mut v = tokio::task::spawn_blocking(move || -> Result<Value> {
                let digest = pe_verify::publish::hash(&body);
                let mut tmp = tempfile::NamedTempFile::new_in(&tools.root)?;
                tmp.write_all(&body)?;
                tmp.flush()?;
                let req = json!({"mode":"page","page":page,"offset":offset});
                tools.pdf.lock().unwrap().read(&digest, 1, tmp.path(), &req)
            })
            .await??;
            v["url"] = json!(url.as_str());
            v["kind"] = json!("web_document");
            return Ok(v);
        }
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
            json!({"kind":"web_document","url":url.as_str(),"text":text_window(&s,offset),"length":s.chars().count()}),
        );
    }
    bail!("重定向过多")
}
pub(crate) async fn execute(rt: &Runtime, name: &str, a: &Value) -> Result<Value> {
    if name == "web_fetch" {
        return fetch(rt, address(field(a, "url")?)?, a).await;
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
                rt.client
                    .post(endpoint.join("/v1/tools/search")?)
                    .json(&json!({"query":q,"count":6,"need_content":false}))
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
        ] {
            assert!(address(url).is_err(), "{url}");
        }
        assert!(address("https://example.org/annual.pdf").is_ok());
    }
}
