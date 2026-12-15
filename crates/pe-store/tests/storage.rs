use pe_core::*;
use pe_store::*;
use rusqlite::Connection;
use std::{
    fs,
    io::{Cursor, Read},
    sync::{Arc, Barrier},
    thread,
};
use tempfile::tempdir;
fn fact(id: &str, mat: &MaterialId, version: u32) -> Fact {
    Fact {
        fact_id: id.into(),
        material_id: mat.clone(),
        material_version: version,
        locator: "IS!B2".into(),
        entity: "甲公司".into(),
        metric: "营业收入".into(),
        period: Period::Annual(2024),
        basis_type: BasisType::Actual,
        quantity: Quantity {
            value: Decimal::from(100),
            unit: Unit::YiYuan,
            currency: Currency::Cny,
        },
        source_kind: SourceKind::WorkbookCell,
        origin: CellOrigin {
            table: "IS".into(),
            row: 2,
            col: 2,
            row_label: "营业收入".into(),
            headers: vec!["2024".into()],
            measure: Measure::Amount,
            raw_text: "100".into(),
            page: None,
            report_period: None,
            bbox: None,
        },
    }
}
#[test]
fn streaming_hash_is_chunked_and_exact() {
    struct Observe {
        r: Cursor<Vec<u8>>,
        max: usize,
    }
    impl Read for Observe {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.max = self.max.max(b.len());
            self.r.read(b)
        }
    }
    let data = vec![b'a'; 1_000_000];
    let mut src = Observe {
        r: Cursor::new(data.clone()),
        max: 0,
    };
    let mut out = vec![];
    let (sha, n) = hash_stream(&mut src, &mut out).unwrap();
    assert_eq!(
        sha,
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
    assert_eq!(n, 1_000_000);
    assert_eq!(src.max, 65536);
    assert_eq!(out, data);
}
#[test]
fn versions_fts_isolation_and_rollbacks() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("work.db");
    let f = dir.path().join("upload");
    let p = ProjectId::from("p");
    let q = ProjectId::from("q");
    let m = MaterialId::from("m");
    let mut s = Store::open(&db).unwrap();
    for id in [&p, &q] {
        s.create_project(id, "test", ".").unwrap()
    }
    fs::write(&f, b"first").unwrap();
    let first = s.import_material(&p, &m, "model", "xlsx", &f).unwrap();
    assert_eq!(first.version, 1);
    assert_eq!(
        s.import_material(&p, &m, "model", "xlsx", &f)
            .unwrap()
            .version,
        1
    );
    assert!(s.import_material(&q, &m, "other", "xlsx", &f).is_err());
    assert!(s.material_version(&q, &m, 1).unwrap().is_none());
    let a = fact("sales", &m, 1);
    s.write_facts(&p, std::slice::from_ref(&a)).unwrap();
    let query = FactQuery {
        text: Some("营业"),
        metric: Some("营业收入"),
        period: Some(&Period::Annual(2024)),
        ..Default::default()
    };
    assert_eq!(s.query_facts(&p, &query).unwrap()[0].fact, a);
    assert!(s.query_facts(&q, &query).unwrap().is_empty());
    assert!(s.write_facts(&q, std::slice::from_ref(&a)).is_err());
    let mut prohibited = a.clone();
    prohibited.source_kind = SourceKind::SearchLead;
    assert!(s.write_facts(&p, &[a.clone(), prohibited]).is_err());
    assert_eq!(s.query_facts(&p, &query).unwrap()[0].fact_version, 1);
    fs::write(&f, b"second").unwrap();
    let second = s.import_material(&p, &m, "model", "xlsx", &f).unwrap();
    assert_eq!(second.version, 2);
    assert_ne!(first.rel_path, second.rel_path);
    assert_eq!(
        fs::read(dir.path().join(&first.rel_path)).unwrap(),
        b"first"
    );
    assert!(s.query_facts(&p, &query).unwrap().is_empty());
    assert_eq!(
        s.query_facts(
            &p,
            &FactQuery {
                lifecycle: Some("stale"),
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        1
    );
    assert!(s.write_facts(&p, &[a]).is_err());
    s.write_facts(&p, &[fact("sales", &m, 2)]).unwrap();
    assert_eq!(s.query_facts(&p, &query).unwrap()[0].fact_version, 2);
    fs::write(&f, b"first").unwrap();
    assert_eq!(
        s.import_material(&p, &m, "model", "xlsx", &f)
            .unwrap()
            .version,
        1
    );
    assert_eq!(
        s.query_facts(&p, &query).unwrap()[0].fact.material_version,
        2
    );
    let reader = Store::reader(&db).unwrap();
    assert!(reader
        .create_project(&ProjectId::from("bad"), "", "")
        .is_err());
    assert_eq!(reader.query_facts(&p, &query).unwrap().len(), 1);
}
#[test]
fn immutable_events_and_audit_are_scoped() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("work.db");
    let s = Store::open(&db).unwrap();
    let pid = ProjectId::from("p");
    let other = ProjectId::from("q");
    let sid = SessionId::from("s");
    let tid = TurnId::from("t");
    s.create_project(&pid, "p", ".").unwrap();
    s.create_project(&other, "q", ".").unwrap();
    s.create_session(&pid, &sid, "test").unwrap();
    s.append_turn(
        &pid,
        &sid,
        &tid,
        &TurnTiming {
            total_ms: 22,
            ..Default::default()
        },
    )
    .unwrap();
    for stream in [Stream::Event, Stream::Audit] {
        for n in 1..=2 {
            assert_eq!(
                s.append_entry(&pid, &tid, stream, "done", &serde_json::json!({"n":n}))
                    .unwrap(),
                n
            )
        }
        assert_eq!(s.entries(&pid, &tid, stream).unwrap()[1].seq, 2);
        assert!(s.entries(&other, &tid, stream).unwrap().is_empty());
        assert!(s
            .append_entry(&other, &tid, stream, "bad", &serde_json::Value::Null)
            .is_err())
    }
    let conn = Connection::open(db).unwrap();
    for t in ["turn_events", "audit_logs", "turns"] {
        assert!(conn
            .execute(&format!("DELETE FROM {t} WHERE project_id='p'"), [])
            .is_err())
    }
}
#[test]
fn wal_readers_and_single_writer_overlap() {
    let d = tempdir().unwrap();
    let db = d.path().join("work.db");
    let p = ProjectId::from("p");
    let m = MaterialId::from("m");
    let mut s = Store::open(&db).unwrap();
    s.create_project(&p, "p", ".").unwrap();
    let file = d.path().join("book");
    fs::write(&file, "workbook").unwrap();
    s.import_material(&p, &m, "book", "xlsx", &file).unwrap();
    let start = Arc::new(Barrier::new(5));
    thread::scope(|scope| {
        for _ in 0..4 {
            let (db, start, p) = (db.clone(), start.clone(), p.clone());
            scope.spawn(move || {
                let r = Store::reader(db).unwrap();
                start.wait();
                let mut last = 0;
                for _ in 0..60 {
                    let rows = r.query_facts(&p, &FactQuery::default()).unwrap();
                    assert!(rows.len() >= last);
                    last = rows.len();
                    thread::yield_now()
                }
            });
        }
        start.wait();
        for j in 0..20 {
            s.write_facts(&p, &[fact(&format!("r{j}"), &m, 1)]).unwrap();
        }
    });
    assert_eq!(s.query_facts(&p, &FactQuery::default()).unwrap().len(), 20);
}

