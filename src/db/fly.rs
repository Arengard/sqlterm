//! SQLite on a Fly.io machine over `fly ssh`: `fly+sqlite://app/data/app.db`, read-only unless `?mode=rw`.
//! One `fly ssh console` session runs the sqlite3 shell in quote mode (every value an exact SQL literal);
//! each statement is followed by a marker query, so the output splits cleanly per statement.

use super::http::{Remote, RemoteSqlite};
use super::{Canceller, Table};
use anyhow::{Context, Result, bail};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

pub struct FlySqlite {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    /// What the command wrote to stderr (fly's own messages), for when the session dies.
    stderr: Arc<Mutex<String>>,
    nonce: String,
    n: u64,
}

/// Opens `fly+sqlite://app/path[?mode=rw]`.
pub fn connect(target: &str) -> Result<(RemoteSqlite<FlySqlite>, Vec<String>)> {
    let rest = target.strip_prefix("fly+sqlite://").context("use fly+sqlite://app/path/to/file.db")?;
    let (db, note) = open(rest, false)?;
    Ok((RemoteSqlite(db), vec![note]))
}

/// Opens `fly+duckdb://app/path`: the SQLite file, read-only, through the machine's duckdb CLI, so queries are DuckDB SQL.
pub fn connect_duckdb(target: &str) -> Result<(FlyDuck, Vec<String>)> {
    let rest = target.strip_prefix("fly+duckdb://").context("use fly+duckdb://app/path/to/file.db")?;
    let (db, note) = open(rest, true)?;
    let path = format!("/{}", rest.split_once('?').unwrap_or((rest, "")).0.split_once('/').map_or("", |(_, p)| p));
    Ok((FlyDuck { db, path }, vec![note]))
}

fn open(rest: &str, duck: bool) -> Result<(FlySqlite, String)> {
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let rw = query.split('&').any(|kv| kv == "mode=rw");
    let Some((app, path)) = rest.split_once('/') else { bail!("use fly+sqlite://app/path/to/file.db, e.g. fly+sqlite://my-app/data/app.db") };
    if app.is_empty() || !app.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("{app:?} isn't a Fly app name");
    }
    // The path goes inside a remote sh -c '...'.
    let path = format!("/{path}");
    if path.contains(['\'', '\\', '"', '$', '`']) || path.contains("..") {
        bail!("the database path {path:?} has characters sqlterm won't pass to a remote shell");
    }
    let rw = rw && !duck;
    let flag = if rw { "" } else { "-readonly " };
    let mut cmd = Command::new("fly");
    // duckdb runs in /tmp so it can't drop files next to the database.
    let shell = if duck { "cd /tmp && exec duckdb".to_string() } else { format!("exec sqlite3 {flag}{path}") };
    cmd.args(["ssh", "console", "-a", app, "-C", &format!("sh -c '{shell} 2>&1'")]);
    let mut db = FlySqlite::spawn(cmd).map_err(|e| {
        if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            anyhow::anyhow!("fly+sqlite needs the fly CLI (flyctl) installed and logged in")
        } else {
            e
        }
    })?;
    // Wait up to 5 s for locks the app holds, rather than failing at once.
    db.run(if duck { "" } else { ".timeout 5000" }).context("connecting")?;
    if duck {
        // Own objects go in memory; names not found there fall through to the SQLite file.
        db.run(&format!("ATTACH '{path}' AS db (TYPE sqlite, READ_ONLY);\nUSE memory;\nSET search_path = 'memory.main,db.main';"))
            .context("attaching the database in duckdb")?;
        // DuckDB re-parses a SQLite view's SQL and hands SQLite back text it can't read; sqlite_query runs the body as written.
        let views = db.run(&format!("SELECT name, sql FROM sqlite_scan('{path}', 'sqlite_master') WHERE type = 'view'"))?;
        for v in views.rows {
            if let Some(body) = view_body(&v[1]) {
                db.run(&format!("CREATE VIEW memory.main.{} AS FROM sqlite_query('db', {})", super::ident(&v[0]), super::lit(body)))
                    .with_context(|| format!("view {}", v[0]))?;
            }
        }
    }
    let note = if rw { format!("{app}: full access, writes go to the live database") } else { format!("{app}: read-only") };
    Ok((db, note))
}

