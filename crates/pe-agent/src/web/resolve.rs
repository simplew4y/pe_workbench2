//! Resolve and pin a destination before every request, including redirects.
//! A DNS proxy's synthetic address is a signal to re-resolve, never a target.
use super::public_v4;
use anyhow::{bail, ensure, Context, Result};
use reqwest::{Client, Url};
use serde_json::Value;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => {
            let [first, second, ..] = a.segments();
            // Global unicast only; exclude special, documentation and 6to4 ranges.
            (0x2000..=0x3fff).contains(&first)
                && !(first == 0x2001 && (second < 0x200 || second == 0xdb8))
                && first != 0x2002
                && !(first == 0x3fff && second < 0x1000)
        }
    }
}

fn public_name(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    let Some((_, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    !matches!(
        suffix,
        "local"
            | "localhost"
            | "localdomain"
            | "lan"
            | "corp"
            | "internal"
            | "intranet"
            | "home"
            | "private"
            | "onion"
            | "test"
            | "example"
            | "invalid"
            | "arpa"
    ) && suffix.len() >= 2
        && suffix.as_bytes()[0].is_ascii_alphabetic()
        && host.len() <= 253
        && host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn literal(host: &str) -> Option<IpAddr> {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
        .parse()
        .ok()
}
pub(super) fn allowed_host(host: &str) -> bool {
    literal(host).map_or_else(|| public_name(host), public)
}

#[derive(Debug, PartialEq)]
enum Route {
    Direct,
    Recheck,
}
fn route(url: &Url, addrs: &[SocketAddr]) -> Result<Route> {
    ensure!(!addrs.is_empty(), "网址没有可用地址");
    if addrs.iter().all(|s| public(s.ip())) {
        return Ok(Route::Direct);
    }
    if url.scheme() == "https"
        && url.port().is_none()
        && url.host_str().is_some_and(public_name)
        && addrs.iter().all(|a| {
            a.port() == 443
                && matches!(a.ip(),IpAddr::V4(ip) if matches!(ip.octets(),[198,18|19,_,_]))
        })
    {
        return Ok(Route::Recheck);
    }
    bail!("网址指向非公开地址，已停止读取")
}
fn checked_answer(host: &str, json: &Value) -> Result<Vec<SocketAddr>> {
    let question = &json["Question"][0];
    ensure!(
        json["Status"] == 0
            && json["TC"] != true
            && question["type"] == 1
            && question["name"]
                .as_str()
                .is_some_and(|n| n.trim_end_matches('.').eq_ignore_ascii_case(host)),
        "域名核对失败，未取得匹配的公开解析结果"
    );
    let records = json["Answer"].as_array().context("域名没有公开记录")?;
    let normalize = |s: &str| s.trim_end_matches('.').to_ascii_lowercase();
    let mut owner = normalize(host);
    // Follow the alias chain from this exact question. Ignore record order.
    for _ in 0..=records.len().min(16) {
        let alias = records
            .iter()
            .find(|r| r["type"] == 5 && r["name"].as_str().is_some_and(|s| normalize(s) == owner));
        let Some(alias) = alias else { break };
        owner = normalize(alias["data"].as_str().context("别名记录缺少目标")?);
        ensure!(public_name(&owner), "别名不是公开域名");
    }
    let mut out = Vec::new();
    for rr in records {
        if rr["type"] == 1 {
            ensure!(
                rr["name"].as_str().is_some_and(|s| normalize(s) == owner),
                "域名复查返回无关地址"
            );
            let ip = rr["data"]
                .as_str()
                .context("解析返回空地址")?
                .parse::<Ipv4Addr>()?;
            ensure!(public_v4(ip), "域名复查返回非公开地址");
            let socket = SocketAddr::new(ip.into(), 443);
            if !out.contains(&socket) {
                out.push(socket);
            }
        }
    }
    ensure!(!out.is_empty(), "域名复查未得到公网 IPv4 地址");
    Ok(out)
}

async fn recheck(host: &str) -> Result<Vec<SocketAddr>> {
    // Fixed HTTPS origin; no API credentials, path, query, filename or question.
    let host = host.trim_end_matches('.');
    let mut response = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(7))
        .build()?
        .get("https://cloudflare-dns.com/dns-query")
        .query(&[("name", host), ("type", "A")])
        .header("accept", "application/dns-json")
        .send()
        .await
        .context("无法核对代理返回的域名")?;
    ensure!(
        response.status().is_success(),
        "公共域名复查失败，状态码 {}",
        response.status()
    );
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(data.len() + chunk.len() <= 65536, "域名记录超过大小限制");
        data.extend(chunk);
    }
    checked_answer(host, &serde_json::from_slice(&data)?)
}

pub(super) async fn destination(url: &Url, allow_recheck: bool) -> Result<(Vec<SocketAddr>, bool)> {
    let host = url.host_str().context("缺少主机名")?;
    let port = url.port_or_known_default().context("缺少端口")?;
    if let Some(ip) = literal(host) {
        ensure!(public(ip), "网址指向非公开地址，已停止读取");
        return Ok((vec![SocketAddr::new(ip, port)], false));
    }
    let mut ips = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::net::lookup_host((host, port)),
    )
    .await??
    .collect::<Vec<_>>();
    match route(url, &ips)? {
        Route::Direct => {
            ips.sort_by_key(|a| a.is_ipv6());
            ips.dedup();
            Ok((ips, false))
        }
        Route::Recheck if allow_recheck => Ok((recheck(host).await?, true)),
        Route::Recheck => bail!("系统返回代理占位地址，未启用公共域名复查"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_exclusively_synthetic_dns_for_https_can_trigger_an_independent_check() {
        let u = Url::parse("https://investor.example.org/report.pdf").unwrap();
        let fake = "198.18.0.12:443".parse().unwrap();
        let routable = "1.2.3.4:443".parse().unwrap();
        assert_eq!(route(&u, &[routable]).unwrap(), Route::Direct);
        assert_eq!(route(&u, &[fake]).unwrap(), Route::Recheck);
        assert!(route(&u, &[]).is_err());
        assert!(route(&u, &[fake, routable]).is_err());
        for s in [
            "https://198.18.0.5/",
            "http://issuer.cn/",
            "https://issuer.cn:8443/",
            "https://printer.local/",
            "https://localhost/",
            "https://intranet/",
            "https://files.internal/",
            "https://app.home.arpa/",
        ] {
            assert!(route(&Url::parse(s).unwrap(), &[fake]).is_err(), "{s}");
        }
        for s in [
            "127.0.0.1:443",
            "169.254.169.254:443",
            "10.0.0.1:443",
            "[::1]:443",
            "[fc00::1]:443",
            "[::ffff:127.0.0.1]:443",
            "[2002:7f00:1::1]:443",
        ] {
            let dest = s.parse().unwrap();
            assert!(route(&u, &[dest]).is_err(), "{s}");
            assert!(route(&u, &[routable, dest]).is_err(), "{s}");
        }
    }
    #[test]
    fn every_address_in_a_matching_response_must_be_public() {
        let host = "reports.example.org";
        let mut record = json!({"Status":0,"Question":[{"type":1,"name":"reports.example.org."}],
            "Answer":[{"name":host,"type":5,"data":"cdn.example.org."},{"name":"CDN.example.org","type":1,"data":"1.2.3.4"}]});
        assert_eq!(
            checked_answer(host, &record).unwrap(),
            vec!["1.2.3.4:443".parse::<SocketAddr>().unwrap()]
        );
        assert!(checked_answer("other.example.org", &record).is_err());
        record["Answer"][1]["name"] = json!("unrelated.example.com");
        assert!(checked_answer(host, &record).is_err());
        record["Answer"][1]["name"] = json!("cdn.example.org");
        record["Answer"].as_array_mut().unwrap().push(Value::Null);
        for ip in [
            "127.0.0.1",
            "198.18.0.1",
            "10.1.2.3",
            "100.64.1.1",
            "169.254.169.254",
            "192.168.0.9",
            "0.0.0.0",
            "224.0.0.1",
        ] {
            record["Answer"][2] = json!({"name":"cdn.example.org","type":1,"data":ip});
            assert!(checked_answer(host, &record).is_err(), "{ip}");
        }
        record["Answer"] = json!([]);
        assert!(checked_answer(host, &record).is_err());
    }
}
