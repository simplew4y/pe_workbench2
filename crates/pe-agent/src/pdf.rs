use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct Process {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
type PageKey = (String, u32, u64, u64);
pub(crate) struct Pdf {
    python: PathBuf,
    process: Option<Process>,
    pages: VecDeque<(PageKey, Value)>,
}
impl Pdf {
    pub fn new(python: PathBuf) -> Self {
        Self {
            python,
            process: None,
            pages: VecDeque::new(),
        }
    }
    pub fn read(&mut self, id: &str, version: u32, path: &Path, args: &Value) -> Result<Value> {
        let key = (
            id.to_owned(),
            version,
            args["page"].as_u64().unwrap_or(1),
            args["offset"].as_u64().unwrap_or(0),
        );
        let cache = args["mode"] == "page";
        if cache {
            if let Some(pos) = self.pages.iter().position(|(k, _)| k == &key) {
                let entry = self.pages.remove(pos).unwrap();
                let value = entry.1.clone();
                self.pages.push_back(entry);
                return Ok(value);
            }
        }
        if self.process.is_none() {
            let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/pdf_worker.py");
            let mut child = Command::new(&self.python)
                .arg("-u")
                .arg(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .context("启动本地 PDF worker")?;
            self.process = Some(Process {
                input: child.stdin.take().unwrap(),
                output: BufReader::new(child.stdout.take().unwrap()),
                child,
            });
        }
        let p = self.process.as_mut().unwrap();
        let mut request = args.clone();
        request["blob"] = json!(path);
        let exchange = (|| -> Result<Value> {
            serde_json::to_writer(&mut p.input, &request)?;
            p.input.write_all(b"\n")?;
            p.input.flush()?;
            let mut line = String::new();
            ensure!(p.output.read_line(&mut line)? > 0, "PDF worker 已退出");
            Ok(serde_json::from_str(&line)?)
        })();
        let reply = match exchange {
            Ok(v) => v,
            Err(e) => {
                self.process = None;
                return Err(e);
            }
        };
        ensure!(reply["ok"] == true, "PDF 读取失败：{}", reply["error"]);
        let v = reply["value"].clone();
        if cache {
            if self.pages.len() == 128 {
                self.pages.pop_front();
            }
            self.pages.push_back((key, v.clone()));
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_worker_reuses_process_and_keys_cached_pages_by_version_and_offset() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"));
        let dir = tempfile::tempdir_in(base.join("../../target")).unwrap();
        let a = base.join("tests/fixtures/brief.pdf");
        let b = dir.path().join("updated.pdf");
        std::fs::write(
            &b,
            std::fs::read_to_string(&a)
                .unwrap()
                .replace("Revenue 100", "Revenue 200"),
        )
        .unwrap();
        let mut pdf = Pdf::new(
            std::env::var_os("PYTHON_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| crate::AgentConfig::new(dir.path(), "p", "s").python),
        );
        let req = json!({"mode":"page","page":1});
        let first = pdf.read("brief", 1, &a, &req).unwrap();
        assert!(first["text"].as_str().unwrap().contains("Revenue 100"));
        let pid = pdf.process.as_ref().unwrap().child.id();
        assert_eq!(
            pdf.read("brief", 1, &dir.path().join("no-file"), &req)
                .unwrap(),
            first
        );
        let slice = pdf
            .read("brief", 1, &a, &json!({"mode":"page","page":1,"offset":8}))
            .unwrap();
        assert!(slice["text"].as_str().unwrap().starts_with("100"));
        let newer = pdf.read("brief", 2, &b, &req).unwrap();
        assert!(newer["text"].as_str().unwrap().contains("Revenue 200"));
        assert_eq!(pid, pdf.process.as_ref().unwrap().child.id());
    }
}
