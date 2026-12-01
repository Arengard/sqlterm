//! Databases reached over HTTP APIs: ClickHouse, Trino/Presto, Turso (libsql), Cloudflare D1, SurrealDB,
//! Databricks, BigQuery and Snowflake.

use super::{Canceller, Db, Ddl, Dialect, Kind, Object, Table, bail, lit, quote_ident, sqlite, standard_ddl};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Response = Result<ureq::http::Response<ureq::Body>, ureq::Error>;

fn agent() -> ureq::Agent {
    use ureq::tls::{TlsConfig, TlsProvider};
    // native-tls, like the Postgres and SQL Server drivers, so the system's trusted certificates apply.
    ureq::Agent::config_builder().http_status_as_error(false).tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build()).build().new_agent()
}

/// The response body, or an error carrying the server's message for a 4xx/5xx status.
fn body(res: Response) -> Result<String> {
    let mut res = res?;
    let status = res.status();
    let text = res.body_mut().with_config().limit(u64::MAX).read_to_string()?;
    if status.is_client_error() || status.is_server_error() {
        let trimmed = text.trim();
        bail!("{}", error_message(&text).unwrap_or_else(|| if trimmed.is_empty() { format!("HTTP {status}") } else { trimmed.to_string() }));
    }
    Ok(text)
}

fn error_message(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    ["/error/message", "/message", "/errors/0/message", "/status/error/message", "/error", "/information", "/details"]
        .iter()
        .find_map(|p| v.pointer(p).and_then(Value::as_str))
        .map(String::from)
}

fn json_body(res: Response) -> Result<Value> {
    let text = body(res)?;
    serde_json::from_str(&text).with_context(|| format!("unexpected response: {}", text.chars().take(300).collect::<String>()))
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => super::NULL.into(),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// A table from (name, type) columns and rows given as JSON arrays.
fn json_table<'a>(cols: Vec<(String, String)>, rows: impl IntoIterator<Item = &'a Value>) -> Table {
    let (headers, types) = cols.into_iter().unzip();
    let rows = rows.into_iter().map(|r| r.as_array().map(|a| a.iter().map(cell).collect()).unwrap_or_default()).collect();
    Table { headers, rows, types }
}

fn str_at<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn unique_id() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("sqlterm-{}-{nanos}", std::process::id())
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn basic(user: &str, pass: &str) -> String {
    use base64::Engine;
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")))
}

/// The parts of `scheme://user:pass@host:port/a/b?k=v`, percent-decoded. Parameter names are lowercased.
struct Target {
    scheme: String,
    user: String,
    pass: Option<String>,
    host: String,
    port: Option<u16>,
    path: Vec<String>,
    params: HashMap<String, String>,
}

impl Target {
    fn parse(target: &str) -> Result<Target> {
        let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
        let u = url::Url::parse(target).with_context(|| format!("bad URL {target:?}"))?;
        Ok(Target {
            scheme: u.scheme().to_string(),
            user: dec(u.username()),
            pass: u.password().map(dec),
            host: u.host_str().unwrap_or("").to_string(),
            port: u.port(),
            path: u.path_segments().map(|s| s.filter(|s| !s.is_empty()).map(dec).collect()).unwrap_or_default(),
            params: u.query_pairs().map(|(k, v)| (k.to_lowercase(), v.into_owned())).collect(),
        })
    }

    fn param(&self, k: &str) -> Option<String> {
        self.params.get(k).cloned().filter(|v| !v.is_empty())
    }

    /// `https://host:port` when `tls`, else `http://`.
    fn base(&self, tls: bool, default_port: u16) -> String {
        format!("{}://{}:{}", if tls { "https" } else { "http" }, self.host, self.port.unwrap_or(default_port))
    }

    fn flag(&self, k: &str) -> bool {
        self.param(k).is_some_and(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes"))
    }
}

fn sleep_poll() {
    std::thread::sleep(Duration::from_millis(250));
}

// ---- ClickHouse ----

/// `clickhouse://user:pass@host:8123/db` over HTTP; `clickhouses://` or `?secure=true` for HTTPS (port 8443).
pub struct ClickHouse {
    agent: ureq::Agent,
    base: String,
    user: String,
    pass: String,
    database: Option<String>,
    query_id: Arc<Mutex<String>>,
}

impl ClickHouse {
    pub fn connect(target: &str) -> Result<ClickHouse> {
        let t = Target::parse(target)?;
        let tls = t.scheme == "clickhouses" || t.flag("secure") || matches!(t.port, Some(443 | 8443));
        let db = ClickHouse {
            agent: agent(),
            base: t.base(tls, if tls { 8443 } else { 8123 }),
            user: if t.user.is_empty() { "default".into() } else { t.user.clone() },
            pass: t.pass.clone().unwrap_or_default(),
            database: t.path.first().cloned(),
            query_id: Arc::default(),
        };
        db.post("SELECT 1", &unique_id())?;
        Ok(db)
    }

    fn post(&self, sql: &str, query_id: &str) -> Result<String> {
        let mut url = format!("{}/?default_format=JSONCompact&query_id={}", self.base, enc(query_id));
        if let Some(d) = &self.database {
            url += &format!("&database={}", enc(d));
        }
        body(self.agent.post(&url).header("X-ClickHouse-User", &self.user).header("X-ClickHouse-Key", &self.pass).send(sql))
    }
}

/// `Nullable(LowCardinality(String))` -> `String`.
fn clickhouse_type(t: &str) -> String {
    let mut t = t;
    while let Some(inner) = t.strip_prefix("Nullable(").or_else(|| t.strip_prefix("LowCardinality(")) {
        t = inner.strip_suffix(')').unwrap_or(inner);
    }
    t.to_string()
}

impl Db for ClickHouse {
    fn sql_dialect(&self) -> Option<&'static str> {
        Some("clickhouse")
    }

    fn primary_key_sql(&self, _schema: &str, _table: &str, _cols: &[(String, String)]) -> Result<String> {
        bail!("ClickHouse can't change a table's primary key (it is the sort order, set when the table is created)")
    }

