mod app;
mod connform;
mod db;
mod discover;
mod keymap;
mod secrets;
mod snippet;
mod theme;

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::PathBuf;

const USAGE: &str = "\
usage:
  sqlterm                         open the TUI with your saved connections
  sqlterm <name|url|file>         open the TUI connected to a saved connection, URL or file
  sqlterm <name|url|file> -e SQL  run SQL, print the result and exit
  sqlterm <name|url|file> -f FILE run a SQL file, print the last result and exit
      --format table|csv|json|markdown   how -e and -f print (default table)
  sqlterm add <name> <url|file>   save a connection
  sqlterm rm <name>               delete a saved connection
  sqlterm list                    list saved connections
  sqlterm --version               print the version

targets:
  data.duckdb  app.db  app.sqlite    database files (.db is detected by its header; a new one is DuckDB)
  duckdb:///path/file.duckdb     duckdb:// alone is in-memory
  sqlite:///path/file.db
  postgres://user:pass@host:5432/db   (?sslmode=require|verify-ca|verify-full; also cockroachdb:// redshift:// supabase://)
  mysql://user:pass@host:3306/db      (mariadb:// too; ?ssl-mode=required|verify_ca|verify_identity)
  sqlserver://host:1433;user=sa;password=...;databaseName=master;trustServerCertificate=true
  md:db  clickhouse://  trino://  presto://  libsql://  d1://  surrealdb://  databricks://  bigquery://  snowflake://
  ...?ssh=user@jumphost[:port]&ssh_password=...|ssh_key=path   tunnel any network URL through SSH
  ...?password_command=op read op://vault/db/password   get the password from a command (write & as %26)
  sales.parquet  .csv .tsv .json .ndjson .jsonl (also .gz, local or URL)
                                 a data file, opened as a view in in-memory DuckDB

In the TUI, press ? for help.";

/// name -> url, stored as JSON.
type Connections = BTreeMap<String, String>;

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct HistoryEntry {
    pub sql: String,
    /// Unix seconds of the last run.
    pub at: i64,
    #[serde(default)]
    pub starred: bool,
}

/// connection name -> queries, most recent first.
pub type History = BTreeMap<String, Vec<HistoryEntry>>;

/// connection name -> query name -> SQL.
pub type Saved = BTreeMap<String, BTreeMap<String, String>>;

/// UI settings, in settings.json.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub theme: String,
    /// Vim-style modal editing in the query editor; off, it always types.
    #[serde(default = "yes")]
    pub vim: bool,
    /// Connection name -> folder path such as `work/prod`; connections without one sit at the top.
    #[serde(default)]
    pub folders: BTreeMap<String, String>,
    /// Rows the TUI keeps of a result; the rest isn't read into memory.
    #[serde(default = "default_max_rows")]
    pub max_rows: usize,
    /// How the results grid looks: standard, grid, minimal, compact or record.
    #[serde(default)]
    pub table_layout: String,
    /// Thousands separators and decimals aligned on the point.
    #[serde(default = "yes")]
    pub number_format: bool,
}

fn default_max_rows() -> usize {
    100_000
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { theme: String::new(), vim: true, folders: BTreeMap::new(), max_rows: default_max_rows(), table_layout: String::new(), number_format: true }
    }
}

pub fn load_settings() -> Settings {
    read_json("settings.json").unwrap_or_default()
}

pub fn save_settings(settings: &Settings) -> Result<()> {
    write_json("settings.json", settings)
}

