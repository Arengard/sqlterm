use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};

mod copy;
mod fly;
pub use copy::{Dialect, copy_table};
mod http;
mod mysql;
mod ssh;

/// How a NULL cell is stored in a `Table`, so it can't be confused with the text 'NULL'.
/// Text a value can't be: no database driver returns a lone NUL character as data in practice.
pub const NULL: &str = "\u{0}";

/// A cell as plain text, NULL spelled out: what copies, CSV and the CLI print.
pub fn shown(v: &str) -> &str {
    if v == NULL { "NULL" } else { v }
}

thread_local! {
    /// Rows a query keeps on this thread; the TUI's query thread sets it so a huge result can't exhaust memory.
    static ROW_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// Keeps at most `n` rows of each result run on this thread, reading one more to tell that there are more.
pub fn set_row_limit(n: usize) {
    ROW_LIMIT.set(n);
}

/// How many rows a driver keeps: the limit plus one, which shows the result was cut short.
fn rows_to_keep() -> usize {
    ROW_LIMIT.get().saturating_add(1)
}

pub struct Table {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// SQL type name per column, lowercase; empty when the backend can't tell.
    pub types: Vec<String>,
}

impl Table {
    pub(crate) fn status(msg: String) -> Table {
        Table { headers: vec!["result".into()], rows: vec![vec![msg]], types: vec!["".into()] }
    }

    /// (type label, kind) per column, inferring from the values where the backend gave no type.
    pub fn column_kinds(&self) -> Vec<(String, ValueKind)> {
        (0..self.headers.len())
            .map(|i| {
                let ty = self.types.get(i).map_or("", String::as_str);
                let label = if ty.is_empty() { infer_type(self.rows.iter().map(|r| r[i].as_str())) } else { ty };
                (label.to_string(), value_kind(label))
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ValueKind {
    Text,
    Integer,
    Float,
    Decimal,
    Bool,
    Date,
    Time,
    Timestamp,
    Interval,
    Uuid,
    Json,
    Nested,
    Binary,
    Other,
}

/// First matching prefix wins, so longer spellings come before their prefixes (interval before int, datetime before date).
const TYPE_PREFIXES: &[(&[&str], ValueKind)] = {
    use ValueKind::*;
    &[
        (&["list", "struct", "map", "array", "union", "_"], Nested),
        (&["json"], Json),
        (&["uuid", "uniqueidentifier", "guid"], Uuid),
        (&["bool", "bit"], Bool),
        (&["interval"], Interval),
        (&["timestamp", "datetime", "smalldatetime"], Timestamp),
        (&["date"], Date),
        (&["time"], Time),
        (&["decimal", "numeric", "money", "smallmoney"], Decimal),
        (&["float", "double", "real"], Float),
        (
            &[
                "int",
                "bigint",
                "smallint",
                "tinyint",
                "mediumint",
                "hugeint",
                "ubigint",
                "uinteger",
                "usmallint",
                "utinyint",
                "uhugeint",
                "serial",
                "bigserial",
                "smallserial",
                "bignum",
            ],
            Integer,
        ),
        (&["blob", "bytea", "binary", "varbinary", "image", "bigvarbin", "bigbinary"], Binary),
        (&["char", "varchar", "text", "string", "nvarchar", "nchar", "ntext", "name", "citext", "enum", "bigvarchar", "bigchar", "bpchar", "xml"], Text),
    ]
};

/// Classifies a type name from any backend (DuckDB, SQLite, Postgres, tiberius ColumnType Debug names).
pub fn value_kind(type_name: &str) -> ValueKind {
    let t = type_name.trim().to_lowercase();
    if t.ends_with("[]") {
        return ValueKind::Nested;
    }
    TYPE_PREFIXES.iter().find(|(ps, _)| ps.iter().any(|p| t.starts_with(p))).map_or(ValueKind::Other, |&(_, k)| k)
}

/// Guesses a column type from its rendered values (up to 1000 non-NULL); "" when all are NULL.
pub fn infer_type<'a>(values: impl Iterator<Item = &'a str>) -> &'static str {
    fn ymd(v: &str) -> bool {
        let b = v.as_bytes();
        b.len() >= 10 && b[..10].iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
    }
    fn ymd_hm(v: &str) -> bool {
        let b = v.as_bytes();
        ymd(v) && b.len() >= 16 && matches!(b[10], b' ' | b'T') && b[11..13].iter().chain(&b[14..16]).all(u8::is_ascii_digit) && b[13] == b':'
    }
    let vals: Vec<&str> = values.filter(|v| *v != NULL).take(1000).collect();
    let all = |f: fn(&str) -> bool| vals.iter().all(|v| f(v));
    if vals.is_empty() {
        ""
    } else if all(|v| v.parse::<i64>().is_ok()) {
        "integer"
    } else if all(|v| v.parse::<f64>().is_ok()) {
        "double"
    } else if all(|v| matches!(v, "true" | "false" | "t" | "f")) {
        "boolean"
    } else if all(ymd_hm) {
        "timestamp"
    } else if all(|v| v.len() == 10 && ymd(v)) {
        "date"
    } else {
        "text"
    }
}

/// Explorer folders, in display order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    Table,
    View,
    Function,
    Procedure,
    Index,
    Trigger,
    Sequence,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::Table, Kind::View, Kind::Function, Kind::Procedure, Kind::Index, Kind::Trigger, Kind::Sequence];

    /// The SQL keyword, as in `DROP TABLE`.
    pub fn sql(self) -> &'static str {
        ["TABLE", "VIEW", "FUNCTION", "PROCEDURE", "INDEX", "TRIGGER", "SEQUENCE"][self as usize]
    }

    pub fn folder(self) -> &'static str {
        ["Tables", "Views", "Functions", "Procedures", "Indexes", "Triggers", "Sequences"][self as usize]
    }

    /// Tables and views can be expanded into columns and selected from.
    pub fn is_relation(self) -> bool {
        matches!(self, Kind::Table | Kind::View)
    }

    fn parse(s: &str) -> Option<Kind> {
        Some(match s.to_lowercase().as_str() {
            "table" | "base table" => Kind::Table,
            "view" => Kind::View,
            "function" | "macro" => Kind::Function,
            "procedure" => Kind::Procedure,
            "index" => Kind::Index,
            "trigger" => Kind::Trigger,
            "sequence" => Kind::Sequence,
            _ => return None,
        })
    }
}

/// A catalog change made from the explorer. Names are unquoted; `definition` and `ty` are SQL the user typed.
pub enum Ddl<'a> {
    Rename {
        kind: Kind,
        schema: &'a str,
        name: &'a str,
        to: &'a str,
    },
    Drop {
        kind: Kind,
        schema: &'a str,
        name: &'a str,
    },
    /// A new table with the same columns and data.
    Copy {
        schema: &'a str,
        name: &'a str,
        to: &'a str,
    },
    /// `definition` is "name type".
    AddColumn {
        schema: &'a str,
        table: &'a str,
        definition: &'a str,
    },
    RenameColumn {
        schema: &'a str,
        table: &'a str,
        column: &'a str,
        to: &'a str,
    },
    DropColumn {
        schema: &'a str,
        table: &'a str,
        column: &'a str,
    },
    SetType {
        schema: &'a str,
        table: &'a str,
        column: &'a str,
        ty: &'a str,
    },
}

fn qualified(q: char, schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(q, schema), quote_ident(q, name))
}

/// Standard SQL for `op`, the `Db::ddl_sql` default that backends adjust.
fn standard_ddl(op: &Ddl, q: char) -> Result<String> {
    Ok(match *op {
        Ddl::Rename { kind: kind @ (Kind::Table | Kind::View), schema, name, to } => {
            format!("ALTER {} {} RENAME TO {}", kind.sql(), qualified(q, schema, name), quote_ident(q, to))
        }
        Ddl::Rename { kind, .. } => bail!("can't rename a {} here", kind.sql().to_lowercase()),
        Ddl::Drop { kind, schema, name } => format!("DROP {} {}", kind.sql(), qualified(q, schema, name)),
        Ddl::Copy { schema, name, to } => format!("CREATE TABLE {} AS SELECT * FROM {}", qualified(q, schema, to), qualified(q, schema, name)),
        Ddl::AddColumn { schema, table, definition } => format!("ALTER TABLE {} ADD COLUMN {definition}", qualified(q, schema, table)),
        Ddl::RenameColumn { schema, table, column, to } => {
            format!("ALTER TABLE {} RENAME COLUMN {} TO {}", qualified(q, schema, table), quote_ident(q, column), quote_ident(q, to))
        }
        Ddl::DropColumn { schema, table, column } => format!("ALTER TABLE {} DROP COLUMN {}", qualified(q, schema, table), quote_ident(q, column)),
        Ddl::SetType { schema, table, column, ty } => format!("ALTER TABLE {} ALTER COLUMN {} TYPE {ty}", qualified(q, schema, table), quote_ident(q, column)),
    })
}

/// The first cell of a one-value query, as the DDL text of an object.
fn ddl_text(t: Table) -> Result<String> {
    match t.rows.into_iter().next().and_then(|r| r.into_iter().next()) {
        Some(sql) if sql != NULL => Ok(sql),
        _ => bail!("no DDL found"),
    }
}

pub struct Object {
    pub kind: Kind,
    pub schema: String,
    pub name: String,
}

/// One column of a foreign key: `schema.table.column` references `ref_schema.ref_table.ref_column`.
#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKey {
    /// Columns of a composite key share it, within one table.
    pub name: String,
    pub schema: String,
    pub table: String,
    pub column: String,
    pub ref_schema: String,
    pub ref_table: String,
    /// Empty when SQLite leaves it implicit: the referenced table's primary key.
    pub ref_column: String,
}

/// Every foreign key column through information_schema (Postgres, SQL Server and others).
const FOREIGN_KEYS: &str = "SELECT rc.constraint_name, kcu.table_schema, kcu.table_name, kcu.column_name, \
     ref.table_schema, ref.table_name, ref.column_name \
     FROM information_schema.referential_constraints rc \
     JOIN information_schema.key_column_usage kcu ON kcu.constraint_schema = rc.constraint_schema AND kcu.constraint_name = rc.constraint_name \
     JOIN information_schema.key_column_usage ref ON ref.constraint_schema = rc.unique_constraint_schema \
     AND ref.constraint_name = rc.unique_constraint_name AND ref.ordinal_position = kcu.position_in_unique_constraint \
     ORDER BY 2, 3, 1, kcu.ordinal_position";

const SYSTEM_SCHEMAS: &str = "('information_schema', 'pg_catalog', 'sys')";

/// The information_schema queries shared by Postgres and SQL Server.
fn default_object_queries() -> Vec<String> {
    struct Generic;
    impl Db for Generic {
        fn query(&mut self, _: &str) -> Result<Table> {
            unreachable!()
        }
    }
    Generic.object_queries()
}

/// Aborts the query currently running on a connection, from another thread.
pub type Canceller = Box<dyn Fn() + Send>;

pub trait Db: Send {
    fn query(&mut self, sql: &str) -> Result<Table>;

    fn canceller(&self) -> Option<Canceller> {
        None
    }

    /// Whether this is DuckDB, whose readers can import data files.
    fn is_duckdb(&self) -> bool {
        false
    }

    /// Queries returning (kind, schema, name) rows. The first must succeed; the rest are best-effort,
    /// since catalogs vary between versions and permissions.
    fn object_queries(&self) -> Vec<String> {
        vec![
            format!(
                "SELECT CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END, table_schema, table_name \
                 FROM information_schema.tables WHERE table_schema NOT IN {SYSTEM_SCHEMAS} ORDER BY 2, 3"
            ),
            format!(
                "SELECT DISTINCT LOWER(routine_type), routine_schema, routine_name FROM information_schema.routines \
                 WHERE routine_schema NOT IN {SYSTEM_SCHEMAS} ORDER BY 2, 3"
            ),
            format!(
                "SELECT 'sequence', sequence_schema, sequence_name FROM information_schema.sequences \
                 WHERE sequence_schema NOT IN {SYSTEM_SCHEMAS} ORDER BY 2, 3"
            ),
        ]
    }

    fn objects(&mut self) -> Result<Vec<Object>> {
        let mut out = vec![];
        for (i, sql) in self.object_queries().iter().enumerate() {
            match self.query(sql) {
                Ok(t) => out.extend(t.rows.into_iter().filter_map(|r| Some(Object { kind: Kind::parse(&r[0])?, schema: r[1].clone(), name: r[2].clone() }))),
                Err(e) if i == 0 => return Err(e),
                Err(_) => {}
            }
        }
        Ok(out)
    }

