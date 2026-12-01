//! Copies a table to another connection, possibly another kind of database: the columns get the
//! nearest type there, the primary key comes along, and every row is copied. The original stays.

use super::{Db, lit, quote_ident};
use anyhow::{Result, bail};

/// Which SQL a connection speaks, for writing types and values.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dialect {
    Standard,
    Postgres,
    MySql,
    SqlServer,
    Sqlite,
}

/// A column type in database-neutral terms.
#[derive(Clone, PartialEq, Debug)]
enum Ty {
    Int,
    BigInt,
    SmallInt,
    Decimal(String),
    Real,
    Double,
    Bool,
    /// Text with a maximum length, or unbounded.
    Str(Option<u32>),
    Date,
    Time,
    Timestamp,
    TimestampTz,
    Uuid,
    Json,
    Bytes,
}

/// Reads a type name as any of the supported databases writes it.
fn parse(ty: &str) -> Ty {
    let t = ty.trim().to_lowercase();
    let (base, args) = match t.split_once('(') {
        Some((b, a)) => (b.trim(), Some(a.trim_end_matches(')').trim())),
        None => (t.as_str(), None),
    };
    let len = args.and_then(|a| a.parse::<u32>().ok());
    match base {
        // MySQL's BOOLEAN.
        "tinyint" if len == Some(1) => Ty::Bool,
        "int" | "integer" | "int4" | "mediumint" | "serial" => Ty::Int,
        "bigint" | "int8" | "bigserial" | "hugeint" | "ubigint" => Ty::BigInt,
        "smallint" | "tinyint" | "int2" => Ty::SmallInt,
        "decimal" | "numeric" => Ty::Decimal(args.unwrap_or("18,4").replace(' ', "")),
        "money" | "smallmoney" => Ty::Decimal("19,4".into()),
        "real" | "float4" => Ty::Real,
        "float" | "double" | "double precision" | "float8" => Ty::Double,
        "bit" | "bool" | "boolean" => Ty::Bool,
        "char" | "varchar" | "nchar" | "nvarchar" | "character" | "character varying" | "bpchar" | "varchar2" => Ty::Str(len),
        "date" => Ty::Date,
        "time" | "time without time zone" => Ty::Time,
        "datetime" | "datetime2" | "smalldatetime" | "timestamp" | "timestamp without time zone" => Ty::Timestamp,
        "datetimeoffset" | "timestamptz" | "timestamp with time zone" => Ty::TimestampTz,
        "uuid" | "uniqueidentifier" => Ty::Uuid,
        "json" | "jsonb" => Ty::Json,
        "bytea" | "blob" | "longblob" | "mediumblob" | "varbinary" | "binary" | "image" => Ty::Bytes,
        _ => Ty::Str(None),
    }
}

