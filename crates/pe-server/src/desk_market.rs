//! Closing prices, explicit quote subscriptions and per-project notifications.
//! No material, company name or portfolio data goes to the quote provider.
use crate::{bad, business as b, conflict, missing, not_found, store, transport, App};
use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, TimeDelta, Timelike, Utc};
use hyper::{body::Incoming, Method, StatusCode};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, time::Duration};

// The source is part of each observation. Importing a partial update must not
// relabel old data, nor mutate previously issued notifications.
type Point = (String, f64, String);
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS desk_market_quotes(
 name TEXT PRIMARY KEY, code TEXT NOT NULL, currency TEXT NOT NULL, history TEXT NOT NULL,
 updated TEXT NOT NULL, next_at TEXT, error TEXT);
CREATE TABLE IF NOT EXISTS desk_market_rules(
 id TEXT PRIMARY KEY, name TEXT NOT NULL REFERENCES desk_market_quotes(name),
 metric TEXT NOT NULL, direction TEXT NOT NULL, threshold REAL NOT NULL,
 frequency TEXT NOT NULL, weeks INTEGER NOT NULL, expires TEXT NOT NULL, enabled INTEGER NOT NULL,
 checked_day TEXT, notified_period TEXT, UNIQUE(name,metric,direction,threshold,frequency));
CREATE INDEX IF NOT EXISTS desk_market_due ON desk_market_quotes(next_at);";

fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    let s = b::required(v, k)?;
    if s.chars().count() > 180 || s.chars().any(char::is_control) {
        return Err(bad("标的或来源名称过长或含控制字符"));
    }
    Ok(s)
}
fn symbol(code: &str) -> Result<(&str, &str, &str)> {
    let (number, suffix) = code
        .split_once('.')
        .ok_or_else(|| bad("证券代码需要交易所后缀"))?;
    let (exchange, currency, digits) = match suffix {
        "SH" => ("sh", "元", 6),
        "SZ" => ("sz", "元", 6),
        "BJ" => ("bj", "元", 6),
        "HK" => ("hk", "港元", 5),
        "US" if !number.is_empty()
            && number.len() <= 10
            && number.bytes().all(|b| b.is_ascii_uppercase()) =>
        {
            return Ok(("", number, "美元"))
        }
        _ => return Err(bad("支持 SH、SZ、BJ、HK 或 US 交易所代码")),
    };
    if number.len() != digits || !number.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad("A 股代码应为六位，港股代码应为五位"));
    }
    Ok((exchange, number, currency))
}
fn local_now() -> DateTime<Utc> {
    DateTime::<Utc>::from(std::time::SystemTime::now()) + TimeDelta::hours(8)
}
fn valid_day(date: &str) -> Result<NaiveDate> {
    let day =
        NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| bad("交易日应为 YYYY-MM-DD"))?;
    if day.to_string() != date || day.year() < 1900 || day > local_now().date_naive() {
        return Err(bad("无法导入无效或未来交易日"));
    }
    Ok(day)
}
fn observations(raw: &Value, source: &str) -> Result<Vec<Point>> {
    let rows: Vec<(String, f64)> =
        serde_json::from_value(raw.clone()).map_err(|_| bad("请提供日期和收盘价"))?;
    if rows.is_empty() || rows.len() > 10000 {
        return Err(bad("请导入 1 至 10000 条收盘记录"));
    }
    let mut values = BTreeMap::new();
    for (day, price) in rows {
        valid_day(&day)?;
        if !price.is_finite() || price <= 0.0 || price > 1e12 {
            return Err(bad("收盘价须为有效正数"));
        }
        if values.insert(day, price).is_some_and(|old| old != price) {
            return Err(bad("同一交易日出现多个不同的收盘价"));
        }
    }
    Ok(values
        .into_iter()
        .map(|(day, price)| (day, price, source.into()))
        .collect())
}