    fn foreign_key_sql(&self, _schema: &str, _table: &str, _column: &str, _refs: &str) -> Result<String> {
        bail!("ClickHouse has no foreign keys")
    }

    fn has_foreign_keys(&self) -> bool {
        false
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        use std::io::BufRead;
        let id = unique_id();
        *self.query_id.lock().unwrap_or_else(|e| e.into_inner()) = id.clone();
        // Rows arrive one JSON line each, so reading stops at the row limit instead of holding the whole result
        // (all 10M rows, 6.5 GB, before). max_result_rows would do it server-side but also truncates subqueries.
        const EACH_ROW: &str = "JSONCompactEachRowWithNamesAndTypes";
        let mut url = format!("{}/?default_format={EACH_ROW}&query_id={}", self.base, enc(&id));
        if let Some(d) = &self.database {
            url += &format!("&database={}", enc(d));
        }
        let res = self.agent.post(&url).header("X-ClickHouse-User", &self.user).header("X-ClickHouse-Key", &self.pass).send(sql)?;
        let streams = res.status().is_success() && res.headers().get("X-ClickHouse-Format").is_some_and(|f| f.as_bytes() == EACH_ROW.as_bytes());
        if streams {
            let mut lines = std::io::BufReader::new(res.into_body().into_reader()).lines();
            let mut next = || -> Result<Option<Value>> {
                let Some(line) = lines.next().transpose()? else { return Ok(None) };
                // An error after rows started arrives as plain text in the body.
                serde_json::from_str(&line).map(Some).map_err(|_| anyhow!("{}", line.trim()))
            };
            let (Some(names), Some(types)) = (next()?, next()?) else { return Ok(Table::status("OK".into())) };
            let strs = |v: &Value| v.as_array().into_iter().flatten().map(|s| s.as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
            let cols: Vec<(String, String)> = strs(&names).into_iter().zip(strs(&types).iter().map(|t| clickhouse_type(t))).collect();
            let mut rows = vec![];
            while rows.len() < super::rows_to_keep() {
                match next()? {
                    Some(r) => rows.push(r),
                    None => return Ok(json_table(cols, &rows)),
                }
            }
            // Enough rows: stop the server instead of reading the rest.
            if let Some(cancel) = self.canceller() {
                cancel();
            }
            return Ok(json_table(cols, &rows));
        }
        let text = body(Ok(res))?;
        if text.trim().is_empty() {
            return Ok(Table::status("OK".into()));
        }
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            // The query asked for another FORMAT: show its lines.
            return Ok(Table { headers: vec!["result".into()], rows: text.lines().map(|l| vec![l.to_string()]).collect(), types: vec![String::new()] });
        };
        let cols = v["meta"].as_array().into_iter().flatten().map(|c| (str_at(c, "/name").to_string(), clickhouse_type(str_at(c, "/type")))).collect();
        Ok(json_table(cols, v["data"].as_array().into_iter().flatten()))
    }

    fn canceller(&self) -> Option<Canceller> {
        let (agent, base, user, pass, id) = (self.agent.clone(), self.base.clone(), self.user.clone(), self.pass.clone(), self.query_id.clone());
        Some(Box::new(move || {
            let id = id.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let sql = format!("KILL QUERY WHERE query_id = {} ASYNC", lit(&id));
            _ = agent.post(format!("{base}/")).header("X-ClickHouse-User", &user).header("X-ClickHouse-Key", &pass).send(sql);
        }))
    }

    fn object_queries(&self) -> Vec<String> {
        vec![
            "SELECT if(engine LIKE '%View', 'view', 'table'), database, name FROM system.tables \
             WHERE database NOT IN ('system', 'INFORMATION_SCHEMA', 'information_schema') AND NOT is_temporary ORDER BY 2, 3"
                .into(),
            "SELECT 'function', '', name FROM system.functions WHERE origin = 'SQLUserDefined' ORDER BY 3".into(),
        ]
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let t = self.query(&format!("SELECT name, type FROM system.columns WHERE database = {} AND table = {} ORDER BY position", lit(schema), lit(table)))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    fn primary_key(&mut self, schema: &str, table: &str) -> Result<Vec<String>> {
        let t = self.query(&format!(
            "SELECT name FROM system.columns WHERE database = {} AND table = {} AND is_in_primary_key ORDER BY position",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|mut r| r.remove(0)).collect())
    }

    fn object_ddl(&mut self, _kind: Kind, schema: &str, name: &str) -> Result<String> {
        let t = self.query(&format!("SHOW CREATE TABLE {}.{}", quote_ident('"', schema), quote_ident('"', name)))?;
        t.rows.first().and_then(|r| r.first()).cloned().ok_or_else(|| anyhow!("no definition returned"))
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        let q = |s: &str, n: &str| format!("{}.{}", quote_ident('"', s), quote_ident('"', n));
        Ok(match *op {
            Ddl::Rename { kind: Kind::Table | Kind::View, schema, name, to } => format!("RENAME TABLE {} TO {}", q(schema, name), q(schema, to)),
            Ddl::Copy { schema, name, to } => {
                format!("CREATE TABLE {} ENGINE = MergeTree ORDER BY tuple() AS SELECT * FROM {}", q(schema, to), q(schema, name))
            }
            Ddl::SetType { schema, table, column, ty } => format!("ALTER TABLE {} MODIFY COLUMN {} {ty}", q(schema, table), quote_ident('"', column)),
            _ => standard_ddl(op, '"')?,
        })
    }
}

// ---- Trino / Presto ----

/// `trino://user[:pass]@host:8080/catalog/schema` (`presto://` too). HTTPS with `trinos://`, `?ssl=true` or port 443;
/// a password needs HTTPS, as the server requires.
pub struct Trino {
    agent: ureq::Agent,
    base: String,
    headers: Vec<(String, String)>,
    next: Arc<Mutex<Option<String>>>,
}

impl Trino {
    pub fn connect(target: &str) -> Result<Trino> {
        let t = Target::parse(target)?;
        let presto = t.scheme.starts_with("presto");
        let tls = t.scheme.ends_with('s') || t.flag("ssl") || t.port == Some(443);
        let p = if presto { "Presto" } else { "Trino" };
        let user = if t.user.is_empty() { std::env::var("USER").unwrap_or_else(|_| "sqlterm".into()) } else { t.user.clone() };
        let mut headers = vec![(format!("X-{p}-User"), user.clone()), (format!("X-{p}-Source"), "sqlterm".into())];
        if let Some(c) = t.path.first() {
            headers.push((format!("X-{p}-Catalog"), c.clone()));
        }
        if let Some(s) = t.path.get(1) {
            headers.push((format!("X-{p}-Schema"), s.clone()));
        }
        if let Some(pass) = &t.pass {
            headers.push(("Authorization".into(), basic(&user, pass)));
        }
        let mut db = Trino { agent: agent(), base: t.base(tls, if tls { 443 } else { 8080 }), headers, next: Arc::default() };
        db.query("SELECT 1")?;
        Ok(db)
    }

