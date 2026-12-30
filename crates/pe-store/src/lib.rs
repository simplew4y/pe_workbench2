//! Project-scoped transactional material, fact and turn storage.
use pe_core::{
    BasisType, MaterialId, Period, ProjectId, Quantity, SessionId, SourceKind, TurnId, TurnTiming,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(&'static str),
}
pub type Result<T> = std::result::Result<T, Error>;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Fact {
    pub fact_id: String,
    pub material_id: MaterialId,
    pub material_version: u32,
    pub locator: String,
    pub entity: String,
    pub metric: String,
    pub period: Period,
    pub basis_type: BasisType,
    pub quantity: Quantity,
    pub source_kind: SourceKind,
    pub origin: pe_core::CellOrigin,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredFact {
    pub fact: Fact,
    pub fact_version: u32,
    pub sha256: String,
    pub lifecycle: String,
}
#[derive(Debug, Default)]
pub struct FactQuery<'a> {
    pub text: Option<&'a str>,
    pub material: Option<&'a MaterialId>,
    pub metric: Option<&'a str>,
    pub entity: Option<&'a str>,
    pub period: Option<&'a Period>,
    pub basis_type: Option<BasisType>,
    pub lifecycle: Option<&'a str>,
    pub limit: Option<usize>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialVersion {
    pub version: u32,
    pub rel_path: String,
    pub blob_sha256: String,
    pub size_bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub kind: String,
    pub payload: serde_json::Value,
}
#[derive(Debug, Clone, Copy)]
pub enum Stream {
    Event,
    Audit,
}
pub struct Store {
    db: Connection,
    root: PathBuf,
    has_delivery_receipts: bool,
}
pub fn hash_stream(mut input: impl Read, mut output: impl Write) -> Result<(String, u64)> {
    let mut digest = Sha256::new();
    let mut buf = [0; 64 * 1024];
    let mut size = 0;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        size += n as u64
    }
    Ok((format!("{:x}", digest.finalize()), size))
}
// SQLite cannot drop an inline UNIQUE constraint. Rebuild its parent table in one
// transaction, preserving every version key referenced by historical facts.
fn migrate_material_versions(db: &mut Connection) -> Result<()> {
    let legacy = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='material_versions' AND instr(sql,'UNIQUE(project_id,material_id,blob_sha256)')>0)";
    if !db.query_row(legacy, [], |r| r.get::<_, bool>(0))? {
        return Ok(());
    }
    db.pragma_update(None, "foreign_keys", "OFF")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.query_row(legacy, [], |r| r.get::<_, bool>(0))? {
        tx.execute_batch("CREATE TABLE material_versions_new(
 material_id TEXT NOT NULL, version INTEGER NOT NULL CHECK(version>0), project_id TEXT NOT NULL,
 rel_path TEXT NOT NULL, blob_sha256 TEXT NOT NULL, size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),
 parsed_at TEXT, summary_json TEXT NOT NULL DEFAULT '{}', PRIMARY KEY(material_id,version),
 FOREIGN KEY(project_id,material_id) REFERENCES materials(project_id,id),
 UNIQUE(project_id,material_id,version));
            INSERT INTO material_versions_new SELECT * FROM material_versions;
            DROP TABLE material_versions;
            ALTER TABLE material_versions_new RENAME TO material_versions;")?;
        if tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
            return Err(Error::Invalid(
                "material version migration would break fact references",
            ));
        }
    }
    tx.commit()?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}
impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::connect(path.as_ref(), false)
    }
    pub fn reader(path: impl AsRef<Path>) -> Result<Self> {
        Self::connect(path.as_ref(), true)
    }
    fn connect(path: &Path, readonly: bool) -> Result<Self> {
        let flags = if readonly {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        };
        let mut db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(Duration::from_millis(5000))?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        if readonly {
            db.pragma_update(None, "query_only", "ON")?
        } else {
            db.execute_batch("PRAGMA journal_mode=WAL;")?;
            migrate_material_versions(&mut db)?;
            let tx = db.unchecked_transaction()?;
            tx.execute_batch(include_str!("schema.sql"))?;
            tx.commit()?
        }
        let has_delivery_receipts=!readonly || db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='delivery_receipts')",[],|r|r.get::<_,bool>(0))?;
        Ok(Self {
            has_delivery_receipts,
            db,
            root: path.parent().unwrap_or(Path::new(".")).to_owned(),
        })
    }
    pub fn create_project(&self, id: &ProjectId, name: &str, root_path: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO projects(id,name,root_path) VALUES(?1,?2,?3)",
            params![id.0, name, root_path],
        )?;
        Ok(())
    }
    pub fn import_material(
        &mut self,
        p: &ProjectId,
        m: &MaterialId,
        name: &str,
        kind: &str,
        source: impl AsRef<Path>,
    ) -> Result<MaterialVersion> {
        if !self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
            [&p.0],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(Error::Invalid("unknown project"));
        }
        let rel_dir = format!("blobs/{:x}", Sha256::digest(p.0.as_bytes()));
        let dir = self.root.join(&rel_dir);
        fs::create_dir_all(&dir)?;
        let mut stage = tempfile::NamedTempFile::new_in(&dir)?;
        let (hash, size) = hash_stream(File::open(source)?, stage.as_file_mut())?;
        stage.as_file_mut().sync_all()?;
        let rel_path = format!("{rel_dir}/{hash}");
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT INTO materials(project_id,id,name,kind) VALUES(?1,?2,?3,?4) ON CONFLICT(id) DO NOTHING",params![p.0,m.0,name,kind])?;
        let current: u32 = tx
            .query_row(
                "SELECT latest_version FROM materials WHERE project_id=?1 AND id=?2",
                params![p.0, m.0],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Invalid("material belongs to another project"))?;
        let prior:Option<u32>=tx.query_row("SELECT version FROM material_versions WHERE project_id=?1 AND material_id=?2 AND blob_sha256=?3 ORDER BY version DESC LIMIT 1",params![p.0,m.0,hash],|r|r.get(0)).optional()?;
        let version = prior.unwrap_or(current + 1);
        match stage.persist_noclobber(self.root.join(&rel_path)) {
            Ok(_) => {}
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.error.into()),
        }
        if prior.is_none() {
            tx.execute("INSERT INTO material_versions(project_id,material_id,version,rel_path,blob_sha256,size_bytes) VALUES(?1,?2,?3,?4,?5,?6)",params![p.0,m.0,version,rel_path,hash,size])?;
            tx.execute("UPDATE materials SET latest_version=?3,updated_at=CURRENT_TIMESTAMP WHERE project_id=?1 AND id=?2",params![p.0,m.0,version])?;
            tx.execute("UPDATE facts SET lifecycle='stale' WHERE project_id=?1 AND material_id=?2 AND material_version < ?3 AND lifecycle='active'",params![p.0,m.0,version])?;
        }
        tx.commit()?;
        Ok(MaterialVersion {
            version,
            rel_path,
            blob_sha256: hash,
            size_bytes: size,
        })
    }
    pub fn material_name(&self, p: &ProjectId, m: &MaterialId) -> Result<String> {
        Ok(self.db.query_row(
            "SELECT name FROM materials WHERE project_id=? AND id=?",
            params![p.0, m.0],
            |row| row.get(0),
        )?)
    }
    pub fn latest_material_version(
        &self,
        p: &ProjectId,
        m: &MaterialId,
    ) -> Result<Option<MaterialVersion>> {
        let n: Option<u32> = self
            .db
            .query_row(
                "SELECT latest_version FROM materials WHERE project_id=?1 AND id=?2",
                params![p.0, m.0],
                |r| r.get(0),
            )
            .optional()?;
        n.map_or(Ok(None), |v| self.material_version(p, m, v))
    }
    pub fn material_version(
        &self,
        p: &ProjectId,
        m: &MaterialId,
        version: u32,
    ) -> Result<Option<MaterialVersion>> {
        Ok(self.db.query_row("SELECT version,rel_path,blob_sha256,size_bytes FROM material_versions WHERE project_id=?1 AND material_id=?2 AND version=?3",params![p.0,m.0,version],|r|Ok(MaterialVersion{version:r.get(0)?,rel_path:r.get(1)?,blob_sha256:r.get(2)?,size_bytes:r.get(3)?})).optional()?)
    }
    pub fn write_facts(&mut self, p: &ProjectId, facts: &[Fact]) -> Result<()> {
        use rusqlite::types::Value as SqlValue;
        use std::collections::HashSet;
        const BATCH: usize = 64;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut remaining = facts;
        while !remaining.is_empty() {
            // Updating a fact twice in one user batch creates two ordered, distinct versions.
            let mut unique = HashSet::with_capacity(BATCH.min(remaining.len()));
            let count = remaining
                .iter()
                .take(BATCH)
                .take_while(|f| unique.insert(f.fact_id.as_str()))
                .count();
            let (batch, rest) = remaining.split_at(count);
            remaining = rest;
            let ids: Vec<_> = batch.iter().map(|f| f.fact_id.as_str()).collect();
            tx.prepare_cached("UPDATE facts SET lifecycle='superseded' WHERE project_id=?1 AND lifecycle='active' AND fact_id IN (SELECT value FROM json_each(?2))")?
                .execute(params![p.0,serde_json::to_string(&ids)?])?;
            let mut values = Vec::<SqlValue>::with_capacity(1 + 13 * count);
            values.push(p.0.clone().into());
            for f in batch {
                if !f.source_kind.is_authoritative_fact()
                    || (f.source_kind == SourceKind::PdfTableCell) != f.origin.page.is_some()
                    || f.entity.trim().is_empty()
                    || !f.origin.has_axes(&f.metric, &f.period)
                    || matches!(f.basis_type, BasisType::Assumption | BasisType::Forecast)
                    || !f
                        .origin
                        .matches(&f.locator, f.quantity.unit, f.quantity.value)
                {
                    return Err(Error::Invalid("fact requires a typed, located source cell"));
                }
                values.extend([
                    f.fact_id.clone().into(),
                    f.material_id.0.clone().into(),
                    i64::from(f.material_version).into(),
                    f.locator.clone().into(),
                    f.entity.clone().into(),
                    f.metric.clone().into(),
                    serde_json::to_string(&f.period)?.into(),
                    enum_text(f.basis_type)?.into(),
                    f.quantity.value.to_string().into(),
                    enum_text(f.quantity.unit)?.into(),
                    enum_text(f.quantity.currency)?.into(),
                    enum_text(f.source_kind)?.into(),
                    serde_json::to_string(f)?.into(),
                ]);
            }
            let tuples = std::iter::repeat_n("(?,?,?,?,?,?,?,?,?,?,?,?,?)", count)
                .collect::<Vec<_>>()
                .join(",");
            let sql=format!("WITH scope(pid) AS (VALUES(?1)), batch(fid,mid,mver,loc,entity,metric,period,basis,amount,unit,currency,kind,payload) AS (VALUES {tuples})
                INSERT INTO facts(project_id,fact_id,fact_version,material_id,material_version,locator,entity,metric,period_key,basis_type,value_decimal,unit,currency,source_kind,lifecycle,payload_json)
                SELECT pid,fid,(SELECT COALESCE(MAX(fact_version),0)+1 FROM facts WHERE project_id=pid AND fact_id=fid),
                    mid,mver,loc,entity,metric,period,basis,amount,unit,currency,batch.kind,'active',payload
                FROM scope CROSS JOIN batch JOIN materials m ON m.project_id=pid AND m.id=mid AND m.latest_version=mver");
            let n = tx
                .prepare_cached(&sql)?
                .execute(rusqlite::params_from_iter(values))?;
            if n != count {
                return Err(Error::Invalid("unknown or stale material version"));
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn query_facts(&self, p: &ProjectId, q: &FactQuery<'_>) -> Result<Vec<StoredFact>> {
        let mut sql =
            String::from("SELECT f.payload_json,f.fact_version,f.lifecycle,v.blob_sha256 FROM facts f
             JOIN material_versions v ON v.project_id=f.project_id AND v.material_id=f.material_id AND v.version=f.material_version ");
        let text = q.text.map(str::trim).filter(|t| !t.is_empty());
        if text.is_some() {
            sql.push_str("JOIN facts_fts ON facts_fts.rowid=f.rowid ")
        }
        sql.push_str("WHERE f.project_id=?1 AND f.lifecycle=?2 AND (?3 IS NULL OR f.material_id=?3) AND (?4 IS NULL OR f.metric=?4) AND (?5 IS NULL OR f.period_key=?5) AND (?7 IS NULL OR f.basis_type=?7) ");
        // Legacy records remain intact for old clients but never supply values to new queries.
        sql.push_str(
            "AND json_type(f.payload_json,'$.origin')='object' AND (?8 IS NULL OR f.entity=?8) ",
        );
        if text.is_some() {
            sql.push_str("AND facts_fts MATCH ?9 ")
        }
        sql.push_str("ORDER BY f.rowid LIMIT ?6");
        let mut stmt = self.db.prepare_cached(&sql)?;
        let period = q.period.map(serde_json::to_string).transpose()?;
        let basis = q.basis_type.map(enum_text).transpose()?;
        let limit = q.limit.unwrap_or(usize::MAX).min(i64::MAX as usize) as i64;
        let mat = q.material.map(|x| x.0.as_str());
        let lifecycle = q.lifecycle.unwrap_or("active");
        let mut rows = if let Some(t) = text {
            let phrase = format!("\"{}\"*", t.replace('"', "\"\""));
            stmt.query(params![
                p.0, lifecycle, mat, q.metric, period, limit, basis, q.entity, phrase
            ])?
        } else {
            stmt.query(params![
                p.0, lifecycle, mat, q.metric, period, limit, basis, q.entity
            ])?
        };
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            let raw = r
                .get_ref(0)?
                .as_str()
                .map_err(|_| Error::Invalid("invalid fact JSON"))?;
            out.push(StoredFact {
                fact: serde_json::from_str(raw)?,
                fact_version: r.get(1)?,
                lifecycle: r.get(2)?,
                sha256: r.get(3)?,
            });
        }
        Ok(out)
    }
    pub fn create_session(&self, p: &ProjectId, s: &SessionId, title: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO sessions(project_id,id,title) VALUES(?1,?2,?3)",
            params![p.0, s.0, title],
        )?;
        Ok(())
    }
    /// Create or reopen the same project/session without replacing either identity.
    pub fn ensure_session(&mut self, p: &ProjectId, s: &SessionId, root: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO projects(id,name,root_path) VALUES(?1,?1,?2) ON CONFLICT(id) DO NOTHING",
            params![p.0, root],
        )?;
        tx.execute("INSERT INTO sessions(project_id,id,title) VALUES(?1,?2,?2) ON CONFLICT(project_id,id) DO NOTHING",params![p.0,s.0])?;
        tx.commit()?;
        Ok(())
    }

    /// The auditor decision and the visible answer become durable together.
    pub fn deliver(
        &mut self,
        p: &ProjectId,
        s: &SessionId,
        t: &TurnId,
        timing: &TurnTiming,
        answer: &serde_json::Value,
        audit: &serde_json::Value,
    ) -> Result<()> {
        self.deliver_prepared(p, s, t, timing, &[], |_| {
            Ok((answer.clone(), audit.clone()))
        })
    }

    /// Reserve the turn and pin the evidence versions before performing final publication.
    /// A competing process cannot import another version or deliver the same turn mid-commit.
    pub fn deliver_prepared(
        &mut self,
        p: &ProjectId,
        s: &SessionId,
        t: &TurnId,
        timing: &TurnTiming,
        materials: &[(&str, u32, &str)],
        prepare: impl FnOnce(bool) -> Result<(serde_json::Value, serde_json::Value)>,
    ) -> Result<()> {
        self.deliver_prepared_with_versions(p, s, t, timing, materials, |current| {
            let (answer, audit) = prepare(current)?;
            Ok((answer, audit, None))
        })
    }

    /// Commit optional local draft history atomically with the delivery.
    /// Only the first two values are visible to event and audit readers.
    pub fn deliver_prepared_with_versions(
        &mut self,
        p: &ProjectId,
        s: &SessionId,
        t: &TurnId,
        timing: &TurnTiming,
        materials: &[(&str, u32, &str)],
        prepare: impl FnOnce(bool) -> Result<(Value, Value, Option<Value>)>,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO turns(project_id,session_id,id,timing_json) VALUES(?1,?2,?3,?4)",
            params![p.0, s.0, t.0, serde_json::to_string(timing)?],
        )?;
        let mut current = true;
        for (name, version, hash) in materials {
            current=tx.query_row("SELECT EXISTS(SELECT 1 FROM materials m JOIN material_versions v ON v.project_id=m.project_id AND v.material_id=m.id AND v.version=m.latest_version WHERE m.project_id=?1 AND m.id=?2 AND v.version=?3 AND v.blob_sha256=?4)",params![p.0,name,version,hash],|r|r.get(0))?;
            if !current {
                break;
            }
        }
        let (answer, audit, versions) = prepare(current)?;
        tx.execute("INSERT INTO audit_logs(project_id,turn_id,seq,kind,payload_json) VALUES(?1,?2,1,'research.review',?3)",params![p.0,t.0,serde_json::to_string(&audit)?])?;
        tx.execute("INSERT INTO turn_events(project_id,turn_id,seq,kind,payload_json) VALUES(?1,?2,1,'research.delivery',?3)",params![p.0,t.0,serde_json::to_string(&answer)?])?;
        if let Some(versions) = versions {
            tx.execute(
                "INSERT INTO answer_versions(project_id,turn_id,payload_json) VALUES(?1,?2,?3)",
                params![p.0, t.0, serde_json::to_string(&versions)?],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Explicit local lookup only. Older read-only archives need no migration.
    pub fn answer_versions(&self, p: &ProjectId, t: &TurnId) -> Result<Option<Value>> {
        if !self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='answer_versions')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(None);
        }
        let payload: Option<String> = self
            .db
            .query_row(
                "SELECT payload_json FROM answer_versions WHERE project_id=?1 AND turn_id=?2",
                params![p.0, t.0],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|raw| Ok(serde_json::from_str(&raw)?))
            .transpose()
    }

    pub fn complete_review(
        &mut self,
        p: &ProjectId,
        s: &SessionId,
        t: &TurnId,
        timing: &TurnTiming,
        answer: &serde_json::Value,
        audit: &serde_json::Value,
    ) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed=tx.execute("INSERT INTO turn_events(project_id,turn_id,seq,kind,payload_json) SELECT ?1,?3,2,'research.review_timing',?4 FROM turns WHERE project_id=?1 AND session_id=?2 AND id=?3 AND EXISTS(SELECT 1 FROM turn_events WHERE project_id=?1 AND turn_id=?3 AND seq=1 AND json_extract(payload_json,'$.status')='pending') AND NOT EXISTS(SELECT 1 FROM turn_events WHERE project_id=?1 AND turn_id=?3 AND seq=2)",params![p.0,s.0,t.0,serde_json::to_string(timing)?])?;
        if changed != 1 {
            return Err(Error::Invalid("no pending review for this turn"));
        }
        tx.execute("INSERT INTO audit_logs(project_id,turn_id,seq,kind,payload_json) VALUES(?1,?2,2,'research.review',?3)",params![p.0,t.0,serde_json::to_string(audit)?])?;
        tx.execute("INSERT INTO turn_events(project_id,turn_id,seq,kind,payload_json) VALUES(?1,?2,3,'research.delivery',?3)",params![p.0,t.0,serde_json::to_string(answer)?])?;
        tx.commit()?;
        Ok(())
    }
    /// Confirm elapsed time after the durable answer and review have both been read back.
    pub fn confirm_delivery_time(
        &mut self,
        p: &ProjectId,
        t: &TurnId,
        seq: u64,
        elapsed: u64,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("INSERT INTO delivery_receipts(project_id,turn_id,event_seq,total_ms) VALUES(?1,?2,?3,?4)",params![p.0,t.0,seq,elapsed])?;
        let actual:u64=tx.query_row("SELECT total_ms FROM delivery_receipts WHERE project_id=?1 AND turn_id=?2 AND event_seq=?3",params![p.0,t.0,seq],|r|r.get(0))?;
        if actual != elapsed {
            return Err(Error::Invalid("elapsed time readback mismatch"));
        }
        tx.commit()?;
        Ok(())
    }
    pub fn session_deliveries(
        &self,
        p: &ProjectId,
        s: &SessionId,
    ) -> Result<Vec<serde_json::Value>> {
        self.deliveries(p, s, None)
    }
    /// Read one committed answer revision and its delivery receipt.
    pub fn turn_delivery(
        &self,
        p: &ProjectId,
        s: &SessionId,
        t: &TurnId,
    ) -> Result<Option<serde_json::Value>> {
        Ok(self.deliveries(p, s, Some(t))?.pop())
    }
    fn deliveries(
        &self,
        p: &ProjectId,
        s: &SessionId,
        t: Option<&TurnId>,
    ) -> Result<Vec<serde_json::Value>> {
        let (payload, receipt_join) = if self.has_delivery_receipts {
            ("CASE WHEN d.total_ms IS NULL THEN e.payload_json WHEN json_extract(e.payload_json,'$.status')='pending' THEN json_set(e.payload_json,'$.timing.total_ms',d.total_ms,'$.pending_delivery_ms',d.total_ms) ELSE json_set(e.payload_json,'$.timing.total_ms',d.total_ms) END",
             "LEFT JOIN delivery_receipts d ON d.project_id=e.project_id AND d.turn_id=e.turn_id AND d.event_seq=e.seq")
        } else {
            ("e.payload_json", "")
        };
        let filter = if t.is_some() { "AND t.id=:turn" } else { "" };
        let sql=format!("SELECT {payload} FROM turns t JOIN turn_events e ON e.project_id=t.project_id AND e.turn_id=t.id
            {receipt_join} WHERE t.project_id=:project AND t.session_id=:session {filter} AND e.kind='research.delivery'
            AND e.seq=(SELECT MAX(e2.seq) FROM turn_events e2 WHERE e2.project_id=t.project_id AND e2.turn_id=t.id AND e2.kind='research.delivery') ORDER BY t.rowid");
        let mut q = self.db.prepare(&sql)?;
        let mut bindings: Vec<(&str, &dyn rusqlite::ToSql)> =
            vec![(":project", &p.0), (":session", &s.0)];
        if let Some(t) = t {
            bindings.push((":turn", &t.0));
        }
        let rows = q.query_map(bindings.as_slice(), |r| r.get::<_, String>(0))?;
        rows.map(|r| Ok(serde_json::from_str(&r?)?)).collect()
    }

    pub fn append_turn(
        &self,
        p: &ProjectId,
        s: &SessionId,
        t: &TurnId,
        timing: &TurnTiming,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO turns(project_id,session_id,id,timing_json) VALUES(?1,?2,?3,?4)",
            params![p.0, s.0, t.0, serde_json::to_string(timing)?],
        )?;
        Ok(())
    }
    pub fn append_entry(
        &self,
        p: &ProjectId,
        t: &TurnId,
        stream: Stream,
        kind: &str,
        payload: &serde_json::Value,
    ) -> Result<u64> {
        let table = table(stream);
        let sql=format!("INSERT INTO {table}(project_id,turn_id,seq,kind,payload_json) SELECT ?1,?2,COALESCE(MAX(seq),0)+1,?3,?4 FROM {table} WHERE project_id=?1 AND turn_id=?2 RETURNING seq");
        Ok(self.db.query_row(
            &sql,
            params![p.0, t.0, kind, serde_json::to_string(payload)?],
            |r| r.get(0),
        )?)
    }
    pub fn entries(&self, p: &ProjectId, t: &TurnId, stream: Stream) -> Result<Vec<Entry>> {
        let sql = format!(
            "SELECT seq,kind,payload_json FROM {} WHERE project_id=?1 AND turn_id=?2 ORDER BY seq",
            table(stream)
        );
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut rows = stmt.query(params![p.0, t.0])?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            out.push(Entry {
                seq: r.get(0)?,
                kind: r.get(1)?,
                payload: serde_json::from_str(&r.get::<_, String>(2)?)?,
            })
        }
        Ok(out)
    }
}
fn enum_text<T: Serialize>(v: T) -> Result<String> {
    Ok(serde_json::to_string(&v)?.trim_matches('"').to_string())
}
fn table(s: Stream) -> &'static str {
    match s {
        Stream::Event => "turn_events",
        Stream::Audit => "audit_logs",
    }
}
