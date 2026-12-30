CREATE TABLE IF NOT EXISTS projects(
 id TEXT PRIMARY KEY, name TEXT NOT NULL, root_path TEXT NOT NULL,
 created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE IF NOT EXISTS materials(
 id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id), name TEXT NOT NULL, kind TEXT NOT NULL,
 latest_version INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
 updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, UNIQUE(project_id,id));
CREATE TABLE IF NOT EXISTS material_versions(
 material_id TEXT NOT NULL, version INTEGER NOT NULL CHECK(version>0), project_id TEXT NOT NULL,
 rel_path TEXT NOT NULL, blob_sha256 TEXT NOT NULL, size_bytes INTEGER NOT NULL CHECK(size_bytes>=0),
 parsed_at TEXT, summary_json TEXT NOT NULL DEFAULT '{}', PRIMARY KEY(material_id,version),
 FOREIGN KEY(project_id,material_id) REFERENCES materials(project_id,id),
 UNIQUE(project_id,material_id,version));
CREATE INDEX IF NOT EXISTS idx_material_content ON material_versions(project_id,material_id,blob_sha256,version);
CREATE TABLE IF NOT EXISTS facts(
 project_id TEXT NOT NULL, fact_id TEXT NOT NULL, fact_version INTEGER NOT NULL, material_id TEXT NOT NULL,
 material_version INTEGER NOT NULL, locator TEXT NOT NULL, entity TEXT NOT NULL, metric TEXT NOT NULL,
 period_key TEXT NOT NULL,basis_type TEXT NOT NULL,value_decimal TEXT NOT NULL,unit TEXT NOT NULL,currency TEXT NOT NULL,
 source_kind TEXT NOT NULL,lifecycle TEXT NOT NULL CHECK(lifecycle IN ('active','stale','superseded')),
 payload_json TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
 PRIMARY KEY(project_id,fact_id,fact_version),
 FOREIGN KEY(project_id,material_id,material_version) REFERENCES material_versions(project_id,material_id,version));
CREATE INDEX IF NOT EXISTS idx_facts_project_lifecycle ON facts(project_id,lifecycle,material_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_facts_one_active ON facts(project_id,fact_id) WHERE lifecycle='active';
CREATE VIRTUAL TABLE IF NOT EXISTS facts_fts USING fts5(entity,metric,locator,content='facts',content_rowid='rowid');
CREATE TRIGGER IF NOT EXISTS facts_search_insert AFTER INSERT ON facts BEGIN
 INSERT INTO facts_fts(rowid,entity,metric,locator) VALUES(new.rowid,new.entity,new.metric,new.locator);
END;
CREATE TABLE IF NOT EXISTS sessions(project_id TEXT NOT NULL REFERENCES projects(id),id TEXT NOT NULL,title TEXT NOT NULL,
 created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,PRIMARY KEY(project_id,id));
CREATE TABLE IF NOT EXISTS turns(project_id TEXT NOT NULL,session_id TEXT NOT NULL,id TEXT NOT NULL,timing_json TEXT NOT NULL,
 created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,PRIMARY KEY(project_id,id),
 FOREIGN KEY(project_id,session_id) REFERENCES sessions(project_id,id));
CREATE TABLE IF NOT EXISTS turn_events(project_id TEXT NOT NULL,turn_id TEXT NOT NULL,seq INTEGER NOT NULL,
 kind TEXT NOT NULL,payload_json TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
 PRIMARY KEY(project_id,turn_id,seq),FOREIGN KEY(project_id,turn_id) REFERENCES turns(project_id,id));
CREATE TABLE IF NOT EXISTS audit_logs(project_id TEXT NOT NULL,turn_id TEXT NOT NULL,seq INTEGER NOT NULL,
 kind TEXT NOT NULL,payload_json TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
 PRIMARY KEY(project_id,turn_id,seq),FOREIGN KEY(project_id,turn_id) REFERENCES turns(project_id,id));
-- Local draft history is deliberately outside the delivery and audit streams.
CREATE TABLE IF NOT EXISTS answer_versions(project_id TEXT NOT NULL,turn_id TEXT NOT NULL,payload_json TEXT NOT NULL,
 PRIMARY KEY(project_id,turn_id),FOREIGN KEY(project_id,turn_id) REFERENCES turns(project_id,id));
CREATE TABLE IF NOT EXISTS delivery_receipts(project_id TEXT NOT NULL,turn_id TEXT NOT NULL,event_seq INTEGER NOT NULL,
 total_ms INTEGER NOT NULL CHECK(total_ms>=0),PRIMARY KEY(project_id,turn_id,event_seq),
 FOREIGN KEY(project_id,turn_id,event_seq) REFERENCES turn_events(project_id,turn_id,seq));
CREATE INDEX IF NOT EXISTS idx_turns_session ON turns(project_id,session_id,id);
CREATE INDEX IF NOT EXISTS idx_turn_events_turn_id ON turn_events(turn_id,project_id,seq);
CREATE INDEX IF NOT EXISTS idx_audit_logs_turn_id ON audit_logs(turn_id,project_id,seq);
CREATE TRIGGER IF NOT EXISTS immutable_audit_update BEFORE UPDATE ON audit_logs BEGIN SELECT RAISE(ABORT,'immutable audit'); END;
CREATE TRIGGER IF NOT EXISTS immutable_audit_delete BEFORE DELETE ON audit_logs BEGIN SELECT RAISE(ABORT,'immutable audit'); END;
CREATE TRIGGER IF NOT EXISTS immutable_event_update BEFORE UPDATE ON turn_events BEGIN SELECT RAISE(ABORT,'immutable event'); END;
CREATE TRIGGER IF NOT EXISTS immutable_event_delete BEFORE DELETE ON turn_events BEGIN SELECT RAISE(ABORT,'immutable event'); END;
CREATE TRIGGER IF NOT EXISTS immutable_turn_update BEFORE UPDATE ON turns BEGIN SELECT RAISE(ABORT,'immutable turn'); END;
CREATE TRIGGER IF NOT EXISTS immutable_turn_delete BEFORE DELETE ON turns BEGIN SELECT RAISE(ABORT,'immutable turn'); END;