    fn get(&self, url: &str) -> Result<Value> {
        let mut req = self.agent.get(url);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        json_body(req.call())
    }
}

impl Db for Trino {
    fn sql_dialect(&self) -> Option<&'static str> {
        Some("trino")
    }

    fn primary_key_sql(&self, _schema: &str, _table: &str, _cols: &[(String, String)]) -> Result<String> {
        bail!("Trino has no primary keys")
    }

    fn foreign_key_sql(&self, _schema: &str, _table: &str, _column: &str, _refs: &str) -> Result<String> {
        bail!("Trino has no foreign keys")
    }

    fn has_foreign_keys(&self) -> bool {
        false
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        let mut req = self.agent.post(format!("{}/v1/statement", self.base));
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        // Trino rejects a trailing semicolon.
        let mut v = json_body(req.send(sql.trim().trim_end_matches(';')))?;
        let (mut cols, mut rows) = (None, vec![]);
        loop {
            if let Some(msg) = v.pointer("/error/message").and_then(Value::as_str) {
                bail!("{msg}");
            }
            if cols.is_none()
                && let Some(c) = v["columns"].as_array()
            {
                cols = Some(c.iter().map(|c| (str_at(c, "/name").to_string(), str_at(c, "/type").to_string())).collect::<Vec<_>>());
            }
            rows.extend(v["data"].as_array().into_iter().flatten().cloned());
            let next = v["nextUri"].as_str().map(String::from);
            *self.next.lock().unwrap_or_else(|e| e.into_inner()) = next.clone();
            let Some(next) = next else { break };
            v = self.get(&next)?;
        }
        Ok(match cols {
            Some(cols) => json_table(cols, &rows),
            None => Table::status("OK".into()),
        })
    }

    fn canceller(&self) -> Option<Canceller> {
        let (agent, next, headers) = (self.agent.clone(), self.next.clone(), self.headers.clone());
        Some(Box::new(move || {
            if let Some(url) = next.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let mut req = agent.delete(&url);
                for (k, v) in &headers {
                    req = req.header(k, v);
                }
                _ = req.call();
            }
        }))
    }
}

// ---- Remote SQLite: Turso and D1 ----

/// A transport that runs one SQLite statement.
pub trait Remote: Send {
    fn run(&mut self, sql: &str) -> Result<Table>;

    fn canceller(&self) -> Option<Canceller> {
        None
    }
}

/// SQLite's catalog over a remote transport.
pub struct RemoteSqlite<R>(pub R);

impl<R: Remote> Db for RemoteSqlite<R> {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn foreign_keys_sql(&self) -> &'static str {
        super::sqlite::FOREIGN_KEYS
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("sqlite")
    }

    fn primary_key_sql(&self, _schema: &str, _table: &str, _cols: &[(String, String)]) -> Result<String> {
        bail!("SQLite can't add a primary key to an existing table; set it when creating the table")
    }

    fn foreign_key_sql(&self, _schema: &str, _table: &str, _column: &str, _refs: &str) -> Result<String> {
        bail!("SQLite can't add a foreign key to an existing table; set References when creating the table")
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        self.0.run(sql)
    }

    fn canceller(&self) -> Option<Canceller> {
        self.0.canceller()
    }

    fn object_queries(&self) -> Vec<String> {
        sqlite::object_queries()
    }

    fn columns(&mut self, _schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        sqlite::columns(self, table)
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        sqlite::ddl_sql(op)
    }

    fn object_ddl(&mut self, _kind: Kind, _schema: &str, name: &str) -> Result<String> {
        sqlite::object_ddl(self, name)
    }

    fn primary_key(&mut self, _schema: &str, table: &str) -> Result<Vec<String>> {
        sqlite::primary_key(self, table)
    }
}

/// `libsql://db-org.turso.io?authToken=...` (also `turso://`) over HTTPS; `libsql+http://host:8080` for a local sqld.
pub struct Turso {
    agent: ureq::Agent,
    url: String,
    token: Option<String>,
}

impl Turso {
    pub fn connect(target: &str) -> Result<RemoteSqlite<Turso>> {
        let t = Target::parse(target)?;
        let tls = t.scheme != "libsql+http";
        let base = match t.port {
            Some(p) => format!("{}://{}:{p}", if tls { "https" } else { "http" }, t.host),
            None => format!("{}://{}", if tls { "https" } else { "http" }, t.host),
        };
        let token = t.param("authtoken").or_else(|| t.param("token")).or_else(|| std::env::var("TURSO_AUTH_TOKEN").ok());
        let mut db = RemoteSqlite(Turso { agent: agent(), url: format!("{base}/v2/pipeline"), token });
        db.query("SELECT 1")?;
        Ok(db)
    }
}

impl Remote for Turso {
    fn run(&mut self, sql: &str) -> Result<Table> {
        let mut req = self.agent.post(&self.url);
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        let v = json_body(req.send_json(json!({"requests": [{"type": "execute", "stmt": {"sql": sql}}, {"type": "close"}]})))?;
        let r = &v["results"][0];
        if r["type"] == "error" {
            bail!("{}", str_at(r, "/error/message"));
        }
        let res = &r["response"]["result"];
        let cols: Vec<(String, String)> =
            res["cols"].as_array().into_iter().flatten().map(|c| (cell_or_empty(&c["name"]), cell_or_empty(&c["decltype"]).to_lowercase())).collect();
        if cols.is_empty() {
            return Ok(Table::status(format!("{} rows affected", res["affected_row_count"].as_u64().unwrap_or(0))));
        }
        let (headers, types) = cols.into_iter().unzip();
        let rows = res["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                row.as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| match c["type"].as_str() {
                        Some("null") => super::NULL.into(),
                        Some("blob") => format!("<{} bytes>", str_at(c, "/base64").len() * 3 / 4),
                        _ => cell(&c["value"]),
                    })
                    .collect()
            })
            .collect();
        Ok(Table { headers, rows, types })
    }
}

