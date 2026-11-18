//! Finds databases to connect to, like sqlit's picker: running Docker containers (with the credentials from their
//! environment) and cloud databases listed by the az, aws and gcloud CLIs (without passwords).

use serde_json::Value;
use std::process::Command;

pub struct Found {
    /// docker, azure, aws or gcp.
    pub source: &'static str,
    pub label: String,
    pub url: String,
    /// Whether the URL carries everything needed to connect; cloud ones still need the password.
    pub ready: bool,
}

/// Runs a CLI and parses its JSON output; None if it's missing, fails, or isn't signed in.
fn cli_json(cmd: &str, args: &[&str]) -> Option<Value> {
    let out = Command::new(cmd).args(args).output().ok().filter(|o| o.status.success())?;
    serde_json::from_slice(&out.stdout).ok()
}

fn s<'a>(v: &'a Value, pointer: &str) -> &'a str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

const USERINFO: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, USERINFO).to_string()
}

/// `user[:pass]@`, or nothing for an empty user.
fn userinfo(user: &str, pass: &str) -> String {
    match (user, pass) {
        ("", _) => String::new(),
        (u, "") => format!("{}@", enc(u)),
        (u, p) => format!("{}:{}@", enc(u), enc(p)),
    }
}

fn sqlserver_url(host: &str, port: u64, user: &str, pass: &str, db: &str, trust: bool) -> String {
    // Values holding `;` are braced in a connection string.
    let pass = if pass.contains(';') { format!("{{{pass}}}") } else { pass.to_string() };
    format!("sqlserver://{host}:{port};user={user};password={pass};databaseName={db};{}", if trust { "trustServerCertificate=true" } else { "encrypt=true" })
}

// ---- Docker ----

/// The database a container image runs: (kind, default port).
fn image_kind(image: &str) -> Option<(&'static str, u64)> {
    // Ignore the registry and tag: mcr.microsoft.com/mssql/server:2022-latest -> mssql/server
    let name = image.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(image, |(n, _)| n).to_lowercase();
    [
        (&["mssql", "azure-sql-edge"][..], "sqlserver", 1433),
        (&["mariadb"], "mariadb", 3306),
        (&["mysql", "percona"], "mysql", 3306),
        (&["cockroach"], "cockroach", 26257),
        (&["postgres", "postgis", "timescale", "pgvector", "supabase/postgres"], "postgres", 5432),
        (&["clickhouse"], "clickhouse", 8123),
        (&["trino"], "trino", 8080),
        (&["presto"], "presto", 8080),
        (&["libsql"], "libsql", 8080),
        (&["surrealdb"], "surrealdb", 8000),
    ]
    .into_iter()
    .find(|(keys, ..)| keys.iter().any(|k| name.contains(k)))
    .map(|(_, kind, port)| (kind, port))
}

