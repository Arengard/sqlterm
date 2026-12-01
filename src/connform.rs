//! The connection form: a type picker and per-type fields that build the same URL a user would type.
//! Connections are still stored as URLs, so saved connections load unchanged.

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Shape {
    /// A file path; empty is in-memory.
    File,
    /// scheme://user:pass@host:port/database?options
    Server,
    /// sqlserver://host:port;user=..;password=..;databaseName=..
    SqlServer,
    /// Anything else, typed as a URL.
    Url,
}

pub struct Kind {
    pub name: &'static str,
    scheme: &'static str,
    port: &'static str,
    shape: Shape,
    /// What the Database field holds for this type.
    db_label: &'static str,
}

const fn k(name: &'static str, scheme: &'static str, port: &'static str, shape: Shape, db_label: &'static str) -> Kind {
    Kind { name, scheme, port, shape, db_label }
}

pub const KINDS: &[Kind] = &[
    k("DuckDB file", "duckdb", "", Shape::File, ""),
    k("SQLite file", "sqlite", "", Shape::File, ""),
    k("PostgreSQL", "postgres", "5432", Shape::Server, "Database"),
    k("MySQL", "mysql", "3306", Shape::Server, "Database"),
    k("MariaDB", "mariadb", "3306", Shape::Server, "Database"),
    k("SQL Server", "sqlserver", "1433", Shape::SqlServer, "Database"),
    k("ClickHouse", "clickhouse", "8123", Shape::Server, "Database"),
    k("Trino", "trino", "8080", Shape::Server, "Catalog/schema"),
    k("CockroachDB", "cockroachdb", "26257", Shape::Server, "Database"),
    k("Redshift", "redshift", "5439", Shape::Server, "Database"),
    k("SurrealDB", "surrealdb", "8000", Shape::Server, "Namespace/db"),
    k("Other (URL)", "", "", Shape::Url, ""),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Field {
    Name,
    Type,
    Path,
    Url,
    Host,
    Port,
    User,
    Password,
    Database,
    Ssh,
    Options,
}

impl Field {
    pub fn label(self, kind: &Kind) -> &'static str {
        match self {
            Field::Name => "Name",
            Field::Type => "Type",
            Field::Path => "File",
            Field::Url => "URL",
            Field::Host => "Host",
            Field::Port => "Port",
            Field::User => "User",
            Field::Password => "Password",
            Field::Database => kind.db_label,
            Field::Ssh => "SSH via",
            Field::Options => "Options",
        }
    }

    pub fn hint(self, kind: &Kind) -> &'static str {
        match self {
            Field::Path if kind.scheme == "duckdb" => "path to .duckdb, or empty for in-memory",
            Field::Path => "path to .db/.sqlite, or empty for in-memory",
            Field::Url => "e.g. md:db, libsql://..., snowflake://..., data.parquet",
            Field::Ssh => "optional user@jumphost[:port]",
            Field::Options if kind.shape == Shape::SqlServer => "optional, e.g. trustServerCertificate=true",
            Field::Options => "optional, e.g. sslmode=require",
            Field::Password => "stored in the OS keyring",
            _ => "",
        }
    }
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct Values {
    pub path: String,
    pub url: String,
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
    pub database: String,
    pub ssh: String,
    pub options: String,
}

pub struct ConnForm {
    pub name: String,
    pub kind: usize,
    pub v: Values,
    /// Index into fields().
    pub at: usize,
    /// The field the last error points at.
    pub bad: Option<Field>,
    pub error: Option<String>,
    pub editing: Option<usize>,
}

impl ConnForm {
    pub fn new(name: &str, url: &str, editing: Option<usize>) -> ConnForm {
        let (kind, v) = parse(url);
        ConnForm { name: name.into(), kind, v, at: 0, bad: None, error: None, editing }
    }

