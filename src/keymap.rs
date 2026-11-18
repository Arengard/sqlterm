//! Your own key mappings, like vim's `noremap`: a mapped key is replaced by the built-in keys it stands for.
//! Kept in keymaps.json as context -> key -> keys, in vim notation:
//! `{"normal": {"H": "^", "L": "$"}, "global": {"<C-p>": "<leader>dc"}}`.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::{BTreeMap, HashMap};

/// Where a mapping applies. `global` covers every pane except typing in insert mode.
pub const CONTEXTS: [&str; 6] = ["global", "explorer", "results", "normal", "insert", "visual"];

pub type File = BTreeMap<String, BTreeMap<String, String>>;

const NAMED: &[(&str, KeyCode)] = &[
    ("cr", KeyCode::Enter),
    ("enter", KeyCode::Enter),
    ("esc", KeyCode::Esc),
    ("tab", KeyCode::Tab),
    ("bs", KeyCode::Backspace),
    ("del", KeyCode::Delete),
    ("space", KeyCode::Char(' ')),
    ("leader", KeyCode::Char(' ')),
    ("up", KeyCode::Up),
    ("down", KeyCode::Down),
    ("left", KeyCode::Left),
    ("right", KeyCode::Right),
    ("home", KeyCode::Home),
    ("end", KeyCode::End),
    ("pageup", KeyCode::PageUp),
    ("pagedown", KeyCode::PageDown),
    ("lt", KeyCode::Char('<')),
];

/// Vim notation to keys: `<C-s>`, `<A-CR>`, `<S-Tab>`, `<leader>dc`, `gg`.
pub fn parse(s: &str) -> Result<Vec<KeyEvent>, String> {
    let mut out = vec![];
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let (key, len) = match rest.find('>').filter(|_| c == '<' && rest.len() > 2) {
            Some(end) => (parse_special(&rest[1..end]).ok_or_else(|| format!("unknown key {}", &rest[..=end]))?, end + 1),
            None => (KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), c.len_utf8()),
        };
        out.push(key);
        rest = &rest[len..];
    }
    if out.is_empty() {
        return Err("no keys".into());
    }
    Ok(out)
}

/// The inside of `<...>`: modifiers (`C-`, `A-`/`M-`, `S-`, `D-`) then a name, a single char or F1-F12.
fn parse_special(inner: &str) -> Option<KeyEvent> {
    let mut mods = KeyModifiers::NONE;
    let mut name = inner;
    while name.len() > 2 && name.as_bytes()[1] == b'-' {
        mods |= match name.as_bytes()[0].to_ascii_lowercase() {
            b'c' => KeyModifiers::CONTROL,
            b'a' | b'm' => KeyModifiers::ALT,
            b's' => KeyModifiers::SHIFT,
            b'd' => KeyModifiers::SUPER,
            _ => return None,
        };
        name = &name[2..];
    }
    let lower = name.to_lowercase();
    let code = if let Some(&(_, code)) = NAMED.iter().find(|(n, _)| *n == lower) {
        code
    } else if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=12).contains(n)) {
        KeyCode::F(n)
    } else if name.chars().count() == 1 {
        KeyCode::Char(name.chars().next()?)
    } else {
        return None;
    };
    // Shift+Tab arrives as BackTab.
    if code == KeyCode::Tab && mods.contains(KeyModifiers::SHIFT) {
        return Some(KeyEvent::new(KeyCode::BackTab, mods - KeyModifiers::SHIFT));
    }
    Some(KeyEvent::new(code, mods))
}