/// The query of a `CREATE VIEW name [(cols)] AS query` statement.
fn view_body(sql: &str) -> Option<&str> {
    let lower = sql.to_ascii_lowercase();
    let b = lower.as_bytes();
    // The first standalone AS; view names here are plain identifiers.
    let at = lower.match_indices("as").map(|(i, _)| i).find(|&i| {
        let edge = |c: u8| c.is_ascii_whitespace() || c == b')' || c == b'"';
        i > 0 && edge(b[i - 1]) && b.get(i + 2).is_some_and(|&c| c.is_ascii_whitespace() || c == b'(')
    })?;
    Some(sql[at + 2..].trim())
}

/// A Fly SQLite file seen through DuckDB. Listing reads sqlite_master raw: DuckDB's own catalog fails on a view it can't prepare.
pub struct FlyDuck {
    db: FlySqlite,
    path: String,
}

impl super::Db for FlyDuck {
    fn query(&mut self, sql: &str) -> Result<Table> {
        self.db.run(sql)
    }

    fn canceller(&self) -> Option<Canceller> {
        self.db.canceller()
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("duckdb")
    }

    fn object_queries(&self) -> Vec<String> {
        vec![format!(
            "SELECT type, 'main', name FROM sqlite_scan('{}', 'sqlite_master') WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY 3",
            self.path
        )]
    }

    fn columns(&mut self, _schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        super::sqlite::columns(self, table)
    }

    fn object_ddl(&mut self, _kind: super::Kind, _schema: &str, name: &str) -> Result<String> {
        super::ddl_text(self.query(&format!("SELECT sql FROM sqlite_scan('{}', 'sqlite_master') WHERE name = {}", self.path, super::lit(name)))?)
    }

    fn primary_key(&mut self, _schema: &str, table: &str) -> Result<Vec<String>> {
        super::sqlite::primary_key(self, table)
    }
}

impl FlySqlite {
    /// Starts a sqlite3 shell (`cmd` runs it, with stderr merged into stdout) and checks it answers.
    pub fn spawn(mut cmd: Command) -> Result<FlySqlite> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(mut err) = child.stderr.take() {
            let sink = stderr.clone();
            std::thread::spawn(move || {
                let mut s = String::new();
                _ = std::io::Read::read_to_string(&mut err, &mut s);
                sink.lock().unwrap_or_else(|e| e.into_inner()).push_str(&s);
            });
        }
        let (Some(stdin), Some(out)) = (child.stdin.take(), child.stdout.take()) else { bail!("couldn't talk to sqlite3") };
        let nonce = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        let mut db = FlySqlite { child, stdin, out: BufReader::new(out), stderr, nonce, n: 0 };
        db.run(".mode quote\n.headers on").context("connecting")?;
        Ok(db)
    }

    /// Runs `sql` and the marker query after it; the output up to the marker, parsed.
    fn exec(&mut self, sql: &str) -> Result<Table> {
        let marker = format!("<<sqlterm {} {}>>", self.nonce, self.n);
        // The lone ; ends a statement missing one; SQLite ignores the empty statement.
        if writeln!(self.stdin, "{sql}\n;\nSELECT '{marker}';").and_then(|()| self.stdin.flush()).is_err() {
            return Err(self.died());
        }
        let end = format!("'{marker}'");
        let mut text = String::new();
        loop {
            let mut line = String::new();
            match self.out.read_line(&mut line) {
                Ok(0) | Err(_) => return Err(self.died()),
                Ok(_) => {}
            }
            if line.trim_end_matches(['\n', '\r']) == end {
                break;
            }
            text.push_str(&line);
        }
        // Drop the marker's own header line.
        let text = text.strip_suffix(&format!("'''{marker}'''\n")).unwrap_or(&text);
        parse(text)
    }

    fn died(&mut self) -> anyhow::Error {
        _ = self.child.kill();
        let err = self.stderr.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
        // fly's own chatter says nothing about the cause.
        let noise = ["Connecting to", "A copy of this log", "Error: ssh shell: Process exited"];
        let why: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty() && !noise.iter().any(|n| l.starts_with(n))).take(3).collect();
        anyhow::anyhow!("the session ended{}; reconnect to start a new one", if why.is_empty() { String::new() } else { format!(": {}", why.join("; ")) })
    }
}

