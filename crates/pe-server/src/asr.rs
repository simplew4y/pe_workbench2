use crate::{bad, business, materials, not_found, store, transport, App, Config};
use anyhow::{Context, Result};
use hyper::StatusCode;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
pub fn endpoint(cfg: &Config) -> Result<url::Url> {
    let base = cfg
        .asr_api_base
        .as_deref()
        .context("开启转写需要 PE_ASR_API_BASE")?;
    let mut url = url::Url::parse(base)?;
    anyhow::ensure!(
        url.scheme() == "https"
            || (url.scheme() == "http"
                && url
                    .host_str()
                    .is_some_and(|s| matches!(s, "localhost" | "127.0.0.1" | "[::1]"))),
        "转写服务需要 HTTPS 或回环地址"
    );
    anyhow::ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "转写地址不可携带凭据或参数"
    );
    let path = url.path().trim_end_matches('/');
    if !path.ends_with("/audio/transcriptions") {
        url.set_path(&format!("{path}/audio/transcriptions"));
    }
    Ok(url)
}
fn audio(id: &str) -> bool {
    Path::new(id)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "mp3" | "wav" | "m4a" | "ogg" | "webm" | "flac" | "mp4"
            )
        })
}
fn stamp(seconds: f64) -> String {
    let ms = (seconds.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3600000,
        (ms / 60000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}
pub fn summary(c: &Connection, id: &str, v: u32, full: bool) -> Result<Value> {
    if !audio(id) {
        return Ok(Value::Null);
    }
    let configured = c.query_row(
        "SELECT value FROM web_settings WHERE key='asr_enabled'",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    let raw:Option<(String,String,String,String,String)>=c.query_row("SELECT status,content,segments,error,updated_at FROM material_asr WHERE material_id=? AND version=?",params![id,v],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    let (status, text, segments, error, at) = raw.unwrap_or_else(|| {
        (
            "idle".into(),
            String::new(),
            "[]".into(),
            String::new(),
            String::new(),
        )
    });
    let segments: Vec<Value> = serde_json::from_str(&segments)?;
    let active = matches!(status.as_str(), "queued" | "running");
    let mut result = json!({"materialId":id,"version":v,"configured":configured,"supported":true,"status":if configured{&status}else{"disabled"},"active":active,"canStart":configured&&!active,"chars":text.chars().count(),"hasContent":!text.is_empty(),"hasSrt":!segments.is_empty(),"error":error,"updatedAt":at});
    if full {
        let mut captions = vec![];
        for s in &segments {
            if let (Some(from), Some(to), Some(line)) =
                (s["start"].as_f64(), s["end"].as_f64(), s["text"].as_str())
            {
                captions.push(format!(
                    "{}\n{} --> {}\n{}",
                    captions.len() + 1,
                    stamp(from),
                    stamp(to),
                    line.trim()
                ));
            }
        }
        result["text"] = json!(text);
        result["content"] = json!(text);
        result["segments"] = json!(segments);
        result["srt"] = json!(captions.join("\n\n"));
    }
    Ok(result)
}
async fn transcribe(cfg: &Config, path: &Path, name: &str) -> Result<(String, Value)> {
    let url = endpoint(cfg)?;
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(300));
    if url.scheme() == "http" {
        builder = builder.no_proxy();
    }
    let boundary = format!("pe-asr-{}", pe_agent::turn_id());
    let mut body=format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\nverbose_json\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",crate::encode(name)).into_bytes();
    body.extend(tokio::fs::read(path).await?);
    body.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut request = builder
        .build()?
        .post(url)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    if let Some(key) = &cfg.asr_api_key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await?;
    anyhow::ensure!(
        response.status().is_success(),
        "转写服务返回 HTTP {}",
        response.status()
    );
    let v: Value = response.json().await?;
    let text = v["text"].as_str().context("转写响应缺少 text")?;
    Ok((
        text.into(),
        json!(v["segments"].as_array().cloned().unwrap_or_default()),
    ))
}
fn updated(a: &App, p: &str, root: &Path, id: &str, v: u32) -> Result<()> {
    let visible =
        store::db(root)?.query_row("SELECT visible FROM web_materials WHERE id=?", [id], |r| {
            r.get::<_, bool>(0)
        })?;
    if visible {
        a.emit(
            p,
            None,
            json!({"type":"material.updated","version":v,"asr":summary(&store::db(root)?,id,v,false)?,"material":materials::record(root,p,id)?}),
        );
    }
    Ok(())
}
fn disabled() -> transport::Reply {
    transport::json_response(
        StatusCode::NOT_FOUND,
        json!({"error":"语音转写未启用","code":"disabled"}),
    )
}
pub fn content(
    a: &App,
    p: &str,
    root: &Path,
    id: &str,
    version: u32,
    format: &str,
) -> Result<transport::Reply> {
    if !a.config.asr_enabled {
        return Ok(disabled());
    }
    materials::blob(root, p, id, Some(version))?;
    let s = summary(&store::db(root)?, id, version, true)?;
    if s["status"] != "ready" {
        return Err(not_found());
    }
    let (field, ext) = match format {
        "txt" | "text" => ("content", "txt"),
        "srt" => ("srt", "srt"),
        _ => return Err(bad("未知转写格式")),
    };
    Ok(hyper::Response::builder()
        .header("content-type", "text/plain; charset=utf-8")
        .header(
            "content-disposition",
            format!("attachment; filename*=UTF-8''{}.{}", crate::encode(id), ext),
        )
        .body(transport::full(s[field].as_str().unwrap_or("").to_owned()))?)
}
pub fn route(
    a: &App,
    p: &str,
    root: &Path,
    id: &str,
    requested: Option<u32>,
    post: bool,
    body: Value,
) -> Result<transport::Reply> {
    if !a.config.asr_enabled {
        return Ok(disabled());
    }
    let version = if let Some(v) = body.get("version") {
        Some(
            v.as_u64()
                .and_then(|n| n.try_into().ok())
                .ok_or_else(|| bad("版本号无效"))?,
        )
    } else {
        requested
    };
    let (_, path, v) = materials::blob(root, p, id, version)?;
    if !audio(id) {
        return Err(bad("需要音频材料"));
    }
    let mut c = store::db(root)?;
    if !post {
        return Ok(transport::json_response(
            StatusCode::OK,
            summary(&c, id, v, true)?,
        ));
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = summary(&tx, id, v, true)?;
    if existing["active"] == true || (existing["status"] == "ready" && body["force"] != true) {
        return Ok(transport::json_response(
            StatusCode::ACCEPTED,
            json!({"ok":true,"asr":existing}),
        ));
    }
    tx.execute("INSERT INTO material_asr(material_id,version,status,updated_at) VALUES(?,?,'queued',?) ON CONFLICT(material_id,version) DO UPDATE SET status='queued',content='',segments='[]',error='',updated_at=excluded.updated_at",params![id,v,store::now(&tx)?])?;
    let queued = summary(&tx, id, v, true)?;
    tx.commit()?;
    updated(a, p, root, id, v)?;
    let (app, p2, root, id) = (a.clone(), p.to_string(), root.to_owned(), id.to_owned());
    business::spawn(a, p, async move {
        let c = store::db(&root)?;
        c.execute("UPDATE material_asr SET status='running',updated_at=? WHERE material_id=? AND version=?",params![store::now(&c)?,id,v])?;
        updated(&app, &p2, &root, &id, v)?;
        let result = tokio::select! {_=app.stop.cancelled()=>Err(anyhow::anyhow!("服务停止，转写中断")),r=transcribe(&app.config,&path,&id)=>r};
        let (status, text, segments, error) = match result {
            Ok((s, list)) => ("ready", s, list, String::new()),
            Err(e) => ("failed", String::new(), json!([]), e.to_string()),
        };
        c.execute("UPDATE material_asr SET status=?,content=?,segments=?,error=?,updated_at=? WHERE material_id=? AND version=?",params![status,text,segments.to_string(),error,store::now(&c)?,id,v])?;
        updated(&app, &p2, &root, &id, v)
    });
    Ok(transport::json_response(
        StatusCode::ACCEPTED,
        json!({"ok":true,"asr":queued}),
    ))
}