    /// Column types the table form offers, most common first.
    fn column_types(&self) -> &'static [&'static str] {
        &[
            "INTEGER",
            "BIGINT",
            "SMALLINT",
            "DECIMAL(10,2)",
            "NUMERIC",
            "REAL",
            "DOUBLE PRECISION",
            "VARCHAR(255)",
            "TEXT",
            "CHAR(1)",
            "BOOLEAN",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "INTEGER PRIMARY KEY",
        ]
    }

    /// The server's databases and the current one, for servers where `USE name` switches between them.
    fn databases(&mut self) -> Result<(Vec<String>, String)> {
        Ok((vec![], String::new()))
    }

    /// (name, type) per column.
    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let t = self.query(&format!(
            "SELECT column_name, data_type FROM information_schema.columns \
             WHERE table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    /// The SQL that makes the catalog change, or why this database can't.
    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        standard_ddl(op, self.quote())
    }

    /// The identifier quote character.
    fn quote(&self) -> char {
        '"'
    }

    /// The CREATE statement of an object, where the catalog keeps it.
    fn object_ddl(&mut self, _kind: Kind, _schema: &str, _name: &str) -> Result<String> {
        bail!("not available for this database")
    }

    fn preview_sql(&self, schema: &str, table: &str) -> String {
        format!("SELECT * FROM {}.{} LIMIT 100", ident(schema), ident(table))
    }

    /// Makes `cols` (name, type) the table's primary key.
    fn primary_key_sql(&self, schema: &str, table: &str, cols: &[(String, String)]) -> Result<String> {
        let q = self.quote();
        let names: Vec<String> = cols.iter().map(|(c, _)| quote_ident(q, c)).collect();
        Ok(format!("ALTER TABLE {} ADD PRIMARY KEY ({})", qualified(q, schema, table), names.join(", ")))
    }

    /// Adds a foreign key from `column` to `refs` (`table` or `table(column)`).
    fn foreign_key_sql(&self, schema: &str, table: &str, column: &str, refs: &str) -> Result<String> {
        let q = self.quote();
        Ok(format!("ALTER TABLE {} ADD FOREIGN KEY ({}) REFERENCES {}", qualified(q, schema, table), quote_ident(q, column), refs.trim()))
    }

    /// Which SQL this connection speaks, for copying tables into it.
    fn dialect(&self) -> Dialect {
        Dialect::Standard
    }

    /// Appends text rows (NULL as the text NULL) to `table`, freshly created with columns of `types`, by the
    /// database's bulk path. None where there is none, or a value doesn't fit it; the copy then uses INSERT.
    fn bulk_load(&mut self, _table: &str, _types: &[String], _rows: &[Vec<String>]) -> Option<Result<()>> {
        None
    }

    /// Loads every chunk `next` yields in one bulk operation; None (before calling `next`) where there's none.
    fn bulk_stream(&mut self, _table: &str, _types: &[String], _next: &mut dyn FnMut() -> Option<Vec<Vec<String>>>) -> Option<Result<()>> {
        None
    }

    /// Runs a query and hands its rows to `f` in chunks of up to `chunk`, all of them (no row limit).
    /// Drivers that can stream override this, so copying a table never holds all of it in memory.
    fn query_each(&mut self, sql: &str, chunk: usize, f: &mut dyn FnMut(Vec<Vec<String>>) -> Result<()>) -> Result<()> {
        let mut rows = self.query(sql)?.rows;
        while !rows.is_empty() {
            let rest = rows.split_off(rows.len().min(chunk));
            f(std::mem::replace(&mut rows, rest))?;
        }
        Ok(())
    }

    /// Databases on this server a table in `schema` can be moved to.
    fn move_targets(&mut self, _schema: &str) -> Result<Vec<String>> {
        bail!("moving a table to another database works on SQL Server, MySQL and MariaDB")
    }

    /// Moves `schema.table` to database `to`, all or nothing.
    fn move_table_sql(&mut self, _schema: &str, _table: &str, _to: &str) -> Result<String> {
        bail!("moving a table to another database works on SQL Server, MySQL and MariaDB")
    }

    /// False where foreign keys don't exist (or would be silently ignored).
    fn has_foreign_keys(&self) -> bool {
        true
    }

    /// A query for every foreign key column, as (name, schema, table, column, ref schema, ref table, ref column) rows.
    fn foreign_keys_sql(&self) -> &'static str {
        FOREIGN_KEYS
    }

    fn foreign_keys(&mut self) -> Result<Vec<ForeignKey>> {
        if !self.has_foreign_keys() {
            bail!("this database has no foreign keys");
        }
        let t = self.query(self.foreign_keys_sql())?;
        let mut keys: Vec<ForeignKey> = t
            .rows
            .into_iter()
            .map(|r| {
                let mut r = r.into_iter().map(|v| if v == NULL { String::new() } else { v });
                let mut next = || r.next().unwrap_or_default();
                ForeignKey { name: next(), schema: next(), table: next(), column: next(), ref_schema: next(), ref_table: next(), ref_column: next() }
            })
            .collect();
        // SQLite's `REFERENCES t` without columns means t's primary key, in key order.
        let mut i = 0;
        while i < keys.len() {
            let n = keys[i..].iter().take_while(|k| k.name == keys[i].name && k.table == keys[i].table).count();
            if keys[i].ref_column.is_empty() {
                let (schema, table) = (keys[i].ref_schema.clone(), keys[i].ref_table.clone());
                let pk = self.primary_key(&schema, &table).unwrap_or_default();
                for (k, col) in keys[i..i + n].iter_mut().zip(pk) {
                    k.ref_column = col;
                }
            }
            i += n;
        }
        Ok(keys)
    }

    /// Whether BEGIN ... COMMIT holds across queries, so a script can run as one transaction.
    fn transactions(&self) -> bool {
        false
    }

    /// The SQL dialect's name in polyglot-sql, for translating queries into it. None where it has none.
    fn sql_dialect(&self) -> Option<&'static str> {
        None
    }

    /// Primary-key column names, in key order (empty if none or unknown).
    fn primary_key(&mut self, schema: &str, table: &str) -> Result<Vec<String>> {
        let t = self.query(&format!(
            "SELECT kcu.column_name FROM information_schema.table_constraints tc \
             JOIN information_schema.key_column_usage kcu \
             ON tc.constraint_name = kcu.constraint_name AND tc.table_schema = kcu.table_schema AND tc.table_name = kcu.table_name \
             WHERE tc.constraint_type = 'PRIMARY KEY' AND tc.table_schema = {} AND tc.table_name = {} ORDER BY kcu.ordinal_position",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|mut r| r.remove(0)).collect())
    }
}

/// Splits SQL on `;`, ignoring ones inside quotes, comments, `$$` bodies and BEGIN ... END or CASE ... END blocks
/// (triggers, procedures). A line holding only `GO` ends a statement too, as in SQL Server scripts.
/// Returns (char offset, statement) pairs.
pub fn split_statements(sql: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = sql.chars().collect();
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    // The word at `i` and where it ends.
    let word_at = |i: usize| {
        let end = (i..chars.len()).find(|&j| !(chars[j].is_alphanumeric() || chars[j] == '_')).unwrap_or(chars.len());
        (chars[i..end].iter().collect::<String>().to_ascii_uppercase(), end)
    };
    let next_word = |mut i: usize| {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i < chars.len() && chars[i].is_alphabetic() { word_at(i).0 } else { chars.get(i).map_or(String::new(), |c| c.to_string()) }
    };
    let (mut out, mut start, mut i, mut depth) = (vec![], 0, 0, 0usize);
    while i < chars.len() {
        let line_start = i == 0 || chars[i - 1] == '\n';
        match chars[i] {
            _ if line_start && {
                let end = (i..chars.len()).find(|&j| chars[j] == '\n').unwrap_or(chars.len());
                chars[i..end].iter().collect::<String>().trim().eq_ignore_ascii_case("go")
            } =>
            {
                out.push((start, chars[start..i].iter().collect()));
                i = (i..chars.len()).find(|&j| chars[j] == '\n').unwrap_or(chars.len());
                start = i;
                depth = 0;
                continue;
            }
            q @ ('\'' | '"' | '`') => {
                i += 1;
                while i < chars.len() && chars[i] != q {
                    i += 1;
                }
            }
            '-' if chars.get(i + 1) == Some(&'-') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 1;
            }
            // $$ or $tag$ opens a dollar-quoted body (Postgres, DuckDB); $1 is a parameter.
            '$' if i == 0 || !ident(chars[i - 1]) => {
                let tag_end = (i + 1..chars.len()).find(|&j| !(chars[j].is_alphanumeric() || chars[j] == '_')).unwrap_or(chars.len());
                if chars.get(tag_end) == Some(&'$') && !chars.get(i + 1).is_some_and(char::is_ascii_digit) {
                    let tag: String = chars[i..=tag_end].iter().collect();
                    let body = chars[tag_end + 1..].iter().collect::<String>();
                    i = match body.find(&tag) {
                        Some(at) => tag_end + 1 + body[..at].chars().count() + tag.chars().count() - 1,
                        None => chars.len(),
                    };
                }
            }
            c if c.is_alphabetic() && (i == 0 || !ident(chars[i - 1])) => {
                let (word, end) = word_at(i);
                match word.as_str() {
                    // BEGIN alone (or BEGIN TRANSACTION ...) starts a transaction, not a block.
                    "BEGIN"
                        if !matches!(
                            next_word(end).as_str(),
                            "" | ";" | "TRAN" | "TRANSACTION" | "WORK" | "DISTRIBUTED" | "DEFERRED" | "IMMEDIATE" | "EXCLUSIVE" | "ISOLATION" | "READ" | "NOT"
                        ) =>
                    {
                        depth += 1
                    }
                    "CASE" => depth += 1,
                    // END IF / END LOOP close blocks that didn't open one; END, END CASE and END TRY do.
                    "END" if !matches!(next_word(end).as_str(), "IF" | "LOOP" | "WHILE" | "REPEAT" | "FOR") => {
                        depth = depth.saturating_sub(1);
                        if matches!(next_word(end).as_str(), "CASE" | "TRY" | "CATCH") {
                            // Skip that word so END CASE doesn't open a new CASE.
                            let mut j = end;
                            while j < chars.len() && chars[j].is_whitespace() {
                                j += 1;
                            }
                            i = word_at(j).1;
                            continue;
                        }
                    }
                    _ => {}
                }
                i = end;
                continue;
            }
            ';' if depth == 0 => {
                out.push((start, chars[start..i].iter().collect()));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push((start, chars[start.min(chars.len())..].iter().collect()));
    out
}

/// Runs a script's statements in order, stopping at the first error. A lone statement runs as written.
pub fn run_script(db: &mut dyn Db, sql: &str) -> (Vec<(String, Table)>, Option<anyhow::Error>) {
    let stmts: Vec<String> = split_statements(sql).into_iter().map(|(_, s)| s.trim().to_string()).filter(|s| !is_blank_sql(s)).collect();
    let stmts = if stmts.is_empty() { vec![sql.to_string()] } else { stmts };
    let mut out = vec![];
    for s in stmts {
        match db.query(&s) {
            Ok(t) => out.push((s, t)),
            Err(e) => return (out, Some(e)),
        }
    }
    (out, None)
}

/// Runs the script as one transaction: it all commits, or the first failure rolls it all back.
pub fn run_script_atomic(db: &mut dyn Db, sql: &str) -> (Vec<(String, Table)>, Option<anyhow::Error>) {
    let begin = match db.dialect() {
        Dialect::SqlServer => "BEGIN TRANSACTION",
        Dialect::MySql => "START TRANSACTION",
        _ => "BEGIN",
    };
    if let Err(e) = db.query(begin) {
        return (vec![], Some(e));
    }
    let (tables, err) = run_script(db, sql);
    if let Some(e) = err {
        _ = db.query("ROLLBACK");
        return (tables, Some(e));
    }
    let err = db.query("COMMIT").err();
    (tables, err)
}

/// True when `s` holds nothing but whitespace and comments.
fn is_blank_sql(s: &str) -> bool {
    let mut rest = s.trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("--") {
            rest = r.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return rest.is_empty();
        }
    }
}

pub fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

pub fn ident(s: &str) -> String {
    quote_ident('"', s)
}

/// Quotes an identifier with `q` (`"`, or MySQL's backtick), doubling it inside.
pub fn quote_ident(q: char, s: &str) -> String {
    format!("{q}{}{q}", s.replace(q, &format!("{q}{q}")))
}

/// A file format DuckDB can both write (`COPY ... TO`) and read (`reader(path)`).
pub struct FileFormat {
    /// Menu key under `space x` and `ye`.
    pub key: char,
    pub label: &'static str,
    pub ext: &'static str,
    pub copy_options: &'static str,
    pub reader: &'static str,
    /// DuckDB extension to install and load first.
    pub extension: Option<&'static str>,
}

pub const FORMATS: &[FileFormat] = &[
    FileFormat { key: 'c', label: "CSV", ext: "csv", copy_options: "(FORMAT csv, HEADER true)", reader: "read_csv", extension: None },
    FileFormat { key: 't', label: "TSV", ext: "tsv", copy_options: "(FORMAT csv, HEADER true, DELIMITER '\t')", reader: "read_csv", extension: None },
    FileFormat { key: 'p', label: "Parquet", ext: "parquet", copy_options: "(FORMAT parquet)", reader: "read_parquet", extension: None },
    FileFormat { key: 'j', label: "JSON array", ext: "json", copy_options: "(FORMAT json, ARRAY true)", reader: "read_json", extension: None },
    FileFormat { key: 'n', label: "NDJSON", ext: "ndjson", copy_options: "(FORMAT json)", reader: "read_json", extension: None },
    FileFormat { key: 'x', label: "Excel", ext: "xlsx", copy_options: "(FORMAT xlsx, HEADER true)", reader: "read_xlsx", extension: Some("excel") },
];

/// The format a file name's extension names, ignoring case and a trailing `.gz`.
pub fn format_for_path(path: &str) -> Option<&'static FileFormat> {
    let lower = path.to_ascii_lowercase();
    let lower = lower.strip_suffix(".gz").unwrap_or(&lower);
    let ext = match lower.rsplit_once('.')?.1 {
        "jsonl" => "ndjson",
        ext => ext,
    };
    FORMATS.iter().find(|f| f.ext == ext)
}