fn store_path(file: &str) -> Result<PathBuf> {
    // Tests must never touch the user's saved connections.
    let config =
        if cfg!(test) { std::env::temp_dir().join(format!("sqlterm-test-{}", std::process::id())) } else { dirs::config_dir().context("no config dir")? };
    let dir = config.join("sqlterm");
    // The app was called rlduck: carry its connections, history and settings over once.
    if !dir.exists() && config.join("rlduck").is_dir() {
        _ = std::fs::rename(config.join("rlduck"), &dir);
    }
    Ok(dir.join(file))
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned + Default>(file: &str) -> Result<T> {
    match std::fs::read_to_string(store_path(file)?) {
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("corrupt {file}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn write_json(file: &str, value: &impl serde::Serialize) -> Result<()> {
    let path = store_path(file)?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    // URLs and queries may hold passwords; keep the files private to the user.
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    use std::io::Write;
    opts.open(&path)?.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
    Ok(())
}

/// Saved connections with their secrets read back from the keyring.
/// Saved connections as stored: secrets stay `<keyring>` placeholders until a connection is used
/// (`secrets::load`), so starting sqlterm doesn't ask the keyring for every password.
fn load() -> Result<Connections> {
    read_json::<Connections>("connections.json")
}

/// Saves connections, moving their secrets to the keyring (and dropping those of deleted connections).
fn save(conns: &Connections) -> Result<()> {
    let old: Connections = read_json("connections.json").unwrap_or_default();
    old.keys().filter(|n| !conns.contains_key(*n)).for_each(|n| secrets::forget(n));
    write_json("connections.json", &conns.iter().map(|(n, u)| (n.clone(), secrets::store(n, u))).collect::<Connections>())
}

pub fn load_history() -> Result<History> {
    read_json("query_history.json")
}

pub fn save_history(history: &History) -> Result<()> {
    write_json("query_history.json", history)
}

pub fn load_saved() -> Result<Saved> {
    read_json("saved_queries.json")
}

pub fn save_saved(saved: &Saved) -> Result<()> {
    write_json("saved_queries.json", saved)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Some(i) = theme::find(&load_settings().theme) {
        theme::set(i);
    }
    let mut conns = load()?;
    match args.as_slice() {
        [] => app::run(conns.into_iter().collect(), None),
        ["-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("sqlterm {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["list"] => {
            // The stored form, so passwords stay hidden.
            read_json::<Connections>("connections.json")?.iter().for_each(|(n, u)| println!("{n}\t{u}"));
            Ok(())
        }
        ["add", name, url] => {
            conns.insert(name.to_string(), url.to_string());
            save(&conns)
        }
        ["rm", name] => {
            if conns.remove(*name).is_none() {
                bail!("no connection named {name:?}");
            }
            save(&conns)
        }
        [target, opts @ ..] if opts.first().is_some_and(|o| o.starts_with('-')) => run_cli(&conns, target, opts),
        [target] => {
            let url = conns.get(*target).cloned().unwrap_or(target.to_string());
            app::run(conns.into_iter().collect(), Some((target.to_string(), url)))
        }
        _ => bail!("{USAGE}"),
    }
}

/// `sqlterm <target> -e SQL | -f FILE [--format ...]`: runs the SQL and prints the last statement's result.
fn run_cli(conns: &Connections, target: &str, opts: &[&str]) -> Result<()> {
    let (mut sql, mut format) = (None, "table");
    let mut it = opts.iter();
    while let Some(opt) = it.next() {
        let mut value = || it.next().copied().with_context(|| format!("{opt} needs a value\n\n{USAGE}"));
        match *opt {
            "-e" => sql = Some(value()?.to_string()),
            "-f" => {
                let path = value()?;
                sql = Some(std::fs::read_to_string(path).with_context(|| format!("can't read {path}"))?);
            }
            "--format" => format = value()?,
            _ => bail!("unknown option {opt}\n\n{USAGE}"),
        }
    }
    let Some(sql) = sql else { bail!("give the SQL with -e or a file with -f\n\n{USAGE}") };
    let fmt = match format {
        "table" => None,
        "csv" => Some('c'),
        "json" => Some('j'),
        "markdown" | "md" => Some('m'),
        f => bail!("unknown format {f:?}: use table, csv, json or markdown"),
    };
    let url = conns.get(target).map_or(target.to_string(), |u| secrets::load(target, u));
    let (mut db, notes) = db::open_with_notes(&url)?;
    for note in notes {
        eprintln!("{note}");
    }
    let (tables, err) = db::run_script(&mut *db, &sql);
    if let Some(e) = err {
        return Err(if tables.is_empty() { e } else { e.context(format!("statement {} failed", tables.len() + 1)) });
    }
    let Some((_, t)) = tables.last() else { return Ok(()) };
    match fmt {
        None => print!("{}", format_table(t)),
        Some(c) => println!("{}", app::table_text(&t.headers, t.rows.iter(), c).unwrap_or_default().trim_end()),
    }
    Ok(())
}

fn format_table(t: &db::Table) -> String {
    let widths: Vec<usize> =
        (0..t.headers.len()).map(|i| t.rows.iter().map(|r| db::shown(&r[i]).chars().count()).chain([t.headers[i].chars().count()]).max().unwrap()).collect();
    let line = |cells: &[String]| {
        let padded: Vec<String> = cells.iter().zip(&widths).map(|(c, w)| format!("{:<w$}", db::shown(c))).collect();
        padded.join(" | ").trim_end().to_string() + "\n"
    };
    let mut out = line(&t.headers);
    out += &(widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>().join("-+-") + "\n");
    t.rows.iter().for_each(|r| out += &line(r));
    out + &format!("({} rows)\n", t.rows.len())
}

#[test]
fn formats_aligned() {
    let t = db::Table { headers: vec!["id".into(), "name".into()], rows: vec![vec!["10".into(), "a".into()]], types: vec![] };
    assert_eq!(format_table(&t), "id | name\n---+-----\n10 | a\n(1 rows)\n");
}