/// One key in vim notation.
pub fn show(k: &KeyEvent) -> String {
    let name = match k.code {
        KeyCode::Char(' ') => "Space".to_string(),
        KeyCode::Char('<') => "lt".to_string(),
        KeyCode::Char(c) if k.modifiers.difference(KeyModifiers::SHIFT).is_empty() => return c.to_string(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::BackTab => return "<S-Tab>".into(),
        KeyCode::F(n) => format!("F{n}"),
        code => NAMED.iter().find(|(_, c)| *c == code).map_or_else(|| format!("{code:?}"), |(n, _)| if *n == "cr" { "CR".into() } else { capitalize(n) }),
    };
    let mut mods = String::new();
    for (m, p) in [(KeyModifiers::CONTROL, "C-"), (KeyModifiers::ALT, "A-"), (KeyModifiers::SHIFT, "S-"), (KeyModifiers::SUPER, "D-")] {
        if k.modifiers.contains(m) && !(m == KeyModifiers::SHIFT && matches!(k.code, KeyCode::Char(_))) {
            mods += p;
        }
    }
    format!("<{mods}{name}>")
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// What a key is compared by: terminals report shifted letters with or without SHIFT.
fn norm(k: &KeyEvent) -> (KeyCode, KeyModifiers) {
    match k.code {
        KeyCode::Char(c) => (KeyCode::Char(c), k.modifiers - KeyModifiers::SHIFT),
        code => (code, k.modifiers),
    }
}

#[derive(Default)]
pub struct Keymap {
    pub file: File,
    map: HashMap<(String, (KeyCode, KeyModifiers)), Vec<KeyEvent>>,
}

impl Keymap {
    /// Reads keymaps.json. Bad entries are skipped and reported.
    pub fn load() -> (Keymap, Vec<String>) {
        let file: File = match crate::read_json("keymaps.json") {
            Ok(f) => f,
            Err(e) => return (Keymap::default(), vec![format!("keymaps.json: {e:#}")]),
        };
        Keymap::from_file(file)
    }

    pub(crate) fn from_file(file: File) -> (Keymap, Vec<String>) {
        let mut map = HashMap::new();
        let mut problems = vec![];
        for (ctx, keys) in &file {
            if !CONTEXTS.contains(&ctx.as_str()) {
                problems.push(format!("keymaps.json: unknown context {ctx:?} (use {})", CONTEXTS.join(", ")));
                continue;
            }
            for (lhs, rhs) in keys {
                match (parse(lhs), parse(rhs)) {
                    (Ok(l), Ok(r)) if l.len() == 1 => _ = map.insert((ctx.clone(), norm(&l[0])), r),
                    (Ok(_), Ok(_)) => problems.push(format!("keymaps.json: {lhs:?} must be a single key")),
                    (Err(e), _) | (_, Err(e)) => problems.push(format!("keymaps.json: {ctx} {lhs:?}: {e}")),
                }
            }
        }
        (Keymap { file, map }, problems)
    }

    /// The keys `key` stands for in `ctx`, falling back to the global mappings outside insert mode.
    pub fn lookup(&self, ctx: &str, key: &KeyEvent) -> Option<&[KeyEvent]> {
        let k = norm(key);
        self.map.get(&(ctx.to_string(), k)).or_else(|| (ctx != "insert").then(|| self.map.get(&("global".to_string(), k))).flatten()).map(Vec::as_slice)
    }

    /// Maps `lhs` to `rhs` in `ctx` and saves the file.
    pub fn set(&mut self, ctx: &str, lhs: &KeyEvent, rhs: &str) -> anyhow::Result<()> {
        parse(rhs).map_err(anyhow::Error::msg)?;
        self.file.entry(ctx.to_string()).or_default().insert(show(lhs), rhs.to_string());
        self.save()
    }

    pub fn remove(&mut self, ctx: &str, lhs: &str) -> anyhow::Result<()> {
        if let Some(keys) = self.file.get_mut(ctx) {
            keys.remove(lhs);
            if keys.is_empty() {
                self.file.remove(ctx);
            }
        }
        self.save()
    }

    fn save(&mut self) -> anyhow::Result<()> {
        crate::write_json("keymaps.json", &self.file)?;
        *self = Keymap::from_file(std::mem::take(&mut self.file)).0;
        Ok(())
    }
}

/// A key as the help pages write it (`space d c`, `ctrl+enter`, `gg`, `↓`) in vim notation; None for ones that
/// aren't a fixed key sequence (`f <char>`, `ctrl+h/j/k/l`, `:q`, URLs).
pub fn from_help(alt: &str) -> Option<String> {
    let tokens: Vec<&str> = alt.split(' ').collect();
    let chord = |t: &str| -> Option<String> {
        Some(match t {
            "space" => "<leader>".into(),
            "enter" => "<CR>".into(),
            "esc" => "<Esc>".into(),
            "tab" => "<Tab>".into(),
            "shift+tab" => "<S-Tab>".into(),
            "backspace" => "<BS>".into(),
            "delete" => "<Del>".into(),
            "↓" => "<Down>".into(),
            "↑" => "<Up>".into(),
            "←" => "<Left>".into(),
            "→" => "<Right>".into(),
            t if t.len() >= 2 && t.starts_with('F') && t[1..].parse::<u8>().is_ok() => format!("<{t}>"),
            t => {
                let (m, key) = [("ctrl+", "C-"), ("alt+", "A-"), ("cmd+", "D-")].iter().find_map(|(p, m)| t.strip_prefix(p).map(|k| (*m, k)))?;
                let key = if key == "enter" { "CR" } else { key };
                (key.chars().count() == 1 || key == "CR").then(|| format!("<{m}{key}>"))?
            }
        })
    };
    let plain = |t: &str| {
        !t.is_empty()
            && !t.contains(['<', '|', '"'])
            && (t.chars().count() == 1 || !t.contains(['/', ':']))
            && t.chars().all(|c| !c.is_whitespace() && !c.is_control())
    };
    match tokens.as_slice() {
        [t] => chord(t).or_else(|| (plain(t) && !t.starts_with(':') && t.chars().count() <= 4 && t.is_ascii()).then(|| t.replace('<', "<lt>"))),
        // Leader chords: space d c
        [first, rest @ ..] if *first == "space" && rest.iter().all(|t| t.chars().count() == 1 && plain(t)) => Some(format!("<leader>{}", rest.concat())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vim_notation() {
        let k = parse("<C-s><leader>dc<S-Tab>gg<lt>").unwrap();
        assert_eq!(k.len(), 8);
        assert_eq!(k[0], KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert_eq!(k[1].code, KeyCode::Char(' '));
        assert_eq!(k[4].code, KeyCode::BackTab);
        assert_eq!(k[7].code, KeyCode::Char('<'));
        assert!(parse("<Nope>").is_err());
        for s in ["<C-s>", "<A-CR>", "<S-Tab>", "H", "<Space>", "<F5>", "<Down>", "<lt>"] {
            assert_eq!(show(&parse(s).unwrap()[0]), s);
        }
    }

    #[test]
    fn maps_per_context_with_global_fallback() {
        let file: File = serde_json::from_str(r#"{"normal": {"H": "^"}, "global": {"<C-p>": "<leader>dc"}, "bogus": {"x": "y"}}"#).unwrap();
        let (km, problems) = Keymap::from_file(file);
        assert_eq!(problems.len(), 1);
        let shift_h = KeyEvent::new(KeyCode::Char('H'), KeyModifiers::SHIFT);
        assert_eq!(km.lookup("normal", &shift_h).unwrap()[0].code, KeyCode::Char('^'));
        assert!(km.lookup("explorer", &shift_h).is_none());
        let ctrl_p = KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL);
        assert_eq!(km.lookup("results", &ctrl_p).unwrap().len(), 3);
        assert!(km.lookup("insert", &ctrl_p).is_none(), "global maps stay out of insert mode");
    }

    #[test]
    fn reads_help_keys() {
        for (help, vim) in [
            ("space d c", Some("<leader>dc")),
            ("ctrl+enter", Some("<C-CR>")),
            ("gg", Some("gg")),
            ("↓", Some("<Down>")),
            ("dt,", Some("dt,")),
            ("shift+tab", Some("<S-Tab>")),
            ("/", Some("/")),
            ("ctrl+h/j/k/l", None),
            ("t <char>", None),
            (":q", None),
            ("a on Tables", None),
            ("duckdb://", None),
        ] {
            assert_eq!(from_help(help).as_deref(), vim, "{help}");
        }
    }
}
