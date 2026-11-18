//! SSH tunnels: `ssh=user@jumphost[:port]` on a connection URL forwards the database port through the jump host,
//! like sqlit's tunnel. Auth: `ssh_password=`, `ssh_key=path` (with `ssh_key_passphrase=`), else the SSH agent and
//! the default keys in ~/.ssh. Host keys are checked against ~/.ssh/known_hosts.

use super::{Canceller, Db, Ddl, Kind, Object, Table, bail};
use anyhow::{Context, Result, anyhow};
use russh::client;
use russh::keys::{PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use std::sync::{Arc, Mutex};

#[derive(Default, Debug, PartialEq)]
pub struct SshOpts {
    dest: String,
    password: Option<String>,
    key: Option<String>,
    passphrase: Option<String>,
}

/// Takes the `ssh*` parameters out of a URL (`?ssh=...&...`) or connection string (`;ssh=...;`).
/// None if there's no `ssh=`.
pub fn split(target: &str) -> Option<(String, SshOpts)> {
    let mut opts = SshOpts::default();
    let mut take = |kv: &str| -> bool {
        let Some((k, v)) = kv.split_once('=') else { return true };
        let v = percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned();
        match k.to_ascii_lowercase().as_str() {
            "ssh" => opts.dest = v,
            "ssh_password" => opts.password = Some(v),
            "ssh_key" => opts.key = Some(v),
            "ssh_key_passphrase" => opts.passphrase = Some(v),
            _ => return true,
        }
        false
    };
    let (base, query) = target.split_once('?').map_or((target, None), |(b, q)| (b, Some(q)));
    let base: Vec<&str> = base.split(';').enumerate().filter(|&(i, seg)| i == 0 || take(seg)).map(|(_, s)| s).collect();
    let mut out = base.join(";");
    if let Some(q) = query {
        let kept: Vec<&str> = q.split('&').filter(|kv| take(kv)).collect();
        if !kept.is_empty() {
            out = format!("{out}?{}", kept.join("&"));
        }
    }
    (!opts.dest.is_empty()).then_some((out, opts))
}

/// The byte range of `host[:port]` in a URL, and the host and port (the scheme's default when absent).
fn endpoint(url: &str) -> Result<(std::ops::Range<usize>, String, u16)> {
    let Some((scheme, rest)) = url.split_once("://") else { bail!("an SSH tunnel needs a URL with a scheme, e.g. postgres://user@dbhost/db") };
    let start = scheme.len() + 3;
    let auth_end = rest.find(['/', '?', ';']).unwrap_or(rest.len());
    let host_start = rest[..auth_end].rfind('@').map_or(0, |i| i + 1);
    let hostport = &rest[host_start..auth_end];
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, Some(p.parse::<u16>().with_context(|| format!("bad port in {url:?}"))?)),
        None => (hostport, None),
    };
    let default = match scheme {
        "postgres" | "postgresql" | "supabase" => 5432,
        "cockroachdb" | "cockroach" => 26257,
        "redshift" => 5439,
        "mysql" | "mariadb" => 3306,
        "sqlserver" | "mssql" => 1433,
        "clickhouse" => 8123,
        "clickhouses" => 8443,
        "trino" | "presto" => 8080,
        "trinos" | "prestos" => 443,
        "surrealdb" | "surreal" => 8000,
        _ => 0,
    };
    let port = port.unwrap_or(default);
    if host.is_empty() || port == 0 {
        bail!("can't tell which host and port to tunnel to in {url:?}; write host:port");
    }
    Ok((start + host_start..start + auth_end, host.to_string(), port))
}

struct Client {
    host: String,
    port: u16,
    unknown: Arc<Mutex<bool>>,
}

impl client::Handler for Client {
    type Error = anyhow::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let known = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => russh::keys::check_known_hosts(&self.host, self.port, key),
            PublicKeyOrCertificate::Certificate(_) => Ok(false),
        };
        match known {
            Ok(true) => {}
            Err(russh::keys::Error::KeyChanged { line }) => {
                bail!("the SSH host key of {} changed (~/.ssh/known_hosts line {line}); refusing to connect", self.host)
            }
            // Not listed, or no known_hosts file: connect, but say so.
            _ => *self.unknown.lock().unwrap_or_else(|e| e.into_inner()) = true,
        }
        Ok(true)
    }
}