impl Remote for FlySqlite {
    fn run(&mut self, sql: &str) -> Result<Table> {
        let table = self.exec(sql)?;
        if table.headers != ["result"] || table.rows != [vec!["OK".to_string()]] {
            return Ok(table);
        }
        // sqlite3 prints no header for a query with no rows; a temp view of it names the columns.
        let stmts: Vec<String> = super::split_statements(sql).into_iter().map(|(_, s)| s).filter(|s| !s.trim().is_empty()).collect();
        let [one] = stmts.as_slice() else { return Ok(table) };
        let word = one.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("").to_ascii_lowercase();
        if !["select", "with", "values"].contains(&word.as_str()) {
            return Ok(table);
        }
        let view = format!("sqlterm_cols_{}", self.nonce);
        let one = one.trim().trim_end_matches(';');
        let cols = self.exec(&format!("CREATE TEMP VIEW \"{view}\" AS {one};\nSELECT name FROM pragma_table_info('{view}');\nDROP VIEW temp.\"{view}\";"));
        Ok(match cols {
            Ok(c) if c.headers == ["name"] => {
                let headers: Vec<String> = c.rows.into_iter().map(|r| r[0].clone()).collect();
                Table { types: vec![String::new(); headers.len()], headers, rows: vec![] }
            }
            _ => table,
        })
    }

    fn canceller(&self) -> Option<Canceller> {
        // Ending the session stops the query; the next one reports it and asks to reconnect.
        let pid = self.child.id();
        Some(Box::new(move || {
            _ = Command::new("kill").arg(pid.to_string()).status();
        }))
    }
}

impl Drop for FlySqlite {
    fn drop(&mut self) {
        _ = self.child.kill();
        _ = self.child.wait();
    }
}

/// sqlite3's quote-mode output (a header record, then rows) as a table; an error message as an error.
fn parse(text: &str) -> Result<Table> {
    if text.trim().is_empty() {
        return Ok(Table::status("OK".into()));
    }
    let mut records: Vec<Vec<String>> = vec![];
    let mut rec = vec![];
    let mut chars = text.char_indices().peekable();
    // A quoted literal after its opening quote, '' standing for '.
    fn quoted(chars: &mut std::iter::Peekable<std::str::CharIndices>) -> String {
        let mut s = String::new();
        while let Some((_, c)) = chars.next() {
            if c == '\'' {
                if chars.peek().is_some_and(|&(_, c)| c == '\'') {
                    chars.next();
                } else {
                    break;
                }
            }
            s.push(c);
        }
        s
    }
    while let Some(&(at, c)) = chars.peek() {
        match c {
            '\'' => {
                chars.next();
                rec.push(quoted(&mut chars));
            }
            // Newer sqlite3 shells write text with control characters as unistr('a\u000ab').
            'u' if text[at..].starts_with("unistr('") => {
                for _ in 0.."unistr('".len() {
                    chars.next();
                }
                let s = quoted(&mut chars);
                if chars.peek().is_some_and(|&(_, c)| c == ')') {
                    chars.next();
                }
                rec.push(unistr(&s));
            }
            '\n' => {
                chars.next();
                records.push(std::mem::take(&mut rec));
            }
            ',' => {
                chars.next();
            }
            _ => {
                let start = at;
                let mut end = text.len();
                while let Some(&(i, c)) = chars.peek() {
                    if c == ',' || c == '\n' {
                        end = i;
                        break;
                    }
                    chars.next();
                }
                let tok = &text[start..end];
                // Anything that isn't a literal is sqlite3 reporting an error, e.g. "Parse error near line 1: ...".
                let literal = tok == "NULL"
                    || tok.parse::<f64>().is_ok()
                    || tok.eq_ignore_ascii_case("inf")
                    || tok.eq_ignore_ascii_case("-inf")
                    || (tok.len() >= 3 && tok[..2].eq_ignore_ascii_case("x'") && tok.ends_with('\''));
                if !literal {
                    bail!("{}", text[start..].trim());
                }
                rec.push(if tok[..1].eq_ignore_ascii_case("x") && tok.len() >= 3 && tok.ends_with('\'') {
                    format!("<{} bytes>", (tok.len() - 3) / 2)
                } else if tok == "NULL" {
                    super::NULL.to_string()
                } else {
                    tok.to_string()
                });
            }
        }
    }
    if !rec.is_empty() {
        records.push(rec);
    }
    let mut records = records.into_iter();
    let headers = records.next().unwrap_or_default();
    let types = vec![String::new(); headers.len()];
    Ok(Table { headers, rows: records.collect(), types })
}

