use crate::{bad, not_found, App};
use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{stream, TryStreamExt};
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    header, HeaderMap, Response, StatusCode,
};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    io,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::broadcast,
};
use tokio_util::io::ReaderStream;
pub type Body = UnsyncBoxBody<Bytes, io::Error>;
pub type Reply = Response<Body>;
pub(crate) fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never: Infallible| match never {})
        .boxed_unsync()
}
pub fn json_response(code: StatusCode, v: Value) -> Reply {
    Response::builder()
        .status(code)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(full(v.to_string()))
        .unwrap()
}
pub async fn bytes(body: Incoming, max: usize) -> Result<Bytes> {
    Limited::new(body, max)
        .collect()
        .await
        .map(|v| v.to_bytes())
        .map_err(|_| crate::problem(StatusCode::PAYLOAD_TOO_LARGE, "请求体超限或读取失败"))
}
pub async fn payload(body: Incoming) -> Result<Value> {
    let raw = bytes(body, 1 << 20).await?;
    if raw.is_empty() {
        return Ok(json!({}));
    }
    let v: Value = serde_json::from_slice(&raw).map_err(|_| bad("需要有效 JSON"))?;
    if !v.is_object() {
        return Err(bad("需要 JSON 对象"));
    }
    Ok(v)
}
pub fn name(s: &str) -> Result<&str> {
    if s.is_empty()
        || s.starts_with('.')
        || s.contains(['/', '\\', ':'])
        || s.chars().any(char::is_control)
        || s.len() > 255
    {
        return Err(bad("文件名或标识无效"));
    }
    Ok(s)
}
pub fn relative(s: &str) -> Result<&Path> {
    if s.is_empty()
        || s.contains(['\\', '\0'])
        || s.split('/').any(|v| name(v).is_err())
        || Path::new(s)
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(bad("无效相对路径"));
    }
    Ok(Path::new(s))
}
pub fn inside(root: &Path, rel: &str) -> Result<PathBuf> {
    let path = root.join(relative(rel)?).canonicalize()?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(not_found());
    }
    Ok(path)
}
fn mime(p: &Path) -> &'static str {
    match p
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "txt" | "md" => "text/plain; charset=utf-8",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsm" => "application/vnd.ms-excel.sheet.macroenabled.12",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "wasm" => "application/wasm",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}
fn range(s: &str, size: u64) -> Option<(u64, u64)> {
    if size == 0 {
        return None;
    }
    let (a, b) = s.strip_prefix("bytes=")?.split_once('-')?;
    if a.is_empty() {
        let n = b.parse::<u64>().ok()?;
        return (n > 0).then(|| (size.saturating_sub(n), size - 1));
    }
    let a = a.parse::<u64>().ok()?;
    let b = if b.is_empty() {
        size - 1
    } else {
        b.parse::<u64>().ok()?.min(size - 1)
    };
    (a <= b).then_some((a, b))
}
pub async fn file(p: &Path, display: &Path, h: &HeaderMap, download: bool) -> Result<Reply> {
    let mut f = tokio::fs::File::open(p).await?;
    let size = f.metadata().await?.len();
    let mut builder = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CONTENT_TYPE, mime(display));
    if download {
        builder = builder.header(
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename*=UTF-8''{}",
                crate::encode(
                    display
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file")
                )
            ),
        );
    }
    let length = if let Some(r) = h.get(header::RANGE) {
        let Some((a, b)) = r.to_str().ok().and_then(|s| range(s, size)) else {
            return Ok(builder
                .status(416)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(full(Bytes::new()))?);
        };
        f.seek(io::SeekFrom::Start(a)).await?;
        builder = builder
            .status(206)
            .header(header::CONTENT_RANGE, format!("bytes {a}-{b}/{size}"));
        b - a + 1
    } else {
        size
    };
    let body =
        StreamBody::new(ReaderStream::new(f.take(length)).map_ok(Frame::data)).boxed_unsync();
    Ok(builder.header(header::CONTENT_LENGTH, length).body(body)?)
}
pub fn sse(app: &App, project: &str, session: Option<&str>) -> Result<Reply> {
    let guard = app.live.lock().unwrap();
    let rx = app.bus.subscribe();
    let first = session
        .map(|id| crate::chat::snapshot_locked(app, project, id, &guard))
        .transpose()?;
    drop(guard);
    let p = project.to_owned();
    let id = session.map(str::to_owned);
    let hello = id.is_none();
    let stream = stream::unfold(
        (hello, first, rx, p, id),
        |(mut hello, mut first, mut rx, p, id)| async move {
            let frame = loop {
                if hello {
                    hello = false;
                    break ": connected\n\n".into();
                }
                if let Some(mut snap) = first.take() {
                    snap["type"] = json!("snapshot");
                    break format!("data: {snap}\n\n");
                }
                match tokio::time::timeout(Duration::from_secs(15), rx.recv()).await {
                    Err(_) => break ": heartbeat\n\n".into(),
                    Ok(Ok(e)) if e.project == p && e.session == id => {
                        break format!("data: {}\n\n", e.data)
                    }
                    Ok(Ok(_)) => continue,
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => return None,
                    Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                }
            };
            Some((
                Ok::<_, io::Error>(Frame::data(Bytes::from(frame))),
                (hello, first, rx, p, id),
            ))
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("X-Accel-Buffering", "no")
        .body(StreamBody::new(stream).boxed_unsync())
        .context("SSE 响应")
}