#[test]
fn same_batch_versions_rollback_and_wal_reader_during_reserved_write() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("bench.sqlite");
    let file = dir.path().join("source");
    fs::write(&file, b"x").unwrap();
    let p = ProjectId::from("me");
    let m = MaterialId::from("m");
    let mut s = Store::open(&path).unwrap();
    s.create_project(&p, "test", ".").unwrap();
    s.import_material(&p, &m, "model", "xlsx", &file).unwrap();
    let mut batch: Vec<_> = (0..130).map(|i| fact(&i.to_string(), &m, 1)).collect();
    batch.insert(2, fact("0", &m, 1));
    batch.push(fact("0", &m, 1));
    s.write_facts(&p, &batch).unwrap();
    let rows = s
        .query_facts(
            &p,
            &FactQuery {
                basis_type: Some(BasisType::Actual),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(rows.len(), 130);
    assert_eq!(
        rows.iter()
            .find(|r| r.fact.fact_id == "0")
            .unwrap()
            .fact_version,
        3
    );
    assert!(s
        .query_facts(
            &p,
            &FactQuery {
                basis_type: Some(BasisType::Forecast),
                ..Default::default()
            }
        )
        .unwrap()
        .is_empty());
    let before = s
        .query_facts(
            &p,
            &FactQuery {
                lifecycle: Some("superseded"),
                ..Default::default()
            },
        )
        .unwrap();
    batch.push(fact("invalid", &m, 99));
    assert!(s.write_facts(&p, &batch).is_err());
    assert_eq!(
        s.query_facts(
            &p,
            &FactQuery {
                lifecycle: Some("superseded"),
                ..Default::default()
            }
        )
        .unwrap()
        .len(),
        before.len()
    );
    let mut conn = Connection::open(&path).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    let reader = Store::reader(&path).unwrap();
    let held = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    assert_eq!(
        reader.query_facts(&p, &FactQuery::default()).unwrap().len(),
        130
    );
    held.rollback().unwrap();
}

#[test]
fn m4_version_migration_preserves_old_facts_hashes_and_foreign_keys() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("research.sqlite");
    let project = ProjectId::from("p");
    let material = MaterialId::from("a.xlsx");
    let source = dir.path().join("a.xlsx");
    fs::write(&source, b"fixture").unwrap();
    let mut store = Store::open(&path).unwrap();
    store.create_project(&project, "迁移", "test").unwrap();
    let v1 = store
        .import_material(&project, &material, "a.xlsx", "xlsx", &source)
        .unwrap();
    store
        .write_facts(&project, &[fact("revenue", &material, 1)])
        .unwrap();
    drop(store);
    let c = Connection::open(&path).unwrap();
    // Reconstruct the M4 on-disk constraint with an actual fact referencing v1.
    c.execute_batch("PRAGMA foreign_keys=OFF;BEGIN IMMEDIATE;
      CREATE TABLE m4(material_id TEXT NOT NULL,version INTEGER NOT NULL CHECK(version>0),project_id TEXT NOT NULL,
      rel_path TEXT NOT NULL,blob_sha256 TEXT NOT NULL,size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),parsed_at TEXT,
      summary_json TEXT NOT NULL DEFAULT '{}',PRIMARY KEY(material_id,version), FOREIGN KEY(project_id,material_id) REFERENCES materials(project_id,id),
      UNIQUE(project_id,material_id,version), UNIQUE(project_id,material_id,blob_sha256));
      INSERT INTO m4 SELECT * FROM material_versions; DROP TABLE material_versions; ALTER TABLE m4 RENAME TO material_versions;COMMIT;").unwrap();
    drop(c);
    let migrated = Store::open(&path).unwrap();
    assert_eq!(
        migrated
            .material_version(&project, &material, 1)
            .unwrap()
            .unwrap()
            .blob_sha256,
        v1.blob_sha256
    );
    assert_eq!(
        migrated
            .query_facts(&project, &FactQuery::default())
            .unwrap()[0]
            .fact
            .material_version,
        1
    );
    let c = Connection::open(&path).unwrap();
    c.pragma_update(None, "foreign_keys", "ON").unwrap();
    c.execute("INSERT INTO material_versions SELECT material_id,2,project_id,rel_path,blob_sha256,size_bytes,parsed_at,summary_json FROM material_versions WHERE version=1",[]).unwrap();
    assert!(!c
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    assert!(c
        .execute("DELETE FROM material_versions WHERE version=1", [])
        .is_err());
}

#[test]
fn old_untyped_index_remains_untouched_and_typed_filters_match_the_material() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("project.db");
    let p = ProjectId::from("project");
    let m = MaterialId::from("book");
    let mut s = Store::open(&path).unwrap();
    s.create_project(&p, "project", ".").unwrap();
    let file = temp.path().join("source");
    fs::write(&file, "data").unwrap();
    let linked = s.import_material(&p, &m, "source", "xlsx", &file).unwrap();
    let old = fact("before", &m, 1);
    s.write_facts(&p, &[old]).unwrap();
    let sql = Connection::open(&path).unwrap();
    sql.execute(
        "UPDATE facts SET payload_json=json_remove(payload_json,'$.origin') WHERE fact_id='before'",
        [],
    )
    .unwrap();
    assert!(s.query_facts(&p, &FactQuery::default()).unwrap().is_empty());
    let new = fact("now", &m, 1);
    for change in ["period", "metric", "unit", "locator", "amount", "basis"] {
        let mut bad = new.clone();
        match change {
            "period" => bad.period = Period::Annual(2023),
            "metric" => bad.metric = "净利".into(),
            "unit" => bad.quantity.unit = Unit::Percent,
            "locator" => bad.locator = "IS!B5".into(),
            "amount" => bad.quantity.value += Decimal::ONE,
            _ => bad.basis_type = BasisType::Assumption,
        }
        assert!(s.write_facts(&p, &[bad]).is_err(), "{change}");
    }
    s.write_facts(&p, &[new]).unwrap();
    let scope = FactQuery {
        entity: Some("甲公司"),
        period: Some(&Period::Annual(2024)),
        material: Some(&m),
        basis_type: Some(BasisType::Actual),
        ..Default::default()
    };
    let rows = s.query_facts(&p, &scope).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].sha256, linked.blob_sha256);
    assert!(s
        .query_facts(
            &p,
            &FactQuery {
                entity: Some("乙公司"),
                ..scope
            }
        )
        .unwrap()
        .is_empty());
    assert_eq!(sql.query_row("SELECT count(*) FROM facts WHERE fact_id='before' AND json_type(payload_json,'$.origin') IS NULL",[],|r|r.get::<_,i32>(0)).unwrap(),1);
}
