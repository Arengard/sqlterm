//! MySQL and MariaDB.

use super::{Canceller, Db, Ddl, Dialect, Kind, Table, bail, lit, quote_ident, standard_ddl};
use anyhow::Result;
use mysql::prelude::Queryable;
use mysql::{Opts, OptsBuilder, SslOpts};

const SYSTEM: &str = "('information_schema', 'mysql', 'performance_schema', 'sys')";

pub struct MySql {
    conn: mysql::Conn,
    opts: Opts,
}

/// The `ssl-mode` (MySQL client spelling) or `sslmode` parameter, removed from the URL, which the driver rejects.
fn take_ssl_mode(url: &str) -> (String, String) {
    let Some((base, query)) = url.split_once('?') else { return (url.to_string(), "preferred".into()) };
    let mut mode = "preferred".to_string();
    let rest: Vec<&str> = query
        .split('&')
        .filter(|kv| match kv.split_once('=') {
            Some((k, v)) if k.eq_ignore_ascii_case("ssl-mode") || k.eq_ignore_ascii_case("sslmode") => {
                mode = v.to_lowercase().replace('-', "_");
                false
            }
            _ => true,
        })
        .collect();
    let url = if rest.is_empty() { base.to_string() } else { format!("{base}?{}", rest.join("&")) };
    (url, mode)
}

impl MySql {
    /// `mysql://user:pass@host:3306/db?ssl-mode=required`, also `mariadb://`. The modes follow the mysql client:
    /// `preferred` (default: TLS when the server offers it, unverified), `required`, `verify_ca`, `verify_identity`, `disabled`.
    pub fn connect(url: &str) -> Result<MySql> {
        let url = url.replacen("mariadb://", "mysql://", 1);
        let (url, mode) = take_ssl_mode(&url);
        let opts = Opts::from_url(&url)?;
        let tls = SslOpts::default()
            .with_danger_accept_invalid_certs(!matches!(mode.as_str(), "verify_ca" | "verify_identity"))
            .with_danger_skip_domain_validation(mode != "verify_identity");
        let with_tls = Opts::from(OptsBuilder::from_opts(opts.clone()).ssl_opts(tls));
        let opts = match mode.as_str() {
            "disabled" => opts,
            "preferred" => match mysql::Conn::new(with_tls.clone()) {
                Ok(conn) => return Ok(MySql { conn, opts: with_tls }),
                // The server may not offer TLS; retry in the clear, like the mysql client.
                Err(_) => opts,
            },
            "required" | "verify_ca" | "verify_identity" => with_tls,
            m => bail!("unknown ssl-mode {m:?} (use disabled, preferred, required, verify_ca or verify_identity)"),
        };
        Ok(MySql { conn: mysql::Conn::new(opts.clone())?, opts })
    }
}

/// The column's type as MySQL spells it in DDL.
fn type_name(c: &mysql::Column) -> &'static str {
    use mysql::consts::ColumnType::*;
    let binary = c.character_set() == 63;
    match c.column_type() {
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "decimal",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "datetime",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "time",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_ENUM => "enum",
        MYSQL_TYPE_SET => "set",
        MYSQL_TYPE_GEOMETRY => "geometry",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB if binary => "blob",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => "text",
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING if binary => "varbinary",
        MYSQL_TYPE_STRING if binary => "binary",
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => "varchar",
        MYSQL_TYPE_STRING => "char",
        _ => "",
    }
}

fn fmt_value(v: mysql::Value, binary: bool) -> String {
    use mysql::Value::*;
    match v {
        NULL => super::NULL.into(),
        // The text protocol sends every value as text.
        Bytes(b) if binary && std::str::from_utf8(&b).is_err() => format!("<{} bytes>", b.len()),
        Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
        v => v.as_sql(true).trim_matches('\'').to_string(),
    }
}

impl Db for MySql {
    fn dialect(&self) -> Dialect {
        Dialect::MySql
    }