/// Writes `rows` of `table` to `path` through a private in-memory DuckDB, so it works for every backend.
/// Columns are cast to their kind's type where every value allows it, else written as text. Returns the row count.
pub fn export<'a>(table: &Table, kinds: &[(String, ValueKind)], rows: impl Iterator<Item = &'a Vec<String>>, fmt: &FileFormat, path: &str) -> Result<usize> {
    use ValueKind::*;
    let conn = duckdb::Connection::open_in_memory()?;
    if let Some(ext) = fmt.extension {
        conn.execute_batch(&format!("INSTALL {ext}; LOAD {ext};"))?;
    }
    // Staged by position, since result headers can repeat (`select a.id, b.id`).
    let n_cols = table.headers.len();
    let staged = (0..n_cols).map(|i| format!("c{i} VARCHAR")).collect::<Vec<_>>().join(", ");
    conn.execute_batch(&format!("CREATE TABLE staging ({staged})"))?;
    let mut n = 0;
    let mut app = conn.appender("staging")?;
    for row in rows {
        app.append_row(duckdb::appender_params_from_iter(row.iter().map(|v| (v != NULL).then_some(v.as_str()))))?;
        n += 1;
    }
    app.flush()?;
    drop(app);
    let select = |typed: bool| {
        let cols = table.headers.iter().enumerate().map(|(i, h)| {
            let ty = match kinds.get(i).map(|(_, k)| *k).filter(|_| typed) {
                Some(Integer) => "BIGINT", // not HUGEINT: Parquet stores that as DOUBLE
                Some(Float | Decimal) => "DOUBLE",
                Some(Bool) => "BOOLEAN",
                Some(Date) => "DATE",
                Some(Time) => "TIME",
                Some(Timestamp) => "TIMESTAMP",
                _ => "VARCHAR",
            };
            format!("CAST(c{i} AS {ty}) AS {}", ident(h))
        });
        cols.collect::<Vec<_>>().join(", ")
    };
    let copy = |typed| conn.execute_batch(&format!("COPY (SELECT {} FROM staging) TO {} {}", select(typed), lit(path), fmt.copy_options));
    // A value that doesn't cast (e.g. "1.5" in a column typed integer) falls back to text rather than failing the export.
    copy(true).or_else(|_| copy(false))?;
    Ok(n)
}

const DATA_EXTS: [&str; 6] = [".parquet", ".csv", ".tsv", ".json", ".ndjson", ".jsonl"];

/// `open_with_notes` without the notes.
#[cfg(test)]
pub fn open(target: &str) -> Result<Box<dyn Db>> {
    Ok(open_with_notes(target)?.0)
}

/// Takes the parameters `take` claims (it gets the lowercase key and the percent-decoded value, and returns true)
/// out of a URL (`?k=v&...`) or connection string (`;k=v;`), and returns what's left.
pub fn split_params(target: &str, mut take: impl FnMut(&str, String) -> bool) -> String {
    let mut keep = |kv: &str| match kv.split_once('=') {
        Some((k, v)) => !take(&k.to_ascii_lowercase(), percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned()),
        None => true,
    };
    let (base, query) = target.split_once('?').map_or((target, None), |(b, q)| (b, Some(q)));
    let base: Vec<&str> = base.split(';').enumerate().filter(|&(i, seg)| i == 0 || keep(seg)).map(|(_, s)| s).collect();
    let mut out = base.join(";");
    if let Some(q) = query {
        let kept: Vec<&str> = q.split('&').filter(|kv| keep(kv)).collect();
        if !kept.is_empty() {
            out = format!("{out}?{}", kept.join("&"));
        }
    }
    out
}

/// Runs the URL's `password_command` (`op read op://vault/db/password`, `pass show db`) and puts its output
/// in as the password, like sqlit's --password-command. None without one.
fn fill_password_command(target: &str) -> Result<Option<String>> {
    let mut cmd = None;
    let url = split_params(target, |k, v| {
        let found = k == "password_command";
        if found {
            cmd = Some(v);
        }
        found
    });
    let Some(cmd) = cmd else { return Ok(None) };
    let shell = if cfg!(windows) { ["cmd", "/C"] } else { ["sh", "-c"] };
    let out = std::process::Command::new(shell[0]).args([shell[1], &cmd]).output().with_context(|| format!("password_command {cmd:?}"))?;
    if !out.status.success() {
        bail!("password_command {cmd:?} failed ({}): {}", out.status, String::from_utf8_lossy(&out.stderr).trim());
    }
    let password = String::from_utf8(out.stdout).context("password_command printed something that isn't text")?;
    Ok(Some(with_password(&url, password.trim_end_matches(['\r', '\n']))?))
}

/// The URL with `password` in its user info, or as `password=` in a SQL Server connection string.
fn with_password(url: &str, password: &str) -> Result<String> {
    if url.starts_with("sqlserver://") || url.starts_with("mssql://") {
        let url = split_params(url, |k, _| matches!(k, "password" | "pwd"));
        let password = if password.contains([';', '{', '}']) { format!("{{{}}}", password.replace('}', "}}")) } else { password.to_string() };
        return Ok(format!("{};password={password}", url.trim_end_matches(';')));
    }
    let Some((scheme, rest)) = url.split_once("://") else { bail!("password_command needs a URL such as postgres://user@host/db") };
    let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let Some(at) = rest[..auth_end].rfind('@') else { bail!("password_command needs a user in the URL, such as postgres://user@host/db") };
    let user = rest[..at].split(':').next().unwrap_or_default();
    let password = percent_encoding::utf8_percent_encode(password, percent_encoding::NON_ALPHANUMERIC);
    Ok(format!("{scheme}://{user}:{password}{}", &rest[at..]))
}

/// `[user[:pass]@]host[:port]/database` without a scheme, as a `postgres://` URL.
fn bare_postgres(target: &str) -> Option<String> {
    let (authority, db) = target.rsplit_once('/')?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = host_port.split_once(':').map_or((host_port, None), |(h, p)| (h, Some(p)));
    let ok = |s: &str, f: fn(char) -> bool| !s.is_empty() && s.chars().all(f);
    let valid = !target.contains("://")
        && host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && ok(host, |c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && port.is_none_or(|p| ok(p, |c| c.is_ascii_digit()))
        && ok(db, |c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    valid.then(|| format!("postgres://{target}"))
}

/// Opens a connection from a URL (`duckdb://`, `sqlite://`, `postgres://`, `sqlserver://`),
/// a bare file path recognised by extension, or a data file (local or URL) loaded as a view.
/// Also returns a message for each `~/.duckdbrc` statement that failed on a DuckDB connection.
pub fn open_with_notes(target: &str) -> Result<(Box<dyn Db>, Vec<String>)> {
    if let Some(target) = fill_password_command(target)? {
        return open_with_notes(&target);
    }
    if let Some((target, opts)) = ssh::split(target) {
        let (tunnel, local, mut notes) = ssh::open(&target, &opts)?;
        let (db, more) = open_with_notes(&local)?;
        notes.extend(more);
        return Ok((Box::new(ssh::Tunneled { db, _tunnel: tunnel }), notes));
    }
    let file = |rest: &str| if rest.is_empty() { ":memory:".to_string() } else { rest.to_string() };
    if let Some(rest) = target.strip_prefix("duckdb://") {
        return open_duckdb(&file(rest));
    }
    if let Some(rest) = target.strip_prefix("sqlite://") {
        return Ok((Box::new(rusqlite::Connection::open(file(rest))?), vec![]));
    }
    // Postgres-compatible services.
    for scheme in ["cockroachdb://", "cockroach://", "redshift://", "supabase://"] {
        if let Some(rest) = target.strip_prefix(scheme) {
            return open_with_notes(&format!("postgres://{rest}"));
        }
    }
    // MotherDuck: md:db or motherduck://db, with the token in MOTHERDUCK_TOKEN or ?motherduck_token=.
    if let Some(rest) = target.strip_prefix("motherduck://") {
        return open_duckdb(&format!("md:{rest}"));
    }
    if target.starts_with("md:") {
        return open_duckdb(target);
    }
    if target.starts_with("postgres://") || target.starts_with("postgresql://") {
        return Ok((Box::new(Pg::connect(target)?), vec![]));
    }
    let scheme = target.split_once("://").map_or("", |(s, _)| s);
    let http: Option<Box<dyn Db>> = match scheme {
        "clickhouse" | "clickhouses" => Some(Box::new(http::ClickHouse::connect(target)?)),
        "trino" | "trinos" | "presto" | "prestos" => Some(Box::new(http::Trino::connect(target)?)),
        "libsql" | "turso" | "libsql+http" => Some(Box::new(http::Turso::connect(target)?)),
        "d1" => Some(Box::new(http::D1::connect(target)?)),
        "fly+sqlite" => {
            let (db, notes) = fly::connect(target)?;
            return Ok((Box::new(db), notes));
        }
        "fly+duckdb" => {
            let (db, notes) = fly::connect_duckdb(target)?;
            return Ok((Box::new(db), notes));
        }
        "surrealdb" | "surrealdbs" | "surreal" => Some(Box::new(http::Surreal::connect(target)?)),
        "databricks" => Some(Box::new(http::Databricks::connect(target)?)),
        "bigquery" => Some(Box::new(http::BigQuery::connect(target)?)),
        "snowflake" => Some(Box::new(http::Snowflake::connect(target)?)),
        _ => None,
    };
    if let Some(db) = http {
        return Ok((db, vec![]));
    }
    if target.starts_with("mysql://") || target.starts_with("mariadb://") {
        return Ok((Box::new(mysql::MySql::connect(target)?), vec![]));
    }
    if target.starts_with("sqlserver://") || target.starts_with("mssql://") {
        return Ok((Box::new(Mssql::connect(target)?), vec![]));
    }
    if target == ":memory:" {
        return open_duckdb(target);
    }
    // ASCII lowercase keeps byte offsets equal to `target`'s.
    let lower = target.to_ascii_lowercase();
    let lower = lower.strip_suffix(".gz").unwrap_or(&lower);
    if let Some(ext) = DATA_EXTS.iter().find(|e| lower.ends_with(*e)) {
        let stem = &target[target.rfind('/').map_or(0, |i| i + 1)..lower.len() - ext.len()];
        let (mut db, notes) = open_duckdb(":memory:")?;
        // DuckDB's replacement scan picks the reader from the extension.
        db.query(&format!("CREATE VIEW {} AS SELECT * FROM {}", ident(stem), lit(target)))?;
        return Ok((db, notes));
    }
    let ext = std::path::Path::new(target).extension().and_then(|e| e.to_str()).unwrap_or("");
    if !matches!(ext, "duckdb" | "ddb" | "db" | "sqlite" | "sqlite3") {
        if let Some(url) = bare_postgres(target).filter(|_| !std::path::Path::new(target).exists()) {
            return open_with_notes(&url);
        }
        bail!(
            "don't know how to open {target:?} (use duckdb://, sqlite://, postgres://user@host:5432/db or sqlserver://, or a .parquet/.csv/.tsv/.json/.ndjson/.jsonl data file)"
        );
    }
    // Existing files are identified by header, since `.db` is used by both engines.
    let mut head = [0u8; 16];
    let len = std::fs::File::open(target).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    if head.starts_with(b"SQLite format 3\0") {
        return Ok((Box::new(rusqlite::Connection::open(target)?), vec![]));
    }
    if &head[8..12] == b"DUCK" {
        return open_duckdb(target);
    }
    if len > 0 {
        bail!("{target:?} is neither a DuckDB nor a SQLite database");
    }
    if matches!(ext, "sqlite" | "sqlite3") {
        return Ok((Box::new(rusqlite::Connection::open(target)?), vec![]));
    }
    // Missing or 0-byte file: create a DuckDB database. DuckDB rejects an existing empty file, and it holds no data.
    if std::fs::metadata(target).is_ok_and(|m| m.len() == 0) {
        std::fs::remove_file(target)?;
    }
    open_duckdb(target)
}

fn open_duckdb(path: &str) -> Result<(Box<dyn Db>, Vec<String>)> {
    let conn = if path == ":memory:" { duckdb::Connection::open_in_memory()? } else { duckdb::Connection::open(path)? };
    let mut db: Box<dyn Db> = Box::new(conn);
    let notes = run_duckdbrc(&mut *db);
    Ok((db, notes))
}

/// Runs `~/.duckdbrc` like the duckdb CLI, one statement at a time so a failing one doesn't skip the rest.
/// Returns a message per failure. Skipped in tests, which must not depend on the user's file or the network.
fn run_duckdbrc(db: &mut dyn Db) -> Vec<String> {
    let Some(path) = dirs::home_dir().map(|h| h.join(".duckdbrc")).filter(|_| !cfg!(test)) else { return vec![] };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(e) => return vec![format!("~/.duckdbrc: {e}")],
    };
    let stmts = split_statements(&duckdbrc_sql(&text)).into_iter().map(|(_, s)| s.trim().to_string()).filter(|s| !is_blank_sql(s));
    stmts
        .filter_map(|s| {
            let e = db.query(&s).err()?;
            let head: String = s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
            Some(format!("~/.duckdbrc: {} (in: {head})", error_text(&e).replace('\n', " ")))
        })
        .collect()
}

/// Full error message, minus DuckDB's uninformative "Error code 1" cause.
pub fn error_text(e: &anyhow::Error) -> String {
    format!("{e:#}").replace(": Error code 1: Unknown error code", "").trim().to_string()
}

/// The SQL in a duckdbrc file: drops `#` comment lines and `.` CLI dot-commands, keeping line breaks.
fn duckdbrc_sql(text: &str) -> String {
    text.lines().map(|l| if l.trim_start().starts_with(['#', '.']) { "" } else { l }).collect::<Vec<_>>().join("\n")
}

// ---- DuckDB ----

impl Db for duckdb::Connection {
    /// The Appender casts text to each column's type, far faster than INSERT.
    fn bulk_load(&mut self, table: &str, _types: &[String], rows: &[Vec<String>]) -> Option<Result<()>> {
        let load = || -> Result<()> {
            let mut app = self.appender(table)?;
            for r in rows {
                app.append_row(duckdb::appender_params_from_iter(r.iter().map(|v| (v != NULL).then_some(v.as_str()))))?;
            }
            Ok(app.flush()?)
        };
        Some(load())
    }

    fn foreign_key_sql(&self, _schema: &str, _table: &str, _column: &str, _refs: &str) -> Result<String> {
        bail!("DuckDB can't add a foreign key to an existing table; set References when creating the table")
    }

    fn foreign_keys_sql(&self) -> &'static str {
        "SELECT constraint_name, schema_name, table_name, unnest(constraint_column_names), schema_name, referenced_table, \
         unnest(referenced_column_names) FROM duckdb_constraints() \
         WHERE constraint_type = 'FOREIGN KEY' AND database_name = current_database()"
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("duckdb")
    }

    fn transactions(&self) -> bool {
        true
    }

    fn column_types(&self) -> &'static [&'static str] {
        &[
            "INTEGER",
            "BIGINT",
            "SMALLINT",
            "TINYINT",
            "HUGEINT",
            "DOUBLE",
            "FLOAT",
            "DECIMAL(18,3)",
            "VARCHAR",
            "BOOLEAN",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "TIMESTAMPTZ",
            "INTERVAL",
            "UUID",
            "BLOB",
            "JSON",
            "INTEGER PRIMARY KEY",
        ]
    }

    fn is_duckdb(&self) -> bool {
        true
    }

    fn canceller(&self) -> Option<Canceller> {
        let h = self.interrupt_handle();
        Some(Box::new(move || h.interrupt()))
    }

    fn object_queries(&self) -> Vec<String> {
        [
            "SELECT 'table', schema_name, table_name FROM duckdb_tables() WHERE NOT internal ORDER BY 2, 3",
            "SELECT 'view', schema_name, view_name FROM duckdb_views() WHERE NOT internal ORDER BY 2, 3",
            "SELECT DISTINCT 'function', schema_name, function_name FROM duckdb_functions() WHERE NOT internal ORDER BY 2, 3",
            "SELECT 'index', schema_name, index_name FROM duckdb_indexes() ORDER BY 2, 3",
            "SELECT 'sequence', schema_name, sequence_name FROM duckdb_sequences() ORDER BY 2, 3",
        ]
        .map(String::from)
        .to_vec()
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        match *op {
            Ddl::Drop { kind: Kind::Function, schema, name } => Ok(format!("DROP MACRO {}", qualified('"', schema, name))),
            _ => standard_ddl(op, '"'),
        }
    }

    fn object_ddl(&mut self, kind: Kind, schema: &str, name: &str) -> Result<String> {
        let (from, col) = match kind {
            Kind::Table => ("duckdb_tables()", "table_name"),
            Kind::View => ("duckdb_views()", "view_name"),
            Kind::Index => ("duckdb_indexes()", "index_name"),
            Kind::Sequence => ("duckdb_sequences()", "sequence_name"),
            _ => bail!("not available for a {}", kind.sql().to_lowercase()),
        };
        ddl_text(self.query(&format!("SELECT sql FROM {from} WHERE schema_name = {} AND {col} = {}", lit(schema), lit(name)))?)
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        let mut stmt = self.prepare(sql)?;
        let mut rows = stmt.query([])?;
        let headers = rows.as_ref().map(|s| s.column_names()).unwrap_or_default();
        let types = match rows.as_ref() {
            Some(s) => (0..headers.len()).map(|i| format!("{:?}", s.column_logical_type(i).id()).to_lowercase()).collect(),
            None => vec![String::new(); headers.len()],
        };
        let mut out = Vec::new();
        while out.len() < rows_to_keep()
            && let Some(r) = rows.next()?
        {
            out.push((0..headers.len()).map(|i| r.get::<_, duckdb::types::Value>(i).map(fmt_duck)).collect::<Result<_, _>>()?);
        }
        Ok(Table { headers, rows: out, types })
    }

    fn query_each(&mut self, sql: &str, chunk: usize, f: &mut dyn FnMut(Vec<Vec<String>>) -> Result<()>) -> Result<()> {
        let mut stmt = self.prepare(sql)?;
        let mut rows = stmt.query([])?;
        let n = rows.as_ref().map_or(0, |s| s.column_count());
        let mut buf = Vec::with_capacity(chunk);
        while let Some(r) = rows.next()? {
            buf.push((0..n).map(|i| r.get::<_, duckdb::types::Value>(i).map(fmt_duck)).collect::<Result<_, _>>()?);
            if buf.len() == chunk {
                f(std::mem::take(&mut buf))?;
            }
        }
        if !buf.is_empty() {
            f(buf)?;
        }
        Ok(())
    }
}

