CREATE TABLE IF NOT EXISTS notifications(
 id TEXT PRIMARY KEY,title TEXT NOT NULL,body TEXT NOT NULL,kind TEXT NOT NULL,level TEXT NOT NULL,
 tracking_id TEXT,plan_id TEXT,read INTEGER NOT NULL DEFAULT 0,created_at TEXT NOT NULL,read_at TEXT,meta_json TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS notification_filter ON notifications(read,tracking_id,created_at);
CREATE TABLE IF NOT EXISTS plans(
 id TEXT PRIMARY KEY,title TEXT NOT NULL,prompt TEXT NOT NULL,schedule TEXT NOT NULL,interval_ms INTEGER NOT NULL,
 daily_time TEXT,enabled INTEGER NOT NULL,status TEXT NOT NULL,session_id TEXT NOT NULL REFERENCES web_sessions(id),
 input_ids TEXT NOT NULL,created_at TEXT NOT NULL,next_run_at TEXT,last_run_at TEXT,last_result TEXT,run_id TEXT);
CREATE INDEX IF NOT EXISTS plan_due ON plans(enabled,next_run_at);
CREATE TABLE IF NOT EXISTS plan_runs(
 id TEXT PRIMARY KEY,plan_id TEXT NOT NULL REFERENCES plans(id),at TEXT NOT NULL,result TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS approvals(
 id TEXT PRIMARY KEY,kind TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN('pending','approved','rejected')),
 title TEXT NOT NULL,summary TEXT NOT NULL,thread_id TEXT,turn_id TEXT,material_id TEXT,payload_json TEXT NOT NULL,
 decision_note TEXT,decided_by TEXT,created_at TEXT NOT NULL,decided_at TEXT,execution_json TEXT,labels_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS watches(
 id TEXT PRIMARY KEY,singleton INTEGER NOT NULL DEFAULT 1 UNIQUE CHECK(singleton=1),name TEXT NOT NULL,enabled INTEGER NOT NULL,
 interval_minutes INTEGER NOT NULL,deep_check_time TEXT NOT NULL,conditions TEXT NOT NULL,bindings TEXT NOT NULL,
 automatic_bindings INTEGER NOT NULL,brief TEXT NOT NULL,status TEXT NOT NULL,session_id TEXT NOT NULL REFERENCES web_sessions(id),
 unread INTEGER NOT NULL DEFAULT 0,created_at TEXT NOT NULL,last_scan_at TEXT,next_scan_at TEXT,next_deep_at TEXT,run_id TEXT);
CREATE TABLE IF NOT EXISTS watch_messages(
 id TEXT PRIMARY KEY,watch_id TEXT NOT NULL REFERENCES watches(id) ON DELETE CASCADE,run_id TEXT NOT NULL,
 role TEXT NOT NULL,kind TEXT NOT NULL,title TEXT NOT NULL,body TEXT NOT NULL,at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS watch_logs(
 seq INTEGER PRIMARY KEY,watch_id TEXT NOT NULL REFERENCES watches(id) ON DELETE CASCADE,run_id TEXT NOT NULL,
 kind TEXT NOT NULL,payload TEXT NOT NULL,at TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS watch_logs_run ON watch_logs(watch_id,run_id,seq);
CREATE TABLE IF NOT EXISTS trace_entries(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,kind TEXT NOT NULL,title TEXT NOT NULL,summary TEXT NOT NULL,
 reason TEXT NOT NULL,session_id TEXT,turn_id TEXT,stage TEXT,files TEXT NOT NULL,changes TEXT NOT NULL,
 at TEXT NOT NULL,archived INTEGER NOT NULL DEFAULT 0,UNIQUE(turn_id,stage));
CREATE TABLE IF NOT EXISTS trace_judgments(
 id TEXT PRIMARY KEY,entry_id TEXT NOT NULL REFERENCES trace_entries(id),verdict TEXT NOT NULL,note TEXT NOT NULL,
 status TEXT NOT NULL,at TEXT NOT NULL,confirmed_at TEXT);
CREATE UNIQUE INDEX IF NOT EXISTS judgment_active ON trace_judgments(entry_id) WHERE status!='cancelled';
CREATE TABLE IF NOT EXISTS material_restores(material_id TEXT NOT NULL,version INTEGER NOT NULL,source_version INTEGER NOT NULL,
 PRIMARY KEY(material_id,version),FOREIGN KEY(material_id,version) REFERENCES material_versions(material_id,version),
 FOREIGN KEY(material_id,source_version) REFERENCES material_versions(material_id,version));
CREATE TABLE IF NOT EXISTS material_sync(id TEXT PRIMARY KEY REFERENCES materials(id));
CREATE TABLE IF NOT EXISTS material_asr(
 material_id TEXT NOT NULL,version INTEGER NOT NULL,status TEXT NOT NULL,content TEXT NOT NULL DEFAULT '',
 segments TEXT NOT NULL DEFAULT '[]',error TEXT NOT NULL DEFAULT '',updated_at TEXT NOT NULL,
 PRIMARY KEY(material_id,version),FOREIGN KEY(material_id,version) REFERENCES material_versions(material_id,version));
CREATE TABLE IF NOT EXISTS desk_requests(
 request_key TEXT PRIMARY KEY, turn_id TEXT NOT NULL UNIQUE REFERENCES web_turns(id) ON DELETE CASCADE,
 fingerprint TEXT NOT NULL);