    pub fn kind(&self) -> &'static Kind {
        &KINDS[self.kind]
    }

    pub fn fields(&self) -> Vec<Field> {
        use Field::*;
        let mut f = vec![Name, Type];
        f.extend(match self.kind().shape {
            Shape::File => vec![Path],
            Shape::Url => vec![Url],
            Shape::Server | Shape::SqlServer => vec![Host, Port, User, Password, Database, Ssh, Options],
        });
        f
    }

    pub fn field(&self) -> Field {
        self.fields()[self.at.min(self.fields().len() - 1)]
    }

    pub fn value(&self, f: Field) -> &str {
        match f {
            Field::Name => &self.name,
            Field::Type => self.kind().name,
            _ => self.slot(f).map_or("", |s| s),
        }
    }

    fn slot(&self, f: Field) -> Option<&String> {
        let v = &self.v;
        Some(match f {
            Field::Path => &v.path,
            Field::Url => &v.url,
            Field::Host => &v.host,
            Field::Port => &v.port,
            Field::User => &v.user,
            Field::Password => &v.password,
            Field::Database => &v.database,
            Field::Ssh => &v.ssh,
            Field::Options => &v.options,
            Field::Name | Field::Type => return None,
        })
    }

    pub fn value_mut(&mut self, f: Field) -> Option<&mut String> {
        let v = &mut self.v;
        Some(match f {
            Field::Name => &mut self.name,
            Field::Path => &mut v.path,
            Field::Url => &mut v.url,
            Field::Host => &mut v.host,
            Field::Port => &mut v.port,
            Field::User => &mut v.user,
            Field::Password => &mut v.password,
            Field::Database => &mut v.database,
            Field::Ssh => &mut v.ssh,
            Field::Options => &mut v.options,
            Field::Type => return None,
        })
    }

    /// Moves the type picker; the server fields carry over and the port follows the type.
    pub fn cycle_kind(&mut self, step: isize) {
        let old = self.kind();
        self.kind = (self.kind as isize + step).rem_euclid(KINDS.len() as isize) as usize;
        if self.v.port.is_empty() || self.v.port == old.port {
            self.v.port = self.kind().port.into();
        }
        self.bad = None;
    }

    pub fn url(&self) -> String {
        build(self.kind, &self.v)
    }

    /// Checks the fields before connecting, so an empty host is named rather than a driver error shown.
    pub fn validate(&self) -> Result<(), (Field, String)> {
        if self.name.trim().is_empty() {
            return Err((Field::Name, "give the connection a name".into()));
        }
        match self.kind().shape {
            Shape::Url if self.v.url.trim().is_empty() => Err((Field::Url, "type a URL or file path".into())),
            Shape::Server | Shape::SqlServer => {
                if self.v.host.trim().is_empty() {
                    return Err((Field::Host, "the host is empty".into()));
                }
                if !self.v.port.is_empty() && self.v.port.parse::<u16>().is_err() {
                    return Err((Field::Port, format!("{:?} is not a port number (1-65535)", self.v.port)));
                }
                if self.v.host.contains(['/', '@', '?', ' ']) {
                    return Err((Field::Host, "the host is just a name or address, without / @ ? or spaces".into()));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The field a connection error most likely points at.
    pub fn blame(&self, error: &str) -> Field {
        let e = error.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| e.contains(w));
        match self.kind().shape {
            Shape::File => Field::Path,
            Shape::Url => Field::Url,
            _ if has(&["ssh", "jump host", "known_hosts"]) => Field::Ssh,
            _ if has(&["password", "authentication", "access denied", "login failed", "auth"]) => Field::Password,
            _ if has(&["role", "user"]) => Field::User,
            _ if has(&["database", "catalog", "schema", "namespace"]) && has(&["not exist", "unknown", "not found"]) => Field::Database,
            _ if has(&["sslmode", "ssl-mode", "option", "parameter"]) => Field::Options,
            // Refused: the host answered but nothing listens on that port.
            _ if has(&["port", "refused"]) => Field::Port,
            _ => Field::Host,
        }
    }
}

fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}

fn dec(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

pub fn build(kind: usize, v: &Values) -> String {
    let k = &KINDS[kind];
    match k.shape {
        Shape::File if v.path.trim().is_empty() => format!("{}://", k.scheme),
        // A path keeps working as the user typed it; the scheme only pins the engine.
        Shape::File => format!("{}://{}", k.scheme, v.path.trim()),
        Shape::Url => v.url.trim().to_string(),
        Shape::SqlServer => {
            let mut s = format!("sqlserver://{}", v.host.trim());
            if !v.port.is_empty() {
                s += &format!(":{}", v.port);
            }
            let brace = |x: &str| if x.contains([';', '{', '}']) { format!("{{{}}}", x.replace('}', "}}")) } else { x.to_string() };
            for (key, val) in [("user", &v.user), ("password", &v.password), ("databaseName", &v.database), ("ssh", &v.ssh)] {
                if !val.is_empty() {
                    s += &format!(";{key}={}", brace(val));
                }
            }
            for o in v.options.split([';', '&']).map(str::trim).filter(|o| !o.is_empty()) {
                s += &format!(";{o}");
            }
            s
        }
        Shape::Server => {
            let mut s = format!("{}://", k.scheme);
            if !v.user.is_empty() {
                s += &enc(&v.user);
                if !v.password.is_empty() {
                    s += &format!(":{}", enc(&v.password));
                }
                s += "@";
            }
            s += v.host.trim();
            if !v.port.is_empty() {
                s += &format!(":{}", v.port);
            }
            if !v.database.is_empty() {
                s += &format!("/{}", v.database.trim_start_matches('/'));
            }
            let mut q: Vec<String> = v.options.split('&').map(str::trim).filter(|o| !o.is_empty()).map(String::from).collect();
            if !v.ssh.is_empty() {
                q.push(format!("ssh={}", v.ssh));
            }
            if !q.is_empty() {
                s += &format!("?{}", q.join("&"));
            }
            s
        }
    }
}

/// The form type and fields for a saved URL; URLs the form can't split exactly open as "Other (URL)".
pub fn parse(url: &str) -> (usize, Values) {
    let other = (KINDS.len() - 1, Values { url: url.into(), ..Default::default() });
    if url.is_empty() {
        return (0, Values::default());
    }
    let parsed = parse_known(url);
    match parsed {
        // Only take a split that builds back to the very same URL, so editing never changes a connection by accident.
        Some((kind, v)) if build(kind, &v) == url => (kind, v),
        _ => other,
    }
}

fn parse_known(url: &str) -> Option<(usize, Values)> {
    let (scheme, rest) = url.split_once("://")?;
    let kind = KINDS.iter().position(|k| k.scheme == scheme && k.shape != Shape::Url)?;
    let mut v = Values::default();
    match KINDS[kind].shape {
        Shape::File => v.path = rest.into(),
        Shape::SqlServer => {
            let mut parts = rest.split(';');
            let hp = parts.next()?;
            (v.host, v.port) = hp.split_once(':').map_or((hp.into(), String::new()), |(h, p)| (h.into(), p.into()));
            let mut opts = vec![];
            for p in parts.filter(|p| !p.is_empty()) {
                let (key, val) = p.split_once('=')?;
                if val.starts_with('{') {
                    return None;
                }
                match key {
                    "user" => v.user = val.into(),
                    "password" => v.password = val.into(),
                    "databaseName" => v.database = val.into(),
                    "ssh" => v.ssh = val.into(),
                    _ => opts.push(p),
                }
            }
            v.options = opts.join(";");
        }
        Shape::Server => {
            let (main, query) = rest.split_once('?').unwrap_or((rest, ""));
            let (auth_host, db) = main.split_once('/').unwrap_or((main, ""));
            let (auth, hp) = auth_host.rsplit_once('@').map_or(("", auth_host), |(a, h)| (a, h));
            if !auth.is_empty() {
                let (u, p) = auth.split_once(':').unwrap_or((auth, ""));
                (v.user, v.password) = (dec(u), dec(p));
            }
            (v.host, v.port) = hp.rsplit_once(':').map_or((hp.into(), String::new()), |(h, p)| (h.into(), p.into()));
            v.database = db.into();
            let mut opts = vec![];
            for o in query.split('&').filter(|o| !o.is_empty()) {
                match o.strip_prefix("ssh=") {
                    Some(s) => v.ssh = s.into(),
                    None => opts.push(o),
                }
            }
            v.options = opts.join("&");
        }
        Shape::Url => return None,
    }
    Some((kind, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(name: &str) -> usize {
        KINDS.iter().position(|k| k.name == name).unwrap()
    }

    #[test]
    fn builds_the_urls_the_app_opens() {
        let v = |host: &str, user: &str, pw: &str, db: &str| Values {
            host: host.into(),
            port: "5432".into(),
            user: user.into(),
            password: pw.into(),
            database: db.into(),
            ..Default::default()
        };
        assert_eq!(build(kind("PostgreSQL"), &v("h", "me", "p@ss:w/rd", "sales")), "postgres://me:p%40ss%3Aw%2Frd@h:5432/sales");
        let mut ssh = v("db.internal", "me", "", "x");
        (ssh.ssh, ssh.options) = ("me@jump".into(), "sslmode=require".into());
        assert_eq!(build(kind("PostgreSQL"), &ssh), "postgres://me@db.internal:5432/x?sslmode=require&ssh=me@jump");
        let mut ms = v("h", "sa", "a;b", "master");
        (ms.port, ms.options) = ("1433".into(), "trustServerCertificate=true".into());
        assert_eq!(build(kind("SQL Server"), &ms), "sqlserver://h:1433;user=sa;password={a;b};databaseName=master;trustServerCertificate=true");
        assert_eq!(build(kind("DuckDB file"), &Values::default()), "duckdb://");
        assert_eq!(build(kind("SQLite file"), &Values { path: "/tmp/a.db".into(), ..Default::default() }), "sqlite:///tmp/a.db");
    }

    #[test]
    fn every_saved_url_round_trips() {
        // Editing a connection and saving it untouched must give back the same URL, whatever its shape.
        for url in [
            "postgres://me:p%40ss@h:5432/sales?sslmode=require&ssh=u@jump",
            "postgres://h/db",
            "mysql://root@127.0.0.1:3306/app",
            "sqlserver://h:1433;user=sa;password=x;databaseName=m;trustServerCertificate=true",
            "sqlserver://h:1433;password={a;b}",
            "trino://me@h:8080/hive/default",
            "duckdb:///abs/x.duckdb",
            "duckdb://",
            "data.duckdb",
            "md:analytics",
            "postgresql://h/db",
            "libsql://db.turso.io?authToken=abc",
            "localhost:5432/sales_report",
            "postgres://u:p%2Fq@h/db",
        ] {
            let (k, v) = parse(url);
            assert_eq!(build(k, &v), url, "{url} as {}", KINDS[k].name);
        }
        assert_eq!(KINDS[parse("mysql://root@h:3306/app").0].name, "MySQL");
        assert_eq!(KINDS[parse("data.duckdb").0].name, "Other (URL)");
    }

    /// Needs throwaway docker servers on the ports below (postgres:16, mysql:8, mariadb:11, mssql 2022, clickhouse, trino, surrealdb,
    /// linuxserver openssh-server); run with `cargo test live_every -- --ignored`.
    #[test]
    #[ignore]
    fn live_every_form_type_connects() {
        const PW: &str = "St0ng!Pass;w/rd";
        let s = |kind_name: &str, port: &str, user: &str, pw: &str, db: &str, opts: &str| {
            let v = Values {
                host: "127.0.0.1".into(),
                port: port.into(),
                user: user.into(),
                password: pw.into(),
                database: db.into(),
                options: opts.into(),
                ..Default::default()
            };
            (kind_name.to_string(), v)
        };
        let mut cases = vec![
            s("PostgreSQL", "35432", "postgres", PW, "app", ""),
            s("MySQL", "33306", "root", PW, "app", ""),
            s("MariaDB", "33307", "root", PW, "app", ""),
            s("SQL Server", "31433", "sa", PW, "master", "trustServerCertificate=true"),
            s("ClickHouse", "38123", "me", PW, "default", ""),
            s("Trino", "38080", "me", "", "tpch/tiny", ""),
            s("SurrealDB", "38000", "root", PW, "ns/db", ""),
        ];
        // Postgres again, through the SSH jump host, which reaches the database at host.docker.internal.
        let mut tunnel = s("PostgreSQL", "35432", "postgres", PW, "app", "ssh_password=sshpw");
        (tunnel.1.host, tunnel.1.ssh) = ("host.docker.internal".into(), "me@127.0.0.1:32222".into());
        cases.push(tunnel);
        let mut failed = vec![];
        for (name, v) in cases {
            let kind = KINDS.iter().position(|k| k.name == name).unwrap();
            let url = build(kind, &v);
            assert_eq!(build(parse(&url).0, &parse(&url).1), url);
            let sql = if name == "SurrealDB" { "RETURN 1" } else { "select 1" };
            match crate::db::open_with_notes(&url).and_then(|(mut db, _)| db.query(sql).map(|_| ())) {
                Ok(()) => eprintln!("ok   {name}  {}", v.ssh),
                Err(e) => failed.push(format!("{name}{}: {e:#}", if v.ssh.is_empty() { "" } else { " via ssh" })),
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// Writes to the real OS keyring; run by hand with `cargo test live_keyring -- --ignored`.
    #[test]
    #[ignore]
    fn live_keyring_round_trip() {
        let url = build(2, &Values { host: "h".into(), user: "u".into(), password: "St0ng!Pass;w/rd".into(), ..Default::default() });
        let stored = crate::secrets::store("sqlterm-selftest", &url);
        assert!(!stored.contains("St0ng"), "{stored}");
        assert_eq!(crate::secrets::load("sqlterm-selftest", &stored), url);
        keyring::Entry::new("sqlterm", "sqlterm-selftest").unwrap().delete_credential().unwrap();
    }

    /// Time to a result for a 10M-row table; needs the bench container. `cargo test --release bench_big -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_big_result() {
        crate::db::set_row_limit(10_000);
        let all = [
            "postgres://postgres:pw@127.0.0.1:35432/app",
            "mysql://root:pw@127.0.0.1:33306/app",
            "sqlserver://127.0.0.1:31433;user=sa;password=Str0ng!pw;databaseName=master;trustServerCertificate=true",
            "clickhouse://me:pw@127.0.0.1:38123/default",
        ];
        let only = std::env::var("BENCH_URL").ok();
        for url in all.into_iter().filter(|u| only.as_deref().is_none_or(|o| u.starts_with(o))) {
            let (mut db, _) = crate::db::open_with_notes(url).unwrap();
            let t0 = std::time::Instant::now();
            let t = db.query("select * from big").unwrap();
            eprintln!("{url}: {} rows kept in {:?}", t.rows.len(), t0.elapsed());
        }
        if std::env::var("PG_ONLY").is_ok() {
            return;
        }
        let (mut db, _) = crate::db::open_with_notes(":memory:").unwrap();
        db.query("create table big as select g as id, g%1000 as fk, md5(g::text) as name from range(10000000) t(g)").unwrap();
        let t0 = std::time::Instant::now();
        let t = db.query("select * from big").unwrap();
        eprintln!("duckdb: {} rows kept in {:?}", t.rows.len(), t0.elapsed());
    }

    /// COPY streaming must show exactly what simple_query showed, keep the connection usable, and not abort transactions.
    #[test]
    #[ignore]
    fn live_pg_copy_matches_simple_query() {
        let (mut db, _) = crate::db::open_with_notes("postgres://postgres:pw@127.0.0.1:35432/app").unwrap();
        let sql = r#"select null::text a, '' b, E'tab\there\nnew\\back' c, '{1,NULL,3}'::int[] d, '{"k": [1, null]}'::jsonb e,
            '\xdeadbeef'::bytea f, 1.50::numeric g, 'žluťoučký 🦆' h, true i, '2026-01-02 03:04:05+00'::timestamptz j, interval '1 day' k, 'N' l"#;
        let fast = db.query(sql).unwrap();
        // A leading comment-free multi-statement script takes the old simple_query path: same values expected.
        let slow = db.query(&format!("select 1; {sql}")).unwrap();
        assert_eq!(fast.headers, slow.headers);
        assert_eq!(fast.rows, slow.rows);
        assert_eq!(fast.types, slow.types);
        // Cut short and cancelled: the connection still works and nothing else changes.
        crate::db::set_row_limit(5);
        assert_eq!(db.query("select * from big").unwrap().rows.len(), 6);
        assert_eq!(db.query("select count(*) from t1").unwrap().rows, vec![vec!["0".to_string()]]);
        // Inside a transaction: no cancel, so the transaction survives and commits.
        db.query("begin").unwrap();
        db.query("insert into t1 (id) values (1)").unwrap();
        assert_eq!(db.query("select * from big").unwrap().rows.len(), 6);
        db.query("commit").unwrap();
        crate::db::set_row_limit(usize::MAX);
        assert_eq!(db.query("select count(*) from t1").unwrap().rows, vec![vec!["1".to_string()]]);
        db.query("delete from t1").unwrap();
        // Statements COPY can't take still work.
        assert!(db.query("select 1 as x into temp tmp_x").is_ok());
        assert_eq!(db.query("select x from tmp_x for update").unwrap().rows, vec![vec!["1".to_string()]]);
        assert!(db.query("select nope").is_err());
        assert_eq!(db.query("select 2").unwrap().rows, vec![vec!["2".to_string()]]);
    }

    /// Prints each backend's answer to awkward queries, to diff between builds.
    #[test]
    #[ignore]
    fn live_snapshot() {
        let cases: &[(&str, &[&str])] = &[
            (
                "postgres://postgres:pw@127.0.0.1:35432/app",
                &[
                    "select null::text a, '' b, E'x\\ty' c, '{1,NULL}'::int[] d, 1.50::numeric e",
                    "select count(*) from (select * from big) s",
                    "select 1; select 2 x",
                    "select id from big order by id limit 3",
                ],
            ),
            (
                "mysql://root:pw@127.0.0.1:33306/app",
                &[
                    "select null a, '' b, 'x\ty' c, 1.50 e, cast('{\"k\":1}' as json) j, x'DEAD' bin",
                    "select count(*) from (select * from big) s",
                    "select 1; select 2 x",
                    "select id from big order by id limit 3",
                    "select nope",
                ],
            ),
            (
                "sqlserver://127.0.0.1:31433;user=sa;password=Str0ng!pw;databaseName=master;trustServerCertificate=true",
                &[
                    "select null a, '' b, N'žluť' c, cast(1.50 as decimal(5,2)) e, cast(0xDEAD as varbinary(2)) f",
                    "select count(*) from (select * from big) s",
                    "select top 3 id from big order by id",
                    "select 1/0 from big",
                    // ROWCOUNT must not leak past a failed limited query: 50 rows inserted, not 6.
                    "declare @t table(a int); insert @t select top 50 id from big; select count(*) from @t",
                    "select 1; select 2 x",
                ],
            ),
            (
                "clickhouse://me:pw@127.0.0.1:38123/default",
                &[
                    "select NULL a, '' b, 'x\ty' c, [1,2] d, toDecimal64(1.5, 2) e, 18446744073709551615 big",
                    "select count() from (select * from big)",
                    "select id from big order by id limit 3",
                    "select 1 format TSV",
                    "select nope",
                    "create table if not exists tmp_s (a Int32) engine=Memory",
                    "insert into tmp_s values (1)",
                    "drop table tmp_s",
                ],
            ),
        ];
        crate::db::set_row_limit(5);
        for (url, qs) in cases {
            let (mut db, _) = crate::db::open_with_notes(url).unwrap();
            for q in *qs {
                match db.query(q) {
                    Ok(t) => println!("SNAP {url} | {q} => {:?} {:?} {:?}", t.headers, t.types, t.rows),
                    Err(e) => println!("SNAP {url} | {q} => ERR {}", e.to_string().lines().next().unwrap_or_default().chars().take(60).collect::<String>()),
                }
            }
            println!("SNAP {url} | big => {} rows", db.query("select * from big").map(|t| t.rows.len()).unwrap_or(0));
            println!("SNAP {url} | after => {:?}", db.query("select 7").map(|t| t.rows));
        }
    }

    #[test]
    fn errors_point_at_a_field() {
        let mut f = ConnForm::new("x", "postgres://me@h:5432/db", None);
        assert_eq!(f.blame("password authentication failed for user \"me\""), Field::Password);
        assert_eq!(f.blame("role \"bob\" does not exist"), Field::User);
        assert_eq!(f.blame("database \"nope\" does not exist"), Field::Database);
        assert_eq!(f.blame("Connection refused (os error 61)"), Field::Port);
        assert_eq!(f.blame("failed to lookup address information: nodename nor servname provided"), Field::Host);
        f.v.port = "99999".into();
        assert_eq!(f.validate().unwrap_err().0, Field::Port);
        f.v.host.clear();
        assert_eq!(f.validate().unwrap_err().0, Field::Host);
        f.name.clear();
        assert_eq!(f.validate().unwrap_err().0, Field::Name);
        // Switching type moves a default port along but keeps one the user typed.
        let mut g = ConnForm::new("x", "", None);
        g.kind = kind("PostgreSQL");
        g.v.port = "5432".into();
        g.cycle_kind(1);
        assert_eq!(g.v.port, "3306");
        g.v.port = "4000".into();
        g.cycle_kind(1);
        assert_eq!(g.v.port, "4000");
    }
}
