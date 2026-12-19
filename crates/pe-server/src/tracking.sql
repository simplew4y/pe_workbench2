CREATE TABLE IF NOT EXISTS trackings(
 id TEXT PRIMARY KEY,target_id TEXT NOT NULL UNIQUE,config TEXT NOT NULL,state_path TEXT NOT NULL,session_id TEXT NOT NULL REFERENCES web_sessions,
 enabled INTEGER NOT NULL DEFAULT 1,next_run_at TEXT,run_id TEXT,monitor_run_id TEXT,next_poll_at TEXT,created_at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS tracking_schedule ON trackings(enabled,next_run_at);
CREATE TABLE IF NOT EXISTS tracking_runs(id TEXT PRIMARY KEY,tracking_id TEXT NOT NULL REFERENCES trackings ON DELETE CASCADE,started TEXT NOT NULL,result TEXT NOT NULL,snapshot TEXT NOT NULL,undone_at TEXT);
CREATE TABLE IF NOT EXISTS tracking_files(id TEXT PRIMARY KEY REFERENCES materials,rel TEXT NOT NULL UNIQUE);
CREATE TABLE IF NOT EXISTS tracking_sync(id TEXT PRIMARY KEY REFERENCES tracking_files);
CREATE TABLE IF NOT EXISTS tracking_run_changes(run_id TEXT NOT NULL REFERENCES tracking_runs ON DELETE CASCADE,material_id TEXT NOT NULL REFERENCES tracking_files,before_version INTEGER NOT NULL,after_version INTEGER NOT NULL,restored_version INTEGER,
 PRIMARY KEY(run_id,material_id),FOREIGN KEY(material_id,before_version) REFERENCES material_versions(material_id,version),FOREIGN KEY(material_id,after_version) REFERENCES material_versions(material_id,version));
CREATE TABLE IF NOT EXISTS tracking_proposals(approval_id TEXT PRIMARY KEY REFERENCES approvals,run_id TEXT NOT NULL REFERENCES tracking_runs ON DELETE CASCADE,state_hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS source_events(id TEXT PRIMARY KEY,tracking_id TEXT NOT NULL REFERENCES trackings ON DELETE CASCADE,source_key TEXT NOT NULL,payload TEXT NOT NULL,UNIQUE(tracking_id,source_key));
CREATE TABLE IF NOT EXISTS monitor_items(id TEXT PRIMARY KEY,tracking_id TEXT NOT NULL REFERENCES trackings ON DELETE CASCADE,rule_key TEXT NOT NULL,item TEXT NOT NULL,next_at TEXT,UNIQUE(tracking_id,rule_key));
CREATE INDEX IF NOT EXISTS monitor_due ON monitor_items(tracking_id,next_at);
CREATE TABLE IF NOT EXISTS monitor_runs(id TEXT PRIMARY KEY,tracking_id TEXT NOT NULL REFERENCES trackings ON DELETE CASCADE,result TEXT NOT NULL,at TEXT NOT NULL);
