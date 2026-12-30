use pe_core::{ProjectId, SessionId, TurnId, TurnTiming};
use pe_store::{Store, Stream};
use serde_json::json;

#[test]
fn readonly_pre_m3_database_can_read_history_without_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive.sqlite");
    let (p, s, t) = (
        ProjectId::from("p"),
        SessionId::from("s"),
        TurnId::from("t"),
    );
    let row = json!({"id":"t","text":"前次交付"});
    let mut db = Store::open(&path).unwrap();
    db.ensure_session(&p, &s, ".").unwrap();
    db.deliver(&p, &s, &t, &TurnTiming::default(), &row, &json!([]))
        .unwrap();
    drop(db);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE delivery_receipts; DROP TABLE answer_versions;")
        .unwrap();
    let reader = Store::reader(&path).unwrap();
    assert_eq!(reader.answer_versions(&p, &t).unwrap(), None);
    assert_eq!(reader.session_deliveries(&p, &s).unwrap(), vec![row]);
    drop(reader);
    let mut migrated = Store::open(&path).unwrap();
    assert_eq!(migrated.answer_versions(&p, &t).unwrap(), None);
    let next = TurnId::from("t2");
    migrated
        .deliver_prepared_with_versions(&p, &s, &next, &TurnTiming::default(), &[], |_| {
            Ok((json!({"id":"t2"}), json!([]), Some(json!(["首稿"]))))
        })
        .unwrap();
    assert_eq!(
        migrated.answer_versions(&p, &next).unwrap(),
        Some(json!(["首稿"]))
    );
    assert_eq!(migrated.session_deliveries(&p, &s).unwrap().len(), 2);
}

#[test]
fn approval_and_answer_are_atomic_and_history_is_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("store.sqlite");
    let mut store = Store::open(&database).unwrap();
    let p = ProjectId::from("p");
    let other = ProjectId::from("other");
    let s = SessionId::from("s");
    let t = TurnId::from("t");
    for project in [&p, &other] {
        store.ensure_session(project, &s, ".").unwrap();
    }
    store.ensure_session(&p, &s, ".").unwrap();
    let answer = json!({"text":"first"});
    let audit = json!({"pass":true});
    store
        .deliver(&p, &s, &t, &TurnTiming::default(), &answer, &audit)
        .unwrap();
    assert!(store
        .deliver(
            &p,
            &s,
            &t,
            &TurnTiming::default(),
            &json!("overwrite"),
            &json!(false)
        )
        .is_err());
    assert!(store
        .deliver(
            &p,
            &SessionId::from("missing"),
            &TurnId::from("missing"),
            &TurnTiming::default(),
            &answer,
            &audit
        )
        .is_err());
    drop(store);
    let store = Store::open(&database).unwrap();
    assert_eq!(store.answer_versions(&p, &t).unwrap(), None);
    assert_eq!(store.session_deliveries(&p, &s).unwrap(), vec![answer]);
    assert!(store.session_deliveries(&other, &s).unwrap().is_empty());
    assert!(store
        .session_deliveries(&p, &SessionId::from("other"))
        .unwrap()
        .is_empty());
    assert_eq!(
        store.entries(&p, &t, Stream::Audit).unwrap()[0].payload,
        audit
    );
    for stream in [Stream::Audit, Stream::Event] {
        assert!(store
            .entries(&p, &TurnId::from("missing"), stream)
            .unwrap()
            .is_empty());
    }
}

#[test]
fn versions_are_local_project_scoped_and_separate_from_both_streams() -> pe_store::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("store.sqlite");
    let (p, other, s, t) = (
        ProjectId::from("p"),
        ProjectId::from("other"),
        SessionId::from("s"),
        TurnId::from("t"),
    );
    let mut store = Store::open(&path)?;
    let answer = json!({"text":"终稿"});
    let audit = json!([{"status":"Approved"}]);
    let versions = json!([{"text":"仅限本地的首稿"}, {"text":"终稿"}]);
    let timing = TurnTiming::default();
    for project in [&p, &other] {
        store.ensure_session(project, &s, ".")?;
    }
    store.deliver_prepared_with_versions(&p, &s, &t, &timing, &[], |current| {
        assert!(current);
        Ok((answer.clone(), audit.clone(), Some(versions.clone())))
    })?;
    store.deliver(&other, &s, &t, &timing, &answer, &audit)?;
    assert!(store
        .deliver_prepared_with_versions(&p, &s, &t, &timing, &[], |_| {
            panic!("duplicate turn must fail before preparing a replacement")
        })
        .is_err());
    drop(store);
    let reader = Store::reader(&path)?;
    assert_eq!(reader.answer_versions(&p, &t)?, Some(versions));
    assert_eq!(reader.answer_versions(&other, &t)?, None);
    assert_eq!(reader.answer_versions(&p, &TurnId::from("absent"))?, None);
    assert_eq!(reader.session_deliveries(&p, &s)?, vec![answer.clone()]);
    assert_eq!(reader.turn_delivery(&p, &s, &t)?, Some(answer.clone()));
    for (stream, expected) in [(Stream::Event, answer), (Stream::Audit, audit)] {
        let records = reader.entries(&p, &t, stream)?;
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].payload, expected);
    }
    Ok(())
}

#[test]
fn failing_to_save_versions_rolls_back_turn_audit_and_delivery() -> pe_store::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("store.sqlite");
    let (p, s, t) = (
        ProjectId::from("p"),
        SessionId::from("s"),
        TurnId::from("t"),
    );
    let mut store = Store::open(&path)?;
    store.ensure_session(&p, &s, ".")?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TRIGGER reject_versions BEFORE INSERT ON answer_versions
         BEGIN SELECT RAISE(ABORT, 'cannot save private drafts'); END;",
    )?;
    let timing = TurnTiming::default();
    let prepare = |_| Ok((json!({"text":"final"}), json!([]), Some(json!(["first"]))));
    let error = store
        .deliver_prepared_with_versions(&p, &s, &t, &timing, &[], prepare)
        .unwrap_err();
    assert!(error.to_string().contains("cannot save private drafts"));
    assert_eq!(store.answer_versions(&p, &t)?, None);
    assert!(store.entries(&p, &t, Stream::Audit)?.is_empty());
    assert!(store.entries(&p, &t, Stream::Event)?.is_empty());
    db.execute_batch("DROP TRIGGER reject_versions")?;
    // The failed transaction did not consume the turn ID.
    store.deliver_prepared_with_versions(&p, &s, &t, &timing, &[], prepare)?;
    assert_eq!(store.answer_versions(&p, &t)?, Some(json!(["first"])));
    Ok(())
}
