//! Keeps connection passwords and tokens in the OS keyring (Keychain, Credential Manager, Secret Service),
//! leaving a `<keyring>` placeholder in the saved URL, like sqlit does.

const SERVICE: &str = "sqlterm";
const MARK: &str = "<keyring>";
/// Query/connection-string keys whose values are secrets.
const KEYS: &[&str] = &["password", "pwd", "token", "access_token", "api_key", "ssh_password", "ssh_key_passphrase", "authtoken", "motherduck_token"];

/// Byte ranges of the secret values in a URL or `key=value;` connection string.
fn secret_spans(url: &str) -> Vec<(usize, usize)> {
    let mut spans = vec![];
    // `scheme://user:pass@host`; passwords with `@` or `/` must be percent-encoded in a URL anyway.
    if let Some(start) = url.find("://").map(|i| i + 3) {
        let rest = &url[start..];
        let end = rest.find(['/', '?', ';']).unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@')
            && let Some(colon) = rest[..at].find(':')
        {
            spans.push((start + colon + 1, start + at));
        }
    }
    let lower = url.to_ascii_lowercase();
    for (i, _) in lower.match_indices(['?', '&', ';']) {
        let rest = &lower[i + 1..];
        let Some(key) = KEYS.iter().find(|k| rest.starts_with(*k) && rest[k.len()..].starts_with('=')) else { continue };
        let start = i + 1 + key.len() + 1;
        // SQL Server quotes values holding `;` in braces.
        let end = if url[start..].starts_with('{') {
            url[start..].find('}').map_or(url.len(), |e| start + e + 1)
        } else {
            url[start..].find([';', '&']).map_or(url.len(), |e| start + e)
        };
        spans.push((start, end));
    }
    spans.retain(|&(s, e)| s < e && &url[s..e] != MARK);
    spans.sort();
    spans
}

/// The URL with each secret replaced by the placeholder, and the secrets in order.
pub fn strip(url: &str) -> (String, Vec<String>) {
    let (mut out, mut secrets, mut last) = (String::new(), vec![], 0);
    for (s, e) in secret_spans(url) {
        out += &url[last..s];
        out += MARK;
        secrets.push(url[s..e].to_string());
        last = e;
    }
    (out + &url[last..], secrets)
}

/// Fills the placeholders with the secrets, in order.
pub fn fill(url: &str, secrets: &[String]) -> String {
    let mut parts = url.split(MARK);
    let mut out = parts.next().unwrap_or_default().to_string();
    for (i, part) in parts.enumerate() {
        out += secrets.get(i).map_or(MARK, String::as_str);
        out += part;
    }
    out
}

fn entry(name: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, name)
}

/// Moves the URL's secrets to the keyring and returns the URL to write to disk.
/// If the keyring is unavailable the URL is kept as is (the file is still private to the user).
pub fn store(name: &str, url: &str) -> String {
    let (stripped, secrets) = strip(url);
    if secrets.is_empty() {
        return url.to_string();
    }
    let saved = serde_json::to_string(&secrets).ok().and_then(|json| entry(name).and_then(|e| e.set_password(&json)).ok());
    if saved.is_some() { stripped } else { url.to_string() }
}

/// The URL with its secrets read back from the keyring. Only touches the keyring when the URL has placeholders.
pub fn load(name: &str, url: &str) -> String {
    if !url.contains(MARK) {
        return url.to_string();
    }
    let json = entry(name).and_then(|e| e.get_password()).or_else(|_| old_entry(name).and_then(|e| e.get_password()));
    let secrets: Vec<String> = json.ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
    fill(url, &secrets)
}

/// Secrets saved while the app was called rlduck.
fn old_entry(name: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new("rlduck", name)
}

pub fn forget(name: &str) {
    _ = entry(name).and_then(|e| e.delete_credential());
    _ = old_entry(name).and_then(|e| e.delete_credential());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_url_matches_its_filled_form_once_stripped() {
        // How the picker tells a saved connection (placeholders) from a discovered one (real secrets).
        assert_eq!(strip("postgres://u:<keyring>@h/db").0, strip("postgres://u:pw@h/db").0);
        assert_eq!(strip("sqlserver://h;user=sa;password=<keyring>").0, strip("sqlserver://h;user=sa;password=x").0);
    }

    #[test]
    fn strips_and_fills() {
        for (url, want, n) in [
            ("postgres://bob:s3cret@db:5432/app?sslmode=require", "postgres://bob:<keyring>@db:5432/app?sslmode=require", 1),
            ("postgres://bob@db/app", "postgres://bob@db/app", 0),
            ("sqlserver://h:1433;user=sa;Password={a;b};databaseName=m", "sqlserver://h:1433;user=sa;Password=<keyring>;databaseName=m", 1),
            ("clickhouse://u:p@h:8123/db?ssh=me@jump&ssh_password=x", "clickhouse://u:<keyring>@h:8123/db?ssh=me@jump&ssh_password=<keyring>", 2),
            ("libsql://db.turso.io?authToken=abc", "libsql://db.turso.io?authToken=<keyring>", 1),
            ("app.db", "app.db", 0),
            ("postgres://bob:<keyring>@db/app", "postgres://bob:<keyring>@db/app", 0),
        ] {
            let (stripped, secrets) = strip(url);
            assert_eq!((stripped.as_str(), secrets.len()), (want, n), "{url}");
            assert_eq!(fill(&stripped, &secrets), url);
        }
    }

    /// Uses the real OS keyring: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn keyring_round_trip() {
        let url = "postgres://bob:s3cret@db/app";
        let stored = store("sqlterm-selftest", url);
        assert_eq!(stored, "postgres://bob:<keyring>@db/app");
        assert_eq!(load("sqlterm-selftest", &stored), url);
        forget("sqlterm-selftest");
        assert_eq!(load("sqlterm-selftest", &stored), stored);
    }
}