fn fmt_duck(v: duckdb::types::Value) -> String {
    use duckdb::types::Value::*;
    match v {
        Null => NULL.into(),
        Boolean(b) => b.to_string(),
        TinyInt(n) => n.to_string(),
        SmallInt(n) => n.to_string(),
        Int(n) => n.to_string(),
        BigInt(n) => n.to_string(),
        HugeInt(n) => n.to_string(),
        UTinyInt(n) => n.to_string(),
        USmallInt(n) => n.to_string(),
        UInt(n) => n.to_string(),
        UBigInt(n) => n.to_string(),
        UHugeInt(n) => n.to_string(),
        Float(n) => n.to_string(),
        Double(n) => n.to_string(),
        Decimal(d) => d.to_string(),
        Text(s) | Enum(s) => s,
        Blob(b) => format!("<{} bytes>", b.len()),
        Date32(days) => (NaiveDate::default() + chrono::Duration::days(days.into())).to_string(),
        Timestamp(unit, v) => DateTime::from_timestamp_micros(unit.to_micros(v)).map_or(v.to_string(), |d| d.naive_utc().to_string()),
        Time64(unit, v) => (NaiveTime::MIN + chrono::Duration::microseconds(unit.to_micros(v))).to_string(),
        List(xs) | Array(xs) => format!("[{}]", xs.into_iter().map(fmt_duck).collect::<Vec<_>>().join(", ")),
        other => format!("{other:?}"),
    }
}

// ---- SQLite ----

impl Db for rusqlite::Connection {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn column_types(&self) -> &'static [&'static str] {
        &["INTEGER", "REAL", "TEXT", "BLOB", "NUMERIC", "INTEGER PRIMARY KEY"]
    }

    fn canceller(&self) -> Option<Canceller> {
        let h = self.get_interrupt_handle();
        Some(Box::new(move || h.interrupt()))
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        // rusqlite prepares one statement at a time; run the earlier ones and show the last result.
        let mut stmts: Vec<String> = split_statements(sql).into_iter().map(|(_, s)| s).filter(|s| !s.trim().is_empty()).collect();
        let last = stmts.pop().unwrap_or_default();
        for s in &stmts {
            self.execute_batch(s)?;
        }
        let mut stmt = self.prepare(&last)?;
        let headers: Vec<String> = stmt.column_names().map(String::from).collect();
        if headers.is_empty() {
            let n = stmt.execute([])?;
            return Ok(Table::status(format!("{n} rows affected")));
        }
        let types = stmt.columns().map(|c| c.decl_type().unwrap_or("").to_lowercase()).collect();
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while out.len() < rows_to_keep()
            && let Some(r) = rows.next()?
        {
            out.push((0..headers.len()).map(|i| r.get_ref(i).map(fmt_sqlite)).collect::<Result<_, _>>()?);
        }
        Ok(Table { headers, rows: out, types })
    }

    fn query_each(&mut self, sql: &str, chunk: usize, f: &mut dyn FnMut(Vec<Vec<String>>) -> Result<()>) -> Result<()> {
        let mut stmt = self.prepare(sql)?;
        let n = stmt.column_count();
        let mut rows = stmt.query([])?;
        let mut buf = Vec::with_capacity(chunk);
        while let Some(r) = rows.next()? {
            buf.push((0..n).map(|i| r.get_ref(i).map(fmt_sqlite)).collect::<Result<_, _>>()?);
            if buf.len() == chunk {
                f(std::mem::take(&mut buf))?;
            }
        }
        if !buf.is_empty() {
            f(buf)?;
        }
        Ok(())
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

    fn primary_key_sql(&self, _schema: &str, _table: &str, _cols: &[(String, String)]) -> Result<String> {
        bail!("SQLite can't add a primary key to an existing table; set it when creating the table")
    }

    fn foreign_key_sql(&self, _schema: &str, _table: &str, _column: &str, _refs: &str) -> Result<String> {
        bail!("SQLite can't add a foreign key to an existing table; set References when creating the table")
    }

    fn object_ddl(&mut self, _kind: Kind, _schema: &str, name: &str) -> Result<String> {
        sqlite::object_ddl(self, name)
    }

    fn primary_key(&mut self, _schema: &str, table: &str) -> Result<Vec<String>> {
        sqlite::primary_key(self, table)
    }

    fn foreign_keys_sql(&self) -> &'static str {
        sqlite::FOREIGN_KEYS
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("sqlite")
    }

    fn transactions(&self) -> bool {
        true
    }
}

fn fmt_sqlite(v: rusqlite::types::ValueRef) -> String {
    use rusqlite::types::ValueRef::*;
    match v {
        Null => NULL.into(),
        Integer(n) => n.to_string(),
        Real(n) => n.to_string(),
        Text(t) => String::from_utf8_lossy(t).into_owned(),
        Blob(b) => format!("<{} bytes>", b.len()),
    }
}

/// SQLite's catalog, shared by local SQLite and the remote ones (Turso, D1).
pub(crate) mod sqlite {
    use super::*;

    pub const FOREIGN_KEYS: &str = "SELECT m.name || '#' || p.id, 'main', m.name, p.\"from\", 'main', p.\"table\", p.\"to\" \
         FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) p WHERE m.type = 'table' ORDER BY m.name, p.id, p.seq";

    pub fn object_queries() -> Vec<String> {
        vec!["SELECT type, 'main', name FROM sqlite_master WHERE type IN ('table', 'view', 'index', 'trigger') AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_cf_%' ORDER BY 3".into()]
    }

    pub fn columns(db: &mut dyn Db, table: &str) -> Result<Vec<(String, String)>> {
        let t = db.query(&format!("SELECT name, type FROM pragma_table_info({})", lit(table)))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    pub fn ddl_sql(op: &Ddl) -> Result<String> {
        match op {
            Ddl::SetType { .. } => bail!("SQLite can't change a column's type"),
            Ddl::Rename { kind: Kind::View, .. } => bail!("SQLite can't rename a view"),
            _ => standard_ddl(op, '"'),
        }
    }

    pub fn object_ddl(db: &mut dyn Db, name: &str) -> Result<String> {
        ddl_text(db.query(&format!("SELECT sql FROM sqlite_master WHERE name = {}", lit(name)))?)
    }

    pub fn primary_key(db: &mut dyn Db, table: &str) -> Result<Vec<String>> {
        let t = db.query(&format!("SELECT name FROM pragma_table_info({}) WHERE pk > 0 ORDER BY pk", lit(table)))?;
        Ok(t.rows.into_iter().map(|mut r| r.remove(0)).collect())
    }
}

// ---- Postgres ----

struct Pg {
    client: postgres::Client,
    tls: postgres_native_tls::MakeTlsConnector,
}

impl Pg {
    /// Follows libpq's `sslmode`: `prefer` (the default) and `require` encrypt without checking the certificate,
    /// `verify-ca` checks it, `verify-full` also checks the host name.
    fn connect(url: &str) -> Result<Pg> {
        let (url, verify) = pg_sslmode(url);
        let tls =
            native_tls::TlsConnector::builder().danger_accept_invalid_certs(verify.is_none()).danger_accept_invalid_hostnames(verify != Some(true)).build()?;
        let tls = postgres_native_tls::MakeTlsConnector::new(tls);
        Ok(Pg { client: postgres::Client::connect(&url, tls.clone())?, tls })
    }

    /// A single read-only query streamed through COPY, so only the kept rows are read into memory and the server
    /// stops once there are enough (simple_query buffers the whole result: 22 s and ~4 GB for 10M rows).
    /// None when the statement isn't a plain query, and simple_query runs it as before.
    fn copy_query(&mut self, sql: &str) -> Result<Option<Table>> {
        use std::io::BufRead;
        let Some(body) = plain_query(sql) else { return Ok(None) };
        let body = body.as_str();
        let st = self.client.prepare(body)?;
        let headers: Vec<String> = st.columns().iter().map(|c| c.name().to_string()).collect();
        let types = st.columns().iter().map(|c| c.type_().name().to_string()).collect();
        if headers.is_empty() {
            return Ok(None);
        }
        // Inside an open transaction a cancel would abort it, so there the rest is read and dropped instead.
        let in_tx = self
            .client
            .simple_query("SELECT now() <> statement_timestamp()")?
            .iter()
            .any(|m| matches!(m, postgres::SimpleQueryMessage::Row(r) if r.get(0) == Some("t")));
        let keep = rows_to_keep();
        let mut rows = vec![];
        let mut cancelled = false;
        let token = self.client.cancel_token();
        {
            let mut reader = self.client.copy_out(&format!("COPY ({body}) TO STDOUT"))?;
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) if cancelled => break,
                    Err(e) => return Err(e.into()),
                }
                if rows.len() < keep {
                    let text = String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line)).into_owned();
                    rows.push(text.split('\t').map(copy_text_value).collect());
                } else if !in_tx && !cancelled {
                    cancelled = true;
                    _ = token.cancel_query(self.tls.clone());
                }
            }
        }
        Ok(Some(Table { headers, rows, types }))
    }
}

