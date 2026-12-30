//! Drive the actual HTTP/SQLite/SpreadsheetML path without a model service.
use anyhow::{Context, Result};
use pe_agent::CancellationToken;
use pe_excel::Workbook;
use pe_server::{App, Config};
use serde_json::{json, Value};
use std::io::Cursor;
use tokio::net::TcpListener;

fn edit(cell: &str, before: f64, after: f64) -> Value {
    json!({"ref":format!("经营模型!{cell}"),"before":before,"after":after,"label":"预测假设","unit":"%",
           "sources":[{"kind":"assumption","label":"输入","location":cell,"excerpt":"人工试算"}]})
}
fn proposal(s: &Value) -> Value {
    json!({"event":{"goal":"经营模型!D8","changes":[edit("D7",0.35,0.4),edit("D12",0.18,0.2)],"accepted":["经营模型!D7"]},
       "baseVersion":s["version"],"baseSha256":s["sha256"],"expectedTarget":566.4,"seq":s["events"].as_array().unwrap().len()})
}

#[tokio::test]
async fn desk_book_partial_approval_then_rollback_survives_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let app = App::open(Config {
        data_dir: dir.path().into(),
        enable_web: false,
        ..Config::default()
    })?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/api/desk-book", listener.local_addr()?);
    let stop = CancellationToken::new();
    let task = tokio::spawn(app.serve(listener, stop.clone()));
    let client = reqwest::Client::builder().no_proxy().build()?;
    let data = include_bytes!("../../../fixtures/星河科技经营模型_虚构演示.xlsx");
    let open = || {
        client
            .post(format!("{base}/open?name=trial.xlsx"))
            .body(data.as_slice())
    };
    assert_eq!(
        open()
            .header("Origin", "https://elsewhere.example")
            .send()
            .await?
            .status(),
        403
    );
    let initial: Value = open().send().await?.error_for_status()?.json().await?;
    let id = initial["id"].as_str().context("working id")?;
    assert_eq!(initial["version"], 1);
    let rows: Value = client
        .get(&base)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(rows[0]["id"], id);
    let url = format!("{base}/{id}");
    let save = |v: &Value| client.post(format!("{url}/decisions")).json(v).send();
    let committed = proposal(&initial);
    for (key, before) in [("C7", 0.38), ("D6", 1416.)] {
        let mut forged = committed.clone();
        forged["event"]["changes"][0] = edit(key, before, 0.4);
        forged["event"]["accepted"][0] = json!(format!("经营模型!{key}"));
        assert_eq!(save(&forged).await?.status(), 400);
    }
    let mut wrong = committed.clone();
    wrong["expectedTarget"] = json!(1);
    assert_eq!(save(&wrong).await?.status(), 409);
    let mut duplicate = committed.clone();
    duplicate["event"]["accepted"] = json!(["经营模型!D7", "经营模型!D7"]);
    assert_eq!(save(&duplicate).await?.status(), 400);
    let mut lost = committed.clone();
    lost["event"]["noticeId"] = json!("superseded");
    assert_eq!(save(&lost).await?.status(), 409);

    let filings_url = format!("{base}/filings");
    let empty: Value = client
        .get(&filings_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let data_request = json!({"revision":empty["revision"],"raw":json!({"rows":[],"alerts":[],"threshold":4.5}).to_string()});
    let write = || client.post(&filings_url).json(&data_request).send();
    assert_eq!(write().await?.status(), 200);
    assert_eq!(write().await?.status(), 409);
    let latest: Value = client
        .get(&filings_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(latest["raw"], data_request["raw"]);
    let response = save(&committed).await?;
    let status = response.status();
    let second: Value = response.json().await?;
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["version"], 2);
    assert_eq!(second["events"][0]["receipt"]["target"], "566.4");
    assert_eq!(save(&committed).await?.status(), 409);
    let file = |n: u32| client.get(format!("{url}/{n}")).send();
    let downloaded = file(2).await?.error_for_status()?;
    assert!(downloaded.headers()["content-disposition"]
        .to_str()?
        .contains("v1%2E1%2Exlsx"));
    let copy = downloaded.bytes().await?;
    let wb = Workbook::read(Cursor::new(copy))?;
    for (coord, want) in [("D7", "0.4"), ("D12", "0.18"), ("D8", "566.4")] {
        let r = format!("经营模型!{coord}").parse().unwrap();
        let cell = wb.cell(&r).context("working cell")?;
        assert_eq!(cell.value.text(), want);
        assert_eq!(cell.formula.is_some(), coord == "D8");
    }
    let mut restore = proposal(&second);
    restore["event"] = json!({"goal":"经营模型!D8","restore":0});
    let third: Value = save(&restore).await?.error_for_status()?.json().await?;
    assert_eq!(third["version"], 3);
    assert_eq!(third["sha256"], initial["sha256"]);
    assert_eq!(
        file(3).await?.error_for_status()?.bytes().await?.as_ref(),
        data
    );
    assert_eq!(
        file(1).await?.error_for_status()?.bytes().await?.as_ref(),
        data
    );
    assert_eq!(save(&committed).await?.status(), 409);
    let mut reject = proposal(&third);
    reject["event"]["accepted"] = json!([]);
    let rejected: Value = save(&reject).await?.error_for_status()?.json().await?;
    assert_eq!(rejected["version"], 3);
    assert_eq!(save(&reject).await?.status(), 409);
    let reopened: Value = open().send().await?.error_for_status()?.json().await?;
    assert_eq!(reopened, rejected);
    assert_eq!(reopened["events"].as_array().unwrap().len(), 3);
    stop.cancel();
    task.await??;
    Ok(())
}