fn cell_or_empty(v: &Value) -> String {
    if v.is_null() { String::new() } else { cell(v) }
}

/// `d1://ACCOUNT_ID/DATABASE_ID?token=API_TOKEN` (or the token in CLOUDFLARE_API_TOKEN), over Cloudflare's REST API.
pub struct D1 {
    agent: ureq::Agent,
    url: String,
    token: String,
}

impl D1 {
    pub fn connect(target: &str) -> Result<RemoteSqlite<D1>> {
        let t = Target::parse(target)?;
        let Some(db_id) = t.path.first() else { bail!("use d1://ACCOUNT_ID/DATABASE_ID?token=API_TOKEN") };
        let token = t.param("token").or_else(|| std::env::var("CLOUDFLARE_API_TOKEN").ok()).context("D1 needs ?token= or CLOUDFLARE_API_TOKEN")?;
        let url = format!("https://api.cloudflare.com/client/v4/accounts/{}/d1/database/{}/raw", enc(&t.host), enc(db_id));
        let mut db = RemoteSqlite(D1 { agent: agent(), url, token });
        db.query("SELECT 1")?;
        Ok(db)
    }
}

impl Remote for D1 {
    fn run(&mut self, sql: &str) -> Result<Table> {
        let v = json_body(self.agent.post(&self.url).header("Authorization", format!("Bearer {}", self.token)).send_json(json!({"sql": sql})))?;
        if v["success"] == false {
            bail!("{}", error_message(&v.to_string()).unwrap_or_else(|| v.to_string()));
        }
        let last = v["result"].as_array().and_then(|r| r.last()).cloned().unwrap_or_default();
        let cols: Vec<(String, String)> = last["results"]["columns"].as_array().into_iter().flatten().map(|c| (cell(c), String::new())).collect();
        if cols.is_empty() {
            return Ok(Table::status(format!("{} rows affected", last["meta"]["changes"].as_u64().unwrap_or(0))));
        }
        Ok(json_table(cols, last["results"]["rows"].as_array().into_iter().flatten()))
    }
}

// ---- SurrealDB ----

/// `surrealdb://user:pass@host:8000/namespace/database` over HTTP; `surrealdbs://` for HTTPS. Queries are SurrealQL.
pub struct Surreal {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    database: String,
}

impl Surreal {
    pub fn connect(target: &str) -> Result<Surreal> {
        let t = Target::parse(target)?;
        let tls = t.scheme.ends_with('s') || t.port == Some(443);
        let (Some(ns), Some(db)) = (t.path.first(), t.path.get(1)) else { bail!("use surrealdb://user:pass@host:8000/namespace/database") };
        let mut headers = vec![("Accept".into(), "application/json".into())];
        // 1.x reads NS/DB, 2.x and later surreal-ns/surreal-db.
        for (k, v) in [("surreal-ns", ns), ("surreal-db", db), ("NS", ns), ("DB", db)] {
            headers.push((k.into(), v.clone()));
        }
        if !t.user.is_empty() {
            headers.push(("Authorization".into(), basic(&t.user, t.pass.as_deref().unwrap_or(""))));
        }
        let mut s = Surreal { agent: agent(), url: format!("{}/sql", t.base(tls, 8000)), headers, database: db.clone() };
        s.query("RETURN 1")?;
        Ok(s)
    }

    /// The `result` of each statement.
    fn results(&self, sql: &str) -> Result<Vec<Value>> {
        let mut req = self.agent.post(&self.url);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let v = json_body(req.send(sql))?;
        let mut out = vec![];
        for r in v.as_array().into_iter().flatten() {
            if r["status"] == "ERR" {
                bail!("{}", cell(&r["result"]));
            }
            out.push(r["result"].clone());
        }
        Ok(out)
    }

    /// The `INFO FOR ...` map under its 2.x name or its 1.x abbreviation.
    fn info(&self, sql: &str, key: &str, short: &str) -> Result<serde_json::Map<String, Value>> {
        let r = self.results(sql)?.pop().unwrap_or_default();
        Ok(r.get(key).or_else(|| r.get(short)).and_then(Value::as_object).cloned().unwrap_or_default())
    }
}

impl Db for Surreal {
    fn primary_key_sql(&self, _schema: &str, _table: &str, _cols: &[(String, String)]) -> Result<String> {
        bail!("SurrealDB has no primary keys")
    }

    fn foreign_key_sql(&self, _schema: &str, _table: &str, _column: &str, _refs: &str) -> Result<String> {
        bail!("SurrealDB has no foreign keys")
    }

    fn has_foreign_keys(&self) -> bool {
        false
    }