/// The statement when `sql` is one read-only query (no INTO, DML, or FOR UPDATE/XML), without its semicolon.
fn plain_query(sql: &str) -> Option<String> {
    let stmts: Vec<String> = split_statements(sql).into_iter().map(|(_, s)| s).filter(|s| !is_blank_sql(s)).collect();
    let [stmt] = stmts.as_slice() else { return None };
    let body = stmt.trim().trim_end_matches(';').trim_end();
    let lower = body.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
    let plain = matches!(words.first(), Some(&("select" | "values" | "table" | "with")))
        && !words.iter().any(|w| matches!(*w, "into" | "insert" | "update" | "delete" | "merge" | "for" | "exec" | "execute"));
    plain.then(|| body.to_string())
}

/// One field of COPY's text format, as simple_query would show it.
fn copy_text_value(field: &str) -> String {
    if field == "\\N" {
        return NULL.to_string();
    }
    if !field.contains('\\') {
        return field.to_string();
    }
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('v') => out.push('\u{b}'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// Rewrites `sslmode=verify-ca|verify-full`, which the driver doesn't parse, to `require`.
/// Returns the URL and None (no verification), Some(false) (CA only) or Some(true) (CA and host name).
fn pg_sslmode(url: &str) -> (String, Option<bool>) {
    for (mode, full) in [("sslmode=verify-full", true), ("sslmode=verify-ca", false)] {
        if url.contains(mode) {
            return (url.replace(mode, "sslmode=require"), Some(full));
        }
    }
    (url.to_string(), None)
}

impl Db for Pg {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("postgres")
    }

    fn transactions(&self) -> bool {
        true
    }

    /// COPY FROM STDIN in text format: one statement, no SQL to parse per row.
    fn bulk_load(&mut self, table: &str, types: &[String], rows: &[Vec<String>]) -> Option<Result<()>> {
        let mut once = Some(rows.to_vec());
        self.bulk_stream(table, types, &mut || once.take())
    }

    /// One COPY for every chunk, so a streamed copy pays its round-trips once.
    fn bulk_stream(&mut self, table: &str, _types: &[String], next: &mut dyn FnMut() -> Option<Vec<Vec<String>>>) -> Option<Result<()>> {
        use std::io::Write;
        let mut load = || -> Result<()> {
            let mut w = self.client.copy_in(&format!("COPY {} FROM STDIN", ident(table)))?;
            let mut line = String::new();
            while let Some(rows) = next() {
                for r in &rows {
                    line.clear();
                    for (i, v) in r.iter().enumerate() {
                        if i > 0 {
                            line.push('\t');
                        }
                        if v == NULL {
                            line.push_str("\\N");
                        } else {
                            for c in v.chars() {
                                match c {
                                    '\\' => line.push_str("\\\\"),
                                    '\t' => line.push_str("\\t"),
                                    '\n' => line.push_str("\\n"),
                                    '\r' => line.push_str("\\r"),
                                    c => line.push(c),
                                }
                            }
                        }
                    }
                    line.push('\n');
                    w.write_all(line.as_bytes())?;
                }
            }
            w.finish()?;
            Ok(())
        };
        Some(load())
    }

    /// Types with their length or precision, e.g. numeric(10,2), from the catalog.
    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let t = self.query(&format!(
            "SELECT a.attname, format_type(a.atttypid, a.atttypmod) FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = {} AND c.relname = {} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    fn column_types(&self) -> &'static [&'static str] {
        &[
            "integer",
            "bigint",
            "smallint",
            "serial",
            "bigserial",
            "numeric(10,2)",
            "real",
            "double precision",
            "text",
            "varchar(255)",
            "char(1)",
            "boolean",
            "date",
            "time",
            "timestamp",
            "timestamptz",
            "interval",
            "uuid",
            "json",
            "jsonb",
            "bytea",
            "serial primary key",
            "bigint generated always as identity primary key",
        ]
    }

    fn query_each(&mut self, sql: &str, chunk: usize, f: &mut dyn FnMut(Vec<Vec<String>>) -> Result<()>) -> Result<()> {
        use std::io::BufRead;
        let Some(body) = plain_query(sql) else {
            let mut rows = self.query(sql)?.rows;
            while !rows.is_empty() {
                let rest = rows.split_off(rows.len().min(chunk));
                f(std::mem::replace(&mut rows, rest))?;
            }
            return Ok(());
        };
        let mut reader = self.client.copy_out(&format!("COPY ({body}) TO STDOUT"))?;
        let (mut buf, mut line) = (Vec::with_capacity(chunk), Vec::new());
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            let text = String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line)).into_owned();
            buf.push(text.split('\t').map(copy_text_value).collect());
            if buf.len() == chunk {
                f(std::mem::take(&mut buf))?;
            }
        }
        if !buf.is_empty() {
            f(buf)?;
        }
        Ok(())
    }

    fn canceller(&self) -> Option<Canceller> {
        let (token, tls) = (self.client.cancel_token(), self.tls.clone());
        Some(Box::new(move || _ = token.cancel_query(tls.clone())))
    }

    fn object_queries(&self) -> Vec<String> {
        let mut q = default_object_queries();
        q.push(format!("SELECT 'index', schemaname, indexname FROM pg_indexes WHERE schemaname NOT IN {SYSTEM_SCHEMAS} ORDER BY 2, 3"));
        q.push("SELECT DISTINCT 'trigger', trigger_schema, trigger_name FROM information_schema.triggers ORDER BY 2, 3".into());
        q
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        match *op {
            Ddl::SetType { column, ty, .. } => Ok(format!("{} USING {}::{ty}", standard_ddl(op, '"')?, ident(column))),
            Ddl::Drop { kind: Kind::Trigger, .. } => bail!("dropping a trigger needs its table: run DROP TRIGGER name ON table"),
            _ => standard_ddl(op, '"'),
        }
    }

    fn object_ddl(&mut self, kind: Kind, schema: &str, name: &str) -> Result<String> {
        if kind != Kind::View {
            bail!("not available for a {}", kind.sql().to_lowercase());
        }
        let q = qualified('"', schema, name);
        let body = ddl_text(Db::query(self, &format!("SELECT pg_get_viewdef({}::regclass, true)", lit(&q)))?)?;
        Ok(format!("CREATE VIEW {q} AS\n{body}"))
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        if let Some(t) = self.copy_query(sql)? {
            return Ok(t);
        }
        use postgres::SimpleQueryMessage as M;
        // simple_query runs every statement; show the last result set (like psql -c).
        let mut table = None;
        // Statements completed since the last result set began; 1 means it came from the last statement.
        let mut completed = 0;
        for msg in self.client.simple_query(sql)? {
            match msg {
                M::RowDescription(cols) => {
                    completed = 0;
                    table = Some(Table { headers: cols.iter().map(|c| c.name().to_string()).collect(), rows: vec![], types: vec![] })
                }
                // shortcut: simple_query reads every row before this loop; only the kept ones become strings.
                // Stream with tokio-postgres if huge Postgres results must stay small in memory too.
                M::Row(r) => {
                    let t =
                        table.get_or_insert_with(|| Table { headers: r.columns().iter().map(|c| c.name().to_string()).collect(), rows: vec![], types: vec![] });
                    if t.rows.len() < rows_to_keep() {
                        t.rows.push((0..r.len()).map(|i| r.get(i).unwrap_or(NULL).to_string()).collect());
                    }
                }
                M::CommandComplete(n) if table.is_none() => table = Some(Table::status(format!("{n} rows affected"))),
                M::CommandComplete(_) => completed += 1,
                _ => {}
            }
        }
        let mut table = table.unwrap_or_else(|| Table::status("OK".into()));
        if table.types.is_empty() && completed == 1 {
            // simple_query's text protocol carries no types. Re-describing the statement that just succeeded runs nothing,
            // and can't fail and abort an open transaction the way describing a later statement could.
            let last = split_statements(sql).into_iter().map(|(_, s)| s).rfind(|s| !s.trim().is_empty()).unwrap_or_default();
            let described = self.client.prepare(&last).map(|st| st.columns().iter().map(|c| c.type_().name().to_string()).collect::<Vec<_>>());
            table.types = match described {
                Ok(t) if t.len() == table.headers.len() => t,
                _ => vec![String::new(); table.headers.len()],
            };
        }
        table.types.resize(table.headers.len(), String::new());
        Ok(table)
    }
}

// ---- SQL Server ----

type MssqlClient = tiberius::Client<tokio_util::compat::Compat<tokio::net::TcpStream>>;

struct Mssql {
    rt: tokio::runtime::Runtime,
    client: MssqlClient,
}

impl Mssql {
    fn run(&mut self, sql: &str) -> Result<Table> {
        let Mssql { rt, client } = self;
        rt.block_on(async {
            let mut stream = client.simple_query(sql).await?;
            let Some(cols) = stream.columns().await? else {
                stream.into_results().await?;
                return Ok(Table::status("OK".into()));
            };
            let headers = cols.iter().map(|c| c.name().to_string()).collect();
            let types = cols.iter().map(|c| format!("{:?}", c.column_type()).to_lowercase()).collect();
            use futures_util::TryStreamExt;
            // Read every row so the connection is ready for the next query, but keep only the first ones.
            let mut rows = vec![];
            let mut stream = stream.into_row_stream();
            while let Some(r) = stream.try_next().await? {
                if rows.len() < rows_to_keep() {
                    rows.push(r.cells().map(|(_, d)| fmt_mssql(d)).collect());
                }
            }
            Ok(Table { headers, rows, types })
        })
    }

    /// Accepts the JDBC-style string, e.g.
    /// `sqlserver://localhost:1433;user=sa;password=...;databaseName=master;trustServerCertificate=true`.
    fn connect(url: &str) -> Result<Mssql> {
        use tokio_util::compat::TokioAsyncWriteCompatExt;
        let jdbc = format!("jdbc:sqlserver://{}", url.split_once("://").unwrap().1);
        let cfg = tiberius::Config::from_jdbc_string(&jdbc).context("bad sqlserver:// connection string")?;
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let client = rt.block_on(async {
            let tcp = tokio::net::TcpStream::connect(cfg.get_addr()).await?;
            tcp.set_nodelay(true)?;
            anyhow::Ok(tiberius::Client::connect(cfg, tcp.compat_write()).await?)
        })?;
        Ok(Mssql { rt, client })
    }
}

impl Db for Mssql {
    /// SQL Server's bulk load (what bcp uses). Every value is converted first, so a value that doesn't
    /// parse falls back to INSERT before anything is sent.
    fn bulk_load(&mut self, table: &str, types: &[String], rows: &[Vec<String>]) -> Option<Result<()>> {
        let rows: Vec<tiberius::TokenRow<'static>> = rows
            .iter()
            .map(|r| {
                let mut row = tiberius::TokenRow::with_capacity(r.len());
                for (v, ty) in r.iter().zip(types) {
                    row.push(mssql_value(v, ty)?);
                }
                Some(row)
            })
            .collect::<Option<_>>()?;
        let Mssql { rt, client } = self;
        let name = format!("[{}]", table.replace(']', "]]"));
        Some(rt.block_on(async {
            // The table is new and ours, so locking it lets the server log minimally.
            let mut req = client.bulk_insert_with_options(&name, &["*"], tiberius::SqlBulkCopyOption::TableLock.into(), &[]).await?;
            for row in rows {
                req.send(row).await?;
            }
            req.finalize().await?;
            Ok(())
        }))
    }

    fn dialect(&self) -> Dialect {
        Dialect::SqlServer
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("tsql")
    }