/// A container from `docker inspect` as a connection, if it runs a database with a published port.
fn docker_found(c: &Value) -> Option<Found> {
    let (kind, default_port) = image_kind(s(c, "/Config/Image"))?;
    let env: std::collections::HashMap<&str, &str> =
        c.pointer("/Config/Env").and_then(Value::as_array).into_iter().flatten().filter_map(|e| e.as_str()?.split_once('=')).collect();
    let env = |k: &str| env.get(k).copied().unwrap_or("");
    let first = |ks: &[&str]| ks.iter().map(|k| env(k)).find(|v| !v.is_empty()).unwrap_or("").to_string();
    // The host port bound to the database's port, else the only published port.
    let ports = c.pointer("/NetworkSettings/Ports").and_then(Value::as_object)?;
    let bound = |b: &Value| -> Option<(String, u64)> {
        let b = b.as_array()?.first()?;
        let ip = match s(b, "/HostIp") {
            "" | "0.0.0.0" => "127.0.0.1".to_string(),
            "::" => "[::1]".to_string(),
            ip if ip.contains(':') => format!("[{ip}]"),
            ip => ip.to_string(),
        };
        Some((ip, s(b, "/HostPort").parse().ok()?))
    };
    let published: Vec<(String, u64)> = ports.iter().filter(|(k, _)| k.ends_with("/tcp")).filter_map(|(_, b)| bound(b)).collect();
    let (host, port) = ports.get(&format!("{default_port}/tcp")).and_then(bound).or_else(|| (published.len() == 1).then(|| published[0].clone()))?;
    let cmd: Vec<&str> = c.pointer("/Config/Cmd").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    let arg = |flag: &str| cmd.iter().position(|a| *a == flag).and_then(|i| cmd.get(i + 1)).copied().unwrap_or("");
    let url = match kind {
        "postgres" => {
            let user = first(&["POSTGRES_USER"]);
            let user = if user.is_empty() { "postgres".to_string() } else { user };
            let db = first(&["POSTGRES_DB"]);
            let db = if db.is_empty() { user.clone() } else { db };
            format!("postgres://{}{host}:{port}/{}", userinfo(&user, env("POSTGRES_PASSWORD")), enc(&db))
        }
        "mysql" | "mariadb" => {
            let (user, pass) = match first(&["MARIADB_USER", "MYSQL_USER"]) {
                u if !u.is_empty() => (u, first(&["MARIADB_PASSWORD", "MYSQL_PASSWORD"])),
                _ => ("root".to_string(), first(&["MARIADB_ROOT_PASSWORD", "MYSQL_ROOT_PASSWORD"])),
            };
            format!("{kind}://{}{host}:{port}/{}", userinfo(&user, &pass), enc(&first(&["MARIADB_DATABASE", "MYSQL_DATABASE"])))
        }
        "sqlserver" => sqlserver_url(&host, port, "sa", &first(&["MSSQL_SA_PASSWORD", "SA_PASSWORD", "MSSQL_PASSWORD"]), "master", true),
        "cockroach" => format!("postgres://root@{host}:{port}/defaultdb?sslmode=disable"),
        "clickhouse" => {
            let user = first(&["CLICKHOUSE_USER"]);
            let db = first(&["CLICKHOUSE_DB"]);
            format!("clickhouse://{}{host}:{port}/{}", userinfo(if user.is_empty() { "default" } else { &user }, env("CLICKHOUSE_PASSWORD")), enc(&db))
        }
        "trino" | "presto" => format!("{kind}://{kind}@{host}:{port}"),
        "libsql" => format!("libsql+http://{host}:{port}"),
        // The namespace and database aren't knowable from outside; test/test is SurrealDB's usual default.
        "surrealdb" => format!("surrealdb://{}{host}:{port}/test/test", userinfo(arg("--user"), arg("--pass"))),
        _ => return None,
    };
    Some(Found { source: "docker", label: format!("{} ({kind})", s(c, "/Name").trim_start_matches('/')), url, ready: true })
}

pub fn docker() -> Vec<Found> {
    let Ok(out) = Command::new("docker").args(["ps", "-q"]).output() else { return vec![] };
    let ids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
    if ids.is_empty() {
        return vec![];
    }
    let args: Vec<&str> = ["inspect"].into_iter().chain(ids.iter().map(String::as_str)).collect();
    cli_json("docker", &args).and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().filter_map(docker_found).collect()
}

// ---- Cloud ----

fn aws_rds(v: &Value) -> Vec<Found> {
    let instances = v["DBInstances"].as_array().into_iter().flatten();
    instances
        .filter_map(|d| {
            let (host, port) = (s(d, "/Endpoint/Address"), d.pointer("/Endpoint/Port").and_then(Value::as_u64)?);
            let (user, db, engine) = (s(d, "/MasterUsername"), s(d, "/DBName"), s(d, "/Engine"));
            let url = match engine {
                e if e.contains("postgres") => {
                    format!("postgres://{}{host}:{port}/{}?sslmode=require", userinfo(user, ""), if db.is_empty() { "postgres" } else { db })
                }
                e if e.contains("mysql") => format!("mysql://{}{host}:{port}/{db}?ssl-mode=required", userinfo(user, "")),
                e if e.contains("mariadb") => format!("mariadb://{}{host}:{port}/{db}?ssl-mode=required", userinfo(user, "")),
                e if e.starts_with("sqlserver") => sqlserver_url(host, port, user, "", "master", false),
                _ => return None,
            };
            Some(Found { source: "aws", label: format!("rds {} ({engine})", s(d, "/DBInstanceIdentifier")), url, ready: false })
        })
        .collect()
}