    fn sql_dialect(&self) -> Option<&'static str> {
        Some("mysql")
    }

    /// MySQL's referential_constraints names every primary key PRIMARY, so read the reference off key_column_usage.
    fn foreign_keys_sql(&self) -> &'static str {
        "SELECT constraint_name, table_schema, table_name, column_name, referenced_table_schema, referenced_table_name, \
         referenced_column_name FROM information_schema.key_column_usage \
         WHERE referenced_table_name IS NOT NULL AND table_schema = DATABASE() ORDER BY 2, 3, 1, ordinal_position"
    }

    fn transactions(&self) -> bool {
        true
    }

    /// LOAD DATA LOCAL INFILE: one stream instead of INSERT round-trips. Skipped (None) when the server has
    /// local_infile off. LOCAL loads turn bad values into warnings, so any warning fails the copy instead.
    fn bulk_load(&mut self, table: &str, types: &[String], rows: &[Vec<String>]) -> Option<Result<()>> {
        let on = self.conn.query_first::<String, _>("SELECT @@local_infile").ok().flatten().is_some_and(|v| v == "1");
        if !on {
            return None;
        }
        let bools: Vec<bool> = types.iter().map(|t| t.eq_ignore_ascii_case("boolean")).collect();
        let mut data = Vec::with_capacity(rows.len() * 64);
        for r in rows {
            for (i, v) in r.iter().enumerate() {
                if i > 0 {
                    data.push(b'\t');
                }
                if v == super::NULL {
                    data.extend_from_slice(b"\\N");
                } else if bools[i] {
                    data.push(if matches!(v.to_lowercase().as_str(), "true" | "t" | "1" | "yes") { b'1' } else { b'0' });
                } else {
                    for b in v.bytes() {
                        match b {
                            b'\\' => data.extend_from_slice(b"\\\\"),
                            b'\t' => data.extend_from_slice(b"\\t"),
                            b'\n' => data.extend_from_slice(b"\\n"),
                            b'\r' => data.extend_from_slice(b"\\r"),
                            b => data.push(b),
                        }
                    }
                }
            }
            data.push(b'\n');
        }
        let mut data = Some(data);
        self.conn.set_local_infile_handler(Some(mysql::LocalInfileHandler::new(move |_, w| {
            use std::io::Write;
            w.write_all(&data.take().unwrap_or_default())
        })));
        let sql = format!("LOAD DATA LOCAL INFILE 'sqlterm' INTO TABLE `{}` CHARACTER SET utf8mb4", table.replace('`', "``"));
        let load = self.conn.query_drop(sql).map_err(anyhow::Error::from).and_then(|_| {
            let warnings: Vec<(String, u32, String)> = self.conn.query("SHOW WARNINGS")?;
            match warnings.first() {
                Some((_, code, msg)) => anyhow::bail!("MySQL changed a value while loading ({code}: {msg}; {} warnings)", warnings.len()),
                None => Ok(()),
            }
        });
        self.conn.set_local_infile_handler(None);
        Some(load)
    }

    fn column_types(&self) -> &'static [&'static str] {
        &[
            "int",
            "bigint",
            "smallint",
            "tinyint",
            "decimal(10,2)",
            "float",
            "double",
            "varchar(255)",
            "text",
            "longtext",
            "char(1)",
            "boolean",
            "date",
            "time",
            "datetime",
            "timestamp",
            "json",
            "blob",
            "int auto_increment primary key",
        ]
    }

    fn query_each(&mut self, sql: &str, chunk: usize, f: &mut dyn FnMut(Vec<Vec<String>>) -> Result<()>) -> Result<()> {
        let mut result = self.conn.query_iter(sql)?;
        let Some(set) = result.iter() else { return Ok(()) };
        let binary: Vec<bool> = set.columns().as_ref().iter().map(|c| matches!(type_name(c), "blob" | "binary" | "varbinary" | "geometry")).collect();
        let mut buf = Vec::with_capacity(chunk);
        for row in set {
            buf.push(row?.unwrap().into_iter().zip(&binary).map(|(v, &b)| fmt_value(v, b)).collect());
            if buf.len() == chunk {
                f(std::mem::take(&mut buf))?;
            }
        }
        if !buf.is_empty() {
            f(buf)?;
        }
        Ok(())
    }

    fn query(&mut self, sql: &str) -> Result<Table> {
        // Like psql -c, show the last result set; a statement without one reports its row count.
        // A single statement past the row limit is stopped with KILL QUERY instead of read to the end (12 s for 10M rows);
        // that only ends the statement, never the transaction. The kill finishes before the next statement can be sent.
        let single = super::split_statements(sql).iter().filter(|(_, s)| !s.trim().is_empty()).count() == 1;
        let mut cancel = if single { self.canceller() } else { None };
        let mut result = self.conn.query_iter(sql)?;
        let mut table = None;
        let mut killed = false;
        while let Some(set) = result.iter() {
            let cols = set.columns();
            let cols = cols.as_ref();
            if cols.is_empty() {
                let n = set.affected_rows();
                drop(set);
                table = table.or(Some(Table::status(format!("{n} rows affected"))));
                continue;
            }
            let binary: Vec<bool> = cols.iter().map(|c| matches!(type_name(c), "blob" | "binary" | "varbinary" | "geometry")).collect();
            let mut t = Table {
                headers: cols.iter().map(|c| c.name_str().into_owned()).collect(),
                types: cols.iter().map(|c| type_name(c).to_string()).collect(),
                rows: vec![],
            };
            // Every row is read so the next result set can be, but only the first ones are kept.
            for row in set {
                let row = match row {
                    Ok(row) => row,
                    Err(_) if killed => break,
                    Err(e) => return Err(e.into()),
                };
                if t.rows.len() < super::rows_to_keep() {
                    t.rows.push(row.unwrap().into_iter().zip(&binary).map(|(v, &b)| fmt_value(v, b)).collect());
                } else if let Some(kill) = cancel.take() {
                    kill();
                    killed = true;
                }
            }
            table = Some(t);
            if killed {
                break;
            }
        }
        Ok(table.unwrap_or_else(|| Table::status("OK".into())))
    }

    fn canceller(&self) -> Option<Canceller> {
        let (opts, id) = (self.opts.clone(), self.conn.connection_id());
        Some(Box::new(move || {
            if let Ok(mut c) = mysql::Conn::new(opts.clone()) {
                _ = c.query_drop(format!("KILL QUERY {id}"));
            }
        }))
    }

    fn quote(&self) -> char {
        '`'
    }

    fn move_targets(&mut self, schema: &str) -> Result<Vec<String>> {
        let t = self.query("SHOW DATABASES")?;
        let system = ["information_schema", "mysql", "performance_schema", "sys"];
        Ok(t.rows.into_iter().map(|mut r| r.remove(0)).filter(|n| n != schema && !system.contains(&n.as_str())).collect())
    }

    /// RENAME TABLE moves it whole: data, keys, indexes and triggers.
    fn move_table_sql(&mut self, schema: &str, table: &str, to: &str) -> Result<String> {
        Ok(format!("RENAME TABLE {}.{} TO {}.{}", quote_ident('`', schema), quote_ident('`', table), quote_ident('`', to), quote_ident('`', table)))
    }

    fn object_queries(&self) -> Vec<String> {
        vec![
            format!(
                "SELECT CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END, table_schema, table_name \
                 FROM information_schema.tables WHERE table_schema NOT IN {SYSTEM} ORDER BY 2, 3"
            ),
            format!(
                "SELECT LOWER(routine_type), routine_schema, routine_name FROM information_schema.routines \
                 WHERE routine_schema NOT IN {SYSTEM} ORDER BY 2, 3"
            ),
            // Index names are only unique per table.
            format!(
                "SELECT DISTINCT 'index', index_schema, CONCAT(table_name, '.', index_name) FROM information_schema.statistics \
                 WHERE index_schema NOT IN {SYSTEM} ORDER BY 2, 3"
            ),
            format!("SELECT 'trigger', trigger_schema, trigger_name FROM information_schema.triggers WHERE trigger_schema NOT IN {SYSTEM} ORDER BY 2, 3"),
        ]
    }

    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        let t = self.query(&format!(
            "SELECT column_name, column_type FROM information_schema.columns \
             WHERE table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|r| (r[0].clone(), r[1].clone())).collect())
    }

    fn primary_key(&mut self, schema: &str, table: &str) -> Result<Vec<String>> {
        let t = self.query(&format!(
            "SELECT column_name FROM information_schema.key_column_usage \
             WHERE constraint_name = 'PRIMARY' AND table_schema = {} AND table_name = {} ORDER BY ordinal_position",
            lit(schema),
            lit(table)
        ))?;
        Ok(t.rows.into_iter().map(|mut r| r.remove(0)).collect())
    }

    fn preview_sql(&self, schema: &str, table: &str) -> String {
        format!("SELECT * FROM {}.{} LIMIT 100", quote_ident('`', schema), quote_ident('`', table))
    }

    fn object_ddl(&mut self, kind: Kind, schema: &str, name: &str) -> Result<String> {
        let what = match kind {
            Kind::Table => "TABLE",
            Kind::View => "VIEW",
            Kind::Function => "FUNCTION",
            Kind::Procedure => "PROCEDURE",
            Kind::Trigger => "TRIGGER",
            _ => bail!("not available for a {}", kind.sql().to_lowercase()),
        };
        let t = self.query(&format!("SHOW CREATE {what} {}.{}", quote_ident('`', schema), quote_ident('`', name)))?;
        // The statement is the column named "Create ...".
        let i = t.headers.iter().position(|h| h.starts_with("Create ") || h.starts_with("SQL Original")).unwrap_or(1);
        t.rows.first().and_then(|r| r.get(i)).cloned().ok_or_else(|| anyhow::anyhow!("no definition returned"))
    }

    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        let q = |s: &str, n: &str| format!("{}.{}", quote_ident('`', s), quote_ident('`', n));
        Ok(match *op {
            Ddl::Rename { kind: Kind::Table | Kind::View, schema, name, to } => format!("RENAME TABLE {} TO {}", q(schema, name), q(schema, to)),
            Ddl::Drop { kind: Kind::Index, schema, name } => match name.split_once('.') {
                Some((table, index)) => format!("DROP INDEX {} ON {}", quote_ident('`', index), q(schema, table)),
                None => bail!("can't tell the index's table"),
            },
            Ddl::SetType { schema, table, column, ty } => format!("ALTER TABLE {} MODIFY COLUMN {} {ty}", q(schema, table), quote_ident('`', column)),
            _ => standard_ddl(op, '`')?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssl_mode_is_taken_out_of_the_url() {
        assert_eq!(take_ssl_mode("mysql://u@h/db"), ("mysql://u@h/db".into(), "preferred".into()));
        assert_eq!(take_ssl_mode("mysql://u@h/db?ssl-mode=VERIFY_IDENTITY"), ("mysql://u@h/db".into(), "verify_identity".into()));
        assert_eq!(take_ssl_mode("mysql://u@h/db?compress=true&sslmode=required"), ("mysql://u@h/db?compress=true".into(), "required".into()));
    }

    /// Needs a server: `SQLTERM_MYSQL=mysql://root:pw@127.0.0.1:3306/test cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn round_trip() {
        let mut db = MySql::connect(&std::env::var("SQLTERM_MYSQL").unwrap()).unwrap();
        db.query("DROP TABLE IF EXISTS sqlterm_t").unwrap();
        db.query("CREATE TABLE sqlterm_t (id INT PRIMARY KEY, name VARCHAR(10), data BLOB, at DATETIME)").unwrap();
        db.query("INSERT INTO sqlterm_t VALUES (1, 'a', x'00ff', '2024-01-02 03:04:05'), (2, NULL, NULL, NULL)").unwrap();
        let t = db.query("SELECT * FROM sqlterm_t ORDER BY id").unwrap();
        assert_eq!(t.types, ["int", "varchar", "blob", "datetime"]);
        assert_eq!(t.rows, [vec!["1", "a", "<2 bytes>", "2024-01-02 03:04:05"], vec!["2", crate::db::NULL, crate::db::NULL, crate::db::NULL]]);
        let schema = db.query("SELECT DATABASE()").unwrap().rows[0][0].clone();
        assert_eq!(db.primary_key(&schema, "sqlterm_t").unwrap(), ["id"]);
        assert!(db.objects().unwrap().iter().any(|o| o.kind == Kind::Index && o.name == "sqlterm_t.PRIMARY"));
        assert!(db.object_ddl(Kind::Table, &schema, "sqlterm_t").unwrap().starts_with("CREATE TABLE `sqlterm_t`"));
        assert_eq!(db.query("SELECT 1; UPDATE sqlterm_t SET id = id").unwrap().headers, ["1"]);
        db.query("DROP TABLE sqlterm_t").unwrap();
        let cancel = db.canceller().unwrap();
        let start = std::time::Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            cancel();
        });
        _ = db.query("SELECT SLEEP(5)");
        assert!(start.elapsed().as_secs() < 3);
    }
}