/// The type's name in `d`. A key column needs a bounded text type on SQL Server and MySQL.
fn render(ty: &Ty, d: Dialect, key: bool) -> String {
    use Dialect::*;
    let ty = match ty {
        Ty::Str(None) if key && matches!(d, MySql | SqlServer) => &Ty::Str(Some(255)),
        t => t,
    };
    match (ty, d) {
        (Ty::Int, Sqlite) | (Ty::BigInt, Sqlite) | (Ty::SmallInt, Sqlite) | (Ty::Bool, Sqlite) => "INTEGER".into(),
        (Ty::Decimal(_), Sqlite) => "NUMERIC".into(),
        (Ty::Real | Ty::Double, Sqlite) => "REAL".into(),
        (Ty::Bytes, Sqlite) => "BLOB".into(),
        (_, Sqlite) => "TEXT".into(),
        (Ty::Int, _) => "INTEGER".into(),
        (Ty::BigInt, _) => "BIGINT".into(),
        (Ty::SmallInt, _) => "SMALLINT".into(),
        (Ty::Decimal(a), _) => format!("DECIMAL({a})"),
        (Ty::Real, _) => "REAL".into(),
        (Ty::Double, SqlServer) => "FLOAT".into(),
        (Ty::Double, Postgres) => "DOUBLE PRECISION".into(),
        (Ty::Double, _) => "DOUBLE".into(),
        (Ty::Bool, SqlServer) => "BIT".into(),
        (Ty::Bool, _) => "BOOLEAN".into(),
        (Ty::Str(Some(n)), SqlServer) if *n <= 4000 => format!("NVARCHAR({n})"),
        (Ty::Str(_), SqlServer) | (Ty::Json, SqlServer) => "NVARCHAR(MAX)".into(),
        (Ty::Str(Some(n)), MySql) if *n <= 16383 => format!("VARCHAR({n})"),
        (Ty::Str(_), MySql) => "LONGTEXT".into(),
        (Ty::Str(Some(n)), _) => format!("VARCHAR({n})"),
        (Ty::Str(None), Postgres) => "TEXT".into(),
        (Ty::Str(None), _) => "VARCHAR".into(),
        (Ty::Date, _) => "DATE".into(),
        (Ty::Time, _) => "TIME".into(),
        (Ty::Timestamp, SqlServer) => "DATETIME2".into(),
        (Ty::Timestamp, MySql) => "DATETIME(6)".into(),
        (Ty::Timestamp, _) => "TIMESTAMP".into(),
        (Ty::TimestampTz, SqlServer) => "DATETIMEOFFSET".into(),
        (Ty::TimestampTz, MySql) => "DATETIME(6)".into(),
        (Ty::TimestampTz, _) => "TIMESTAMPTZ".into(),
        (Ty::Uuid, SqlServer) => "UNIQUEIDENTIFIER".into(),
        (Ty::Uuid, MySql) => "CHAR(36)".into(),
        (Ty::Uuid, _) => "UUID".into(),
        (Ty::Json, Postgres) => "JSONB".into(),
        (Ty::Json, _) => "JSON".into(),
        (Ty::Bytes, Postgres) => "BYTEA".into(),
        (Ty::Bytes, SqlServer) => "VARBINARY(MAX)".into(),
        (Ty::Bytes, _) => "BLOB".into(),
    }
}

/// One cell as a SQL literal in `d`.
fn value(v: &str, ty: &Ty, d: Dialect) -> String {
    if v == super::NULL {
        return "NULL".into();
    }
    match ty {
        Ty::Int | Ty::BigInt | Ty::SmallInt | Ty::Decimal(_) | Ty::Real | Ty::Double if v.parse::<f64>().is_ok() => v.into(),
        Ty::Bool => {
            let on = matches!(v.to_lowercase().as_str(), "true" | "t" | "1" | "yes");
            match (d, on) {
                (Dialect::SqlServer | Dialect::MySql | Dialect::Sqlite, true) => "1".into(),
                (Dialect::SqlServer | Dialect::MySql | Dialect::Sqlite, false) => "0".into(),
                (_, true) => "TRUE".into(),
                (_, false) => "FALSE".into(),
            }
        }
        _ if d == Dialect::SqlServer => format!("N{}", lit(v)),
        // MySQL reads backslashes in literals as escapes (unless NO_BACKSLASH_ESCAPES is set).
        _ if d == Dialect::MySql => lit(&v.replace('\\', "\\\\")),
        _ => lit(v),
    }
}