/// A local port forwarded to the database through the jump host, open until dropped.
pub struct Tunnel {
    _rt: tokio::runtime::Runtime,
    pub port: u16,
}

fn expand_home(p: &str) -> String {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => p.to_string(),
    }
}

async fn authenticate(s: &mut client::Handle<Client>, user: &str, o: &SshOpts) -> Result<bool> {
    if let Some(pw) = &o.password {
        return Ok(s.authenticate_password(user, pw).await?.success());
    }
    let rsa_hash = s.best_supported_rsa_hash().await?.flatten();
    let try_file = async |s: &mut client::Handle<Client>, path: &str, required: bool| -> Result<bool> {
        let key = match russh::keys::load_secret_key(path, o.passphrase.as_deref()) {
            Ok(k) => k,
            Err(e) if required => return Err(anyhow!("SSH key {path}: {e}")),
            // A missing default key, or one that needs a passphrase: try the next.
            Err(_) => return Ok(false),
        };
        Ok(s.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash)).await?.success())
    };
    if let Some(key) = &o.key {
        return try_file(s, &expand_home(key), true).await;
    }
    // shortcut: the agent is reached through SSH_AUTH_SOCK, so Windows (Pageant, OpenSSH pipe) skips it; add connect_named_pipe if Windows users need it.
    #[cfg(unix)]
    if let Ok(mut agent) = russh::keys::agent::client::AgentClient::connect_env().await {
        for id in agent.request_identities().await.unwrap_or_default() {
            if let russh::keys::agent::AgentIdentity::PublicKey { key, .. } = id
                && s.authenticate_publickey_with(user, key, rsa_hash, &mut agent).await.is_ok_and(|r| r.success())
            {
                return Ok(true);
            }
        }
    }
    for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
        if try_file(s, &expand_home(&format!("~/.ssh/{name}")), false).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Tunnel {
    /// Connects to the jump host and listens on a local port. Returns the tunnel and any warning.
    pub fn open(o: &SshOpts, host: &str, port: u16) -> Result<(Tunnel, Vec<String>)> {
        let (user, jump) = match o.dest.rsplit_once('@') {
            Some((u, h)) => (u.to_string(), h),
            None => (std::env::var("USER").unwrap_or_default(), o.dest.as_str()),
        };
        let (jhost, jport) = match jump.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse::<u16>().context("bad SSH port")?),
            None => (jump.to_string(), 22),
        };
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        let unknown = Arc::new(Mutex::new(false));
        let (session, listener) = rt.block_on(async {
            let config = Arc::new(client::Config { keepalive_interval: Some(std::time::Duration::from_secs(30)), ..Default::default() });
            let handler = Client { host: jhost.clone(), port: jport, unknown: unknown.clone() };
            let mut s = client::connect(config, (jhost.as_str(), jport), handler).await.with_context(|| format!("SSH to {jhost}:{jport}"))?;
            if !authenticate(&mut s, &user, o).await? {
                bail!("SSH authentication as {user}@{jhost} failed (tried {})", if o.password.is_some() { "the password" } else { "the agent and keys" });
            }
            anyhow::Ok((Arc::new(s), tokio::net::TcpListener::bind("127.0.0.1:0").await?))
        })?;
        let local = listener.local_addr()?.port();
        let target = host.to_string();
        rt.spawn(async move {
            while let Ok((mut tcp, peer)) = listener.accept().await {
                let (session, target) = (session.clone(), target.clone());
                tokio::spawn(async move {
                    if let Ok(ch) = session.channel_open_direct_tcpip(target, port as u32, "127.0.0.1", peer.port() as u32).await {
                        _ = tokio::io::copy_bidirectional(&mut tcp, &mut ch.into_stream()).await;
                    }
                });
            }
        });
        let notes = if *unknown.lock().unwrap_or_else(|e| e.into_inner()) {
            vec![format!("SSH host key of {jhost} is not in ~/.ssh/known_hosts, so it wasn't verified")]
        } else {
            vec![]
        };
        Ok((Tunnel { _rt: rt, port: local }, notes))
    }
}

/// Opens `target`'s database through a tunnel; the URL's host:port becomes the tunnel's local port.
pub fn open(target: &str, o: &SshOpts) -> Result<(Tunnel, String, Vec<String>)> {
    let (range, host, port) = endpoint(target)?;
    let (tunnel, notes) = Tunnel::open(o, &host, port)?;
    let local = format!("{}127.0.0.1:{}{}", &target[..range.start], tunnel.port, &target[range.end..]);
    Ok((tunnel, local, notes))
}