fn parse_provider(v: &Value, ticker: &str, now: DateTime<Utc>) -> Result<Vec<Point>> {
    let rows = v["data"][ticker]["day"]
        .as_array()
        .ok_or_else(|| bad("行情源没有返回该证券的不复权日线"))?;
    let mut data = Vec::new();
    for row in rows {
        let day = row[0].as_str().ok_or_else(|| bad("行情日期缺失"))?;
        let date = valid_day(day)?;
        // The last daily bar can be the current session's *intraday* price.
        if date == now.date_naive() && now.hour() < 17 {
            continue;
        }
        let price = row[2]
            .as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| row[2].as_f64())
            .ok_or_else(|| bad("行情源收盘价格式错误"))?;
        data.push((day, price));
    }
    if data.is_empty() {
        return Err(bad("暂无已收盘的日线数据"));
    }
    observations(&json!(data), "腾讯证券 · 不复权")
}

async fn fetch(code: &str) -> Result<Vec<Point>> {
    let (market, number, _) = symbol(code)?;
    if market.is_empty() {
        return Err(bad("该市场仅支持文件导入"));
    }
    let ticker = format!("{market}{number}");
    let url =
        format!("https://web.ifzq.gtimg.cn/appstock/app/fqkline/get?param={ticker},day,,,65,");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| bad("暂时无法读取腾讯证券日线，可稍后重试或导入本地文件"))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| bad("行情数据读取中断"))?
    {
        if bytes.len() + chunk.len() > 1_048_576 {
            return Err(bad("行情数据超出大小限制"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let data = serde_json::from_slice(&bytes).map_err(|_| bad("行情服务返回格式异常"))?;
    parse_provider(&data, &ticker, local_now())
}
fn snapshot(c: &Connection, online: bool) -> Result<Value> {
    let series=b::rows(c,"SELECT json_object('name',name,'code',code,'currency',currency,'history',json(history),'updated',updated,'next',next_at,'error',error) FROM desk_market_quotes ORDER BY name",[])?;
    let rules=b::rows(c,"SELECT json_object('id',id,'name',name,'metric',metric,'direction',direction,'threshold',threshold,'frequency',frequency,'weeks',weeks,'expires',expires,'enabled',json(iif(enabled,'true','false')),'checked',checked_day) FROM desk_market_rules ORDER BY rowid DESC",[])?;
    let notices = b::rows(
        c,
        &format!(
            "{} WHERE kind='desk-market' ORDER BY rowid DESC",
            b::NOTICES
        ),
        [],
    )?;
    Ok(json!({"series":series,"rules":rules,"notices":notices,"online":online}))
}

fn evaluate(c: &Connection, name: &str, only: Option<&str>) -> Result<Vec<Value>> {
    let (code, currency, raw): (String, String, String) = c
        .query_row(
            "SELECT code,currency,history FROM desk_market_quotes WHERE name=?",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| missing("请先为该公司导入收盘行情"))?;
    let data: Vec<Point> = serde_json::from_str(&raw)?;
    let rules=b::rows(c,"SELECT json_object('id',id,'metric',metric,'direction',direction,'threshold',threshold,'frequency',frequency,'day',checked_day,'sent',notified_period) FROM desk_market_rules WHERE name=?1 AND enabled AND expires>?2 AND (?3 IS NULL OR id=?3)",params![name,store::now(c)?,only])?;
    // Both imports and unattended quote refreshes use the owning project's
    // saved preference. Missing or older settings keep threshold-only alerts.
    let updates = !rules.is_empty()
        && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM web_settings
             WHERE key='desk.state' AND json_type(value,'$.settings.quiet')='false')",
            [],
            |r| r.get::<_, bool>(0),
        )?;
    let mut events = vec![];
    for rule in rules {
        let id = b::required(&rule, "id")?;
        let threshold = rule["threshold"].as_f64().unwrap();
        let below = rule["direction"] == "lt";
        let metric = b::required(&rule, "metric")?;
        let unit = if metric == "收盘价" {
            currency.as_str()
        } else {
            "%"
        };
        let mut sent = rule["sent"].as_str().unwrap_or_default().to_owned();
        let last = rule["day"].as_str();
        for (index, (day, price, source)) in data.iter().enumerate() {
            // New and resumed rules start with the latest observation, never replay the entire archive.
            if last.map_or(index + 1 != data.len(), |s| day.as_str() < s) {
                continue;
            }
            let previous = index.checked_sub(1).map(|i| data[i].1);
            let value = if metric == "收盘价" {
                *price
            } else if let Some(prev) = previous {
                ((price / prev - 1.0) * 1e8).round() / 1e6
            } else {
                continue;
            };
            let triggered = if below {
                value < threshold
            } else {
                value > threshold
            };
            // A backfill can contain multiple important crossings. Send an
            // ordinary update only for its newest, previously unseen close.
            if !triggered && (!updates || index + 1 != data.len() || last == Some(day.as_str())) {
                continue;
            }
            let date = valid_day(day)?;
            let period = match rule["frequency"].as_str() {
                Some("每周") => date.format("%G-W%V").to_string(),
                Some("每月") => date.format("%Y-%m").to_string(),
                _ => day.clone(),
            };
            // An unprefixed period denotes a threshold alert (including older
            // databases). A progress update never consumes that alert.
            if sent == period
                || (!triggered && sent.strip_prefix("update:") == Some(period.as_str()))
            {
                continue;
            }
            let direction = if below { "低于" } else { "高于" };
            let (suffix, level, qualifier) = if triggered {
                sent = period;
                ("提醒", "warning", "")
            } else {
                sent = format!("update:{period}");
                ("跟踪动态", "info", "尚未")
            };
            events.push(b::notice(
                c,
                &format!("{name} · {metric}{suffix}"),
                &format!("{day} {metric} {value}{unit}，{qualifier}{direction} {threshold}{unit}。来源：{source}"),
                "desk-market",
                level,
                json!({
                    "ruleId":id, "company":name, "code":code, "metric":metric, "date":day,
                    "value":value, "unit":unit, "threshold":threshold, "direction":direction,
                    "source":source, "price":price, "previous":previous, "reviewed":false,
                    "triggered": triggered
                }),
            )?);
        }
        c.execute(
            "UPDATE desk_market_rules SET checked_day=?,notified_period=? WHERE id=?",
            params![data.last().map(|row| &row.0), sent, id],
        )?;
    }
    Ok(events)
}
fn save_quotes(c: &Connection, name: &str, code: &str, points: Vec<Point>) -> Result<Vec<Value>> {
    let (_, _, currency) = symbol(code)?;
    let old = c
        .query_row(
            "SELECT code,history FROM desk_market_quotes WHERE name=?",
            [name],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let mut history = BTreeMap::new();
    if let Some((bound, raw)) = old {
        if bound != code {
            return Err(conflict("标的已绑定其他证券，不能混用两种行情"));
        }
        for row in serde_json::from_str::<Vec<Point>>(&raw)? {
            history.insert(row.0.clone(), row);
        }
    }
    for point in points {
        history.insert(point.0.clone(), point);
    }
    let history: Vec<_> = history.into_values().rev().take(500).rev().collect();
    c.execute("INSERT INTO desk_market_quotes(name,code,currency,history,updated) VALUES(?,?,?,?,?) ON CONFLICT(name) DO UPDATE SET history=excluded.history,updated=excluded.updated,error=NULL",params![name,code,currency,serde_json::to_string(&history)?,store::now(c)?])?;
    evaluate(c, name, None)
}
fn rule(c: &Connection, v: &Value) -> Result<Vec<Value>> {
    let name = text(v, "name")?;
    let code = text(v, "code")?;
    let bound: Option<String> = c
        .query_row(
            "SELECT code FROM desk_market_quotes WHERE name=?",
            [name],
            |r| r.get(0),
        )
        .optional()?;
    if bound.as_deref() != Some(code) {
        return Err(conflict("行情绑定已变化，请重新选择标的"));
    }
    let metric = text(v, "metric")?;
    let direction = text(v, "direction")?;
    let frequency = text(v, "frequency")?;
    let weeks = v["weeks"]
        .as_i64()
        .filter(|n| (1..=104).contains(n))
        .ok_or_else(|| bad("跟踪周期为 1 至 104 周"))?;
    let threshold = v["threshold"]
        .as_f64()
        .filter(|n| n.is_finite() && n.abs() <= 1e12)
        .ok_or_else(|| bad("请填写有效阈值"))?;
    if !matches!(metric, "收盘价" | "涨跌幅")
        || !matches!(direction, "lt" | "gt")
        || !matches!(frequency, "每天" | "每周" | "每月")
        || metric == "收盘价" && threshold <= 0.0
    {
        return Err(bad("跟踪条件无效"));
    }
    let id = v["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(pe_agent::turn_id);
    let expires = b::next(weeks * 604800000, None)?;
    if v["id"].is_string() {
        // Extending an active rule must not reset its per-period notifications.
        let extended = c.execute(
            "UPDATE desk_market_rules SET weeks=?,expires=?
             WHERE id=? AND name=? AND metric=? AND direction=? AND threshold=?
             AND frequency=? AND enabled AND expires>?",
            params![
                weeks,
                expires,
                id,
                name,
                metric,
                direction,
                threshold,
                frequency,
                store::now(c)?
            ],
        )?;
        if extended == 1 {
            return Ok(vec![]);
        }
        if c.execute(
            "DELETE FROM desk_market_rules WHERE id=? AND name=?",
            params![id, name],
        )? == 0
        {
            return Err(not_found());
        }
    }
    if c.execute("INSERT OR IGNORE INTO desk_market_rules(id,name,metric,direction,threshold,frequency,weeks,expires,enabled) VALUES(?,?,?,?,?,?,?,?,1)",params![id,name,metric,direction,threshold,frequency,weeks,expires])?==0 {
        return Err(conflict("已有相同条件的跟踪规则，请在规则列表中编辑"));
    }
    evaluate(c, name, Some(&id))
}
fn write(
    c: &Connection,
    path: &[&str],
    v: &Value,
    online: bool,
    download: Option<Vec<Point>>,
) -> Result<Vec<Value>> {
    match path {
        ["import"] => save_quotes(
            c,
            text(v, "name")?,
            text(v, "code")?,
            observations(&v["rows"], text(v, "source")?)?,
        ),
        ["quote"] => save_quotes(
            c,
            text(v, "name")?,
            text(v, "code")?,
            download.ok_or_else(|| bad("缺少行情"))?,
        ),
        ["rule"] => rule(c, v),
        ["status"] => {
            let id = text(v, "id")?;
            let name: String = c
                .query_row("SELECT name FROM desk_market_rules WHERE id=?", [id], |r| {
                    r.get(0)
                })
                .optional()?
                .ok_or_else(not_found)?;
            match text(v, "action")? {
                "remove" => {
                    c.execute("DELETE FROM desk_market_rules WHERE id=?", [id])?;
                }
                "pause" => {
                    c.execute("UPDATE desk_market_rules SET enabled=0 WHERE id=?", [id])?;
                }
                "resume" => {
                    if c.execute("UPDATE desk_market_rules SET enabled=1,checked_day=NULL WHERE id=? AND expires>? AND enabled=0",params![id,store::now(c)?])?==0{return Err(conflict("规则已启用或已过期，请刷新检查"));}
                    return evaluate(c, &name, Some(id));
                }
                _ => return Err(bad("未知跟踪操作")),
            }
            Ok(vec![])
        }
        ["schedule"] => {
            let code = text(v, "code")?;
            let enabled = v["enabled"]
                .as_bool()
                .ok_or_else(|| bad("请指定是否订阅"))?;
            let next = if enabled {
                if !online || symbol(code)?.0.is_empty() {
                    return Err(bad("当前无法开启在线行情"));
                }
                Some(b::next(0, Some("17:00"))?)
            } else {
                None
            };
            if c.execute(
                "UPDATE desk_market_quotes SET next_at=?,error=NULL WHERE name=? AND code=?",
                params![next, text(v, "name")?, code],
            )? == 0
            {
                return Err(not_found());
            }
            Ok(vec![])
        }
        ["read"] | ["review"] => {
            let id = text(v, "id")?;
            if c.execute("UPDATE notifications SET read=1,read_at=coalesce(read_at,?1),meta_json=CASE WHEN ?2 THEN json_set(meta_json,'$.reviewed',json('true'),'$.reviewedAt',coalesce(json_extract(meta_json,'$.reviewedAt'),?1)) ELSE meta_json END WHERE id=?3 AND kind='desk-market'",params![store::now(c)?,path==["review"],id])?==0{return Err(not_found());}
            Ok(vec![b::one(
                c,
                &format!("{} WHERE id=?", b::NOTICES),
                [id],
            )?])
        }
        _ => Err(not_found()),
    }
}
pub async fn route(
    a: &App,
    p: &str,
    root: &Path,
    path: &[&str],
    m: &Method,
    _q: &b::Query,
    body: Incoming,
) -> Result<transport::Reply> {
    let online = a.config.enable_web;
    let input = if m == Method::POST {
        transport::payload(body).await?
    } else if m == Method::GET && path.is_empty() {
        Value::Null
    } else {
        return Err(not_found());
    };
    let download = if path == ["quote"] {
        if !online {
            return Err(bad("服务已关闭联网功能"));
        }
        text(&input, "name")?;
        Some(fetch(text(&input, "code")?).await?)
    } else {
        None
    };
    let _guard = a.writes.lock().unwrap();
    a.project(p)?;
    let mut c = store::db(root)?;
    c.execute_batch(SCHEMA)?;
    let tx = c.transaction()?;
    let notices = if m == Method::POST {
        write(&tx, path, &input, online, download)?
    } else {
        vec![]
    };
    let value = snapshot(&tx, online)?;
    tx.commit()?;
    for notice in notices {
        b::emit(a, p, "notification.updated", "notification", &notice);
    }
    Ok(transport::json_response(StatusCode::OK, value))
}

// Called inside the existing project scheduler with the write lock. No
// network requests under the lock. Only explicit subscriptions are eligible.
pub fn tick(a: &App, p: &str, c: &mut Connection) -> Result<()> {
    if !a.config.enable_web || !c.table_exists(None, "desk_market_quotes")? {
        return Ok(());
    }
    let due=b::rows(c,"SELECT json_array(name,code) FROM desk_market_quotes WHERE next_at<=? ORDER BY next_at LIMIT 8",[store::now(c)?])?;
    for row in due {
        let (name, code): (String, String) = serde_json::from_value(row)?;
        let next = b::next(0, Some("17:00"))?;
        c.execute(
            "UPDATE desk_market_quotes SET next_at=? WHERE name=?",
            params![next, name],
        )?;
        let app = a.clone();
        let project = p.to_string();
        b::spawn(a, p, async move {
            let result = fetch(&code).await;
            let _guard = app.writes.lock().unwrap();
            let mut db = store::db(&app.project(&project)?)?;
            let tx = db.transaction()?;
            let current:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM desk_market_quotes WHERE name=? AND code=? AND next_at=?)",params![name,code,next],|r|r.get(0))?;
            if !current {
                return Ok(());
            }
            match result {
                Ok(rows) => {
                    let events = save_quotes(&tx, &name, &code, rows)?;
                    tx.commit()?;
                    for event in events {
                        b::emit(
                            &app,
                            &project,
                            "notification.updated",
                            "notification",
                            &event,
                        );
                    }
                }
                Err(e) => {
                    tx.execute(
                        "UPDATE desk_market_quotes SET error=? WHERE name=?",
                        params![e.to_string(), name],
                    )?;
                    tx.commit()?;
                }
            }
            Ok(())
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn db() -> Result<Connection> {
        let c = Connection::open_in_memory()?;
        c.execute_batch("CREATE TABLE web_settings(key TEXT PRIMARY KEY,value NOT NULL);")?;
        c.execute_batch(include_str!("business.sql"))?;
        c.execute_batch(SCHEMA)?;
        Ok(c)
    }
    fn watch() -> Value {
        json!({"name":"测试标的","code":"00211.HK","metric":"收盘价","direction":"lt","threshold":10.0,"frequency":"每天","weeks":6})
    }
    fn import(c: &Connection, rows: Value) -> Result<Vec<Value>> {
        write(
            c,
            &["import"],
            &json!({"name":"测试标的","code":"00211.HK","source":"local.csv","rows":rows}),
            false,
            None,
        )
    }
    #[test]
    fn daily_bar_uses_close_not_open_and_excludes_unfinished_trading() -> Result<()> {
        let raw = json!({"data":{"sh123456":{"day":[["2023-09-05","10.4","9.9"],["2023-09-06","12","12.5"]]}}});
        let time = "2023-09-06T16:48:00Z".parse()?;
        let bars = parse_provider(&raw, "sh123456", time)?;
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].1, 9.9);
        assert_eq!(
            parse_provider(&raw, "sh123456", time + TimeDelta::hours(1))?.len(),
            2
        );
        assert!(parse_provider(&raw, "sh654321", time).is_err());
        assert!(symbol("123456.SH&callback=x").is_err());
        assert!(symbol("00712.HK").is_ok());
        Ok(())
    }
    #[test]
    fn import_validation_is_atomic_and_rejects_cross_symbol_prices() -> Result<()> {
        let c = db()?;
        for rows in [
            json!([["2024-02-30", 19.3]]),
            json!([["2024-10-01", 7], ["2024-10-01", 5]]),
            json!([["2024-01-01", 10], ["2024-01-02", 0]]),
            json!([["2999-10-01", 13]]),
        ] {
            assert!(import(&c, rows).is_err());
        }
        assert_eq!(snapshot(&c, false)?["series"], json!([]));
        import(&c, json!([["2024-01-02", 13], ["2024-01-01", 12]]))?;
        assert!(save_quotes(
            &c,
            "测试标的",
            "002100.SH",
            vec![("2024-01-03".into(), 10.0, "x".into())]
        )
        .is_err());
        let s = snapshot(&c, false)?;
        assert_eq!(s["series"][0]["currency"], "港元");
        assert_eq!(s["series"][0]["history"][0][0], "2024-01-01");
        assert!(write(
            &c,
            &["schedule"],
            &json!({"name":"测试标的","code":"00211.HK","enabled":true}),
            false,
            None
        )
        .is_err());
        Ok(())
    }
    #[test]
    fn one_threshold_event_per_period_read_review_and_pause_are_independent() -> Result<()> {
        let c = db()?;
        import(&c, json!([["2024-01-02", 9], ["2024-01-03", 10]]))?;
        let mut spec = watch();
        spec["frequency"] = json!("每周");
        assert!(rule(&c, &spec)?.is_empty()); // no historical replay, strict inequality
        assert!(rule(&c, &spec).is_err());
        let events = import(
            &c,
            json!([["2024-01-04", 8], ["2024-01-05", 7], ["2024-01-08", 9]]),
        )?;
        assert_eq!(events.len(), 2);
        assert!(import(&c, json!([["2024-01-08", 9]]))?.is_empty());
        let id = &events[0]["id"];
        let read = write(&c, &["read"], &json!({"id":id}), false, None)?;
        assert_eq!(read[0]["read"], true);
        assert_eq!(read[0]["meta"]["reviewed"], false);
        let resolved = write(&c, &["review"], &json!({"id":id}), false, None)?;
        assert_eq!(resolved[0]["meta"]["reviewed"], true);
        let rid = &events[0]["meta"]["ruleId"];
        for action in ["pause", "resume", "remove"] {
            let changes = write(
                &c,
                &["status"],
                &json!({"action":action,"id":rid}),
                false,
                None,
            )?;
            if action == "pause" {
                assert!(import(&c, json!([["2024-02-15", 7], ["2024-02-27", 8]]))?.is_empty());
            }
            if action == "resume" {
                assert_eq!(changes.len(), 1);
            }
        }
        assert_eq!(snapshot(&c, false)?["notices"].as_array().unwrap().len(), 3);
        assert_eq!(snapshot(&c, false)?["rules"], json!([]));
        Ok(())
    }
    #[test]
    fn progress_is_opt_in_and_never_suppresses_a_later_crossing() -> Result<()> {
        let c = db()?;
        let mut spec = watch();
        spec["frequency"] = json!("每周");
        import(&c, json!([["2024-01-02", 11]]))?;
        assert!(rule(&c, &spec)?.is_empty());
        c.execute(
            "INSERT INTO web_settings(key,value) VALUES('desk.state',?)",
            [json!({"settings":{"quiet":false}}).to_string()],
        )?;
        // Changing the preference does not replay yesterday's observation.
        assert!(import(&c, json!([["2024-01-02", 11]]))?.is_empty());
        let events = import(&c, json!([["2024-01-03", 10]]))?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["level"], "info");
        assert_eq!(events[0]["meta"]["triggered"], false);
        assert!(events[0]["body"].as_str().unwrap().contains("尚未低于"));
        spec["id"] = events[0]["meta"]["ruleId"].clone();
        spec["weeks"] = json!(8);
        assert!(rule(&c, &spec)?.is_empty());
        assert_eq!(snapshot(&c, false)?["rules"][0]["weeks"], 8);
        assert!(import(&c, json!([["2024-01-04", 11]]))?.is_empty());
        let alerts = import(&c, json!([["2024-01-05", 8]]))?;
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["meta"]["triggered"], true);
        assert_eq!(alerts[0]["level"], "warning");
        assert!(import(&c, json!([["2024-01-05", 8]]))?.is_empty());
        let events = import(&c, json!([["2024-01-08", 14], ["2024-01-15", 13]]))?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["meta"]["date"], "2024-01-15");
        c.execute(
            "UPDATE web_settings SET value=?",
            [json!({"settings":{"quiet":true}}).to_string()],
        )?;
        assert!(import(&c, json!([["2024-01-22", 11]]))?.is_empty());
        let alerts = import(&c, json!([["2024-01-23", 7]]))?;
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0]["meta"]["triggered"], true);
        Ok(())
    }
    #[test]
    fn move_percentage_needs_real_previous_observation_and_expiry_stops_emission() -> Result<()> {
        let c = db()?;
        import(&c, json!([["2024-01-02", 10]]))?;
        let mut spec = watch();
        spec["metric"] = json!("涨跌幅");
        spec["threshold"] = json!(-10);
        assert!(rule(&c, &spec)?.is_empty());
        assert!(import(&c, json!([["2024-01-03", 9]]))?.is_empty());
        let events = import(&c, json!([["2024-01-04", 7.2]]))?;
        assert_eq!(events[0]["meta"]["value"], -20.0);
        c.execute("UPDATE desk_market_rules SET expires='2000-01-01'", [])?;
        assert!(import(&c, json!([["2024-01-05", 6]]))?.is_empty());
        Ok(())
    }
}