    /// None: SurrealDB defines tables with DEFINE TABLE, not CREATE TABLE.
    fn column_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        let r = self.results(sql)?.pop().unwrap_or_default();
        let records = match r {
            Value::Array(a) => a,
            v => return Ok(Table { headers: vec!["result".into()], rows: vec![vec![cell(&v)]], types: vec![String::new()] }),
        };
        // Records are schemaless: the columns are every key seen, in first-seen order.
        let mut headers: Vec<String> = vec![];
        for rec in &records {
            for k in rec.as_object().into_iter().flat_map(|o| o.keys()) {
                if !headers.contains(k) {
                    headers.push(k.clone());
                }
            }
        }
        if headers.is_empty() && !records.is_empty() {
            headers.push("value".into());
            let rows = records.iter().map(|r| vec![cell(r)]).collect();
            return Ok(Table { headers, rows, types: vec![String::new()] });
        }
        let rows = records.iter().map(|rec| headers.iter().map(|h| rec.get(h).map_or(String::new(), cell)).collect()).collect();
        Ok(Table { types: vec![String::new(); headers.len()], headers, rows })
    }

    fn quote(&self) -> char {
        '`'
    }

    fn objects(&mut self) -> Result<Vec<Object>> {
        let tables = self.info("INFO FOR DB", "tables", "tb")?;
        Ok(tables.keys().map(|n| Object { kind: Kind::Table, schema: self.database.clone(), name: n.clone() }).collect())
    }

    fn columns(&mut self, _schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let fields = self.info(&format!("INFO FOR TABLE {}", quote_ident('`', table)), "fields", "fd")?;
        Ok(fields
            .iter()
            .map(|(name, def)| {
                // "DEFINE FIELD name ON person TYPE string PERMISSIONS FULL" -> "string"
                let def = cell(def);
                let ty = def.split_once(" TYPE ").map_or("", |(_, t)| t.split_whitespace().next().unwrap_or(""));
                (name.clone(), ty.to_string())
            })
            .collect())
    }

    fn primary_key(&mut self, _schema: &str, _table: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }

    fn preview_sql(&self, _schema: &str, table: &str) -> String {
        format!("SELECT * FROM {} LIMIT 100", quote_ident('`', table))
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        match *op {
            Ddl::Drop { kind: Kind::Table, name, .. } => Ok(format!("REMOVE TABLE {}", quote_ident('`', name))),
            _ => bail!("not available for SurrealDB; write the SurrealQL in the query editor"),
        }
    }

    fn object_ddl(&mut self, _kind: Kind, _schema: &str, name: &str) -> Result<String> {
        let r = self.results("INFO FOR DB")?.pop().unwrap_or_default();
        let tables = r.get("tables").or_else(|| r.get("tb"));
        tables.and_then(|t| t.get(name)).map(cell).ok_or_else(|| anyhow!("no definition returned"))
    }
}

// ---- Databricks ----

/// `databricks://token:TOKEN@HOST/WAREHOUSE_ID?catalog=main&schema=default`, over the SQL Statement Execution API.
/// `?http_path=/sql/1.0/warehouses/ID` works in place of the warehouse in the path.
pub struct Databricks {
    agent: ureq::Agent,
    base: String,
    token: String,
    body: Value,
    statement: Arc<Mutex<Option<String>>>,
}

impl Databricks {
    pub fn connect(target: &str) -> Result<Databricks> {
        let t = Target::parse(target)?;
        let warehouse = t
            .path
            .first()
            .cloned()
            .or_else(|| t.param("http_path").and_then(|p| p.rsplit('/').next().map(String::from)))
            .context("use databricks://token:TOKEN@HOST/WAREHOUSE_ID")?;
        let token = t.pass.clone().or_else(|| t.param("token")).or_else(|| std::env::var("DATABRICKS_TOKEN").ok()).context("Databricks needs a token")?;
        let mut body =
            json!({"warehouse_id": warehouse, "wait_timeout": "10s", "on_wait_timeout": "CONTINUE", "format": "JSON_ARRAY", "disposition": "INLINE"});
        for k in ["catalog", "schema"] {
            if let Some(v) = t.param(k) {
                body[k] = v.into();
            }
        }
        let mut db = Databricks { agent: agent(), base: format!("https://{}", t.host), token, body, statement: Arc::default() };
        db.query("SELECT 1")?;
        Ok(db)
    }

    fn get(&self, path: &str) -> Result<Value> {
        json_body(self.agent.get(format!("{}{path}", self.base)).header("Authorization", format!("Bearer {}", self.token)).call())
    }
}