/// Decodes SQLite's unistr() escapes: \\, \XXXX, \uXXXX, \+XXXXXX and \UXXXXXXXX.
fn unistr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let digits = match it.peek() {
            Some('\\') => {
                it.next();
                out.push('\\');
                continue;
            }
            Some('u') => 4,
            Some('+') => 6,
            Some('U') => 8,
            _ => 4,
        };
        if matches!(it.peek(), Some('u' | '+' | 'U')) {
            it.next();
        }
        let hex: String = it.by_ref().take(digits).collect();
        out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    /// The local sqlite3 shell on a scratch file, run the way fly ssh runs it remotely.
    fn local(path: &str, rw: bool) -> RemoteSqlite<FlySqlite> {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("exec sqlite3 {}'{path}' 2>&1", if rw { "" } else { "-readonly " })]);
        RemoteSqlite(FlySqlite::spawn(cmd).unwrap())
    }

    #[test]
    fn reads_writes_and_refuses_writes_when_read_only() {
        let dir = std::env::temp_dir().join(format!("sqlterm-fly-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db").to_string_lossy().into_owned();
        let mut rw = local(&path, true);
        rw.query("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n REAL, b BLOB)").unwrap();
        rw.query("INSERT INTO t VALUES (1, 'it''s, a\nnew line', 1.5, x'00ff'), (2, NULL, -3, NULL)").unwrap();
        let t = rw.query("SELECT * FROM t ORDER BY id").unwrap();
        assert_eq!(t.headers, ["id", "name", "n", "b"]);
        assert_eq!(t.rows, [vec!["1", "it's, a\nnew line", "1.5", "<2 bytes>"], vec!["2", crate::db::NULL, "-3.0", crate::db::NULL]]);
        let e = rw.query("SELECT nope FROM nothing").err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("error"), "{e}");
        assert_eq!(rw.query("SELECT 1 AS x").unwrap().rows, [vec!["1"]], "the session goes on after an error");
        // The explorer's catalog queries work through it.
        assert!(rw.objects().unwrap().iter().any(|o| o.name == "t"));
        assert_eq!(rw.primary_key("main", "t").unwrap(), ["id"]);
        drop(rw);
        let mut ro = local(&path, false);
        assert_eq!(ro.query("SELECT COUNT(*) AS c FROM t").unwrap().rows, [vec!["2"]]);
        let e = ro.query("DELETE FROM t").err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("readonly"), "{e}");
        assert_eq!(ro.query("SELECT COUNT(*) AS c FROM t").unwrap().rows, [vec!["2"]]);
        let empty = ro.query("SELECT id, name FROM t WHERE id > 9;").unwrap();
        assert_eq!((empty.headers, empty.rows.len()), (vec!["id".to_string(), "name".to_string()], 0), "no rows still names the columns");
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_both_quote_styles() {
        let t = parse("'a','b'\n'x\ny',unistr('p\\u000aq\\\\r, s')\n").unwrap();
        assert_eq!(t.rows, [vec!["x\ny", "p\nq\\r, s"]]);
    }

    #[test]
    fn cancel_ends_the_session() {
        let dir = std::env::temp_dir().join(format!("sqlterm-fly-c-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = local(&dir.join("c.db").to_string_lossy(), true);
        let cancel = db.canceller().unwrap();
        cancel();
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(db.query("SELECT 1").err().map(|e| e.to_string()).unwrap_or_default().contains("reconnect"));
        _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unsafe_targets() {
        assert!(connect("fly+sqlite://my app/data/x.db").is_err());
        assert!(connect("fly+sqlite://app/data/x'.db").is_err());
        assert!(connect("fly+sqlite://app").is_err());
    }

    #[test]
    fn view_body_skips_the_header() {
        assert_eq!(view_body("CREATE VIEW v AS\nSELECT 1 AS a"), Some("SELECT 1 AS a"));
        assert_eq!(view_body("create view \"has as\"(x) as select 2"), Some("select 2"));
        assert_eq!(view_body("CREATE VIEW basis AS SELECT 3"), Some("SELECT 3"));
    }
}