/// Copies `schema.table` from `src` into `dst` as `table`, returning how many rows were copied.
/// On any failure after the table is created there, it is dropped again, so nothing half-done stays.
pub fn copy_table(src: &mut dyn Db, schema: &str, table: &str, dst: &mut dyn Db) -> Result<usize> {
    let cols = src.columns(schema, table)?;
    if cols.is_empty() {
        bail!("{table} has no columns to copy");
    }
    let pk = src.primary_key(schema, table).unwrap_or_default();
    let tys: Vec<Ty> = cols.iter().map(|(_, t)| parse(t)).collect();
    if let Some((c, _)) = cols.iter().zip(&tys).find(|(_, t)| **t == Ty::Bytes) {
        bail!("can't copy binary column {} to another server yet", c.0);
    }
    let (d, q) = (dst.dialect(), dst.quote());
    let names: Vec<String> = cols.iter().map(|(c, _)| quote_ident(q, c)).collect();
    let types: Vec<String> = cols.iter().zip(&tys).map(|((c, _), t)| render(t, d, pk.contains(c))).collect();
    let mut defs: Vec<String> = cols.iter().zip(&types).map(|((c, _), t)| format!("  {} {t}", quote_ident(q, c))).collect();
    if !pk.is_empty() {
        defs.push(format!("  PRIMARY KEY ({})", pk.iter().map(|c| quote_ident(q, c)).collect::<Vec<_>>().join(", ")));
    }
    let target = quote_ident(q, table);
    let sq = src.quote();
    let select = format!(
        "SELECT {} FROM {}.{}",
        cols.iter().map(|(c, _)| quote_ident(sq, c)).collect::<Vec<_>>().join(", "),
        quote_ident(sq, schema),
        quote_ident(sq, table)
    );
    dst.query(&format!("CREATE TABLE {target} (\n{}\n)", defs.join(",\n")))?;
    // INSERT batches of 1000 rows (SQL Server's VALUES limit) or ~1 MB per round-trip; MySQL takes one statement up
    // to half its packet size (only used when LOAD DATA LOCAL is off). Several statements per round-trip was
    // measured slower on SQL Server, so each batch is one statement.
    let head = format!("INSERT INTO {target} ({}) VALUES ", names.join(", "));
    let per_trip = match d {
        Dialect::MySql => dst
            .query("SELECT @@max_allowed_packet")
            .ok()
            .and_then(|t| t.rows.first().and_then(|r| r[0].parse::<usize>().ok()))
            .map_or(1 << 20, |p| (p / 2).clamp(1 << 20, 16 << 20)),
        _ => 1 << 20,
    };
    let rows_per_stmt = if matches!(d, Dialect::MySql) { usize::MAX } else { 1000 };
    let insert = |dst: &mut dyn Db, rows: &[Vec<String>]| -> Result<()> {
        let mut sql = String::new();
        let mut n = 0;
        for r in rows {
            if n == 0 {
                if !sql.is_empty() {
                    sql.push_str(";\n");
                }
                sql.push_str(&head);
            } else {
                sql.push_str(", ");
            }
            sql.push('(');
            sql.push_str(&r.iter().zip(&tys).map(|(v, t)| value(v, t, d)).collect::<Vec<_>>().join(", "));
            sql.push(')');
            n += 1;
            if n == rows_per_stmt || sql.len() > per_trip {
                dst.query(&sql)?;
                sql.clear();
                n = 0;
            }
        }
        if !sql.is_empty() {
            dst.query(&sql)?;
        }
        Ok(())
    };
    // The source is read in chunks on its own thread while the destination writes the previous one:
    // a table of any size copies in bounded memory (two chunks in flight), with reading and writing overlapped.
    let mut copied = 0usize;
    let mut fill = |dst: &mut dyn Db| -> Result<()> {
        // One transaction, so the server commits once. ClickHouse and Trino have none; there a failed copy
        // is still undone by dropping the table.
        let tx = dst.query(if d == Dialect::SqlServer { "BEGIN TRANSACTION" } else { "BEGIN" }).is_ok();
        let run = std::thread::scope(|s| -> Result<()> {
            let (send, recv) = std::sync::mpsc::sync_channel::<Vec<Vec<String>>>(1);
            let (src, select) = (&mut *src, &select);
            let reader = s.spawn(move || src.query_each(select, 100_000, &mut |rows| send.send(rows).map_err(|_| anyhow::anyhow!("copy stopped"))));
            let mut next = || {
                let rows = recv.recv().ok()?;
                copied += rows.len();
                Some(rows)
            };
            let wrote = match dst.bulk_stream(table, &types, &mut next) {
                Some(r) => r,
                None => (|| {
                    while let Some(rows) = next() {
                        match dst.bulk_load(table, &types, &rows) {
                            Some(r) => r?,
                            None => insert(dst, &rows)?,
                        }
                    }
                    Ok(())
                })(),
            };
            // Stop the reader if writing failed, then report whichever failed first.
            drop(next);
            drop(recv);
            let read = reader.join().map_err(|_| anyhow::anyhow!("reading the source panicked"))?;
            wrote?;
            read
        });
        match run {
            Ok(()) if tx => dst.query("COMMIT").map(drop)?,
            Ok(()) => {}
            Err(e) => {
                if tx {
                    _ = dst.query("ROLLBACK");
                }
                return Err(e);
            }
        }
        let n = dst.query(&format!("SELECT COUNT(*) FROM {target}"))?.rows.first().and_then(|r| r[0].parse::<usize>().ok()).unwrap_or(0);
        if n != copied {
            bail!("copied {n} of {copied} rows");
        }
        Ok(())
    };
    if let Err(e) = fill(dst) {
        _ = dst.query(&format!("DROP TABLE {target}"));
        return Err(e.context("copy failed, so the new table was removed"));
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_values_cross_databases() {
        assert_eq!(render(&parse("nvarchar(100)"), Dialect::Postgres, false), "VARCHAR(100)");
        assert_eq!(render(&parse("uniqueidentifier"), Dialect::Postgres, false), "UUID");
        assert_eq!(render(&parse("bit"), Dialect::Postgres, false), "BOOLEAN");
        assert_eq!(render(&parse("text"), Dialect::SqlServer, true), "NVARCHAR(255)", "a key needs a bounded type");
        assert_eq!(render(&parse("character varying"), Dialect::SqlServer, false), "NVARCHAR(MAX)");
        assert_eq!(render(&parse("decimal(18, 2)"), Dialect::MySql, false), "DECIMAL(18,2)");
        assert_eq!(render(&parse("datetime2"), Dialect::MySql, false), "DATETIME(6)");
        assert_eq!(parse("tinyint(1)"), Ty::Bool);
        assert_eq!(parse("numeric(10,2)"), Ty::Decimal("10,2".into()));
        assert_eq!(parse("character varying(50)"), Ty::Str(Some(50)));
        assert_eq!(value(crate::db::NULL, &Ty::Int, Dialect::Postgres), "NULL");
        assert_eq!(value("true", &Ty::Bool, Dialect::SqlServer), "1");
        assert_eq!(value("1", &Ty::Bool, Dialect::Postgres), "TRUE");
        assert_eq!(value("O'Brien", &Ty::Str(None), Dialect::SqlServer), "N'O''Brien'");
        assert_eq!(value("12.5", &Ty::Double, Dialect::MySql), "12.5");
        assert_eq!(value("c:\\temp", &Ty::Str(None), Dialect::MySql), "'c:\\\\temp'");
    }

    /// Copies a mixed-type table between every pair: `SQLTERM_COPY_URLS="url url..." cargo test copies_between -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn copies_between_every_pair() {
        let urls: Vec<String> = std::env::var("SQLTERM_COPY_URLS").unwrap().split_whitespace().map(String::from).collect();
        let open = |u: &str| super::super::open(u).unwrap_or_else(|e| panic!("{u}: {e:#}"));
        // The same values in each kind of database's own types.
        let ddl = |d: Dialect| {
            let (b, ts, uuid, s) = match d {
                Dialect::SqlServer => ("bit", "datetime2", "uniqueidentifier", "nvarchar(50)"),
                Dialect::MySql => ("boolean", "datetime", "char(36)", "varchar(50)"),
                Dialect::Sqlite => ("integer", "text", "text", "text"),
                _ => ("boolean", "timestamp", "uuid", "varchar(50)"),
            };
            format!("CREATE TABLE cp_src (id int NOT NULL PRIMARY KEY, name {s}, price decimal(10,2), ok {b}, day date, ts {ts}, u {uuid})")
        };
        let rows = |d: Dialect| {
            let (t, f) = if matches!(d, Dialect::Postgres | Dialect::Standard) { ("true", "false") } else { ("1", "0") };
            let n = if d == Dialect::SqlServer { "N" } else { "" };
            // Row 3's name has a tab, a newline, a backslash and a quote; MySQL literals escape the backslash.
            let bs = if d == Dialect::MySql { "\\\\" } else { "\\" };
            format!(
                "(1, {n}'O''Brien café', 12.50, {t}, '2024-01-02', '2024-01-02 03:04:05', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'), (2, NULL, NULL, {f}, NULL, NULL, NULL), (3, 'a\tb\nc{bs}d''e', NULL, NULL, NULL, NULL, NULL)"
            )
        };
        let short = |u: &str| u.split("://").next().unwrap_or(u).rsplit('/').next().unwrap_or(u).to_string();
        let mut failed = vec![];
        for from in &urls {
            for to in &urls {
                if from == to {
                    continue;
                }
                let (mut src, mut dst) = (open(from), open(to));
                _ = src.query("DROP TABLE cp_src");
                _ = dst.query("DROP TABLE cp_src");
                src.query(&ddl(src.dialect())).unwrap();
                src.query(&format!("INSERT INTO cp_src VALUES {}", rows(src.dialect()))).unwrap();
                let schema = src.objects().unwrap().into_iter().find(|o| o.name == "cp_src").unwrap().schema;
                let got = copy_table(&mut *src, &schema, "cp_src", &mut *dst).and_then(|n| {
                    let t = dst.query("SELECT id, name, price, ok, day, u FROM cp_src ORDER BY id")?;
                    let s = dst.objects()?.into_iter().find(|o| o.name == "cp_src").map(|o| o.schema).unwrap_or_default();
                    Ok((n, t.rows, dst.primary_key(&s, "cp_src")?))
                });
                match got {
                    Ok((n, rows, pk)) => {
                        let r = &rows[0];
                        let ok = n == 3
                            && rows[2][1] == "a\tb\nc\\d'e"
                            && pk == ["id"]
                            && r[1] == "O'Brien café"
                            && r[2].starts_with("12.5")
                            && matches!(r[3].to_lowercase().as_str(), "true" | "t" | "1")
                            && r[4].starts_with("2024-01-02")
                            && r[5].eq_ignore_ascii_case("a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11")
                            && rows[1][1] == crate::db::NULL;
                        println!("{} {:>12} -> {:<12} {n} rows, pk {pk:?}, row 1 {r:?}", if ok { "ok  " } else { "FAIL" }, short(from), short(to));
                        if !ok {
                            failed.push(format!("{} -> {}", short(from), short(to)));
                        }
                    }
                    Err(e) => {
                        println!("FAIL {:>12} -> {:<12} {e:#}", short(from), short(to));
                        failed.push(format!("{} -> {}", short(from), short(to)));
                    }
                }
                _ = src.query("DROP TABLE cp_src");
                _ = dst.query("DROP TABLE cp_src");
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// Copies a table full of awkward values to each URL and compares per-column checksums on both sides:
    /// `SQLTERM_COPY_URLS="url..." SQLTERM_COPY_ROWS=1000000 cargo test --release copy_checksum -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn copy_checksum() {
        let n: usize = std::env::var("SQLTERM_COPY_ROWS").ok().and_then(|v| v.parse().ok()).unwrap_or(100_000);
        let open = |u: &str| super::super::open(u).unwrap_or_else(|e| panic!("{u}: {e:#}"));
        let mut src = open(":memory:");
        src.query(&format!(
            "CREATE TABLE ck AS SELECT i::INTEGER AS id, \
             CASE WHEN i % 7 = 0 THEN NULL ELSE 'naïve ' || i || CASE WHEN i % 5 = 0 THEN e'\\ttab\\nline\\\\back' ELSE '' END || ' 🦆' END AS name, \
             CASE WHEN i % 11 = 0 THEN NULL ELSE ((i % 100000) / 100.0)::DECIMAL(12,2) END AS price, \
             CASE WHEN i % 13 = 0 THEN NULL ELSE i % 2 = 0 END AS ok, \
             TIMESTAMP '2024-01-01 00:00:00' + to_seconds(i) AS ts FROM range({n}) t(i)"
        ))
        .unwrap();
        src.query("ALTER TABLE ck ADD PRIMARY KEY (id)").unwrap();
        // Portable checksums: row count, id sum, non-null counts, name lengths, price sum, true count, latest time.
        let sums = |db: &mut dyn Db| -> Vec<String> {
            let (len, b, epoch) = match db.dialect() {
                // len() counts UTF-16 units: each name's one 🦆 counts twice there.
                Dialect::SqlServer => ("len(name + 'x') - 2", "CAST(ok AS int)", "max(datediff_big(second, '1970-01-01', CAST(ts AS datetime2)))"),
                Dialect::MySql => ("char_length(name)", "ok", "max(unix_timestamp(ts))"),
                Dialect::Sqlite => ("length(name)", "ok", "max(CAST(strftime('%s', ts) AS integer))"),
                Dialect::Postgres => ("char_length(name)", "ok::int", "extract(epoch from max(ts))::bigint"),
                _ => ("length(name)", "ok::int", "max(epoch(ts))::bigint"),
            };
            let big = if db.dialect() == Dialect::MySql { "signed" } else { "bigint" };
            let sql = format!("SELECT count(*), sum(CAST(id AS {big})), count(name), sum({len}), count(price), sum(price), sum({b}), {epoch} FROM ck");
            db.query(&sql)
                .unwrap_or_else(|e| panic!("{sql}: {e:#}"))
                .rows
                .remove(0)
                .into_iter()
                .map(|v| if v.contains('.') { v.trim_end_matches('0').trim_end_matches('.').to_string() } else { v })
                .collect()
        };
        let want = sums(&mut *src);
        let mut failed = vec![];
        for url in std::env::var("SQLTERM_COPY_URLS").unwrap().split_whitespace() {
            let mut dst = open(url);
            _ = dst.query("DROP TABLE ck");
            let t = std::time::Instant::now();
            let got = copy_table(&mut *src, "main", "ck", &mut *dst).map(|_| sums(&mut *dst));
            let name = url.split("://").next().unwrap_or(url);
            match got {
                Ok(g) if g == want => println!("ok   {name:>10} {n} rows in {:.2?}", t.elapsed()),
                Ok(g) => {
                    println!("FAIL {name:>10} {g:?} != {want:?}");
                    failed.push(name.to_string());
                }
                Err(e) => {
                    println!("FAIL {name:>10} {e:#}");
                    failed.push(name.to_string());
                }
            }
            _ = dst.query("DROP TABLE ck");
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    /// Times copying `SQLTERM_COPY_ROWS` rows from a DuckDB file into each URL and back:
    /// `SQLTERM_COPY_URLS="url..." SQLTERM_COPY_ROWS=100000 cargo test --release copy_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn copy_speed() {
        let n: usize = std::env::var("SQLTERM_COPY_ROWS").ok().and_then(|v| v.parse().ok()).unwrap_or(100_000);
        let dir = std::env::temp_dir().join(format!("sqlterm-speed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let duck = dir.join("src.duckdb").to_string_lossy().into_owned();
        let open = |u: &str| super::super::open(u).unwrap_or_else(|e| panic!("{u}: {e:#}"));
        let mut src = open(&duck);
        src.query(&format!(
            "CREATE TABLE sp AS SELECT i::INTEGER AS id, 'name ' || i AS name, (i % 1000) / 10.0::DECIMAL(10,2) AS price, i % 2 = 0 AS ok, DATE '2024-01-01' + (i % 365)::INTEGER AS day FROM range({n}) t(i)"
        ))
        .unwrap();
        src.query("ALTER TABLE sp ADD PRIMARY KEY (id)").unwrap();
        for url in std::env::var("SQLTERM_COPY_URLS").unwrap().split_whitespace() {
            let mut dst = open(url);
            _ = dst.query("DROP TABLE sp");
            let t = std::time::Instant::now();
            let got = copy_table(&mut *src, "main", "sp", &mut *dst);
            let there = t.elapsed();
            let schema = dst.objects().unwrap().into_iter().find(|o| o.name == "sp").map(|o| o.schema).unwrap_or_default();
            _ = src.query("DROP TABLE IF EXISTS sp_back");
            let t = std::time::Instant::now();
            let back = copy_table(&mut *dst, &schema, "sp", &mut *open(&dir.join("back.duckdb").to_string_lossy()));
            let back_t = t.elapsed();
            let name = url.split("://").next().unwrap_or(url);
            println!(
                "{name:>10}: duckdb -> it {:>8.2?} ({:>7.0} rows/s) {:?}   it -> duckdb {:>8.2?} {:?}",
                there,
                n as f64 / there.as_secs_f64(),
                got.as_ref().map_err(|e| format!("{e:#}")),
                back_t,
                back.as_ref().map_err(|e| format!("{e:#}"))
            );
            _ = dst.query("DROP TABLE sp");
            _ = std::fs::remove_file(dir.join("back.duckdb"));
        }
        _ = std::fs::remove_dir_all(&dir);
    }
}