impl Db for Databricks {
    fn sql_dialect(&self) -> Option<&'static str> {
        Some("databricks")
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        let mut body = self.body.clone();
        body["statement"] = sql.into();
        let url = format!("{}/api/2.0/sql/statements", self.base);
        let mut v = json_body(self.agent.post(&url).header("Authorization", format!("Bearer {}", self.token)).send_json(body))?;
        let id = str_at(&v, "/statement_id").to_string();
        *self.statement.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.clone());
        loop {
            match str_at(&v, "/status/state") {
                "PENDING" | "RUNNING" => {
                    sleep_poll();
                    v = self.get(&format!("/api/2.0/sql/statements/{id}"))?;
                }
                "SUCCEEDED" => break,
                state => bail!("{}", v.pointer("/status/error/message").and_then(Value::as_str).unwrap_or(state)),
            }
        }
        let cols: Vec<(String, String)> = v
            .pointer("/manifest/schema/columns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|c| (str_at(c, "/name").to_string(), str_at(c, "/type_text").to_lowercase()))
            .collect();
        if cols.is_empty() {
            return Ok(Table::status("OK".into()));
        }
        let mut rows: Vec<Value> = v.pointer("/result/data_array").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut next = v.pointer("/result/next_chunk_internal_link").and_then(Value::as_str).map(String::from);
        while let Some(link) = next {
            let chunk = self.get(&link)?;
            rows.extend(chunk["data_array"].as_array().into_iter().flatten().cloned());
            next = chunk["next_chunk_internal_link"].as_str().map(String::from);
        }
        Ok(json_table(cols, &rows))
    }

    fn canceller(&self) -> Option<Canceller> {
        let (agent, base, token, id) = (self.agent.clone(), self.base.clone(), self.token.clone(), self.statement.clone());
        Some(Box::new(move || {
            if let Some(id) = id.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                _ = agent.post(format!("{base}/api/2.0/sql/statements/{id}/cancel")).header("Authorization", format!("Bearer {token}")).send_empty();
            }
        }))
    }

    fn quote(&self) -> char {
        '`'
    }

    fn primary_key(&mut self, _schema: &str, _table: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

// ---- BigQuery ----

/// An access token, refreshed from gcloud before it expires (they last an hour).
struct GcloudToken {
    fixed: Option<String>,
    cached: Option<(String, Instant)>,
}

impl GcloudToken {
    fn get(&mut self) -> Result<String> {
        if let Some(t) = &self.fixed {
            return Ok(t.clone());
        }
        if let Some((t, at)) = &self.cached
            && at.elapsed() < Duration::from_secs(45 * 60)
        {
            return Ok(t.clone());
        }
        let out = std::process::Command::new("gcloud").args(["auth", "print-access-token"]).output().context("BigQuery needs gcloud (or ?token=)")?;
        if !out.status.success() {
            bail!("gcloud auth print-access-token: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        self.cached = Some((t.clone(), Instant::now()));
        Ok(t)
    }
}

/// `bigquery://PROJECT[/DATASET]?location=US`, signed in through `gcloud auth login` (or `?token=ACCESS_TOKEN`).
pub struct BigQuery {
    agent: ureq::Agent,
    project: String,
    dataset: Option<String>,
    location: String,
    token: Arc<Mutex<GcloudToken>>,
    job: Arc<Mutex<Option<String>>>,
}

impl BigQuery {
    pub fn connect(target: &str) -> Result<BigQuery> {
        let t = Target::parse(target)?;
        let fixed = t.param("token").or_else(|| std::env::var("GOOGLE_OAUTH_ACCESS_TOKEN").ok());
        let mut db = BigQuery {
            agent: agent(),
            project: t.host.clone(),
            dataset: t.path.first().cloned(),
            location: t.param("location").unwrap_or_else(|| "US".into()),
            token: Arc::new(Mutex::new(GcloudToken { fixed, cached: None })),
            job: Arc::default(),
        };
        db.query("SELECT 1")?;
        Ok(db)
    }

    fn token(&self) -> Result<String> {
        self.token.lock().unwrap_or_else(|e| e.into_inner()).get()
    }

    fn base(&self) -> String {
        format!("https://bigquery.googleapis.com/bigquery/v2/projects/{}", enc(&self.project))
    }

    fn region(&self) -> String {
        format!("`region-{}`", self.location.to_lowercase())
    }
}

/// A BigQuery cell: `{"v": ...}`, where records nest as `{"f": [...]}` and repeated fields as arrays.
fn bq_value(v: &Value) -> Value {
    match v {
        Value::Object(o) if o.contains_key("f") => Value::Array(o["f"].as_array().into_iter().flatten().map(|c| bq_value(&c["v"])).collect()),
        Value::Object(o) if o.contains_key("v") => bq_value(&o["v"]),
        Value::Array(a) => Value::Array(a.iter().map(bq_value).collect()),
        v => v.clone(),
    }
}

fn bq_cell(v: &Value, ty: &str) -> String {
    match (bq_value(v), ty) {
        // Timestamps come as seconds since the epoch.
        (Value::String(s), "timestamp") => s
            .parse::<f64>()
            .ok()
            .and_then(|secs| chrono::DateTime::from_timestamp_micros((secs * 1e6).round() as i64))
            .map_or(s, |t| t.format("%Y-%m-%d %H:%M:%S%.f UTC").to_string()),
        (v, _) => cell(&v),
    }
}

impl Db for BigQuery {
    fn sql_dialect(&self) -> Option<&'static str> {
        Some("bigquery")
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        let mut body = json!({"query": sql, "useLegacySql": false, "location": self.location, "timeoutMs": 2000});
        if let Some(d) = &self.dataset {
            body["defaultDataset"] = json!({"projectId": self.project, "datasetId": d});
        }
        let auth = format!("Bearer {}", self.token()?);
        let mut v = json_body(self.agent.post(format!("{}/queries", self.base())).header("Authorization", &auth).send_json(body))?;
        let job = str_at(&v, "/jobReference/jobId").to_string();
        *self.job.lock().unwrap_or_else(|e| e.into_inner()) = Some(job.clone());
        let results = |extra: &str| -> Result<Value> {
            let url = format!("{}/queries/{}?location={}&timeoutMs=10000{extra}", self.base(), enc(&job), enc(&self.location));
            json_body(self.agent.get(&url).header("Authorization", &auth).call())
        };
        while v["jobComplete"] == false {
            v = results("")?;
        }
        let fields = v.pointer("/schema/fields").and_then(Value::as_array).cloned().unwrap_or_default();
        if fields.is_empty() {
            return Ok(Table::status(format!("{} rows affected", str_at(&v, "/numDmlAffectedRows"))));
        }
        let types: Vec<String> = fields.iter().map(|f| str_at(f, "/type").to_lowercase()).collect();
        let mut out = Table { headers: fields.iter().map(|f| str_at(f, "/name").to_string()).collect(), types, rows: vec![] };
        loop {
            for r in v["rows"].as_array().into_iter().flatten() {
                let cells = r["f"].as_array().into_iter().flatten();
                out.rows.push(cells.zip(&out.types).map(|(c, t)| bq_cell(&c["v"], t)).collect());
            }
            match v["pageToken"].as_str() {
                Some(page) => v = results(&format!("&pageToken={}", enc(page)))?,
                None => break,
            }
        }
        Ok(out)
    }

    fn canceller(&self) -> Option<Canceller> {
        let (agent, base, location, token, job) = (self.agent.clone(), self.base(), self.location.clone(), self.token.clone(), self.job.clone());
        Some(Box::new(move || {
            let job = job.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let (Some(job), Ok(t)) = (job, token.lock().unwrap_or_else(|e| e.into_inner()).get()) {
                _ = agent
                    .post(format!("{base}/jobs/{}/cancel?location={}", enc(&job), enc(&location)))
                    .header("Authorization", format!("Bearer {t}"))
                    .send_empty();
            }
        }))
    }

    fn quote(&self) -> char {
        '`'
    }

    fn object_queries(&self) -> Vec<String> {
        let r = self.region();
        vec![
            format!(
                "SELECT CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END, table_schema, table_name FROM {r}.INFORMATION_SCHEMA.TABLES ORDER BY 2, 3"
            ),
            format!("SELECT LOWER(routine_type), routine_schema, routine_name FROM {r}.INFORMATION_SCHEMA.ROUTINES ORDER BY 2, 3"),
        ]
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let t = self.query(&format!(
            "SELECT column_name, data_type FROM {}.INFORMATION_SCHEMA.COLUMNS WHERE table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            self.region(),
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    fn primary_key(&mut self, _schema: &str, _table: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }

    fn preview_sql(&self, schema: &str, table: &str) -> String {
        format!("SELECT * FROM {}.{} LIMIT 100", quote_ident('`', schema), quote_ident('`', table))
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        let q = |s: &str, n: &str| format!("{}.{}", quote_ident('`', s), quote_ident('`', n));
        Ok(match *op {
            Ddl::SetType { schema, table, column, ty } => {
                format!("ALTER TABLE {} ALTER COLUMN {} SET DATA TYPE {ty}", q(schema, table), quote_ident('`', column))
            }
            _ => standard_ddl(op, '`')?,
        })
    }

    fn object_ddl(&mut self, _kind: Kind, schema: &str, name: &str) -> Result<String> {
        let t = self.query(&format!("SELECT ddl FROM {}.INFORMATION_SCHEMA.TABLES WHERE table_name = {}", quote_ident('`', schema), lit(name)))?;
        t.rows.first().and_then(|r| r.first()).cloned().ok_or_else(|| anyhow!("no definition returned"))
    }
}

// ---- Snowflake ----

/// `snowflake://ACCOUNT/DATABASE/SCHEMA?warehouse=WH&role=ROLE&token=TOKEN`, over the SQL API.
/// The token is a programmatic access token (or `&token_type=OAUTH` / `KEYPAIR_JWT`); `user:TOKEN@ACCOUNT` works too.
pub struct Snowflake {
    agent: ureq::Agent,
    base: String,
    headers: Vec<(String, String)>,
    context: Value,
    handle: Arc<Mutex<Option<String>>>,
}

impl Snowflake {
    pub fn connect(target: &str) -> Result<Snowflake> {
        let t = Target::parse(target)?;
        let token = t.param("token").or(t.pass.clone()).or_else(|| std::env::var("SNOWFLAKE_TOKEN").ok()).context("Snowflake needs ?token=")?;
        let host = if t.host.contains('.') { t.host.clone() } else { format!("{}.snowflakecomputing.com", t.host) };
        let token_type = t.param("token_type").unwrap_or_else(|| "PROGRAMMATIC_ACCESS_TOKEN".into()).to_uppercase();
        let headers = vec![
            ("Authorization".into(), format!("Bearer {token}")),
            ("X-Snowflake-Authorization-Token-Type".into(), token_type),
            ("Accept".into(), "application/json".into()),
            ("User-Agent".into(), "sqlterm/0.1".into()),
        ];
        let mut context = json!({});
        for (k, v) in
            [("database", t.path.first().cloned()), ("schema", t.path.get(1).cloned()), ("warehouse", t.param("warehouse")), ("role", t.param("role"))]
        {
            if let Some(v) = v {
                context[k] = v.into();
            }
        }
        let mut db = Snowflake { agent: agent(), base: format!("https://{host}/api/v2/statements"), headers, context, handle: Arc::default() };
        db.query("SELECT 1")?;
        Ok(db)
    }

    fn send(&self, req: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> Result<(u16, Value)> {
        let mut req = req;
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let res = req.call()?;
        let status = res.status().as_u16();
        Ok((status, json_body(Ok(res))?))
    }
}

/// The SQL API's canonical values -> text: dates are days and timestamps seconds since the epoch.
fn snowflake_cell(v: &Value, ty: &str) -> String {
    let Some(s) = v.as_str() else { return cell(v) };
    let secs = |s: &str| s.parse::<f64>().ok().and_then(|x| chrono::DateTime::from_timestamp_micros((x * 1e6).round() as i64));
    match ty {
        "date" => s.parse::<i64>().ok().and_then(|d| chrono::DateTime::from_timestamp(d * 86400, 0)).map_or(s.into(), |d| d.format("%Y-%m-%d").to_string()),
        "time" => secs(s).map_or(s.into(), |t| t.format("%H:%M:%S%.f").to_string()),
        "timestamp_ntz" | "timestamp_ltz" => secs(s).map_or(s.into(), |t| t.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
        // "seconds offset", where the offset is minutes + 1440.
        "timestamp_tz" => match s.split_once(' ') {
            Some((t, off)) => match (secs(t), off.parse::<i32>().ok().and_then(|m| chrono::FixedOffset::east_opt((m - 1440) * 60))) {
                (Some(t), Some(off)) => t.with_timezone(&off).format("%Y-%m-%d %H:%M:%S%.f %:z").to_string(),
                _ => s.into(),
            },
            None => s.into(),
        },
        _ => s.into(),
    }
}

impl Db for Snowflake {
    fn sql_dialect(&self) -> Option<&'static str> {
        Some("snowflake")
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        let mut body = self.context.clone();
        body["statement"] = sql.into();
        body["timeout"] = 0.into();
        let mut req = self.agent.post(format!("{}?async=true", self.base));
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let v = json_body(req.send_json(body))?;
        let handle = str_at(&v, "/statementHandle").to_string();
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle.clone());
        let url = format!("{}/{handle}", self.base);
        let v = loop {
            // 202 while running, 200 when done; errors come back as 4xx with a message.
            match self.send(self.agent.get(&url))? {
                (202, _) => sleep_poll(),
                (_, v) => break v,
            }
        };
        let types: Vec<String> = v
            .pointer("/resultSetMetaData/rowType")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|c| match str_at(c, "/type").to_lowercase().as_str() {
                "fixed" => "decimal".to_string(),
                "real" => "double".to_string(),
                "text" => "varchar".to_string(),
                t => t.to_string(),
            })
            .collect();
        let headers = v.pointer("/resultSetMetaData/rowType").and_then(Value::as_array).into_iter().flatten().map(|c| str_at(c, "/name").to_string()).collect();
        let mut out = Table { headers, types, rows: vec![] };
        let parts = v.pointer("/resultSetMetaData/partitionInfo").and_then(Value::as_array).map_or(1, Vec::len);
        let mut page = v;
        for p in 0..parts.max(1) {
            if p > 0 {
                page = self.send(self.agent.get(format!("{url}?partition={p}")))?.1;
            }
            for r in page["data"].as_array().into_iter().flatten() {
                out.rows.push(r.as_array().into_iter().flatten().zip(&out.types).map(|(c, t)| snowflake_cell(c, t)).collect());
            }
        }
        Ok(out)
    }

    fn canceller(&self) -> Option<Canceller> {
        let (agent, base, headers, handle) = (self.agent.clone(), self.base.clone(), self.headers.clone(), self.handle.clone());
        Some(Box::new(move || {
            if let Some(h) = handle.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                let mut req = agent.post(format!("{base}/{h}/cancel"));
                for (k, v) in &headers {
                    req = req.header(k, v);
                }
                _ = req.send_empty();
            }
        }))
    }

    fn object_queries(&self) -> Vec<String> {
        vec![
            "SELECT CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END, table_schema, table_name FROM information_schema.tables \
             WHERE table_schema <> 'INFORMATION_SCHEMA' ORDER BY 2, 3"
                .into(),
            "SELECT 'function', function_schema, function_name FROM information_schema.functions ORDER BY 2, 3".into(),
            "SELECT 'procedure', procedure_schema, procedure_name FROM information_schema.procedures ORDER BY 2, 3".into(),
            "SELECT 'sequence', sequence_schema, sequence_name FROM information_schema.sequences ORDER BY 2, 3".into(),
        ]
    }

    fn primary_key(&mut self, _schema: &str, _table: &str) -> Result<Vec<String>> {
        Ok(vec![])
    }

    fn object_ddl(&mut self, kind: Kind, schema: &str, name: &str) -> Result<String> {
        let q = format!("{}.{}", quote_ident('"', schema), quote_ident('"', name));
        let t = self.query(&format!("SELECT GET_DDL({}, {})", lit(kind.sql()), lit(&q)))?;
        t.rows.first().and_then(|r| r.first()).cloned().ok_or_else(|| anyhow!("no definition returned"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets() {
        let t = Target::parse("trino://me:p%40ss@h:8443/hive/web?SSL=true").unwrap();
        assert_eq!((t.user.as_str(), t.pass.as_deref(), t.host.as_str(), t.port), ("me", Some("p@ss"), "h", Some(8443)));
        assert_eq!(t.path, ["hive", "web"]);
        assert!(t.flag("ssl"));
        assert_eq!(clickhouse_type("Nullable(LowCardinality(String))"), "String");
    }

    #[test]
    fn converts_bigquery_and_snowflake_values() {
        assert_eq!(bq_cell(&json!("1.7e9"), "timestamp"), "2023-11-14 22:13:20 UTC");
        assert_eq!(bq_cell(&json!({"f": [{"v": "a"}, {"v": null}]}), "record"), r#"["a",null]"#);
        assert_eq!(snowflake_cell(&json!("19723"), "date"), "2024-01-01");
        assert_eq!(snowflake_cell(&json!("1700000000.5 1500"), "timestamp_tz"), "2023-11-14 23:13:20.500 +01:00");
        assert_eq!(snowflake_cell(&json!(null), "date"), crate::db::NULL);
    }

    /// Needs local servers on the ports below, e.g.
    /// `docker run -p 18123:8123 -e CLICKHOUSE_USER=u -e CLICKHOUSE_PASSWORD=pw clickhouse/clickhouse-server`,
    /// `-p 18080:8080 trinodb/trino`, `-p 18081:8080 ghcr.io/tursodatabase/libsql-server`,
    /// `-p 18000:8000 surrealdb/surrealdb start --user root --pass root memory`; then `cargo test -- --ignored http`.
    #[test]
    #[ignore]
    fn http_round_trips() {
        let open = |url: &str| super::super::open(url).unwrap_or_else(|e| panic!("{url}: {e:#}"));
        for url in ["clickhouse://u:pw@127.0.0.1:18123/default", "libsql+http://127.0.0.1:18081", "trino://me@127.0.0.1:18080/memory/default"] {
            let mut db = open(url);
            _ = db.query("DROP TABLE IF EXISTS sqlterm_t");
            let create = if url.starts_with("clickhouse") {
                "CREATE TABLE sqlterm_t (id Int32, name Nullable(String)) ENGINE = MergeTree ORDER BY id"
            } else {
                "CREATE TABLE sqlterm_t (id INTEGER, name VARCHAR(10))"
            };
            db.query(create).unwrap();
            db.query("INSERT INTO sqlterm_t VALUES (1, 'a'), (2, NULL)").unwrap();
            let t = db.query("SELECT id, name FROM sqlterm_t ORDER BY id").unwrap();
            assert_eq!(t.rows, [vec!["1", "a"], vec!["2", crate::db::NULL]], "{url}");
            let objs = db.objects().unwrap();
            let o = objs.iter().find(|o| o.name == "sqlterm_t").unwrap_or_else(|| panic!("{url}: no sqlterm_t"));
            assert_eq!(db.columns(&o.schema, "sqlterm_t").unwrap().len(), 2, "{url}");
            assert!(db.query("SELEC nonsense").is_err(), "{url}");
            db.query("DROP TABLE sqlterm_t").unwrap();
        }
        let mut db = open("clickhouse://u:pw@127.0.0.1:18123/default");
        let cancel = db.canceller().unwrap();
        let start = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            cancel();
        });
        assert!(db.query("SELECT count() FROM numbers(1000000000000)").is_err());
        assert!(start.elapsed() < Duration::from_secs(5));

        // Newer SurrealDB versions need the namespace and database to exist.
        let setup = "DEFINE NAMESPACE IF NOT EXISTS test; USE NS test; DEFINE DATABASE IF NOT EXISTS test";
        body(agent().post("http://127.0.0.1:18000/sql").header("Authorization", basic("root", "root")).header("Accept", "application/json").send(setup))
            .unwrap();
        let mut db = open("surrealdb://root:root@127.0.0.1:18000/test/test");
        db.query("CREATE person:1 SET name = 'a'; CREATE person:2 SET name = 'b', age = 3").unwrap();
        let t = db.query("SELECT * FROM person ORDER BY id").unwrap();
        assert_eq!(t.rows.len(), 2);
        assert!(t.headers.contains(&"age".into()));
        assert!(db.objects().unwrap().iter().any(|o| o.name == "person"));
        db.query("REMOVE TABLE person").unwrap();
    }
}