    /// SQL Server's information_schema lacks position_in_unique_constraint.
    fn foreign_keys_sql(&self) -> &'static str {
        "SELECT fk.name, OBJECT_SCHEMA_NAME(fk.parent_object_id), OBJECT_NAME(fk.parent_object_id), pc.name, \
         OBJECT_SCHEMA_NAME(fk.referenced_object_id), OBJECT_NAME(fk.referenced_object_id), rc.name \
         FROM sys.foreign_keys fk JOIN sys.foreign_key_columns fkc ON fkc.constraint_object_id = fk.object_id \
         JOIN sys.columns pc ON pc.object_id = fkc.parent_object_id AND pc.column_id = fkc.parent_column_id \
         JOIN sys.columns rc ON rc.object_id = fkc.referenced_object_id AND rc.column_id = fkc.referenced_column_id \
         ORDER BY 2, 3, 1, fkc.constraint_column_id"
    }

    fn transactions(&self) -> bool {
        true
    }

    fn column_types(&self) -> &'static [&'static str] {
        &[
            "int",
            "bigint",
            "smallint",
            "tinyint",
            "bit",
            "decimal(18,2)",
            "numeric(18,2)",
            "money",
            "float",
            "real",
            "nvarchar(100)",
            "nvarchar(max)",
            "varchar(100)",
            "varchar(max)",
            "nchar(10)",
            "char(10)",
            "date",
            "time",
            "datetime2",
            "datetimeoffset",
            "uniqueidentifier",
            "varbinary(max)",
            "int identity(1,1) primary key",
        ]
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        // SET ROWCOUNT stops a lone SELECT at the row limit on the server; the driver can't cancel, so without it
        // every row was read (12 s for 10M). Reset in the same batch, and again if the batch failed part way.
        let keep = rows_to_keep();
        let limited =
            plain_query(sql).filter(|_| keep < usize::MAX && keep <= i32::MAX as usize).map(|q| format!("SET ROWCOUNT {keep};\n{q};\nSET ROWCOUNT 0;"));
        let out = self.run(limited.as_deref().unwrap_or(sql));
        if limited.is_some() && out.is_err() {
            _ = self.run("SET ROWCOUNT 0");
        }
        out
    }

    fn preview_sql(&self, schema: &str, table: &str) -> String {
        format!("SELECT TOP 100 * FROM {}.{}", ident(schema), ident(table))
    }

    /// Types with their length or precision, e.g. nvarchar(100), so they can be written back.
    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let t = self.query(&format!(
            "SELECT column_name, data_type + CASE \
               WHEN data_type IN ('text', 'ntext', 'image', 'xml') THEN '' \
               WHEN character_maximum_length = -1 THEN '(max)' \
               WHEN character_maximum_length IS NOT NULL THEN '(' + CAST(character_maximum_length AS varchar) + ')' \
               WHEN data_type IN ('decimal', 'numeric') THEN '(' + CAST(numeric_precision AS varchar) + ',' + CAST(numeric_scale AS varchar) + ')' \
               ELSE '' END \
             FROM information_schema.columns WHERE table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    /// SQL Server keys only NOT NULL columns, so the columns are made NOT NULL first.
    fn primary_key_sql(&self, schema: &str, table: &str, cols: &[(String, String)]) -> Result<String> {
        let t = qualified('"', schema, table);
        let mut out: Vec<String> = cols.iter().map(|(c, ty)| format!("ALTER TABLE {t} ALTER COLUMN {} {ty} NOT NULL", ident(c))).collect();
        let names: Vec<String> = cols.iter().map(|(c, _)| ident(c)).collect();
        out.push(format!("ALTER TABLE {t} ADD PRIMARY KEY ({})", names.join(", ")));
        Ok(out.join(";\n"))
    }

    fn move_targets(&mut self, _schema: &str) -> Result<Vec<String>> {
        let (names, current) = self.databases()?;
        Ok(names.into_iter().filter(|n| *n != current && !["master", "model", "msdb", "tempdb"].contains(&n.as_str())).collect())
    }

    /// SELECT INTO keeps columns, types, NULLs and IDENTITY; the primary key is added back. One batch with
    /// XACT_ABORT, so a failure (e.g. another table's foreign key blocking the DROP) rolls everything back.
    fn move_table_sql(&mut self, schema: &str, table: &str, to: &str) -> Result<String> {
        let pk = self.primary_key(schema, table)?;
        let (from, dest) = (qualified('"', schema, table), format!("{}.{}", ident(to), qualified('"', schema, table)));
        let mut sql = vec![
            "-- Copies columns, types, NULLs, identity and the primary key; defaults, other indexes, foreign keys and triggers stay behind.".to_string(),
            "SET XACT_ABORT ON".into(),
            "BEGIN TRANSACTION".into(),
            format!("SELECT * INTO {dest} FROM {from}"),
        ];
        if !pk.is_empty() {
            sql.push(format!("ALTER TABLE {dest} ADD PRIMARY KEY ({})", pk.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", ")));
        }
        sql.extend([format!("DROP TABLE {from}"), "COMMIT".into()]);
        // No semicolons: sqlterm splits scripts on them, and this must run as one batch.
        Ok(sql.join("\n"))
    }

    fn databases(&mut self) -> Result<(Vec<String>, String)> {
        let names = self.query("SELECT name FROM sys.databases ORDER BY name")?.rows.into_iter().map(|mut r| r.remove(0)).collect();
        Ok((names, self.query("SELECT DB_NAME()")?.rows.remove(0).remove(0)))
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        Ok(match *op {
            Ddl::Rename { kind: Kind::Table | Kind::View, schema, name, to } => format!("EXEC sp_rename {}, {}", lit(&format!("{schema}.{name}")), lit(to)),
            Ddl::RenameColumn { schema, table, column, to } => {
                format!("EXEC sp_rename {}, {}, 'COLUMN'", lit(&format!("{schema}.{table}.{column}")), lit(to))
            }
            Ddl::Drop { kind: Kind::Index, .. } => bail!("dropping an index needs its table: run DROP INDEX name ON table"),
            Ddl::Copy { schema, name, to } => format!("SELECT * INTO {} FROM {}", qualified('"', schema, to), qualified('"', schema, name)),
            Ddl::SetType { schema, table, column, ty } => format!("ALTER TABLE {} ALTER COLUMN {} {ty}", qualified('"', schema, table), ident(column)),
            Ddl::AddColumn { schema, table, definition } => format!("ALTER TABLE {} ADD {definition}", qualified('"', schema, table)),
            _ => return standard_ddl(op, '"'),
        })
    }

    fn object_queries(&self) -> Vec<String> {
        let mut q = default_object_queries();
        q.pop(); // SQL Server has no information_schema.sequences
        q.extend([
            "SELECT 'index', s.name, i.name FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id \
             JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE i.name IS NOT NULL ORDER BY 2, 3"
                .into(),
            "SELECT 'trigger', s.name, tr.name FROM sys.triggers tr JOIN sys.objects o ON o.object_id = tr.parent_id \
             JOIN sys.schemas s ON s.schema_id = o.schema_id ORDER BY 2, 3"
                .into(),
            "SELECT 'sequence', SCHEMA_NAME(schema_id), name FROM sys.sequences ORDER BY 2, 3".into(),
        ]);
        q
    }
}