/// A connection that keeps its tunnel open.
pub struct Tunneled {
    pub db: Box<dyn Db>,
    pub _tunnel: Tunnel,
}

impl Db for Tunneled {
    fn query(&mut self, sql: &str) -> Result<Table> {
        self.db.query(sql)
    }
    fn canceller(&self) -> Option<Canceller> {
        self.db.canceller()
    }
    fn is_duckdb(&self) -> bool {
        self.db.is_duckdb()
    }
    fn object_queries(&self) -> Vec<String> {
        self.db.object_queries()
    }
    fn objects(&mut self) -> Result<Vec<Object>> {
        self.db.objects()
    }
    fn primary_key_sql(&self, schema: &str, table: &str, cols: &[(String, String)]) -> Result<String> {
        self.db.primary_key_sql(schema, table, cols)
    }
    fn foreign_key_sql(&self, schema: &str, table: &str, column: &str, refs: &str) -> Result<String> {
        self.db.foreign_key_sql(schema, table, column, refs)
    }
    fn bulk_load(&mut self, table: &str, types: &[String], rows: &[Vec<String>]) -> Option<Result<()>> {
        self.db.bulk_load(table, types, rows)
    }
    fn dialect(&self) -> super::Dialect {
        self.db.dialect()
    }
    fn move_targets(&mut self, schema: &str) -> Result<Vec<String>> {
        self.db.move_targets(schema)
    }
    fn move_table_sql(&mut self, schema: &str, table: &str, to: &str) -> Result<String> {
        self.db.move_table_sql(schema, table, to)
    }
    fn has_foreign_keys(&self) -> bool {
        self.db.has_foreign_keys()
    }
    fn foreign_keys_sql(&self) -> &'static str {
        self.db.foreign_keys_sql()
    }
    fn foreign_keys(&mut self) -> Result<Vec<super::ForeignKey>> {
        self.db.foreign_keys()
    }
    fn transactions(&self) -> bool {
        self.db.transactions()
    }
    fn column_types(&self) -> &'static [&'static str] {
        self.db.column_types()
    }
    fn databases(&mut self) -> Result<(Vec<String>, String)> {
        self.db.databases()
    }
    fn columns(&mut self, schema: &str, table: &str) -> Result<Vec<(String, String)>> {
        self.db.columns(schema, table)
    }
    fn ddl_sql(&self, op: &Ddl) -> Result<String> {
        self.db.ddl_sql(op)
    }
    fn quote(&self) -> char {
        self.db.quote()
    }
    fn object_ddl(&mut self, kind: Kind, schema: &str, name: &str) -> Result<String> {
        self.db.object_ddl(kind, schema, name)
    }
    fn preview_sql(&self, schema: &str, table: &str) -> String {
        self.db.preview_sql(schema, table)
    }
    fn primary_key(&mut self, schema: &str, table: &str) -> Result<Vec<String>> {
        self.db.primary_key(schema, table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_ssh_params() {
        let (url, o) = split("postgres://u:p@db:5432/app?sslmode=require&ssh=me@jump:2222&ssh_key=~/.ssh/k").unwrap();
        assert_eq!(url, "postgres://u:p@db:5432/app?sslmode=require");
        assert_eq!((o.dest.as_str(), o.key.as_deref()), ("me@jump:2222", Some("~/.ssh/k")));
        let (url, o) = split("sqlserver://db:1433;user=sa;ssh=me@jump;ssh_password=pw;databaseName=m").unwrap();
        assert_eq!(url, "sqlserver://db:1433;user=sa;databaseName=m");
        assert_eq!(o.password.as_deref(), Some("pw"));
        assert!(split("postgres://db/app").is_none());
    }

    #[test]
    fn finds_the_endpoint() {
        let url = "mysql://u:p@db.internal/app";
        let (r, host, port) = endpoint(url).unwrap();
        assert_eq!((&url[r], host.as_str(), port), ("db.internal", "db.internal", 3306));
        let url = "sqlserver://10.0.0.5:14330;user=sa";
        let (r, _, port) = endpoint(url).unwrap();
        assert_eq!((&url[r], port), ("10.0.0.5:14330", 14330));
        assert!(endpoint("db:5432/app").is_err());
    }
}