fn aws_redshift(v: &Value) -> Vec<Found> {
    v["Clusters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let port = c.pointer("/Endpoint/Port").and_then(Value::as_u64)?;
            let url = format!("redshift://{}{}:{port}/{}?sslmode=require", userinfo(s(c, "/MasterUsername"), ""), s(c, "/Endpoint/Address"), s(c, "/DBName"));
            Some(Found { source: "aws", label: format!("redshift {}", s(c, "/ClusterIdentifier")), url, ready: false })
        })
        .collect()
}

/// `az sql server list` entries with their databases from `az sql db list`.
fn azure_sql(servers: &Value, dbs: impl Fn(&str, &str) -> Vec<String>) -> Vec<Found> {
    let mut out = vec![];
    for srv in servers.as_array().into_iter().flatten() {
        let (name, host, user) = (s(srv, "/name"), s(srv, "/fullyQualifiedDomainName"), s(srv, "/administratorLogin"));
        for db in dbs(name, s(srv, "/resourceGroup")).into_iter().filter(|d| d != "master") {
            out.push(Found { source: "azure", label: format!("sql {name}/{db}"), url: sqlserver_url(host, 1433, user, "", &db, false), ready: false });
        }
    }
    out
}

/// `az postgres|mysql flexible-server list`.
fn azure_flexible(v: &Value, kind: &str) -> Vec<Found> {
    let port = if kind == "postgres" { 5432 } else { 3306 };
    let tls = if kind == "postgres" { "sslmode=require" } else { "ssl-mode=required" };
    let db = if kind == "postgres" { "postgres" } else { "" };
    v.as_array()
        .into_iter()
        .flatten()
        .map(|srv| Found {
            source: "azure",
            label: format!("{kind} {}", s(srv, "/name")),
            url: format!("{kind}://{}{}:{port}/{db}?{tls}", userinfo(s(srv, "/administratorLogin"), ""), s(srv, "/fullyQualifiedDomainName")),
            ready: false,
        })
        .collect()
}

/// `gcloud sql instances list`: the users are Cloud SQL's built-in admins.
fn gcp_sql(v: &Value) -> Vec<Found> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let ips = i["ipAddresses"].as_array()?;
            let ip = ips.iter().find(|a| a["type"] == "PRIMARY").or(ips.first()).map(|a| s(a, "/ipAddress"))?;
            let version = s(i, "/databaseVersion");
            let url = match version {
                v if v.starts_with("POSTGRES") => format!("postgres://postgres@{ip}:5432/postgres?sslmode=require"),
                v if v.starts_with("MYSQL") => format!("mysql://root@{ip}:3306/?ssl-mode=required"),
                v if v.starts_with("SQLSERVER") => sqlserver_url(ip, 1433, "sqlserver", "", "master", true),
                _ => return None,
            };
            Some(Found { source: "gcp", label: format!("sql {} ({})", s(i, "/name"), version.to_lowercase()), url, ready: false })
        })
        .collect()
}

