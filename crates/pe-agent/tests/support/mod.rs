use pe_agent::{AgentConfig, EventSink, ResearchAgent, StreamEvent};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::Notify,
};
pub const APPROVE: &str = r#"{"pass":true,"issues":[]}"#;
pub const REJECT: &str = r#"{"pass":false,"issues":["遗漏应收和存货的剩余金额，请补全"]}"#;
pub fn root() -> tempfile::TempDir {
    tempfile::tempdir_in(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .canonicalize()
            .unwrap(),
    )
    .unwrap()
}
pub fn book() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/甲公司经营简表.xlsx")
}
pub fn events() -> (EventSink, Arc<Mutex<Vec<StreamEvent>>>) {
    let xs = Arc::new(Mutex::new(vec![]));
    let log = xs.clone();
    (Arc::new(move |e| log.lock().unwrap().push(e)), xs)
}

pub struct Script {
    frames: Vec<Value>,
    json_endpoint: Option<(&'static str, Value)>,
    done: bool,
    response: Option<&'static [u8]>,
    pub hold: Option<Arc<Notify>>,
}
fn delta(v: Value) -> Value {
    json!({"choices":[{"index":0,"delta":v,"finish_reason":null}]})
}
fn end(reason: &str) -> Value {
    json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]})
}
fn usage() -> Value {
    json!({"choices":[],"usage":{"prompt_tokens":15,"completion_tokens":5,"prompt_cache_hit_tokens":7}})
}
impl Script {
    pub fn endpoint(path: &'static str, reply: Value) -> Self {
        Self {
            frames: vec![],
            json_endpoint: Some((path, reply)),
            response: None,
            done: true,
            hold: None,
        }
    }

    pub fn checked(quote: &str) -> Self {
        Self::text(&json!({"checks":[{"id":1,"state":"fixed","quote":quote,"reason":"有关限制已写入相应表述。"}]}).to_string())
    }
    pub fn text(s: &str) -> Self {
        let i = s.char_indices().nth(2).map_or(s.len(), |(n, _)| n);
        Self {
            json_endpoint: None,
            response: None,
            frames: vec![
                delta(json!({"content":&s[..i]})),
                delta(json!({"content":&s[i..]})),
                end("stop"),
                usage(),
            ],
            done: true,
            hold: None,
        }
    }
    pub fn calls(tools: Vec<(&str, Value)>, reason: &str) -> Self {
        let mut first = Vec::new();
        let mut last = Vec::new();
        for (i, (name, a)) in tools.into_iter().enumerate() {
            let args = a.to_string();
            let j = args.char_indices().nth(3).map_or(args.len(), |(i, _)| i);
            first.push(json!({"index":i,"type":"function","id":format!("call-{i}"),"function":{"name":name,"arguments":&args[..j]}}));
            last.push(json!({"index":i,"function":{"arguments":&args[j..]}}));
        }
        Self {
            json_endpoint: None,
            response: None,
            frames: vec![
                delta(json!({"reasoning_content":reason})),
                delta(json!({"reasoning_content":"。","tool_calls":first})),
                delta(json!({"tool_calls":last})),
                end("tool_calls"),
                usage(),
            ],
            done: true,
            hold: None,
        }
    }
    pub fn cut() -> Self {
        Self {
            json_endpoint: None,
            response: None,
            frames: vec![delta(json!({"content":APPROVE}))],
            done: false,
            hold: None,
        }
    }
    pub fn without_done(mut self) -> Self {
        self.done = false;
        self
    }
    pub fn raw(response: &'static [u8]) -> Self {
        Self {
            response: Some(response),
            ..Self::cut()
        }
    }
    pub fn disconnected() -> Self {
        Self::raw(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 800\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"incomplete\"}}]}\n\n")
    }
    pub fn reasoning_cutoff() -> Self {
        Self {
            frames: vec![
                delta(json!({"reasoning_content":"private-thought"})),
                end("length"),
                json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":16384,
                    "completion_tokens_details":{"reasoning_tokens":16384}}}),
            ],
            ..Self::text("")
        }
    }
    pub fn truncated() -> Self {
        Self {
            json_endpoint: None,
            response: None,
            frames: vec![delta(json!({"content":APPROVE})), end("length"), usage()],
            done: true,
            hold: None,
        }
    }
}
pub struct Mock {
    pub endpoint: String,
    requests: Arc<Mutex<Vec<Value>>>,
    job: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.job.abort();
    }
}
impl Mock {
    pub async fn new(scripts: Vec<Script>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/chat/completions", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));
        let saved = requests.clone();
        let job = tokio::spawn(async move {
            let mut scripts = VecDeque::from(scripts);
            while let Ok((socket, _)) = listener.accept().await {
                let (read, mut write) = socket.into_split();
                let mut read = BufReader::new(read);
                let mut line = String::new();
                let mut length = 0;
                let mut target = String::new();
                loop {
                    line.clear();
                    if read.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    if line.starts_with("POST ") {
                        target = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut buf = vec![0; length];
                read.read_exact(&mut buf).await.unwrap();
                saved
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(&buf).unwrap());
                let Some(script) = scripts.pop_front() else {
                    let _=write.write_all(b"HTTP/1.1 503 Unscripted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    continue;
                };
                if let Some(response) = script.response {
                    let _ = write.write_all(response).await;
                    continue;
                }
                if let Some((expected, reply)) = &script.json_endpoint {
                    assert_eq!(&target, expected);
                    let json = reply.to_string();
                    let header=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",json.len());
                    write.write_all(header.as_bytes()).await.unwrap();
                    write.write_all(json.as_bytes()).await.unwrap();
                    continue;
                }
                tokio::spawn(async move {
                    let headers=b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n: hello\r\n\r\n";
                    if write.write_all(headers).await.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(4)).await;
                    for (i, frame) in script.frames.iter().enumerate() {
                        let s = format!("data: {frame}\r\n\r\n");
                        let j = s
                            .char_indices()
                            .find(|(_, c)| !c.is_ascii())
                            .map_or(s.len() / 2, |(i, _)| i + 1);
                        if write.write_all(&s.as_bytes()[..j]).await.is_err() {
                            return;
                        }
                        tokio::task::yield_now().await;
                        if write.write_all(&s.as_bytes()[j..]).await.is_err() {
                            return;
                        }
                        if i == 0 {
                            if let Some(g) = &script.hold {
                                g.notified().await;
                            } else {
                                tokio::time::sleep(Duration::from_millis(3)).await;
                            }
                        }
                    }
                    if script.done {
                        let _ = write.write_all(b"data: [DONE]\r\n\r\n").await;
                    }
                });
            }
        });
        Self {
            endpoint,
            requests,
            job,
        }
    }
    pub fn config(&self, root: &Path) -> AgentConfig {
        let mut c = AgentConfig::new(root, "test", "session");
        c.endpoint = self.endpoint.clone();
        c.timeout = Duration::from_secs(5);
        c
    }
    pub fn agent(&self, root: &Path) -> ResearchAgent {
        ResearchAgent::open(self.config(root)).unwrap()
    }
    pub fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}