/// A text value as the bulk-load value for a column of SQL type `ty` (as copy writes it); None if it doesn't parse.
fn mssql_value(v: &str, ty: &str) -> Option<tiberius::ColumnData<'static>> {
    use tiberius::{ColumnData as C, IntoSql};
    let ty = ty.to_uppercase();
    let null = v == NULL;
    let base = ty.split('(').next().unwrap_or("").trim();
    Some(match base {
        "INTEGER" | "INT" => C::I32(if null { None } else { Some(v.parse().ok()?) }),
        "BIGINT" => C::I64(if null { None } else { Some(v.parse().ok()?) }),
        "SMALLINT" => C::I16(if null { None } else { Some(v.parse().ok()?) }),
        "REAL" => C::F32(if null { None } else { Some(v.parse().ok()?) }),
        "FLOAT" => C::F64(if null { None } else { Some(v.parse().ok()?) }),
        "BIT" => C::Bit(if null { None } else { Some(matches!(v.to_lowercase().as_str(), "true" | "t" | "1" | "yes")) }),
        "DECIMAL" => {
            let scale: u8 = ty.split([',', ')']).nth(1)?.trim().parse().ok()?;
            C::Numeric(if null { None } else { Some(tiberius::numeric::Numeric::new_with_scale(scaled(v, scale)?, scale)) })
        }
        "NVARCHAR" => C::String(if null { None } else { Some(v.to_string().into()) }),
        "UNIQUEIDENTIFIER" => C::Guid(if null { None } else { Some(tiberius::Uuid::parse_str(v).ok()?) }),
        _ if null => return None,
        "DATE" => chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").ok()?.into_sql(),
        "TIME" => chrono::NaiveTime::parse_from_str(v, "%H:%M:%S%.f").ok()?.into_sql(),
        "DATETIME2" => chrono::NaiveDateTime::parse_from_str(&v.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f").ok()?.into_sql(),
        "DATETIMEOFFSET" => chrono::DateTime::parse_from_str(&v.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f%#z").ok()?.into_sql(),
        _ => return None,
    })
}

/// "12.5" at scale 2 as 1250; None if it isn't a number or has more decimals than the scale.
fn scaled(v: &str, scale: u8) -> Option<i128> {
    let (neg, v) = v.strip_prefix('-').map_or((false, v), |r| (true, r));
    let (int, frac) = v.split_once('.').unwrap_or((v, ""));
    let frac = frac.trim_end_matches('0');
    if frac.len() > scale as usize || !int.chars().chain(frac.chars()).all(|c| c.is_ascii_digit()) || int.is_empty() && frac.is_empty() {
        return None;
    }
    let n: i128 = format!("{int}{frac:0<width$}", width = scale as usize).parse().ok()?;
    Some(if neg { -n } else { n })
}

fn fmt_mssql(d: &tiberius::ColumnData<'static>) -> String {
    use tiberius::{ColumnData::*, FromSql};
    fn conv<'a, T: FromSql<'a> + ToString>(d: &'a tiberius::ColumnData<'static>) -> std::string::String {
        match T::from_sql(d) {
            Ok(Some(v)) => v.to_string(),
            Ok(None) => NULL.into(),
            Err(e) => format!("<{e}>"),
        }
    }
    match d {
        U8(v) => v.map_or(NULL.into(), |n| n.to_string()),
        I16(v) => v.map_or(NULL.into(), |n| n.to_string()),
        I32(v) => v.map_or(NULL.into(), |n| n.to_string()),
        I64(v) => v.map_or(NULL.into(), |n| n.to_string()),
        F32(v) => v.map_or(NULL.into(), |n| n.to_string()),
        F64(v) => v.map_or(NULL.into(), |n| n.to_string()),
        Bit(v) => v.map_or(NULL.into(), |n| n.to_string()),
        String(v) => v.as_deref().unwrap_or(NULL).to_string(),
        Guid(v) => v.map_or(NULL.into(), |n| n.to_string()),
        Numeric(v) => v.map_or(NULL.into(), |n| n.to_string()),
        Binary(v) => v.as_ref().map_or(NULL.into(), |b| format!("<{} bytes>", b.len())),
        DateTime(_) | SmallDateTime(_) | DateTime2(_) => conv::<NaiveDateTime>(d),
        Date(_) => conv::<NaiveDate>(d),
        Time(_) => conv::<NaiveTime>(d),
        DateTimeOffset(_) => conv::<chrono::DateTime<chrono::FixedOffset>>(d),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_bare_postgres_addresses() {
        assert_eq!(bare_postgres("localhost:5432/postgres").as_deref(), Some("postgres://localhost:5432/postgres"));
        assert_eq!(bare_postgres("db.example.com/app").as_deref(), Some("postgres://db.example.com/app"));
        assert_eq!(bare_postgres("me@localhost/x").as_deref(), Some("postgres://me@localhost/x"));
        for t in ["data.duckdb", "./x.db", "foo", "C:/x", "localhost:abc/x", "duckdb:///a/b"] {
            assert_eq!(bare_postgres(t), None, "{t}");
        }
    }

    fn roundtrip(url: &str) {
        let mut db = open(url).unwrap();
        db.query("CREATE TABLE t (id INTEGER, name TEXT)").unwrap();
        db.query("INSERT INTO t VALUES (1, 'a'), (2, NULL)").unwrap();
        let t = db.query("SELECT id, name FROM t ORDER BY id").unwrap();
        assert_eq!(t.headers, ["id", "name"]);
        assert_eq!(t.rows, [["1", "a"], ["2", NULL]]);
        db.query("CREATE VIEW v AS SELECT id FROM t").unwrap();
        db.query("CREATE TABLE p (a INTEGER, b INTEGER, c TEXT, PRIMARY KEY (b, a))").unwrap();
        let schema = &db.objects().unwrap()[0].schema.clone();
        assert_eq!(db.primary_key(schema, "p").unwrap(), ["b", "a"]);
        assert!(db.primary_key(schema, "t").unwrap().is_empty());
        let objs = db.objects().unwrap();
        let names: Vec<_> = objs.iter().map(|o| (o.kind, o.name.as_str())).collect();
        assert!(names.contains(&(Kind::Table, "t")) && names.contains(&(Kind::View, "v")), "{names:?}");
        let cols = db.columns(&objs[0].schema, "t").unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].0, "id", "{cols:?}");
        assert_eq!(cols[0].1.to_lowercase(), "integer", "{cols:?}");
    }

    #[test]
    fn runs_scripts_statement_by_statement() {
        let mut db = open("duckdb://").unwrap();
        let (tables, err) = run_script(&mut *db, "create table t(a int); insert into t values (1),(2); select * from t; select count(*) from t");
        assert!(err.is_none(), "{err:?}");
        assert_eq!(tables.len(), 4);
        assert_eq!(tables[2].0, "select * from t");
        assert_eq!(tables[3].1.rows, [["2"]]);
        let (tables, err) = run_script(&mut *db, "select 1; select * from missing; select 2");
        assert_eq!(tables.len(), 1);
        assert!(err.is_some());
        let (tables, err) = run_script(&mut *db, "select 1 as one; -- trailing note\n/* block */");
        assert!(err.is_none(), "{err:?}");
        assert_eq!(tables.len(), 1);
        let (tables, err) = run_script(&mut *db, "-- leading note\nselect 2 as two;");
        assert!(err.is_none(), "{err:?}");
        assert_eq!(tables[0].1.rows, [["2"]]);
    }

    #[test]
    fn duckdb_roundtrip() {
        roundtrip("duckdb://");
    }

    #[test]
    fn sqlite_roundtrip() {
        roundtrip("sqlite://");
    }

    #[test]
    fn data_files() {
        let dir = std::env::temp_dir().join(format!("sqlterm-data-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in [("sales.csv", "id,amount\n1,10\n2,20\n3,30\n"), ("events.json", "{\"a\":1}\n{\"a\":2}\n")] {
            let path = dir.join(file);
            std::fs::write(&path, body).unwrap();
            let mut db = open(path.to_str().unwrap()).unwrap();
            let stem = file.split('.').next().unwrap();
            let objs = db.objects().unwrap();
            assert!(objs.iter().any(|o| o.kind == Kind::View && o.name == stem), "{file}");
            let n = body.lines().count() - usize::from(file.ends_with(".csv"));
            assert_eq!(db.query(&format!("SELECT count(*) FROM {stem}")).unwrap().rows, [[n.to_string()]]);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn duckdb_dates() {
        let mut db = open(":memory:").unwrap();
        let t = db.query("SELECT DATE '2024-02-29', TIMESTAMP '2024-02-29 12:34:56', [1, 2]").unwrap();
        assert_eq!(t.rows[0], ["2024-02-29", "2024-02-29 12:34:56", "[1, 2]"]);
    }

    #[test]
    fn sniffs_db_files() {
        let dir = std::env::temp_dir().join(format!("sqlterm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = |n: &str| dir.join(n).to_str().unwrap().to_string();
        let ok = |db: &mut Box<dyn Db>, sql| db.query(sql).is_ok();
        // A SQLite file named .db stays SQLite.
        open(&format!("sqlite://{}", p("lite.db"))).unwrap().query("CREATE TABLE t (x)").unwrap();
        assert!(!ok(&mut open(&p("lite.db")).unwrap(), "SELECT * FROM range(3)"));
        // Missing and 0-byte .db files become DuckDB.
        assert!(ok(&mut open(&p("new.db")).unwrap(), "SELECT * FROM range(3)"));
        std::fs::write(p("empty.db"), b"").unwrap();
        assert!(ok(&mut open(&p("empty.db")).unwrap(), "SELECT * FROM range(3)"));
        // Junk is refused, not overwritten.
        std::fs::write(p("junk.db"), b"hello world, not a db").unwrap();
        assert!(open(&p("junk.db")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn splits_procedural_sql() {
        let split = |sql: &str| split_statements(sql).into_iter().map(|(_, s)| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        let pg = "CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END; $$ LANGUAGE plpgsql; SELECT f()";
        assert_eq!(split(pg), ["CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END; $$ LANGUAGE plpgsql", "SELECT f()"]);
        assert_eq!(split("DO $body$ BEGIN PERFORM 1; END $body$; select $1; select 2").len(), 3);
        let trigger = "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET n = n + 1; INSERT INTO c VALUES (1); END; SELECT 1";
        assert_eq!(split(trigger).len(), 2);
        let tsql = "CREATE PROCEDURE p AS BEGIN SELECT CASE WHEN 1 = 1 THEN 'a' END; BEGIN TRY SELECT 1/0; END TRY BEGIN CATCH SELECT 2; END CATCH END\nGO\nEXEC p\n  go  \nSELECT 3";
        assert_eq!(split(tsql).len(), 3, "{:?}", split(tsql));
        let mysql =
            "CREATE PROCEDURE p() BEGIN IF 1 THEN SELECT 1; END IF; WHILE 0 DO SELECT 2; END WHILE; CASE 1 WHEN 1 THEN SELECT 3; END CASE; END; CALL p()";
        assert_eq!(split(mysql).len(), 2, "{:?}", split(mysql));
        // Transactions aren't blocks.
        assert_eq!(split("BEGIN; INSERT INTO t VALUES (1); COMMIT").len(), 3);
        assert_eq!(split("BEGIN TRANSACTION; UPDATE t SET x = 1; END").len(), 3);
        assert_eq!(split("SELECT \"end\", 'begin' FROM t; SELECT 2").len(), 2);
        // GO alone on a line always ends a statement, as in sqlcmd, even mid-statement.
        assert_eq!(split("SELECT\ngo\nFROM t").len(), 2);
    }

    #[test]
    fn splits_statements() {
        let parts: Vec<String> = split_statements("select ';' as a; -- x;y\nselect 2 /* ; */;").into_iter().map(|(_, s)| s).collect();
        assert_eq!(parts, ["select ';' as a", " -- x;y\nselect 2 /* ; */", ""]);
        let mut db = open("sqlite://").unwrap();
        assert_eq!(db.query("create table t (x); insert into t values (1); select x from t").unwrap().rows, [["1"]]);
    }

    #[test]
    fn duckdbrc_keeps_only_sql() {
        let rc = "# comment\nSET a = 1;\n\n.mode trash\nCREATE MACRO m(x) AS\n  x + 1;\n  .timer on\n# eur(x)\nLOAD stps FROM stps;\n.nullvalue ∅\n";
        let stmts: Vec<String> = split_statements(&duckdbrc_sql(rc)).into_iter().map(|(_, s)| s.trim().to_string()).filter(|s| !is_blank_sql(s)).collect();
        assert_eq!(stmts, ["SET a = 1", "CREATE MACRO m(x) AS\n  x + 1", "LOAD stps FROM stps"]);
    }

    #[test]
    fn classifies_type_names() {
        use ValueKind::*;
        let cases = [
            // DuckDB LogicalTypeId Debug names and SQL spellings
            ("varchar", Text),
            ("bigint", Integer),
            ("integer", Integer),
            ("hugeint", Integer),
            ("ubigint", Integer),
            ("utinyint", Integer),
            ("double", Float),
            ("float", Float),
            ("decimal", Decimal),
            ("decimal(10,2)", Decimal),
            ("boolean", Bool),
            ("date", Date),
            ("time", Time),
            ("timetz", Time),
            ("timestamp", Timestamp),
            ("timestamptz", Timestamp),
            ("timestampns", Timestamp),
            ("interval", Interval),
            ("uuid", Uuid),
            ("list", Nested),
            ("struct", Nested),
            ("map", Nested),
            ("integer[]", Nested),
            ("blob", Binary),
            ("enum", Text),
            ("json", Json),
            // SQLite declared types
            ("INTEGER", Integer),
            ("TEXT", Text),
            ("REAL", Float),
            ("NUMERIC", Decimal),
            ("VARCHAR(20)", Text),
            ("DATETIME", Timestamp),
            // Postgres
            ("int4", Integer),
            ("int8", Integer),
            ("float8", Float),
            ("numeric", Decimal),
            ("bool", Bool),
            ("bpchar", Text),
            ("name", Text),
            ("jsonb", Json),
            ("bytea", Binary),
            ("_int4", Nested),
            ("timestamp with time zone", Timestamp),
            ("character varying", Text),
            ("double precision", Float),
            ("money", Decimal),
            // tiberius ColumnType Debug names, lowercased
            ("int1", Integer),
            ("intn", Integer),
            ("bit", Bool),
            ("bitn", Bool),
            ("decimaln", Decimal),
            ("numericn", Decimal),
            ("floatn", Float),
            ("float4", Float),
            ("money4", Decimal),
            ("datetime2", Timestamp),
            ("datetimen", Timestamp),
            ("datetime4", Timestamp),
            ("datetimeoffsetn", Timestamp),
            ("daten", Date),
            ("timen", Time),
            ("guid", Uuid),
            ("nvarchar", Text),
            ("bigvarchar", Text),
            ("bigchar", Text),
            ("nchar", Text),
            ("ntext", Text),
            ("xml", Text),
            ("bigvarbin", Binary),
            ("bigbinary", Binary),
            ("image", Binary),
            ("udt", Other),
            ("ssvariant", Other),
            ("", Other),
        ];
        for (name, want) in cases {
            assert_eq!(value_kind(name), want, "{name:?}");
        }
    }

    #[test]
    fn infers_types() {
        let cases: [(&[&str], &str); 9] = [
            (&["1", "-2", NULL], "integer"),
            (&["1", "2.5"], "double"),
            (&["true", "f"], "boolean"),
            (&["2024-01-01 10:00:00", "2024-01-02T03:04"], "timestamp"),
            (&["2024-01-01", NULL], "date"),
            (&["2024-01-01", "2024-01-01 10:00"], "text"),
            (&["a", "1"], "text"),
            (&[NULL], ""),
            (&[], ""),
        ];
        for (vals, want) in cases {
            assert_eq!(infer_type(vals.iter().copied()), want, "{vals:?}");
        }
    }

    #[test]
    fn duckdb_column_types() {
        use ValueKind::*;
        let t = open(":memory:")
            .unwrap()
            .query(
                "select 1::int a, 2::bigint b, 1.5::double c, 3.25::decimal(10,2) d, date '2024-01-01' e, timestamp '2024-01-01 10:00' f, \
                 true g, 'x' h, uuid() i, [1,2] j, {'k':1} k, interval 1 day l, 'x'::blob m, time '10:00' n, 1.5::real o, 1::hugeint p",
            )
            .unwrap();
        let kinds: Vec<_> = t.column_kinds().into_iter().map(|(_, k)| k).collect();
        assert_eq!(
            kinds,
            [Integer, Integer, Float, Decimal, Date, Timestamp, Bool, Text, Uuid, Nested, Nested, Interval, Binary, Time, Float, Integer],
            "{:?}",
            t.types
        );
    }

    #[test]
    fn sqlite_column_types() {
        use ValueKind::*;
        let mut db = open("sqlite://").unwrap();
        db.query("create table t (a integer, b text, c real); insert into t values (1, 'x', 1.5)").unwrap();
        let t = db.query("select a, b, c, a + 1, '2024-01-01', null from t").unwrap();
        assert_eq!(t.types, ["integer", "text", "real", "", "", ""]);
        let cols = t.column_kinds();
        assert_eq!(cols.iter().map(|(_, k)| *k).collect::<Vec<_>>(), [Integer, Text, Float, Integer, Date, Other]);
        assert_eq!(cols[3].0, "integer", "inferred label shown for undeclared columns");
    }

    #[test]
    fn exports_every_format() {
        let dir = std::env::temp_dir().join(format!("sqlterm-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let table = Table {
            headers: ["id", "price", "day", "note"].map(String::from).to_vec(),
            types: vec![String::new(); 4],
            rows: [["1", "2.5", "2024-02-29", "a, \"quoted\" note"], ["2", NULL, "2024-03-01", "plain"], ["3", "10", NULL, NULL]]
                .map(|r| r.map(String::from).to_vec())
                .to_vec(),
        };
        let kinds = table.column_kinds();
        for fmt in FORMATS {
            let path = dir.join(format!("out.{}", fmt.ext)).to_str().unwrap().to_string();
            // Skip the last row, as a filter would.
            assert_eq!(export(&table, &kinds, table.rows.iter().take(2), fmt, &path).unwrap(), 2, "{}", fmt.ext);
            // The same statements the app's import runs.
            let mut db = open(":memory:").unwrap();
            if let Some(ext) = fmt.extension {
                db.query(&format!("INSTALL {ext}")).unwrap();
                db.query(&format!("LOAD {ext}")).unwrap();
            }
            db.query(&format!("CREATE TABLE imported AS SELECT * FROM {}({})", fmt.reader, lit(&path))).unwrap();
            let t = db.query("SELECT * FROM imported").unwrap();
            assert_eq!(t.headers, table.headers, "{}", fmt.ext);
            assert_eq!(t.rows.len(), 2, "{}", fmt.ext);
            assert_eq!(t.rows[0][3], "a, \"quoted\" note", "{}", fmt.ext);
            assert_eq!(t.rows[1][1], NULL, "{}", fmt.ext);
            if fmt.ext == "parquet" {
                assert_eq!(t.types, ["bigint", "double", "date", "varchar"]);
                assert_eq!(t.rows[0][..3], ["1", "2.5", "2024-02-29"]);
            }
        }
        // A value that doesn't fit the column's type falls back to text instead of failing.
        let kinds = vec![(String::new(), ValueKind::Integer); 4];
        let path = dir.join("fallback.parquet").to_str().unwrap().to_string();
        assert_eq!(export(&table, &kinds, table.rows.iter(), &FORMATS[2], &path).unwrap(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn formats_from_paths() {
        let ext = |p| format_for_path(p).map(|f| f.ext);
        assert_eq!(ext("data/Sales.CSV"), Some("csv"));
        assert_eq!(ext("logs.csv.gz"), Some("csv"));
        assert_eq!(ext("events.jsonl"), Some("ndjson"));
        assert_eq!(ext("book.xlsx"), Some("xlsx"));
        assert_eq!(ext("notes.txt"), None);
        assert_eq!(ext("no_extension"), None);
    }

    #[test]
    fn ddl_sql_per_backend() {
        let duck = open("duckdb://").unwrap();
        let lite = open("sqlite://").unwrap();
        let (s, t) = ("main", "t");
        let cases: [(Ddl, &str); 8] = [
            (Ddl::Rename { kind: Kind::Table, schema: s, name: t, to: "u" }, r#"ALTER TABLE "main"."t" RENAME TO "u""#),
            (Ddl::Drop { kind: Kind::Index, schema: s, name: "i" }, r#"DROP INDEX "main"."i""#),
            (Ddl::Copy { schema: s, name: t, to: "t_copy" }, r#"CREATE TABLE "main"."t_copy" AS SELECT * FROM "main"."t""#),
            (Ddl::AddColumn { schema: s, table: t, definition: "price DECIMAL(10,2)" }, r#"ALTER TABLE "main"."t" ADD COLUMN price DECIMAL(10,2)"#),
            (Ddl::RenameColumn { schema: s, table: t, column: "a b", to: "c" }, r#"ALTER TABLE "main"."t" RENAME COLUMN "a b" TO "c""#),
            (Ddl::DropColumn { schema: s, table: t, column: "a" }, r#"ALTER TABLE "main"."t" DROP COLUMN "a""#),
            (Ddl::SetType { schema: s, table: t, column: "a", ty: "double precision" }, r#"ALTER TABLE "main"."t" ALTER COLUMN "a" TYPE double precision"#),
            (Ddl::Rename { kind: Kind::View, schema: s, name: "v", to: "w" }, r#"ALTER VIEW "main"."v" RENAME TO "w""#),
        ];
        for (op, want) in &cases {
            assert_eq!(standard_ddl(op, '"').unwrap(), *want);
            assert_eq!(duck.ddl_sql(op).unwrap(), *want);
        }
        assert!(standard_ddl(&Ddl::Rename { kind: Kind::Index, schema: s, name: "i", to: "j" }, '"').is_err());
        assert_eq!(duck.ddl_sql(&Ddl::Drop { kind: Kind::Function, schema: s, name: "m" }).unwrap(), r#"DROP MACRO "main"."m""#);
        assert_eq!(lite.ddl_sql(&cases[0].0).unwrap(), cases[0].1);
        assert!(lite.ddl_sql(&cases[6].0).is_err(), "SQLite can't change a column's type");
        assert!(lite.ddl_sql(&cases[7].0).is_err(), "SQLite can't rename a view");
    }

    #[test]
    fn text_null_is_not_a_null() {
        for url in ["duckdb://", "sqlite://"] {
            let t = open(url).unwrap().query("SELECT 'NULL' AS a, NULL AS b").unwrap();
            assert_eq!(t.rows, [["NULL", NULL]], "{url}");
            assert_eq!((shown(&t.rows[0][0]), shown(&t.rows[0][1])), ("NULL", "NULL"));
        }
    }

    #[test]
    fn row_limit_keeps_one_row_past_it() {
        std::thread::spawn(|| {
            set_row_limit(3);
            for url in ["duckdb://", "sqlite://"] {
                let mut db = open(url).unwrap();
                let t = db.query("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 10) SELECT x FROM n").unwrap();
                assert_eq!(t.rows.len(), 4, "{url}");
            }
        })
        .join()
        .unwrap();
        // Other threads (the CLI, catalog reads) keep everything.
        assert_eq!(open("duckdb://").unwrap().query("SELECT * FROM range(10)").unwrap().rows.len(), 10);
    }

    #[test]
    fn password_command_fills_the_password() {
        let fill = |url: &str| fill_password_command(url).unwrap();
        assert_eq!(fill("postgres://me@db/app"), None);
        assert_eq!(
            fill("postgres://me@db:5432/app?sslmode=require&password_command=printf%20'p%40ss%2Fw'").as_deref(),
            Some("postgres://me:p%40ss%2Fw@db:5432/app?sslmode=require")
        );
        // A spaced command written as is, and a password replacing one in the URL.
        assert_eq!(fill("mysql://me:old@db/app?password_command=echo s3cret").as_deref(), Some("mysql://me:s3cret@db/app"));
        // In a connection string `;` ends the command, so it can't contain one.
        assert_eq!(
            fill("sqlserver://h:1433;user=sa;password=old;password_command=echo pw;databaseName=m").as_deref(),
            Some("sqlserver://h:1433;user=sa;databaseName=m;password=pw")
        );
        assert_eq!(with_password("sqlserver://h;user=sa", "a;b}").unwrap(), "sqlserver://h;user=sa;password={a;b}}}");
        assert!(fill_password_command("postgres://db/app?password_command=echo x").is_err(), "no user");
        let err = fill_password_command("postgres://me@db/app?password_command=echo nope >%262; exit 3").unwrap_err().to_string();
        assert!(err.contains("exit status: 3") && err.ends_with("nope"), "{err}");
    }

    #[test]
    fn reads_foreign_keys() {
        for url in ["duckdb://", "sqlite://"] {
            foreign_keys_roundtrip(url);
        }
    }

    /// Needs servers: `SQLTERM_FK_URLS="postgres://... mysql://..." cargo test servers_read_foreign_keys -- --ignored`.
    /// Also runs a script as a transaction on each.
    #[test]
    #[ignore]
    fn servers_read_foreign_keys() {
        for url in std::env::var("SQLTERM_FK_URLS").unwrap().split_whitespace() {
            let mut db = open(url).unwrap();
            for t in ["c", "p"] {
                _ = db.query(&format!("DROP TABLE {t}"));
            }
            foreign_keys_roundtrip(url);
            for t in ["c", "p"] {
                db.query(&format!("DROP TABLE {t}")).unwrap();
            }
            atomic_roundtrip(url);
            db.query("DROP TABLE t").unwrap();
        }
    }

    fn foreign_keys_roundtrip(url: &str) {
        {
            let mut db = open(url).unwrap();
            db.query("CREATE TABLE p (id INTEGER PRIMARY KEY, a INTEGER, b INTEGER, UNIQUE (a, b))").unwrap();
            // SQLite's bare REFERENCES p means p's primary key.
            // MySQL ignores REFERENCES on a column, so the key is a table constraint.
            let implicit = if url == "sqlite://" { "REFERENCES p" } else { "REFERENCES p (id)" };
            db.query(&format!(
                "CREATE TABLE c (id INTEGER, pid INTEGER, x INTEGER, y INTEGER, FOREIGN KEY (pid) {implicit}, FOREIGN KEY (x, y) REFERENCES p (a, b))"
            ))
            .unwrap();
            let mut keys: Vec<(String, String, String)> =
                db.foreign_keys().unwrap().into_iter().map(|k| (k.table + "." + &k.column, k.ref_table + "." + &k.ref_column, k.name)).collect();
            keys.sort();
            let refs: Vec<_> = keys.iter().map(|(c, r, _)| (c.as_str(), r.as_str())).collect();
            assert_eq!(refs, [("c.pid", "p.id"), ("c.x", "p.a"), ("c.y", "p.b")], "{url}");
            assert_eq!(keys[1].2, keys[2].2, "{url}: the composite key's columns share a name");
            assert_ne!(keys[0].2, keys[1].2, "{url}");
        }
    }

    #[test]
    fn atomic_scripts_roll_back_on_failure() {
        for url in ["duckdb://", "sqlite://"] {
            atomic_roundtrip(url);
        }
    }

    fn atomic_roundtrip(url: &str) {
        {
            let mut db = open(url).unwrap();
            assert!(db.transactions(), "{url}");
            _ = db.query("DROP TABLE t");
            db.query("CREATE TABLE t (x INTEGER)").unwrap();
            let (done, err) = run_script_atomic(&mut *db, "INSERT INTO t VALUES (1); INSERT INTO nope VALUES (2)");
            assert!(err.is_some() && done.len() == 1, "{url}");
            assert_eq!(db.query("SELECT count(*) FROM t").unwrap().rows, [["0"]], "{url}: the first insert is rolled back");
            let (_, err) = run_script_atomic(&mut *db, "INSERT INTO t VALUES (1); INSERT INTO t VALUES (2)");
            assert!(err.is_none(), "{url}");
            assert_eq!(db.query("SELECT count(*) FROM t").unwrap().rows, [["2"]], "{url}");
        }
    }

    /// Runs the explorer's DDL for real and checks the catalog follows.
    fn ddl_roundtrip(url: &str) {
        let mut db = open(url).unwrap();
        db.query("CREATE TABLE t (id INTEGER, \"full name\" TEXT)").unwrap();
        db.query("INSERT INTO t VALUES (1, 'a')").unwrap();
        let schema = db.objects().unwrap()[0].schema.clone();
        let s = schema.as_str();
        let run = |db: &mut Box<dyn Db>, op: Ddl| {
            let sql = db.ddl_sql(&op).unwrap();
            db.query(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        };
        let tables = |db: &mut Box<dyn Db>| db.objects().unwrap().into_iter().filter(|o| o.kind == Kind::Table).map(|o| o.name).collect::<Vec<_>>();
        run(&mut db, Ddl::Rename { kind: Kind::Table, schema: s, name: "t", to: "people" });
        assert_eq!(tables(&mut db), ["people"]);
        run(&mut db, Ddl::Copy { schema: s, name: "people", to: "people_copy" });
        assert_eq!(db.query("SELECT count(*) FROM people_copy").unwrap().rows, [["1"]]);
        run(&mut db, Ddl::AddColumn { schema: s, table: "people", definition: "age INTEGER" });
        run(&mut db, Ddl::RenameColumn { schema: s, table: "people", column: "full name", to: "name" });
        let names = |db: &mut Box<dyn Db>| db.columns(s, "people").unwrap().into_iter().map(|(n, _)| n).collect::<Vec<_>>();
        assert_eq!(names(&mut db), ["id", "name", "age"]);
        if db.is_duckdb() {
            run(&mut db, Ddl::SetType { schema: s, table: "people", column: "id", ty: "BIGINT" });
            assert_eq!(db.columns(s, "people").unwrap()[0], ("id".into(), "BIGINT".into()));
            assert!(db.object_ddl(Kind::Table, s, "people").unwrap().contains("BIGINT"));
            db.query("CREATE VIEW v AS SELECT id FROM people; CREATE SEQUENCE seq; CREATE INDEX idx ON people (id)").unwrap();
            for (kind, name) in [(Kind::View, "v"), (Kind::Sequence, "seq"), (Kind::Index, "idx")] {
                assert!(db.object_ddl(kind, s, name).unwrap().starts_with("CREATE"), "{name}");
            }
            for (kind, name) in [(Kind::View, "v"), (Kind::Index, "idx"), (Kind::Sequence, "seq")] {
                run(&mut db, Ddl::Drop { kind, schema: s, name });
            }
        } else {
            assert!(db.object_ddl(Kind::Table, s, "people").unwrap().starts_with("CREATE TABLE"));
        }
        run(&mut db, Ddl::DropColumn { schema: s, table: "people", column: "age" });
        assert_eq!(names(&mut db), ["id", "name"]);
        run(&mut db, Ddl::Drop { kind: Kind::Table, schema: s, name: "people_copy" });
        assert_eq!(tables(&mut db), ["people"]);
    }

    #[test]
    fn duckdb_ddl() {
        ddl_roundtrip("duckdb://");
    }

    #[test]
    fn sqlite_ddl() {
        ddl_roundtrip("sqlite://");
    }

    #[test]
    fn bulk_values_for_sql_server() {
        assert_eq!(scaled("12.5", 2), Some(1250));
        assert_eq!(scaled("-0.07", 2), Some(-7));
        assert_eq!(scaled("3", 0), Some(3));
        assert_eq!(scaled("1.234", 2), None, "more decimals than the column keeps: fall back, don't round");
        assert_eq!(scaled("abc", 2), None);
        assert!(matches!(mssql_value(NULL, "INTEGER"), Some(tiberius::ColumnData::I32(None))));
        assert!(mssql_value("x", "INTEGER").is_none());
        assert!(mssql_value("2024-01-02 03:04:05.5", "DATETIME2").is_some());
        assert!(mssql_value("2024-01-02 03:04:05+00", "DATETIMEOFFSET").is_some());
        assert!(mssql_value("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "UNIQUEIDENTIFIER").is_some());
    }

    #[test]
    fn rejects_unknown() {
        assert!(open("foo.txt").is_err());
    }

    /// Needs servers: `SQLTERM_MOVE_URLS="sqlserver://... mysql://..." cargo test moves_tables -- --ignored --nocapture`.
    /// Each URL's database gets `mv_t`, which moves to database `mv_dest` and must arrive whole; a blocked move changes nothing.
    #[test]
    #[ignore]
    fn moves_tables_between_databases() {
        for url in std::env::var("SQLTERM_MOVE_URLS").unwrap().split_whitespace() {
            let mut db = open(url).unwrap_or_else(|e| panic!("{url}: {e:#}"));
            let q = db.quote();
            let ok = |db: &mut Box<dyn Db>, sql: &str| {
                let (_, e) = run_script(&mut **db, sql);
                assert!(e.is_none(), "{url}: {sql}: {e:?}");
            };
            let schema = if q == '`' { db.query("SELECT DATABASE()").unwrap().rows[0][0].clone() } else { "dbo".into() };
            for sql in ["DROP TABLE mv_ref", "DROP TABLE mv_t", "DROP DATABASE mv_dest"] {
                let _ = run_script(&mut *db, sql);
            }
            ok(&mut db, "CREATE DATABASE mv_dest");
            ok(&mut db, "CREATE TABLE mv_t (id int NOT NULL PRIMARY KEY, name varchar(20))");
            ok(&mut db, "INSERT INTO mv_t (id, name) VALUES (1, 'a'), (2, 'b')");
            assert!(db.move_targets(&schema).unwrap().contains(&"mv_dest".to_string()), "{url}: targets");
            // A table pointing at mv_t blocks the move on SQL Server; it must change nothing.
            ok(&mut db, "CREATE TABLE mv_ref (id int PRIMARY KEY, t_id int, FOREIGN KEY (t_id) REFERENCES mv_t (id))");
            let sql = db.move_table_sql(&schema, "mv_t", "mv_dest").unwrap();
            let (_, blocked) = run_script(&mut *db, &sql);
            println!(
                "{url}: move with a referencing table -> {}",
                blocked.as_ref().map_or("moved".into(), |e| error_text(e).lines().next().unwrap_or("").to_string())
            );
            if blocked.is_some() {
                assert_eq!(db.query("SELECT COUNT(*) FROM mv_t").unwrap().rows[0][0], "2", "{url}: rolled back");
                ok(&mut db, "DROP TABLE mv_ref");
                ok(&mut db, &sql);
            } else {
                ok(&mut db, "DROP TABLE mv_ref");
            }
            assert!(db.query("SELECT COUNT(*) FROM mv_t").is_err(), "{url}: original gone");
            let dest = if q == '`' { "`mv_dest`.`mv_t`" } else { "\"mv_dest\".\"dbo\".\"mv_t\"" };
            assert_eq!(db.query(&format!("SELECT COUNT(*) FROM {dest}")).unwrap().rows[0][0], "2", "{url}: rows arrived");
            assert!(run_script(&mut *db, &format!("INSERT INTO {dest} (id, name) VALUES (1, 'dup')")).1.is_some(), "{url}: primary key kept");
            println!("{url}: moved with rows and primary key");
            let _ = run_script(&mut *db, "DROP DATABASE mv_dest");
        }
    }

    /// Needs a server: `SQLTERM_MSSQL='sqlserver://127.0.0.1:1433;user=sa;password=...;trustServerCertificate=true' cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn mssql_lists_and_switches_databases() {
        let mut db = open(&std::env::var("SQLTERM_MSSQL").unwrap()).unwrap();
        let (names, current) = db.databases().unwrap();
        assert!(names.iter().any(|n| n == "master") && names.contains(&current), "{names:?} {current}");
        db.query(&format!("USE {}", quote_ident(db.quote(), "tempdb"))).unwrap();
        assert_eq!(db.databases().unwrap().1, "tempdb");
    }
}
