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
        .execute("DROP TABLE delivery_receipts", [])
        .unwrap();
    let reader = Store::reader(path).unwrap();
    assert_eq!(reader.session_deliveries(&p, &s).unwrap(), vec![row]);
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