pub fn cloud() -> Vec<Found> {
    let azure = std::thread::spawn(|| {
        let mut out = vec![];
        if let Some(servers) = cli_json("az", &["sql", "server", "list", "-o", "json"]) {
            out.extend(azure_sql(&servers, |name, rg| {
                let dbs = cli_json("az", &["sql", "db", "list", "--server", name, "--resource-group", rg, "-o", "json"]);
                dbs.and_then(|v| v.as_array().cloned()).unwrap_or_default().iter().map(|d| s(d, "/name").to_string()).collect()
            }));
        }
        for kind in ["postgres", "mysql"] {
            if let Some(v) = cli_json("az", &[kind, "flexible-server", "list", "-o", "json"]) {
                out.extend(azure_flexible(&v, kind));
            }
        }
        out
    });
    let aws = std::thread::spawn(|| {
        let mut out = vec![];
        out.extend(cli_json("aws", &["rds", "describe-db-instances", "--output", "json"]).map(|v| aws_rds(&v)).unwrap_or_default());
        out.extend(cli_json("aws", &["redshift", "describe-clusters", "--output", "json"]).map(|v| aws_redshift(&v)).unwrap_or_default());
        out
    });
    let gcp = std::thread::spawn(|| cli_json("gcloud", &["sql", "instances", "list", "--format=json", "--quiet"]).map(|v| gcp_sql(&v)).unwrap_or_default());
    [azure, aws, gcp].into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_containers() {
        let c = json!({"Name": "/pg", "Config": {"Image": "postgres:16", "Env": ["POSTGRES_PASSWORD=p@ss", "POSTGRES_DB=app"]},
            "NetworkSettings": {"Ports": {"5432/tcp": [{"HostIp": "0.0.0.0", "HostPort": "15432"}]}}});
        let f = docker_found(&c).unwrap();
        assert_eq!((f.label.as_str(), f.url.as_str()), ("pg (postgres)", "postgres://postgres:p%40ss@127.0.0.1:15432/app"));
        let c = json!({"Name": "/sql", "Config": {"Image": "mcr.microsoft.com/mssql/server:2022-latest", "Env": ["MSSQL_SA_PASSWORD=a;b"]},
            "NetworkSettings": {"Ports": {"1433/tcp": [{"HostIp": "", "HostPort": "11433"}]}}});
        assert_eq!(docker_found(&c).unwrap().url, "sqlserver://127.0.0.1:11433;user=sa;password={a;b};databaseName=master;trustServerCertificate=true");
        let c = json!({"Name": "/my", "Config": {"Image": "mysql:8", "Env": ["MYSQL_ROOT_PASSWORD=pw", "MYSQL_DATABASE=test"]},
            "NetworkSettings": {"Ports": {"3306/tcp": null, "33060/tcp": null}}});
        assert!(docker_found(&c).is_none(), "unpublished port");
        let c = json!({"Name": "/web", "Config": {"Image": "nginx"}, "NetworkSettings": {"Ports": {"80/tcp": [{"HostPort": "8080"}]}}});
        assert!(docker_found(&c).is_none());
    }

    #[test]
    fn reads_cloud_listings() {
        let rds = json!({"DBInstances": [{"DBInstanceIdentifier": "prod", "Engine": "aurora-postgresql", "MasterUsername": "admin",
            "DBName": null, "Endpoint": {"Address": "prod.x.rds.amazonaws.com", "Port": 5432}}]});
        assert_eq!(aws_rds(&rds)[0].url, "postgres://admin@prod.x.rds.amazonaws.com:5432/postgres?sslmode=require");
        let servers = json!([{"name": "srv", "fullyQualifiedDomainName": "srv.database.windows.net", "administratorLogin": "boss", "resourceGroup": "rg"}]);
        let found = azure_sql(&servers, |_, _| vec!["master".into(), "sales".into()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url, "sqlserver://srv.database.windows.net:1433;user=boss;password=;databaseName=sales;encrypt=true");
        let gcp = json!([{"name": "db1", "databaseVersion": "MYSQL_8_0", "ipAddresses": [{"type": "PRIMARY", "ipAddress": "34.1.2.3"}]}]);
        assert_eq!(gcp_sql(&gcp)[0].url, "mysql://root@34.1.2.3:3306/?ssl-mode=required");
    }

    /// Opens every database found in the local Docker: `cargo test -- --ignored containers`.
    #[test]
    #[ignore]
    fn opens_running_containers() {
        let found = docker();
        assert!(!found.is_empty(), "no database containers running");
        for f in found {
            let r = crate::db::open_with_notes(&f.url);
            println!("{:<28} {:<6} {}", f.label, if r.is_ok() { "ok" } else { "FAIL" }, crate::secrets::strip(&f.url).0);
            if let Err(e) = r {
                println!("    {e:#}");
            }
        }
    }
}
