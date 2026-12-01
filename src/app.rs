//! The TUI. Panes, menus and editing follow LazyVim conventions (space leader with which-key groups,
//! ctrl+h/j/k/l window moves, vim motions and text objects), plus sqlit's pane keys (e/q/r).

use crate::HistoryEntry;
use crate::db::{self, Canceller, Db, Kind, Table, ValueKind};
use crate::{snippet, theme};
use anyhow::Result;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::{execute, terminal};
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Cell, Clear, List, ListState, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState, Table as TableWidget, TableState, Wrap,
};
use ratatui::{DefaultTerminal, Frame};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{LazyLock, mpsc};
use std::time::{Duration, Instant};
use tui_textarea::{CursorMove, TextArea};
use unicode_width::UnicodeWidthStr;

#[derive(PartialEq, Clone, Copy)]
enum Pane {
    Explorer,
    Query,
    Results,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Mode {
    Normal,
    Insert,
    Visual,
    VisualLine,
}

#[derive(PartialEq, Clone, Copy)]
enum Op {
    Delete,
    Change,
    Yank,
    /// `ys`: wraps what the motion covers in the char typed next.
    Surround,
}

/// Multi-key sequences waiting for their next key.
#[derive(PartialEq, Clone, Copy)]
enum Pending {
    Leader,
    /// A which-key group under the leader, e.g. `space f`.
    Group(char),
    /// ctrl+w
    Window,
    G,
    Gc,
    Op(Op),
    /// Operator + `i`/`a` (around = true), waiting for the object char.
    Object(Op, bool),
    /// f/F/t/T waiting for the target char, optionally under an operator.
    Find(char, Option<Op>),
    Replace,
    /// `ys`/`S`: the editor's selection waits for the char to wrap it in.
    Surround,
    /// `ds` (false) or `cs` (true) waiting for the pair to remove.
    Unwrap(bool),
    /// `cs` + old pair, waiting for the new one.
    Rewrap(char),
    /// `,`: `f` starts a flash jump; any other key repeats the last f/t backwards, then acts.
    Comma,
    /// `>` (true) or `<` waiting for its repeat.
    Indent(bool),
    ResultsY,
    /// `yf`: copy all rows as a format.
    ResultsYF,
    ResultsG,
}

type Menu = (&'static str, &'static [(&'static str, &'static str)]);

/// `space x` and `ye`: every DuckDB file format, plus Markdown written as text.
/// `space k`: editor keys that are hard to remember, as (menu key, label, the keys it runs).
const KEYS_GROUP: [(&str, &str, &str); 9] = [
    ("w", "Surround word…  ysiw", "ysiw"),
    ("l", "Surround line…  yss", "yss"),
    ("d", "Delete surrounding…  ds", "ds"),
    ("c", "Change surrounding…  cs", "cs"),
    ("j", "Jump to a match…  ,f", ",f"),
    ("/", "Search…  / then n N", "/"),
    ("*", "Search word under cursor  *", "*"),
    ("g", "Comment line  gcc", "gcc"),
    ("h", "All editor keys", ""),
];

static KEYS_MENU: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| KEYS_GROUP.iter().map(|&(k, l, _)| (k, l)).collect());

static EXPORT_MENU: LazyLock<Vec<(&'static str, &'static str)>> =
    LazyLock::new(|| db::FORMATS.iter().map(|f| (&*f.key.to_string().leak(), f.label)).chain([("m", "Markdown")]).collect());

impl Pending {
    fn menu(self) -> Option<Menu> {
        Some(match self {
            Pending::Leader => (
                "Leader",
                &[
                    ("space", "Find object"),
                    ("e", "Explorer"),
                    ("/", "Search results"),
                    ("?", "Help"),
                    ("o", "Edit query in $EDITOR"),
                    ("f", "+find"),
                    ("c", "+code"),
                    ("d", "+database"),
                    ("s", "+search"),
                    ("w", "+windows"),
                    ("x", "+export"),
                    ("k", "+keys"),
                    ("u", "+ui"),
                    ("q", "+quit"),
                ],
            ),
            Pending::Group('f') => ("+find", &[("f", "Find object"), ("r", "Recent queries"), ("s", "Saved queries"), ("n", "New query"), ("c", "Connect…")]),
            Pending::Group('c') => (
                "+code",
                &[
                    ("f", "Format query"),
                    ("r", "Run query"),
                    ("s", "Run statement"),
                    ("t", "Run as transaction"),
                    ("d", "Translate dialect…"),
                    ("w", "Save query"),
                    ("W", "Save query as"),
                    ("x", "Cancel query"),
                ],
            ),
            Pending::Group('d') => {
                ("+database", &[("c", "Connect…"), ("n", "New connection"), ("x", "Disconnect"), ("r", "Refresh explorer"), ("i", "Import file…")])
            }
            Pending::Group('s') => ("+search", &[("h", "Help pages"), ("k", "Keymaps"), ("s", "Saved queries"), ("r", "Search results")]),
            Pending::Group('w') => (
                "+windows",
                &[
                    ("h", "Go left (explorer)"),
                    ("l", "Go right (query)"),
                    ("j", "Go down (results)"),
                    ("k", "Go up (query)"),
                    ("m", "Maximize"),
                    ("e", "Toggle explorer"),
                    ("d", "Close split"),
                ],
            ),
            Pending::Group('q') => ("+quit", &[("q", "Quit")]),
            Pending::Group('u') => ("+ui", &[("C", "Colorscheme…"), ("t", "Table layout (next)"), ("v", "Toggle vim mode"), ("k", "Keymaps…")]),
            Pending::Group('x') => ("+export", EXPORT_MENU.as_slice()),
            Pending::Group('k') => ("+keys", KEYS_MENU.as_slice()),
            Pending::Window => ("Window", &[("h", "Left"), ("j", "Down"), ("k", "Up"), ("l", "Right"), ("w", "Next"), ("o", "Maximize"), ("q", "Close split")]),
            Pending::G => ("g", &[("g", "First line"), ("c", "Comment…"), ("r", "Run query"), ("s", "Run statement at cursor")]),
            Pending::Gc => ("Comment", &[("c", "Toggle line comment")]),
            Pending::Comma => (",", &[("f", "Jump to a match (flash)"), ("other", "Repeat f/t backwards")]),
            Pending::Op(_) => (
                "Motion",
                &[
                    ("d/c/y", "Line"),
                    ("w b e", "Word"),
                    ("iw aw", "Inner/around word"),
                    ("i( i\" i'", "Inside pair"),
                    ("$ 0 ^", "Line end/start"),
                    ("f t F T", "To char"),
                    ("j k G", "Lines"),
                ],
            ),
            Pending::ResultsY => ("Copy", &[("c", "Cell"), ("y", "Row"), ("a", "All (TSV)"), ("f", "+copy as…"), ("e", "+export to file…")]),
            Pending::ResultsYF => ("Copy as", &[("c", "CSV"), ("j", "JSON"), ("m", "Markdown")]),
            Pending::ResultsG => ("Go to", &[("g", "First row")]),
            _ => return None,
        })
    }
}

enum Popup {
    /// Your key mappings and the built-in keys to map; `capture` waits for the new key of (context, keys).
    Keymaps {
        input: TextArea<'static>,
        sel: usize,
        capture: Option<(String, String)>,
    },
    /// Colorscheme picker; moving previews, esc goes back to `before`.
    Themes {
        sel: usize,
        before: usize,
    },
    /// New/edit connection form.
    ConnForm(Box<crate::connform::ConnForm>),
    Picker {
        input: TextArea<'static>,
        sel: usize,
    },
    /// Fuzzy finder over database objects (LazyVim's space space).
    Finder {
        input: TextArea<'static>,
        sel: usize,
    },
    /// Fuzzy column picker for the results grid (sqlit's `f`).
    Columns {
        input: TextArea<'static>,
        sel: usize,
    },
    /// Query history (library = false) or saved queries (library = true).
    Queries {
        library: bool,
        sel: usize,
        filter: String,
        filtering: bool,
    },
    SaveAs(TextArea<'static>),
    Search(TextArea<'static>),
    /// A y/n question; `y` does `action`.
    Confirm {
        message: String,
        action: ConfirmAction,
    },
    /// New table, or new columns for one: names and types, with type completion.
    TableForm(Box<TableForm>),
    /// Where `m` can send a table: other databases on this server, or other connections.
    MoveTo {
        schema: String,
        table: String,
        dests: Vec<(String, Dest)>,
        sel: usize,
    },
    /// A name or type for an explorer change; enter does `op` with it.
    ObjectPrompt {
        title: String,
        input: TextArea<'static>,
        op: PendingOp,
    },
    Command(TextArea<'static>),
    Value {
        column: String,
        value: String,
        /// JSON objects and arrays also show as a foldable tree.
        tree: Option<JsonTree>,
    },
    /// The dialect to translate the editor from (`space c d`); index into `SOURCE_DIALECTS`.
    Translate {
        sel: usize,
    },
    /// Rows that reference the cell under the cursor (`O`), one (label, SELECT) per table and key.
    Follow {
        title: String,
        choices: Vec<(String, String)>,
        sel: usize,
    },
    /// Index into `HELP_SECTIONS`, and how far its page is scrolled.
    Help {
        section: usize,
        scroll: u16,
    },
    /// Export path for the results, in the format with this menu key.
    Export {
        fmt_key: char,
        input: TextArea<'static>,
    },
    /// Name of the table the front of `App::import_queue` is imported as.
    ImportName(TextArea<'static>),
    /// Path of a data file to import (`space d i`).
    ImportPath(TextArea<'static>),
}

impl Popup {
    /// The text input, for popups that have one.
    fn input_mut(&mut self) -> Option<&mut TextArea<'static>> {
        match self {
            Popup::Picker { input, .. }
            | Popup::Finder { input, .. }
            | Popup::Columns { input, .. }
            | Popup::Export { input, .. }
            | Popup::ObjectPrompt { input, .. }
            | Popup::Keymaps { input, .. } => Some(input),
            Popup::SaveAs(input) | Popup::Search(input) | Popup::Command(input) | Popup::ImportName(input) | Popup::ImportPath(input) => Some(input),
            Popup::Queries { .. }
            | Popup::Confirm { .. }
            | Popup::Value { .. }
            | Popup::Help { .. }
            | Popup::Themes { .. }
            | Popup::TableForm(_)
            | Popup::ConnForm(_)
            | Popup::MoveTo { .. }
            | Popup::Follow { .. }
            | Popup::Translate { .. } => None,
        }
    }
}

/// One column row of the table form.
#[derive(Default)]
struct FormCol {
    name: String,
    ty: String,
    pk: bool,
    not_null: bool,
    default: String,
    /// `table` or `table(column)` this column points to.
    references: String,
}

/// Fields per column row: name, type, PK, not null, default, references.
const FORM_FIELDS: usize = 6;

/// The new-table / add-columns form. Fields in tab order: the table name (when creating), then the row fields.
struct TableForm {
    /// Some when adding columns to this existing table.
    adding: Option<(String, String)>,
    table: String,
    cols: Vec<FormCol>,
    at: usize,
    /// The highlighted type suggestion.
    sel: usize,
    types: &'static [&'static str],
    /// Tables a column can reference.
    tables: Vec<String>,
    error: Option<String>,
}

impl TableForm {
    fn new(adding: Option<(String, String)>, types: &'static [&'static str], tables: Vec<String>) -> TableForm {
        TableForm { adding, table: String::new(), cols: vec![FormCol::default()], at: 0, sel: 0, types, tables, error: None }
    }

    /// Index of the first column field.
    fn base(&self) -> usize {
        usize::from(self.adding.is_none())
    }

    fn last(&self) -> usize {
        self.base() + FORM_FIELDS * self.cols.len() - 1
    }

    /// (row, field) of the focused field; None on the table name.
    fn pos(&self) -> Option<(usize, usize)> {
        let i = self.at.checked_sub(self.base())?;
        Some((i / FORM_FIELDS, i % FORM_FIELDS))
    }

    /// The focused text field; None on a checkbox.
    fn field(&mut self) -> Option<&mut String> {
        match self.pos() {
            None => Some(&mut self.table),
            Some((r, 0)) => Some(&mut self.cols[r].name),
            Some((r, 1)) => Some(&mut self.cols[r].ty),
            Some((r, 4)) => Some(&mut self.cols[r].default),
            Some((r, 5)) => Some(&mut self.cols[r].references),
            Some(_) => None,
        }
    }

    /// Types (or, in References, tables) starting with what the focused field holds, an exact match first.
    fn suggestions(&self) -> Vec<&str> {
        let (typed, pool): (String, Vec<&str>) = match self.pos() {
            Some((r, 1)) => (self.cols[r].ty.to_lowercase(), self.types.to_vec()),
            Some((r, 5)) => (self.cols[r].references.to_lowercase(), self.tables.iter().map(String::as_str).collect()),
            _ => return vec![],
        };
        let mut out: Vec<&str> = pool.into_iter().filter(|t| t.to_lowercase().starts_with(&typed)).collect();
        out.sort_by_key(|t| t.to_lowercase() != typed);
        if out.len() == 1 && out[0].to_lowercase() == typed { vec![] } else { out }
    }

    fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let n = self.suggestions().len();
        self.error = None;
        match key.code {
            KeyCode::Down if n > 0 => self.sel = (self.sel + 1) % n,
            KeyCode::Char('n') if ctrl && n > 0 => self.sel = (self.sel + 1) % n,
            KeyCode::Up if n > 0 => self.sel = (self.sel + n - 1) % n,
            KeyCode::Char('p') if ctrl && n > 0 => self.sel = (self.sel + n - 1) % n,
            KeyCode::Down => self.at = (self.at + FORM_FIELDS).min(self.last()),
            KeyCode::Up if self.at >= self.base() + FORM_FIELDS => self.at -= FORM_FIELDS,
            KeyCode::Char('d') if ctrl => {
                if let Some((r, _)) = self.pos()
                    && self.cols.len() > 1
                {
                    self.cols.remove(r);
                    self.at = self.at.min(self.last());
                }
            }
            KeyCode::Tab => {
                if let Some(t) = self.suggestions().get(self.sel).map(|t| t.to_string())
                    && let Some(f) = self.field()
                    && !f.is_empty()
                {
                    *f = t;
                }
                self.at += 1;
                if self.at > self.last() {
                    self.cols.push(FormCol::default());
                }
                self.sel = 0;
            }
            KeyCode::BackTab => {
                self.at = self.at.saturating_sub(1);
                self.sel = 0;
            }
            // Space or x toggles the checkbox under the cursor.
            KeyCode::Char(' ' | 'x') if matches!(self.pos(), Some((_, 2 | 3))) => {
                let Some((r, f)) = self.pos() else { return };
                let c = &mut self.cols[r];
                if f == 2 { c.pk = !c.pk } else { c.not_null = !c.not_null }
            }
            KeyCode::Backspace => {
                self.field().map(String::pop);
                self.sel = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                if let Some(f) = self.field() {
                    f.push(c);
                }
                self.sel = 0;
            }
            _ => {}
        }
    }

    /// The SQL the form describes, or what's missing.
    fn sql(&self, db: &dyn Db) -> Result<String, String> {
        let q = |s: &str| db::quote_ident(db.quote(), s.trim());
        let cols: Vec<&FormCol> = self.cols.iter().filter(|c| !c.name.trim().is_empty() || !c.ty.trim().is_empty()).collect();
        if let Some(c) = cols.iter().find(|c| c.ty.trim().is_empty()) {
            return Err(format!("column {} needs a type", c.name.trim()));
        }
        if cols.iter().any(|c| c.name.trim().is_empty()) {
            return Err("every column needs a name".into());
        }
        if cols.is_empty() {
            return Err("add at least one column".into());
        }
        // A key column is NOT NULL anyway; saying so lets SQL Server key it.
        let def = |c: &FormCol| {
            let mut d = format!("{} {}", q(&c.name), c.ty.trim());
            if c.pk || c.not_null {
                d += " NOT NULL";
            }
            if !c.default.trim().is_empty() {
                d += &format!(" DEFAULT {}", c.default.trim());
            }
            d
        };
        let keys: Vec<&&FormCol> = cols.iter().filter(|c| c.pk).collect();
        // Table-level, since MySQL ignores REFERENCES written on the column.
        let fks: Vec<&&FormCol> = cols.iter().filter(|c| !c.references.trim().is_empty()).collect();
        if !fks.is_empty() && !db.has_foreign_keys() {
            return Err("this database has no foreign keys; clear References".into());
        }
        match &self.adding {
            Some((schema, table)) => {
                let mut out = cols
                    .iter()
                    .map(|c| db.ddl_sql(&db::Ddl::AddColumn { schema, table, definition: &def(c) }).map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>, _>>()?;
                if !keys.is_empty() {
                    let named: Vec<(String, String)> = keys.iter().map(|c| (c.name.trim().to_string(), c.ty.trim().to_string())).collect();
                    out.push(db.primary_key_sql(schema, table, &named).map_err(|e| e.to_string())?);
                }
                for c in &fks {
                    out.push(db.foreign_key_sql(schema, table, c.name.trim(), &c.references).map_err(|e| e.to_string())?);
                }
                Ok(out.join(";\n"))
            }
            None if self.table.trim().is_empty() => Err("the table needs a name".into()),
            None => {
                let mut body: Vec<String> = cols.iter().map(|c| format!("  {}", def(c))).collect();
                if !keys.is_empty() {
                    body.push(format!("  PRIMARY KEY ({})", keys.iter().map(|c| q(&c.name)).collect::<Vec<_>>().join(", ")));
                }
                body.extend(fks.iter().map(|c| format!("  FOREIGN KEY ({}) REFERENCES {}", q(&c.name), c.references.trim())));
                Ok(format!("CREATE TABLE {} (\n{}\n)", q(&self.table), body.join(",\n")))
            }
        }
    }
}

/// A row of the keymaps screen: a built-in key (with the keys to map to, `rhs`) or one of your mappings (`rhs` None).
struct KeyRow {
    ctx: String,
    keys: String,
    desc: String,
    rhs: Option<String>,
}

enum ConfirmAction {
    DeleteConnections(Vec<String>),
    /// Deletes a connection folder; what's in it moves up a level.
    DeleteFolder(String),
    RunSql(String),
    /// Copy schema.table to connection `conn`.
    CopyTo {
        schema: String,
        table: String,
        conn: usize,
    },
}

/// Marks a copy to another connection where a query's SQL would be, so it stays out of history.
const COPY_LABEL: &str = "-- sqlterm copy";

/// A destination in the `m` list.
#[derive(Clone)]
enum Dest {
    /// Another database on the same server: the table moves there.
    Database(String),
    /// Another saved connection: the table is copied there and the original stays.
    Conn(usize),
}

/// An explorer change waiting for the name or type the prompt asks for.
enum PendingOp {
    Rename {
        kind: Kind,
        schema: String,
        name: String,
    },
    RenameColumn {
        schema: String,
        table: String,
        column: String,
    },
    Copy {
        schema: String,
        name: String,
    },
    CreateDatabase,
    RenameDatabase {
        name: String,
    },
    ForeignKey {
        schema: String,
        table: String,
        column: String,
    },
    SetType {
        schema: String,
        table: String,
        column: String,
    },
    /// Puts these connections in the folder typed; empty is the top level.
    MoveToFolder(Vec<String>),
    RenameFolder(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Item {
    /// Index into `App::conn_folders()`.
    ConnFolder(usize),
    Conn(usize),
    /// The server's databases (SQL Server); enter on one switches to it.
    Databases,
    Database(usize),
    Folder(Kind),
    Obj(usize),
    Column(usize, usize),
}

/// The connection handed back by the query thread, with each statement's result and the first error.
type QueryDone = (Box<dyn Db>, Vec<(String, Table)>, Option<anyhow::Error>);

struct Conn {
    name: String,
    url: String,
    /// False for a target passed on the command line.
    saved: bool,
}

struct Node {
    kind: Kind,
    schema: String,
    name: String,
    /// (name, type) per column, while expanded.
    columns: Option<Vec<(String, String)>>,
    /// Primary-key columns, loaded with `columns`.
    pk: Vec<String>,
}

/// A query running on a worker thread. The connection travels with it and comes back on `rx`.
struct Running {
    rx: mpsc::Receiver<QueryDone>,
    cancel: Option<Canceller>,
    started: Instant,
    sql: String,
    conn: usize,
    /// Ran as one transaction (`gt`), so a failure rolled it all back.
    atomic: bool,
}

/// One executed statement's output; a script yields one per statement, shown as tabs.
struct ResultSet {
    sql: String,
    table: Table,
    /// (type label, kind) per column, computed once.
    kinds: Vec<(String, ValueKind)>,
    /// The query returned more rows than `Settings::max_rows`, which weren't read.
    more: bool,
    /// Column widths set with < >; None sizes the column from its content.
    widths: Vec<Option<usize>>,
    /// `=`: columns as wide as their content (up to 200), not capped at 40.
    fit: bool,
    /// Leading columns kept on screen while scrolling right (`|`).
    frozen: usize,
}

static NO_TABLE: Table = Table { headers: Vec::new(), rows: Vec::new(), types: Vec::new() };

struct Completion {
    items: Vec<String>,
    /// What accepting each item does, beside inserting it.
    kinds: Vec<CItem>,
    sel: usize,
    /// Chars before the cursor that the accepted item replaces.
    prefix: usize,
    /// Esc was pressed with the menu open (vim): hjkl / enter drive the menu from normal mode.
    nav: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum CItem {
    Word,
    /// A live template from `snippet::TEMPLATES`.
    Template(usize),
    /// A postfix template key, after `table.`.
    Postfix(&'static str),
}

/// A live template being filled in: its variables in Tab order, at absolute editor positions.
struct Snippet {
    stops: Vec<snippet::Stop>,
    cur: usize,
    end: (usize, usize),
    /// Length of the current variable's line when the cursor entered it, to measure what was typed.
    entry_len: usize,
}

/// A row in the history/library popup.
struct QItem {
    key: String,
    label: String,
    sql: String,
}

/// The other half of a `vs` split: its own query and results, swapped into `App` while it has focus.
#[derive(Default)]
struct Side {
    editor: TextArea<'static>,
    editor_top: (u16, u16),
    doc_name: Option<String>,
    replaced: Option<Vec<String>>,
    results: Vec<ResultSet>,
    res_tab: usize,
    res_rows: Vec<usize>,
    res_sel: usize,
    res_off: usize,
    res_col: usize,
    res_col_off: usize,
    error: Option<String>,
    sort: Option<(usize, bool)>,
}

struct App {
    /// `vs`: the inactive side, and whether the active one is the right half.
    split: Option<(Side, bool)>,
    conns: Vec<Conn>,
    active: Option<usize>,
    db: Option<Box<dyn Db>>,
    /// The connected database's identifier quote, kept while `db` is lent to a query thread.
    quote: char,
    /// The connected database's dialect for translating queries (`space c d`), kept like `quote`.
    sql_dialect: Option<&'static str>,
    /// Index into `SOURCE_DIALECTS` of the dialect last translated from.
    translate_from: usize,
    /// The editor's text right after formatting or translating replaced it, so one undo takes it back.
    replaced: Option<Vec<String>>,
    dialect: db::Dialect,
    snippet: Option<Snippet>,
    running: Option<Running>,
    settings: crate::Settings,
    keymap: crate::keymap::Keymap,
    /// Databases found in Docker and the clouds for the connection picker, filled in from a background thread.
    found: Vec<crate::discover::Found>,
    found_rx: Option<mpsc::Receiver<Vec<crate::discover::Found>>>,
    /// A connection being opened on a worker thread.
    connecting: Option<(usize, mpsc::Receiver<Connected>)>,
    job: Option<Job>,
    /// Result column sizing (decimal places, wanted widths) for the key it was measured with.
    res_sizing: Option<(ResSizingKey, Vec<usize>, Vec<usize>)>,
    /// Bumped whenever the active connection changes.
    generation: u64,
    expanded: bool,
    objects: Vec<Node>,
    open_folders: BTreeSet<Kind>,
    /// Connection folders the user closed; the rest show open.
    closed_conn_folders: BTreeSet<String>,
    /// Visual selection of connections in the explorer (`v`): the connection it started on.
    tree_visual: Option<usize>,
    /// The server's databases and the current one, where it has several.
    databases: (Vec<String>, String),
    databases_open: bool,
    /// (relation name, column names) for autocomplete, loaded on first use.
    all_columns: Option<Vec<(String, Vec<String>)>>,
    tree_sel: usize,
    tree_filter: String,
    tree_filtering: bool,
    editor: TextArea<'static>,
    editor_area: Rect,
    /// The editor's first visible (row, column), tracked like tui-textarea's own viewport, which isn't public.
    editor_top: (u16, u16),
    /// `,f`: what's typed so far; matches on screen get letter labels to jump to.
    flash: Option<String>,
    /// The line visual-line mode (V) started on; the selection always covers it whole.
    line_anchor: usize,
    mode: Mode,
    /// Name of the saved query loaded in the editor.
    doc_name: Option<String>,
    completion: Option<Completion>,
    /// When a plain `j` was last typed in insert mode, so a quick second `j` escapes.
    insert_j: Option<Instant>,
    /// Last f/F/t/T (kind, char), for `;` and `,`.
    last_find: Option<(char, char)>,
    /// One per executed statement, in order; empty means no result.
    results: Vec<ResultSet>,
    /// The visible entry of `results`.
    res_tab: usize,
    /// Indices into the current table's rows that pass the filter.
    res_rows: Vec<usize>,
    res_sel: usize,
    res_off: usize,
    res_col: usize,
    res_col_off: usize,
    res_height: usize,
    /// How the results grid looks (`t`).
    layout: TableLayout,
    /// The column widths last drawn, which < and > start from.
    res_widths: Vec<usize>,
    res_filter: String,
    res_filtering: bool,
    /// Last query error, shown in the results pane until the next run.
    error: Option<String>,
    /// Client-side sort: (column, ascending).
    sort: Option<(usize, bool)>,
    pane: Pane,
    pending: Option<Pending>,
    popup: Option<Popup>,
    show_explorer: bool,
    maximized: bool,
    history: crate::History,
    saved: crate::Saved,
    status: Result<String, String>,
    quit: bool,
    /// `space o` asks the event loop, which owns the terminal, to suspend into $EDITOR.
    edit_external: bool,
    /// Whether the kitty keyboard flags are pushed, so suspending can pop and re-push them.
    enhanced: bool,
    /// Dropped files still to name, front first.
    import_queue: VecDeque<String>,
    /// Named files: (path, table), imported together once the queue is empty.
    import_plan: Vec<(String, String)>,
    /// Height of the help page, for ctrl+d/ctrl+u.
    help_height: u16,
    /// The (kind, name, column) an explorer change targets, selected once it runs and the explorer reloads.
    reselect: Option<(Kind, String, Option<String>)>,
}

/// SQLTERM_TRACE=file logs each key and how long it took to handle and draw, in µs.
static TRACE: LazyLock<Option<std::fs::File>> = LazyLock::new(|| std::env::var("SQLTERM_TRACE").ok().and_then(|p| std::fs::File::create(p).ok()));
const JJ_TIMEOUT: Duration = Duration::from_millis(300);

/// One line of a help page.
enum HelpLine {
    /// A paragraph, wrapped to the page width.
    Text(&'static str),
    /// Keys and what they do.
    Key(&'static str, &'static str),
    Blank,
}

struct HelpSection {
    title: &'static str,
    lines: &'static [HelpLine],
}

use HelpLine as H;

/// The help pages. `?` opens the page for the focused pane, so keep Explorer, Query editor and Results at 2, 3 and 4.
const HELP_SECTIONS: &[HelpSection] = &[
    HelpSection {
        title: "Getting started",
        lines: &[
            H::Text(
                "sqlterm is a terminal SQL client for DuckDB, SQLite, PostgreSQL, MySQL, SQL Server and a dozen more. It also opens data files such as Parquet and CSV.",
            ),
            H::Blank,
            H::Text(
                "The screen has three panes. The explorer on the left lists your connections and the tables in the open database. The query editor is at the top right. Results are at the bottom right.",
            ),
            H::Blank,
            H::Text(
                "The query editor works like vim. It starts in normal mode, where keys move and edit. Press i to type (insert mode), and esc or jj to go back. v and V select text (visual mode). The badge at the bottom left shows the mode, or EXPLORER or RESULTS when another pane has focus.",
            ),
            H::Blank,
            H::Text(
                "Press space outside insert mode to open the leader menu. It lists every key that can follow. Entries with a + open a group. The bottom line always shows the main keys for the focused pane.",
            ),
            H::Blank,
            H::Text("Moving between panes"),
            H::Key("ctrl+h/j/k/l", "Go to the pane on the left, below, above or on the right. Not in insert mode."),
            H::Key("ctrl+w h/j/k/l", "The same, vim style. ctrl+w w goes to the next pane. ctrl+w o maximizes. ctrl+w q closes the focused side of a split."),
            H::Key("v s", "Split the query and results in two, side by side. ctrl+w h/l moves between them, ctrl+w q or space w d closes the focused one."),
            H::Key("e  q  r", "Go to the explorer, query editor or results. In the query editor only q works, since e and r are vim keys there."),
            H::Key("alt+e/q/r", "The same jumps from any mode, insert mode included."),
            H::Key("tab  shift+tab", "Go to the next or previous pane. Not in insert mode."),
            H::Key("space e", "Show or focus the explorer. Pressed in the explorer, it hides it."),
            H::Key("space w m", "Maximize the focused pane, or restore it."),
            H::Key(
                "space u C",
                "Pick a colorscheme. j/k preview, enter keeps it (it's remembered), esc goes back. :colorscheme name switches directly. terminal uses your terminal's colors.",
            ),
            H::Blank,
            H::Text("Quitting and help"),
            H::Key("ctrl+q", "Quit from anywhere."),
            H::Key(":q  space q q", "Quit."),
            H::Key(":colorscheme name", "Switch colorscheme. Without a name it opens the picker."),
            H::Key("ctrl+c", "Quit, from normal mode, the explorer or results. In insert mode it copies instead."),
            H::Key("?", "Open this help at the page for the focused pane."),
            H::Key("space ?  space s h", "Open this help at this page."),
            H::Key(":help  :h", "Open this help at this page."),
            H::Key("space s k", "Open this help at the leader menu page."),
            H::Blank,
            H::Text(
                "Inside this help: j/k scroll, ctrl+d/ctrl+u scroll half a page, g/G go to the top or bottom, h/l or tab change page, 1 to 8 jump to a page, q or esc close.",
            ),
        ],
    },
    HelpSection {
        title: "Connections",
        lines: &[
            H::Text("A connection is a name plus a URL or a file path. sqlterm saves it and lists it in the explorer."),
            H::Blank,
            H::Text("Create a connection"),
            H::Key("a  n", "In the explorer, add a new connection."),
            H::Key("space d n", "Add a new connection from anywhere."),
            H::Text(
                "A form opens: name, type (←→ to pick PostgreSQL, MySQL, SQL Server, DuckDB, SQLite, ...), then that type's fields (host, port, user, password, database, SSH jump host, options). Other (URL) takes any URL below. tab or ↑↓ move between fields; ctrl+t tests without saving; enter connects and saves only if that works. On failure the error shows and the field it points at turns red. e on a connection edits it in the same form.",
            ),
            H::Blank,
            H::Text("What you can type as the URL or path"),
            H::Key(
                "data.duckdb",
                "A DuckDB file. .ddb works too. A new file is created. sqlterm runs DuckDB 2.0: files it creates can't be opened by DuckDB 1.x tools, while 1.x files open fine. In 2.0 lambdas are written lambda x: x + 1; the old x -> x + 1 is off.",
            ),
            H::Key("duckdb:///abs/path.duckdb", "A DuckDB file as a URL. Use three slashes for an absolute path."),
            H::Key("duckdb://", "An in-memory DuckDB database. :memory: does the same."),
            H::Key("app.db", "A .db file is checked by its header and opens as DuckDB or SQLite. A new or empty .db file becomes a DuckDB database."),
            H::Key("app.sqlite", "A SQLite file. .sqlite3 works too. A new file becomes a SQLite database."),
            H::Key("sqlite:///path/app.db", "A SQLite file as a URL. sqlite:// alone is an in-memory SQLite database."),
            H::Key(
                "postgres://user:pass@host:5432/db",
                "PostgreSQL. postgresql:// works too. TLS is used when the server offers it; add ?sslmode=require to insist, or verify-ca / verify-full to check the certificate.",
            ),
            H::Key("cockroachdb://  redshift://  supabase://", "Postgres-compatible services, with the same URL shape as postgres://."),
            H::Key(
                "mysql://user:pass@host:3306/db",
                "MySQL. mariadb:// for MariaDB. TLS when offered; ?ssl-mode=required, verify_ca or verify_identity to insist.",
            ),
            H::Key("md:db  motherduck://db", "MotherDuck. The token comes from MOTHERDUCK_TOKEN or ?motherduck_token=."),
            H::Key("clickhouse://user:pass@host:8123/db", "ClickHouse over HTTP. clickhouses:// or ?secure=true for HTTPS."),
            H::Key("trino://user@host:8080/catalog/schema", "Trino. presto:// for Presto, trinos:// or ?ssl=true for HTTPS."),
            H::Key("libsql://db.turso.io?authToken=...", "Turso. libsql+http://host:8080 for a local sqld."),
            H::Key("d1://ACCOUNT_ID/DATABASE_ID?token=...", "Cloudflare D1, through the API. The token can also come from CLOUDFLARE_API_TOKEN."),
            H::Key(
                "fly+sqlite://APP/data/app.db",
                "A SQLite file on a Fly.io machine, live, over fly ssh (the fly CLI must be logged in). Read-only by default: writes are refused. Add ?mode=rw for full access; writes then go to the live database. Esc ends the session; enter on the connection starts a new one.",
            ),
            H::Key("surrealdb://user:pass@host:8000/ns/db", "SurrealDB. Queries are SurrealQL."),
            H::Key("databricks://token:TOKEN@host/WAREHOUSE_ID", "Databricks SQL warehouse. Add ?catalog= and &schema=."),
            H::Key("bigquery://PROJECT/DATASET?location=US", "BigQuery, signed in through gcloud auth login (or ?token=)."),
            H::Key("snowflake://ACCOUNT/DB/SCHEMA?warehouse=WH&token=...", "Snowflake, with a programmatic access token."),
            H::Key(
                "...?ssh=user@jumphost:22",
                "Tunnel any network URL through SSH. Add ssh_password=, or ssh_key=~/.ssh/key (and ssh_key_passphrase=); otherwise the SSH agent and ~/.ssh keys are tried. In sqlserver:// strings write ;ssh=...; instead.",
            ),
            H::Key("passwords", "Saved passwords and tokens go to the OS keyring (Keychain on macOS); connections.json keeps <keyring> in their place."),
            H::Key(
                "...?password_command=op read op://vault/db/password",
                "Get the password from a command instead, such as 1Password's op or pass, each time you connect. The URL needs a user. Write & in the command as %26; in sqlserver:// strings write ;password_command=...; and leave out ;.",
            ),
            H::Key("localhost:5432/postgres", "host:port/db without a scheme is PostgreSQL too. The user defaults to your OS user."),
            H::Key("sqlserver://host:1433;user=sa;password=...;databaseName=master;trustServerCertificate=true", "SQL Server. mssql:// works too."),
            H::Key(
                "~/.duckdbrc",
                "Every DuckDB connection runs this file first, like the duckdb CLI, so its LOADs, macros and SETs apply. Dot-commands such as .mode are skipped. A failing line shows at the bottom but doesn't stop the connection.",
            ),
            H::Key(
                "sales.parquet",
                "A data file opens as an in-memory DuckDB database with one view, named after the file. .csv, .tsv, .json, .ndjson and .jsonl work too, also with .gz at the end. The path can be a URL such as https://, s3://, gs:// or hf://, which DuckDB reads itself.",
            ),
            H::Blank,
            H::Text("Use connections in the explorer"),
            H::Key("enter  l", "Connect to the connection under the cursor. On the open connection, fold or unfold it."),
            H::Key(
                "space d c  space f c",
                "Pick a connection by name and connect. The picker also lists databases it finds (below). You can also type a new URL, file path or address and pick the green Connect to row: sqlterm opens it and saves it as a connection.",
            ),
            H::Key("e  r", "Edit the connection. It asks for the name, then the URL, both filled in."),
            H::Key("D", "Duplicate the connection under a new name."),
            H::Key("m", "Move the connection to a folder. Type a path such as work or work/prod (a / nests folders); leave it empty for the top level."),
            H::Key("v", "Select several connections: j/k extend the selection, then d deletes them all or m moves them all to a folder. esc cancels."),
            H::Key("d  delete", "Delete the connection. It asks y/n first."),
            H::Key("x  space d x", "Disconnect."),
            H::Blank,
            H::Text("Connection folders"),
            H::Key("l  h  enter", "On a folder: open or close it. h on a connection in a folder goes to the folder."),
            H::Key("M  r", "Rename the folder. Its subfolders and connections move with it."),
            H::Key("d", "Delete the folder. Its connections and subfolders move up a level; no connection is deleted."),
            H::Text("Folders are saved in settings.json."),
            H::Blank,
            H::Text("Databases the picker finds"),
            H::Key(
                "docker",
                "Running containers of Postgres, MySQL, MariaDB, SQL Server, CockroachDB, ClickHouse, Trino, libsql and SurrealDB, on the port they publish. The user and password come from the container's environment (POSTGRES_PASSWORD, MYSQL_ROOT_PASSWORD, MSSQL_SA_PASSWORD...). Pick one to connect; it's saved as a connection.",
            ),
            H::Key(
                "azure  aws  gcp",
                "Cloud databases the az, aws and gcloud CLIs can see, when they're installed and signed in: Azure SQL and flexible servers, AWS RDS and Redshift (default region), GCP Cloud SQL. They show up after a few seconds. Picking one puts its URL in the input without a password: add it, then pick Connect to.",
            ),
            H::Text("Saved connections and containers you already saved aren't listed twice."),
            H::Blank,
            H::Text("SSH tunnels"),
            H::Text(
                "Add ssh=user@jumphost[:port] to any network URL to reach the database through that host. In sqlserver:// strings write ;ssh=...; like the other settings. The host and port in the URL are the database as the jump host sees it.",
            ),
            H::Key("ssh_password=...", "Log in with a password."),
            H::Key("ssh_key=~/.ssh/key", "Log in with a key file. Add ssh_key_passphrase= if it's encrypted."),
            H::Key("neither", "Try the SSH agent, then ~/.ssh/id_ed25519, id_ecdsa and id_rsa."),
            H::Text(
                "The jump host's key is checked against ~/.ssh/known_hosts. An unknown host connects with a warning; a changed key is refused. postgres:// with sslmode=verify-full can't work through a tunnel, since the certificate is checked against 127.0.0.1; use require or verify-ca.",
            ),
            H::Blank,
            H::Text("From the shell"),
            H::Key("sqlterm", "Start with your saved connections."),
            H::Key("sqlterm <name|url|file>", "Start connected to a saved connection, a URL or a file. A URL or file given here is not saved."),
            H::Key("sqlterm add <name> <url>", "Save a connection without opening it."),
            H::Key("sqlterm rm <name>", "Delete a saved connection."),
            H::Key("sqlterm list", "Print the saved connections."),
            H::Key("sqlterm <target> -e \"SQL\"", "Run SQL, print the result as a table, and exit."),
            H::Key("sqlterm <target> -f file.sql", "Run a SQL file and print the last statement's result."),
            H::Key("--format csv|json|markdown", "With -e or -f: print CSV, a JSON array or a Markdown table instead of the table."),
            H::Blank,
            H::Text(
                "Connections are saved in connections.json in the sqlterm config folder. On macOS that is ~/Library/Application Support/sqlterm/. On Linux it is ~/.config/sqlterm/. Passwords and tokens in URLs go to the OS keyring (Keychain on macOS, Credential Manager on Windows, Secret Service on Linux) and the file keeps <keyring> in their place. Without a keyring they stay in the file, which only your user can read.",
            ),
        ],
    },
    HelpSection {
        title: "Explorer",
        lines: &[
            H::Text(
                "The explorer lists your connections. The open connection unfolds into folders by object kind: Tables, Views, Functions, Procedures, Indexes, Triggers and Sequences. Tables and Views start open. On SQL Server a Databases folder comes first: it shows the current database, and enter on another switches to it (USE). Running USE in the editor updates the explorer too.",
            ),
            H::Blank,
            H::Key("j  k  ↓  ↑", "Move down or up."),
            H::Key("g  G", "Go to the first or last row. Home and End work too."),
            H::Key("enter", "On a table or view, select its first 100 rows. On a folder, open or close it. On a connection, connect."),
            H::Key("l  →", "Open a folder or connection. On a table or view, show its columns. Press again to hide them."),
            H::Key("h  ←  backspace", "Hide the columns, close the folder, or go to the parent."),
            H::Key("s  P", "Select the first 100 rows of the table or view. The SQL goes into the editor and runs."),
            H::Key("S", "Summarize the table: per column statistics (DuckDB)."),
            H::Key("/", "Filter objects by name. Enter keeps the filter, esc clears it."),
            H::Key("esc", "Clear the filter."),
            H::Key("R  f", "Refresh the object list."),
            H::Key("z", "Collapse everything."),
            H::Key("space space", "Find an object by fuzzy name and jump to it."),
            H::Blank,
            H::Text("On a table, view or other object"),
            H::Key("r", "Rename it. Type the new name and press enter. Tables and views only; SQLite can't rename views."),
            H::Key("d  delete", "Drop it. A window shows the exact SQL first: y runs it, any other key cancels."),
            H::Key("c", "Copy a table, structure and data, to a new table. The name starts as name_copy."),
            H::Key(
                "m",
                "Move or copy the table: pick from a list. \"move to database ...\" moves it to another database on the same server and shows the SQL first: SQL Server copies it in one transaction (columns, types, identity and the primary key; defaults, other indexes, foreign keys and triggers stay behind) and drops the original, and if anything fails nothing changes; MySQL and MariaDB move it whole with RENAME TABLE. \"copy to ...\" copies it to another saved connection, even another kind of database: the table is made there with the nearest types and the primary key, every row is copied and counted, and the original stays. Binary columns can't be copied yet.",
            ),
            H::Key("a", "Add columns to the table in the table form (below): name, type, PK, Not null, default, References."),
            H::Key("i", "Write an INSERT for the table into the editor, with every column."),
            H::Key("y", "Copy the name to the clipboard."),
            H::Key("Y", "Copy the schema-qualified name, quoted."),
            H::Key("K", "Show the CREATE statement (DuckDB and SQLite, and Postgres views)."),
            H::Key(
                "a on Tables",
                "On the Tables folder, create a table in the table form. Tables shows even when the database is empty, so the first table can be made here.",
            ),
            H::Text("After a change runs, the explorer reloads and the cursor stays on the changed object."),
            H::Blank,
            H::Text("On a database (SQL Server's Databases folder)"),
            H::Key("enter", "Switch to it."),
            H::Key("a", "Switch to it and open the new-table form. On the Databases folder, create a database."),
            H::Key("r", "Rename it."),
            H::Key("d  delete", "Drop it. It shows the SQL and asks y/n first; dropping the current database switches to master first."),
            H::Blank,
            H::Text(
                "In the table form each row has a name, type, PK and Not null checkboxes, a default (a SQL value such as 0 or 'none'), and References: the table, or table(column), it points to as a foreign key. Tab goes to the next field and takes the highlighted type or table; tab past the last row adds a row. Space toggles a checkbox. ↑ ↓ (or ctrl+n ctrl+p) pick a suggestion, ctrl+d removes the row, enter shows the SQL to run, esc cancels.",
            ),
            H::Blank,
            H::Text("On a column of a table"),
            H::Key("r", "Rename the column."),
            H::Key("t", "Change the column's type. The prompt starts with the current type. SQLite can't do this, and DuckDB can't for a key column."),
            H::Key("p", "Make the column the primary key. It shows the SQL and asks y/n first. Key columns show pk."),
            H::Key("F", "Add a foreign key: type the table, or table(column), it references."),
            H::Key("d  delete", "Drop the column. It shows the SQL and asks y/n first."),
            H::Key("a", "Add another column to the table."),
            H::Key("y  Y", "Copy the column name, or \"table\".\"column\"."),
            H::Blank,
            H::Text(
                "Keys differ per database. DuckDB, SQLite and Turso set foreign keys (and SQLite and Turso primary keys) only when the table is created, so use the form for them. ClickHouse has no foreign keys, and its primary key is the sort order: it doesn't reject duplicates. Trino and SurrealDB have no keys; SurrealDB tables are made with DEFINE TABLE in the editor.",
            ),
            H::Blank,
            H::Text("Esc or an empty name cancels a prompt. Changes need the connection idle, so not while a query runs."),
            H::Blank,
            H::Text("On a connection row"),
            H::Key("a  n", "Add a new connection."),
            H::Key("e  r", "Edit the connection."),
            H::Key("D", "Duplicate it."),
            H::Key("d", "Delete it."),
            H::Key("x", "Disconnect."),
            H::Text("On folder rows, e and r go to the explorer and results like everywhere else. On object and column rows, r renames."),
        ],
    },
    HelpSection {
        title: "Query editor",
        lines: &[
            H::Text("Type SQL here. Several statements separated by ; can run together."),
            H::Text(
                "The editor works like vim. If you'd rather it always typed, turn vim mode off with space u v: then esc and jj don't change mode, ctrl+enter or F5 runs, and alt+e or alt+r leaves the editor. The vim keys below apply only while vim mode is on.",
            ),
            H::Blank,
            H::Text("Run"),
            H::Key("enter", "Run the whole editor (normal mode)."),
            H::Key("ctrl+enter  alt+enter  F5", "Run the whole editor, from any mode."),
            H::Key(
                "gt  space c t",
                "Run the editor (gt in visual mode: the selection) as one transaction. If a statement fails, everything before it is rolled back. DuckDB, SQLite, PostgreSQL, MySQL, MariaDB and SQL Server. MySQL commits DDL such as CREATE TABLE immediately, so that part can't be rolled back there.",
            ),
            H::Key("gs  space c s", "Run only the statement under the cursor."),
            H::Key("gr  space c r", "Run the whole editor. In visual mode gr runs the selection."),
            H::Key("enter in visual", "Run the selected text."),
            H::Key("esc  space c x", "Cancel the running query. esc works outside insert mode."),
            H::Text("A script with several statements gets one result tab per statement."),
            H::Blank,
            H::Text("Format"),
            H::Key(
                "space c d",
                "Translate the query from another SQL dialect into this connection's: pick the dialect it's written in (PostgreSQL, MySQL, SQL Server, SQLite, DuckDB, Oracle, ClickHouse, Trino, Snowflake, BigQuery and more). TOP becomes LIMIT, ISNULL becomes COALESCE, and so on. The translation (by polyglot-sql) is good but not perfect, so read it before running; u undoes it.",
            ),
            H::Key("cmd+enter  space c f", "Format the query. cmd+enter needs a terminal with the kitty keyboard protocol."),
            H::Blank,
            H::Text("Enter insert mode"),
            H::Key("i  a", "Insert before or after the cursor."),
            H::Key("I  A", "Insert at the start of the line (first non-blank) or at its end."),
            H::Key("o  O", "Open a new line below or above."),
            H::Key("s", "Delete the character and insert."),
            H::Key("C", "Delete to the end of the line and insert."),
            H::Key("esc  jj", "Back to normal mode. Type jj quickly, within 0.3 seconds."),
            H::Key("v  V", "Visual mode, by character or by line."),
            H::Blank,
            H::Text("Move (normal and visual mode)"),
            H::Key("h  j  k  l", "Left, down, up, right. Arrow keys work too."),
            H::Key("w  b  e", "Next word, previous word, end of word. W B E do the same."),
            H::Key("0  ^  $", "Start of line, first non-blank, end of line. Home and End work too."),
            H::Key("gg  G", "First or last line."),
            H::Key("{  }", "Previous or next paragraph."),
            H::Key("f  t <char>", "Jump to the next <char> on the line (f) or just before it (t)."),
            H::Key("F  T <char>", "The same, backwards."),
            H::Key(";  ,", "Repeat the last f/t/F/T, forwards or backwards. , acts when you press the next key."),
            H::Key(",f", "Jump: type a few letters, every match on screen gets a letter label, press one to go there. Enter takes the nearest, esc cancels."),
            H::Blank,
            H::Text("Edit (normal mode)"),
            H::Key("x  X", "Delete the character under or before the cursor."),
            H::Key("D", "Delete to the end of the line."),
            H::Key("r <char>", "Replace one character."),
            H::Key("~", "Switch the case of one character."),
            H::Key("J", "Join the next line onto this one."),
            H::Key("p  P", "Paste after or before the cursor."),
            H::Key("u  ctrl+z", "Undo."),
            H::Key("ctrl+r  ctrl+y", "Redo."),
            H::Key(">>  <<", "Indent or unindent the line by two spaces."),
            H::Key("gcc", "Comment or uncomment the line with --."),
            H::Blank,
            H::Text(
                "Operators: d deletes, c changes (deletes, then insert mode), y copies to the clipboard. Follow one with a motion or a text object. Text objects only look at the current line.",
            ),
            H::Key("dd  cc  yy", "The whole line."),
            H::Key("dw  cw  de  d$", "Up to a motion: w b e W B E 0 ^ $ h l { }."),
            H::Key("dj  dk  dG", "This line and the next, this line and the previous, or to the end."),
            H::Key("dt,  cf;  dF(", "Up to, or up to and including, a character."),
            H::Key("diw  daw", "The word, or the word with the spaces after it. iW and aW too."),
            H::Key("di(  da(", "Inside or around ( ). ib, i[ and i{ (or iB) work too."),
            H::Key("di\"  di'  di`", "Inside or around quotes."),
            H::Key("ysiw)  yss\"", "Surround a motion or text object (yss: the line) with a pair: ( [ { < or any char."),
            H::Key("ds(  cs'\"", "Delete or change the surrounding pair."),
            H::Blank,
            H::Text("Visual mode"),
            H::Key("y", "Copy the selection."),
            H::Key("d  x", "Delete the selection."),
            H::Key("c", "Change the selection."),
            H::Key(">  <", "Indent or unindent the selected lines."),
            H::Key("gc", "Comment or uncomment the selected lines."),
            H::Key("S <char>", "Surround the selection with a pair."),
            H::Key("enter", "Run the selection."),
            H::Key("esc  ctrl+c", "Leave visual mode. v and V switch between character and line selection, or leave."),
            H::Blank,
            H::Text("Autocomplete (insert mode)"),
            H::Text("After two letters, a list of tables, columns, functions and SQL keywords opens. After table. it lists that table's columns."),
            H::Key("tab", "Accept the highlighted item."),
            H::Key("ctrl+j/k  ↓  ↑", "Choose an item. ctrl+n/p work too."),
            H::Key("esc", "Close the list."),
            H::Key("ctrl+a", "Select all."),
            H::Key("ctrl+c  ctrl+v", "Copy the selection, or paste, with the system clipboard."),
            H::Blank,
            H::Text("Live templates (DataGrip's): type the abbreviation, then tab. They also show in the autocomplete list."),
            H::Key("sel", "select * from table;  the cursor goes to the table, with your tables listed."),
            H::Key("selw  selc", "select * / select count(*) from table alias where alias. ; the alias is typed once, used twice."),
            H::Key("lim  top", "select the first 100 rows (top on SQL Server, limit elsewhere)."),
            H::Key("ins  upd  del", "insert (the table's columns are filled in), update, delete."),
            H::Key("tab  view  col", "create table, create view, a column definition."),
            H::Key("joinab", "select * from a join b on ..."),
            H::Key("tab  enter", "While filling one in: take this field and go to the next; past the last, the cursor goes to the end."),
            H::Key("shift+tab", "Back to the previous field. Esc stops filling in."),
            H::Text("A field's default (100, new_table, int) is selected, so typing replaces it."),
            H::Key("t.from", "Postfix, then tab: select | from t. t.cfrom lists every column, t.afrom every column with an alias."),
            H::Blank,
            H::Text("Search"),
            H::Key("/", "Search the editor. The pattern is a regular expression."),
            H::Key("n  N", "Next or previous match."),
            H::Key("*", "Search for the word under the cursor."),
            H::Blank,
            H::Text("History and saved queries (kept per connection)"),
            H::Key("backspace  space f r", "Query history. Every query that ran without an error, starred ones first, then newest first."),
            H::Text("In the history list: enter loads the query, / filters, * stars it, d deletes it, j/k move, q or esc closes."),
            H::Key("ctrl+s  space c w  :w", "Save the query. The first time it asks for a name."),
            H::Key("space c W", "Save under a new name."),
            H::Key("space f s  space s s", "Saved queries. enter loads, / filters, d deletes."),
            H::Key("space f n", "Start a new empty query."),
            H::Key("space o", "Edit the query in $VISUAL, $EDITOR or nvim. Save and quit there to bring it back."),
        ],
    },
    HelpSection {
        title: "Results",
        lines: &[
            H::Text("Results show as a grid. Each column shows its name and, below it, its type. Numbers are right-aligned."),
            H::Blank,
            H::Text("Move"),
            H::Key("h  j  k  l", "Move between cells. Arrow keys work too."),
            H::Key("w  b", "Next or previous column."),
            H::Key("0  ^  $", "First or last column."),
            H::Key("gg  G", "First or last row. Home and End work too."),
            H::Key("ctrl+d  ctrl+u", "Half a page down or up."),
            H::Key("ctrl+f  ctrl+b", "A page down or up. PageDown and PageUp work too."),
            H::Key("f  F", "Jump to a column by fuzzy name."),
            H::Blank,
            H::Text("Result tabs, when a script ran several statements"),
            H::Key("H  L  [  ]", "Previous or next result tab."),
            H::Key("tab  shift+tab", "Next or previous result tab. With one result, they change pane."),
            H::Blank,
            H::Text("Look at the data"),
            H::Key("/  space /", "Filter rows. A row stays if any cell contains the text. Enter keeps the filter, esc clears it."),
            H::Key("s", "Sort by the current column. Press again to reverse."),
            H::Key("S", "Remove the sort."),
            H::Key(
                "t",
                "Switch the table layout, in turn: clean (the default: no lines between columns, the type as a short mark after each name such as # ## #.# s ts t/f {j}), boxed (lines between columns, full types under the names), grid (also lines between rows), minimal (like psql), compact (names only, no padding: the most data on screen) and record (one row at a time, a field per line; h/l change the row, j/k the field). It's remembered in settings.json.",
            ),
            H::Key(
                "#",
                "Number formatting on or off: thousands separators and decimals lined up on the point. Copying and exporting always use the plain values.",
            ),
            H::Key("<  >", "Make the current column narrower or wider."),
            H::Key("=", "Fit every column to its content (up to 200 wide) instead of at most 40; = again goes back."),
            H::Key(
                "|",
                "Freeze the columns up to the cursor, so they stay on the left while you scroll right. A thick line marks the edge. | on the last frozen column unfreezes.",
            ),
            H::Key(
                "reading the grid",
                "∅ is NULL (the text NULL shows as text). ✓ and ✗ mark booleans, …⏎ a value with more lines (enter shows it all), ◂ and ▸ columns scrolled out of view, ▴ and ▾ the sorted column. The cursor's column is tinted too. The bottom line shows the row, the column and its type, and the sort.",
            ),
            H::Key(
                "v  V  enter",
                "View the whole cell. There, y copies it and q or esc closes. JSON objects and arrays show as a tree: j/k move, l or enter opens a node, h closes it (or goes to the parent), z folds everything, Z unfolds everything, t switches between the tree and the text.",
            ),
            H::Key("x", "Clear the error first, then the results."),
            H::Blank,
            H::Text("Copy and export"),
            H::Key("yc", "Copy the cell."),
            H::Key("yy", "Copy the row, tab separated."),
            H::Key("ya", "Copy the visible rows with the headers, tab separated."),
            H::Key("yf c  yf j  yf m", "Copy the visible rows as CSV, JSON or Markdown."),
            H::Key("ye  space x", "Export to a file. See Import and export."),
            H::Blank,
            H::Text("Edit data"),
            H::Text(
                "These keys write SQL into the editor for you to check. Nothing changes until you run it. sqlterm takes the table from the FROM of the query. It matches the row on the primary key when the result has it, else on every column.",
            ),
            H::Key("u", "UPDATE the current cell. Primary key columns can't be edited this way."),
            H::Key("d", "DELETE the current row."),
            H::Key("i", "INSERT a new row with the same columns."),
            H::Key(
                "o",
                "Follow the foreign key under the cursor: select the row it points to. Works when the rows come from one table (SELECT ... FROM table). A key over several columns uses each of them from this row.",
            ),
            H::Key("O", "The reverse: select the rows whose foreign keys point at this cell. If several tables or keys do, pick one from a list."),
            H::Blank,
            H::Text("Cell colours by type"),
            H::Key("integers", "Blue."),
            H::Key("floats", "Light blue."),
            H::Key("decimals, amounts", "Green."),
            H::Key("negative numbers", "Red."),
            H::Key("booleans", "Green for true, red for false."),
            H::Key("dates, times", "Gold."),
            H::Key("intervals", "Orange."),
            H::Key("uuids", "Purple."),
            H::Key("json, lists", "Pale green."),
            H::Key("binary", "Dark grey."),
            H::Key("NULL", "∅ in dark grey, so a NULL is never mistaken for the text NULL."),
            H::Key("text", "Default colour."),
        ],
    },
    HelpSection {
        title: "Import and export",
        lines: &[
            H::Text("Import"),
            H::Text("Importing needs a DuckDB connection. Each file becomes a new table."),
            H::Text(
                "Drop one or more files onto the sqlterm window. Terminals like Warp type the dropped path instead of pasting it, and sqlterm reads that too. sqlterm asks for a table name for each file, suggested from the file name. Press enter to accept each one. esc cancels the whole import. Dropped paths that aren't data files are skipped.",
            ),
            H::Key("space d i", "Type or paste the path of a file to import. Several paths separated by spaces work too."),
            H::Text("Formats: CSV, TSV, Parquet, JSON, NDJSON (.ndjson or .jsonl) and Excel (.xlsx), also with .gz at the end. Files must be on this machine."),
            H::Text("To query a data file without importing it, open it as a connection. See Connections."),
            H::Blank,
            H::Text("Export"),
            H::Key("space x  ye", "Export the results, then press the format key."),
            H::Text("Formats: c CSV, t TSV, p Parquet, j JSON array, n NDJSON, x Excel, m Markdown."),
            H::Text(
                "sqlterm then asks for a path, filled in with the table name and the time, like orders-20261116-142501.parquet. A relative path is written in the folder you started sqlterm from.",
            ),
            H::Text(
                "Export writes the rows you see, after the filter and the sort, with every column. Numbers, dates and booleans keep their type when every value in the column fits it.",
            ),
        ],
    },
    HelpSection {
        title: "Leader menu",
        lines: &[
            H::Text("Press space outside insert mode. A menu shows the keys that can follow. esc closes it."),
            H::Blank,
            H::Key("space space", "Find an object by fuzzy name."),
            H::Key("space e", "Show or focus the explorer. In the explorer, hide it."),
            H::Key("space /", "Filter the result rows."),
            H::Key("space ?", "Open this help."),
            H::Key("space o", "Edit the query in $VISUAL, $EDITOR or nvim."),
            H::Blank,
            H::Text("+find"),
            H::Key("space f f", "Find object."),
            H::Key("space f r", "Recent queries (history)."),
            H::Key("space f s", "Saved queries."),
            H::Key("space f n", "New empty query."),
            H::Key("space f c", "Connect: pick a connection by name."),
            H::Blank,
            H::Text("+code"),
            H::Key("space c f", "Format the query."),
            H::Key("space c r", "Run the query."),
            H::Key("space c s", "Run the statement under the cursor."),
            H::Key("space c t", "Run the query as one transaction."),
            H::Key("space c d", "Translate the query from another SQL dialect into this connection's."),
            H::Key("space c w", "Save the query."),
            H::Key("space c W", "Save the query under a new name."),
            H::Key("space c x", "Cancel the running query."),
            H::Blank,
            H::Text("+database"),
            H::Key("space d c", "Connect: pick a connection by name."),
            H::Key("space d n", "New connection."),
            H::Key("space d x", "Disconnect."),
            H::Key("space d r", "Refresh the explorer."),
            H::Key("space d i", "Import a data file (DuckDB only)."),
            H::Blank,
            H::Text("+search"),
            H::Key("space s h", "Help pages, from the first page."),
            H::Key("space s k", "Keymaps: this page."),
            H::Key("space s s", "Saved queries."),
            H::Key("space s r", "Filter the result rows."),
            H::Blank,
            H::Text("+windows"),
            H::Key("space w h", "Go to the explorer."),
            H::Key("space w l", "Go from the explorer to the query editor."),
            H::Key("space w j", "Go from the query editor to the results."),
            H::Key("space w k", "Go from the results to the query editor."),
            H::Key("space w m", "Maximize the pane, or restore it."),
            H::Key("space w e", "Show or hide the explorer."),
            H::Key("space w d", "Close the focused side of a split (vs in the editor splits query and results side by side)."),
            H::Blank,
            H::Text("+export (results to a file)"),
            H::Key("space x c", "CSV."),
            H::Key("space x t", "TSV."),
            H::Key("space x p", "Parquet."),
            H::Key("space x j", "JSON array."),
            H::Key("space x n", "NDJSON, one JSON object per line."),
            H::Key("space x x", "Excel."),
            H::Key("space x m", "Markdown table."),
            H::Blank,
            H::Text("+keys: editor shortcuts, for when you don't remember them. Each runs in the query editor."),
            H::Key("space k w", "Surround the word under the cursor, then press the pair: ' \" ( [ {. Same as ysiw."),
            H::Key("space k l", "Surround the line. Same as yss."),
            H::Key("space k d", "Delete the pair around the cursor, then press which: ' \" (. Same as ds."),
            H::Key("space k c", "Change the pair around the cursor: press the old one, then the new one. Same as cs."),
            H::Key("space k j", "Jump: type a few letters, then the label on the match you want. Same as ,f."),
            H::Key("space k /", "Search the editor; n and N go to the next and previous match."),
            H::Key("space k *", "Search for the word under the cursor."),
            H::Key("space k g", "Comment or uncomment the line. Same as gcc."),
            H::Key("space k h", "Open the query editor help page with every editor key."),
            H::Blank,
            H::Text("+ui"),
            H::Key("space u C", "Pick a colorscheme, with a live preview."),
            H::Key("space u t", "Switch the results table to the next layout: clean, boxed, grid, minimal, compact, record."),
            H::Key("space u v", "Turn vim mode in the query editor off (it always types, like a plain text box) or back on."),
            H::Key("space u k", "Keymaps: your mappings and every key you can map. Pick a key, press the new key you want for it."),
            H::Blank,
            H::Text("+quit"),
            H::Key("space q q", "Quit."),
        ],
    },
    HelpSection {
        title: "Customize",
        lines: &[
            H::Text("Colorscheme"),
            H::Key("space u C", "Pick a colorscheme. j/k preview it live, enter keeps it, esc goes back to the one you had."),
            H::Key(":colorscheme name", "Switch directly, e.g. :colorscheme tokyo-night. :colo works too."),
            H::Text(
                "terminal (the default) uses your terminal's own colors. The other 39 paint their own background: dark ones such as tokyo-night (also -storm and -moon), catppuccin (mocha, macchiato, frappe), rose-pine, kanagawa, nightfox, one-dark, github-dark, gruvbox, everforest, nord, dracula, ayu, flexoki and cyberdream, then light ones such as catppuccin-latte, tokyo-night-day, github-light and one-light. The picker lists them all. The choice is saved in settings.json.",
            ),
            H::Blank,
            H::Text("Vim mode"),
            H::Key(
                "space u v",
                "Turn vim mode in the query editor off or on. Off, the editor always types like a plain text box and the badge says EDIT. Saved in settings.json.",
            ),
            H::Text("With vim mode off, space types a space in the editor, so press alt+e first to reach the leader menu."),
            H::Blank,
            H::Text("Keymaps"),
            H::Key(
                "space u k",
                "Your mappings and every built-in key you can map. Type to filter, enter on a key, then press the new key you want for it. ctrl+x removes one of yours.",
            ),
            H::Text(
                "A mapping works like vim's noremap: the new key does what the built-in keys it stands for do, and the old key keeps working. Mappings are saved in keymaps.json, which you can also edit:",
            ),
            H::Text("  {\"normal\": {\"H\": \"^\", \"L\": \"$\"}, \"global\": {\"<C-p>\": \"<leader>dc\"}}"),
            H::Key(
                "contexts",
                "global, explorer, results, and the editor's normal, insert and visual modes. A mapping for the current pane or mode wins over a global one; global mappings don't apply while you type in insert mode.",
            ),
            H::Key(
                "notation",
                "Vim's: a letter or symbol, <C-x> ctrl, <A-x> alt, <S-Tab>, <D-CR> cmd, <CR> <Esc> <Tab> <BS> <Del> <Space> <Up> <F5>, <leader> for space, <lt> for <. The right side can be several keys: \"ihi<Esc>\".",
            ),
            H::Text(
                "The key you map must be one key (with modifiers), not a sequence like gx. ctrl+q always quits. A mistake in keymaps.json shows at the bottom when sqlterm starts; the rest still loads.",
            ),
        ],
    },
    HelpSection {
        title: "Commands and files",
        lines: &[
            H::Text("Press : outside insert mode to type a command, then enter."),
            H::Key(":q  :q!  :qa  :quit", "Quit. :qa! works too."),
            H::Key(":w", "Save the query."),
            H::Key(":wq", "Save the query and quit."),
            H::Key(":help  :h", "Open this help."),
            H::Blank,
            H::Text("Shell usage"),
            H::Key("sqlterm", "Start with your saved connections."),
            H::Key("sqlterm <name|url|file>", "Start connected to a saved connection, URL or file."),
            H::Key("sqlterm <target> -e \"SQL\"", "Run SQL, print the result and exit."),
            H::Key("sqlterm <target> -f file.sql", "Run a SQL file, print the last result and exit. --format csv|json|markdown changes the output."),
            H::Key("sqlterm add <name> <url>", "Save a connection."),
            H::Key("sqlterm rm <name>", "Delete a saved connection."),
            H::Key("sqlterm list", "Print the saved connections."),
            H::Key("sqlterm -h", "Print the usage."),
            H::Key("sqlterm --version", "Print the version."),
            H::Blank,
            H::Text("Files sqlterm writes"),
            H::Text(
                "These live in the sqlterm config folder: ~/Library/Application Support/sqlterm/ on macOS, ~/.config/sqlterm/ on Linux. Only your user can read them.",
            ),
            H::Key("connections.json", "Saved connections: name and URL. Passwords and tokens are in the OS keyring; the file has <keyring> in their place."),
            H::Key(
                "settings.json",
                "The colorscheme, whether vim mode is on, the connection folders, and max_rows: how many rows of a result the TUI keeps (100000). Past that the results title shows + and the rest isn't loaded; sqlterm -e and -f always return everything.",
            ),
            H::Key(
                "keymaps.json",
                "Your key mappings, by context (global, explorer, results, normal, insert, visual), in vim notation: {\"normal\": {\"H\": \"^\"}, \"global\": {\"<C-p>\": \"<leader>dc\"}}. A mapped key does what the keys it stands for do. space u k edits it for you.",
            ),
            H::Key("query_history.json", "The last 500 queries per connection, with stars."),
            H::Key("saved_queries.json", "Saved queries per connection."),
            H::Text("Exports go to the path you type. A relative path is written in the folder you started sqlterm from."),
        ],
    },
];

/// Width of the key column on a help page.
const HELP_KEY_W: usize = 24;
const KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "INNER JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "ON",
    "USING",
    "AS",
    "AND",
    "OR",
    "NOT",
    "NULL",
    "IS",
    "IN",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "EXISTS",
    "DISTINCT",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "CREATE TABLE",
    "CREATE OR REPLACE TABLE",
    "CREATE VIEW",
    "DROP TABLE",
    "ALTER TABLE",
    "WITH",
    "UNION",
    "UNION ALL",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "COUNT",
    "SUM",
    "AVG",
    "MIN",
    "MAX",
    "DESC",
    "ASC",
    "DESCRIBE",
    "SUMMARIZE",
    "PRAGMA",
];

pub fn run(conns: Vec<(String, String)>, target: Option<(String, String)>) -> Result<()> {
    let mut app = App::new(conns);
    app.settings = crate::load_settings();
    app.layout = TableLayout::parse(&app.settings.table_layout);
    if !app.settings.vim {
        app.mode = Mode::Insert;
    }
    let (keymap, problems) = crate::keymap::Keymap::load();
    app.keymap = keymap;
    if let Some(p) = problems.first() {
        app.status = Err(format!("{p}{}", if problems.len() > 1 { format!(" (+{} more)", problems.len() - 1) } else { String::new() }));
    }
    if let Some((name, url)) = target {
        let i = app.conns.iter().position(|c| c.name == name).unwrap_or_else(|| {
            // Show just the file name for paths opened from the command line.
            let short = std::path::Path::new(&name).file_name().map_or(name.clone(), |f| f.to_string_lossy().into_owned());
            app.conns.push(Conn { name: if url.contains("://") { name } else { short }, url, saved: false });
            app.conns.len() - 1
        });
        app.connect(i);
        // Started with a target: wait for it, so a bad URL fails here with its error, before the TUI opens.
        while app.connecting.is_some() {
            app.poll_connect(true);
        }
        anyhow::ensure!(app.db.is_some(), app.status.clone().unwrap_err());
        app.pane = Pane::Query;
    }
    let mut terminal = ratatui::init();
    // Terminals only report Cmd/Ctrl+Enter (and ctrl+h vs backspace) when the kitty keyboard protocol is on.
    app.enhanced = terminal::supports_keyboard_enhancement().unwrap_or(false);
    if app.enhanced {
        execute!(std::io::stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    // Terminals deliver a dropped file's path as a paste.
    execute!(std::io::stdout(), EnableBracketedPaste)?;
    let res = app.event_loop(&mut terminal);
    if app.enhanced {
        _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
    }
    _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    if let Some(cancel) = app.running.and_then(|r| r.cancel) {
        cancel();
    }
    res
}

fn err(e: anyhow::Error) -> Result<String, String> {
    Err(db::error_text(&e).replace('\n', " "))
}

/// Column names per relation for autocomplete, in one round-trip where the database has information_schema.
fn load_columns(db: &mut dyn Db, objects: &[Node]) -> Vec<(String, Vec<String>)> {
    let rels: BTreeSet<(&str, &str)> = objects.iter().filter(|n| n.kind.is_relation()).map(|n| (n.schema.as_str(), n.name.as_str())).collect();
    // One round-trip for the whole schema; a remote 73-table database took 4 s one table at a time.
    let bulk = db.query("SELECT table_schema, table_name, column_name FROM information_schema.columns ORDER BY table_schema, table_name, ordinal_position");
    let mut out: Vec<(String, Vec<String>)> = vec![];
    match bulk {
        Ok(t) if t.headers.len() == 3 && !t.rows.is_empty() => {
            for r in t.rows.iter().filter(|r| rels.contains(&(r[0].as_str(), r[1].as_str()))) {
                match out.last_mut() {
                    Some((name, cols)) if *name == r[1] => cols.push(r[2].clone()),
                    _ => out.push((r[1].clone(), vec![r[2].clone()])),
                }
            }
        }
        // SQLite and others without information_schema: per table, local so fast.
        _ => {
            for (schema, name) in rels.iter().take(300) {
                let cols = db.columns(schema, name).unwrap_or_default();
                out.push((name.to_string(), cols.into_iter().map(|(c, _)| c).collect()));
            }
        }
    }
    out
}

/// What connecting reads before the explorer can show: objects, databases and completion columns.
struct Schema {
    objects: Vec<Node>,
    databases: (Vec<String>, String),
    columns: Vec<(String, Vec<String>)>,
}

fn load_schema(db: &mut dyn Db) -> anyhow::Result<Schema> {
    let objects: Vec<Node> = db.objects()?.into_iter().map(|o| Node { kind: o.kind, schema: o.schema, name: o.name, columns: None, pk: vec![] }).collect();
    let databases = db.databases().unwrap_or_default();
    let columns = load_columns(db, &objects);
    Ok(Schema { objects, databases, columns })
}

type Connected = anyhow::Result<(Box<dyn Db>, Vec<String>, Schema)>;

type ResSizingKey = (usize, usize, usize, u8, bool, Option<(usize, bool)>, bool);

/// A long value cut to what `cols` columns can show, keeping a line break after the cut so …⏎ still shows.
/// Short values (under 1 KB, so every number) pass through untouched.
fn clip(v: &str, cols: usize) -> std::borrow::Cow<'_, str> {
    use unicode_width::UnicodeWidthChar;
    if v.len() <= 1024 {
        return v.into();
    }
    let mut used = 0;
    for (at, c) in v.char_indices() {
        if c == '\n' {
            return v.into();
        }
        used += if matches!(c, '\r' | '\t') { 1 } else { c.width().unwrap_or(0) };
        if used > cols {
            let more = if v[at..].contains('\n') { "\n" } else { "" };
            return format!("{}{more}", &v[..at]).into();
        }
    }
    v.into()
}

/// A table's (column, type) pairs and its primary key columns.
type ColumnsAndKey = (Vec<(String, String)>, Vec<String>);

/// Explorer reads that run on a worker thread with the connection, which comes back with the result.
enum JobOut {
    Schema(anyhow::Result<Schema>),
    /// Table index, its schema and name (to check it's still there), and its columns and primary key.
    Columns(usize, String, String, anyhow::Result<ColumnsAndKey>),
}

struct Job {
    rx: mpsc::Receiver<(Box<dyn Db>, JobOut)>,
    /// The connection generation it started on; a result for an older one is dropped.
    generation: u64,
}

fn input(text: &str) -> TextArea<'static> {
    let mut t = TextArea::new(vec![text.to_string()]);
    t.move_cursor(CursorMove::End);
    t.set_cursor_line_style(Style::new());
    t
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn ago(ts: i64) -> String {
    let d = now() - ts;
    match d {
        ..60 => "just now".into(),
        60..3600 => format!("{}m ago", d / 60),
        3600..86400 => format!("{}h ago", d / 3600),
        _ => chrono::DateTime::from_timestamp(ts, 0).map_or(String::new(), |t| t.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string()),
    }
}

/// Statements that change the catalog, after which the explorer reloads.
fn is_ddl(sql: &str) -> bool {
    let s = sql.to_lowercase();
    ["create ", "drop ", "alter ", "rename ", "attach ", "detach "].iter().any(|k| s.contains(k)) || s.trim_start().starts_with("use ")
}

/// Case-insensitive subsequence match, like telescope's fuzzy finder.
/// A connection name for `target` without its scheme or password.
fn conn_name(target: &str) -> String {
    let target = crate::secrets::strip(target).0;
    let rest = target.split_once("://").map_or(target.as_str(), |(_, r)| r);
    let rest = match rest.split_once('@') {
        Some((user, host)) if !user.contains('/') => format!("{}@{host}", user.split(':').next().unwrap()),
        _ => rest.to_string(),
    };
    // Drop secret query parameters (`?token=...`) and `password=...;` segments, keeping the others.
    let rest = match rest.split_once('?') {
        Some((base, query)) => {
            let kept: Vec<&str> = query.split('&').filter(|kv| !kv.ends_with("=<keyring>")).collect();
            if kept.is_empty() { base.to_string() } else { format!("{base}?{}", kept.join("&")) }
        }
        None => rest,
    };
    rest.split(';').filter(|seg| !seg.ends_with("=<keyring>")).collect::<Vec<_>>().join(";")
}

fn fuzzy(needle: &str, hay: &str) -> bool {
    let mut hay = hay.chars().flat_map(char::to_lowercase);
    needle.chars().flat_map(char::to_lowercase).all(|c| hay.any(|h| h == c))
}

fn regex_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl App {
    fn new(conns: Vec<(String, String)>) -> App {
        App {
            conns: conns.into_iter().map(|(name, url)| Conn { name, url, saved: true }).collect(),
            active: None,
            db: None,
            quote: '"',
            sql_dialect: None,
            translate_from: 0,
            replaced: None,
            dialect: db::Dialect::Standard,
            snippet: None,
            running: None,
            settings: crate::Settings::default(),
            keymap: crate::keymap::Keymap::default(),
            found: vec![],
            found_rx: None,
            expanded: false,
            objects: vec![],
            open_folders: BTreeSet::new(),
            closed_conn_folders: BTreeSet::new(),
            tree_visual: None,
            databases: Default::default(),
            databases_open: false,
            all_columns: None,
            tree_sel: 0,
            tree_filter: String::new(),
            tree_filtering: false,
            split: None,
            editor: TextArea::default(),
            editor_area: Rect::default(),
            editor_top: (0, 0),
            flash: None,
            line_anchor: 0,
            mode: Mode::Normal,
            doc_name: None,
            completion: None,
            insert_j: None,
            last_find: None,
            results: vec![],
            res_tab: 0,
            res_rows: vec![],
            res_sel: 0,
            res_off: 0,
            res_col: 0,
            res_col_off: 0,
            res_height: 10,
            layout: TableLayout::Clean,
            res_widths: vec![],
            res_filter: String::new(),
            res_filtering: false,
            error: None,
            sort: None,
            pane: Pane::Explorer,
            pending: None,
            popup: None,
            show_explorer: true,
            maximized: false,
            history: crate::load_history().unwrap_or_default(),
            saved: crate::load_saved().unwrap_or_default(),
            status: Ok(String::new()),
            quit: false,
            edit_external: false,
            enhanced: false,
            import_queue: VecDeque::new(),
            import_plan: vec![],
            help_height: 0,
            reselect: None,
            connecting: None,
            job: None,
            res_sizing: None,
            generation: 0,
        }
    }
}

impl App {
    fn event_loop(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            self.poll_query();
            self.poll_connect(false);
            self.poll_job(false);
            if let Some(rx) = &self.found_rx {
                while let Ok(found) = rx.try_recv() {
                    self.found.extend(found);
                }
            }
            terminal.draw(|f| self.draw(f))?;
            // Poll with a timeout so the running-query timer keeps ticking.
            if event::poll(Duration::from_millis(100))? {
                let mut batch = vec![event::read()?];
                while event::poll(Duration::ZERO)? {
                    batch.push(event::read()?);
                }
                // Terminals like Warp type a dropped file's path as keystrokes rather than a bracketed paste.
                // Only when it names a file: held-down keys arrive in bursts too.
                if let Some(text) = burst_text(&batch).filter(|t| dropped_paths(t).iter().any(|p| std::path::Path::new(p).is_file())) {
                    self.on_paste(text);
                } else {
                    for e in batch {
                        match e {
                            Event::Key(key) if key.kind == KeyEventKind::Press => {
                                let t0 = std::time::Instant::now();
                                self.on_key(key);
                                if let Some(log) = TRACE.as_ref() {
                                    terminal.draw(|f| self.draw(f))?;
                                    _ = std::io::Write::write_fmt(&mut &*log, format_args!("{:?}\t{}\n", key.code, t0.elapsed().as_micros()));
                                }
                            }
                            Event::Paste(text) => self.on_paste(text),
                            _ => {}
                        }
                    }
                }
            }
            if std::mem::take(&mut self.edit_external) {
                self.edit_in_editor(terminal);
            }
        }
        Ok(())
    }

    fn edit_in_editor(&mut self, terminal: &mut DefaultTerminal) {
        let path = std::env::temp_dir().join(format!("sqlterm-{}.sql", std::process::id()));
        let before = self.editor.lines().join("\n");
        if let Err(e) = std::fs::write(&path, &before) {
            self.status = Err(format!("can't write {}: {e}", path.display()));
            return;
        }
        let editor = ["VISUAL", "EDITOR"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty()).unwrap_or("nvim".into());
        if self.enhanced {
            _ = execute!(std::io::stdout(), PopKeyboardEnhancementFlags);
        }
        _ = execute!(std::io::stdout(), DisableBracketedPaste);
        ratatui::restore();
        // Through the shell so $EDITOR values with arguments ("code --wait") work.
        let status = std::process::Command::new("sh").arg("-c").arg(format!("{editor} \"$1\"")).arg("sqlterm").arg(&path).status();
        *terminal = ratatui::init();
        if self.enhanced {
            _ = execute!(std::io::stdout(), PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES));
        }
        _ = execute!(std::io::stdout(), EnableBracketedPaste);
        _ = terminal.clear();
        let after = match status {
            Ok(s) if s.success() => std::fs::read_to_string(&path).map_err(|e| format!("can't read {}: {e}", path.display())),
            Ok(s) => Err(format!("{editor} exited with {s}")),
            Err(e) => Err(format!("can't run {editor}: {e}")),
        };
        _ = std::fs::remove_file(&path);
        match after {
            Ok(text) => {
                // Editors add a trailing newline the query never had.
                let text = text.strip_suffix('\n').unwrap_or(&text);
                if text != before {
                    // Replace through a selection so `u` undoes the edit.
                    self.editor.select_all();
                    self.editor.insert_str(text);
                    self.status = Ok("query updated from editor".into());
                }
                self.editor.move_cursor(CursorMove::Jump(0, 0));
                self.mode = Mode::Normal;
                self.focus(Pane::Query);
            }
            Err(e) => self.status = Err(e),
        }
    }

    // ---- connections ----

    /// Opens the connection and reads its schema on a worker thread, so slow networks never freeze the screen.
    fn connect(&mut self, i: usize) {
        self.reveal_conn(i);
        let url = crate::secrets::load(&self.conns[i].name, &self.conns[i].url);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let done: Connected = db::open_with_notes(&url).and_then(|(mut db, notes)| {
                let s = load_schema(&mut *db)?;
                Ok((db, notes, s))
            });
            _ = tx.send(done);
        });
        self.status = Ok(format!("connecting to {}… (esc cancels)", self.conns[i].name));
        self.connecting = Some((i, rx));
        if cfg!(test) {
            // Tests use the connection right away.
            while self.connecting.is_some() {
                self.poll_connect(true);
            }
        }
    }

    /// Runs `f` with the connection on a worker thread. False (with the reason in the status bar) when it's busy.
    fn spawn_job(&mut self, label: &str, f: impl FnOnce(&mut dyn Db) -> JobOut + Send + 'static) -> bool {
        if self.idle_db().is_none() {
            return false;
        }
        let mut db = self.db.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let out = f(&mut *db);
            _ = tx.send((db, out));
        });
        self.job = Some(Job { rx, generation: self.generation });
        self.status = Ok(format!("{label}…"));
        if cfg!(test) {
            self.poll_job(true);
        }
        true
    }

    fn poll_job(&mut self, wait: bool) {
        let Some(job) = &self.job else { return };
        let done = if wait { job.rx.recv().map_err(|_| mpsc::TryRecvError::Disconnected) } else { job.rx.try_recv() };
        let (db, out) = match done {
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.job = None;
                return;
            }
            Ok(d) => d,
        };
        let job = self.job.take().unwrap();
        if job.generation != self.generation || self.db.is_some() {
            return; // Disconnected or switched meanwhile: drop the old connection.
        }
        self.db = Some(db);
        self.status = Ok(String::new());
        match out {
            JobOut::Schema(Ok(s)) => {
                self.set_schema(s);
                self.status = Ok("refreshed".into());
            }
            JobOut::Columns(t, schema, name, Ok((cols, pk))) => {
                if let Some(o) = self.objects.get_mut(t).filter(|o| o.schema == schema && o.name == name) {
                    (o.columns, o.pk) = (Some(cols), pk);
                }
            }
            JobOut::Schema(Err(e)) | JobOut::Columns(.., Err(e)) => self.status = err(e),
        }
    }

    fn poll_connect(&mut self, wait: bool) {
        let Some((i, rx)) = &self.connecting else { return };
        let i = *i;
        let done = if wait { rx.recv().map_err(|_| mpsc::TryRecvError::Disconnected) } else { rx.try_recv() };
        match done {
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.connecting = None,
            Ok(Err(e)) => (self.connecting, self.status) = (None, err(e)),
            Ok(Ok((db, notes, schema))) => {
                self.connecting = None;
                self.disconnect();
                self.adopt_with(i, db, &notes, Some(schema));
            }
        }
    }

    /// Makes `db` the active connection. `notes` are startup problems (e.g. a failing ~/.duckdbrc line) shown instead of "connected".
    fn adopt(&mut self, i: usize, db: Box<dyn Db>, notes: &[String]) {
        self.adopt_with(i, db, notes, None);
    }

    /// adopt, with the schema already read on the connect thread.
    fn adopt_with(&mut self, i: usize, db: Box<dyn Db>, notes: &[String], schema: Option<Schema>) {
        self.generation += 1;
        self.quote = db.quote();
        self.sql_dialect = db.sql_dialect();
        self.dialect = db.dialect();
        self.db = Some(db);
        self.active = Some(i);
        self.expanded = true;
        self.open_folders = BTreeSet::from([Kind::Table, Kind::View]);
        let ok = match schema {
            Some(s) => {
                self.set_schema(s);
                true
            }
            None => self.reload_objects(),
        };
        if ok {
            self.select_item(Item::Conn(i));
            self.status = match notes {
                [] => Ok(format!("connected to {}", self.conns[i].name)),
                [note] => Err(note.clone()),
                [note, rest @ ..] => Err(format!("{note} (+{} more)", rest.len())),
            };
        } else {
            self.db = None;
            self.active = None;
        }
    }

    /// Re-reads the explorer objects. Returns false (with the error in the status bar) on failure.
    fn reload_objects(&mut self) -> bool {
        let Some(db) = self.db.as_mut() else { return false };
        match load_schema(&mut **db) {
            Ok(s) => {
                self.set_schema(s);
                true
            }
            Err(e) => {
                self.status = err(e);
                false
            }
        }
    }

    fn set_schema(&mut self, s: Schema) {
        (self.objects, self.databases, self.all_columns) = (s.objects, s.databases, Some(s.columns));
        self.tree_sel = self.tree_sel.min(self.tree_items().len().saturating_sub(1));
    }

    fn disconnect(&mut self) {
        if let Some(i) = self.active.take() {
            self.status = Ok(format!("disconnected from {}", self.conns[i].name));
        }
        self.generation += 1;
        self.job = None;
        // Closing a network connection can wait on the server; local files close at once, so reopening one never hits its lock.
        if let Some(db) = self.db.take()
            && !matches!(db.sql_dialect(), Some("duckdb" | "sqlite"))
        {
            std::thread::spawn(move || drop(db));
        }
        self.objects.clear();
        self.all_columns = None;
        self.databases = Default::default();
        self.expanded = false;
    }

    fn refresh(&mut self) {
        self.spawn_job("refreshing", |db| JobOut::Schema(load_schema(db)));
    }

    /// The connection, unless it is busy running a query.
    fn idle_db(&mut self) -> Option<&mut Box<dyn Db>> {
        if self.db.is_none() {
            self.status = Err(if self.running.is_some() {
                "busy: a query is running (esc to cancel)"
            } else if self.job.is_some() {
                "busy: still loading"
            } else {
                "not connected"
            }
            .into());
        }
        self.db.as_mut()
    }

    fn conn_name(&self) -> Option<String> {
        self.active.map(|i| self.conns[i].name.clone())
    }

    fn save_conns(&mut self) {
        let map = self.conns.iter().filter(|c| c.saved).map(|c| (c.name.clone(), c.url.clone())).collect();
        if let Err(e) = crate::save(&map) {
            self.status = err(e);
        }
    }

    fn new_connection(&mut self) {
        self.popup = Some(Popup::ConnForm(Box::new(crate::connform::ConnForm::new("", "", None))));
    }

    // ---- query execution ----

    /// Copies a table to another connection on the query thread, like a running query.
    fn copy_to(&mut self, schema: String, table: String, conn: usize) {
        if self.running.is_some() {
            self.status = Err("a query is already running (esc to cancel)".into());
            return;
        }
        let (Some(i), Some(mut db)) = (self.active, self.db.take()) else {
            self.status = Err("not connected".into());
            return;
        };
        let (url, name) = (crate::secrets::load(&self.conns[conn].name, &self.conns[conn].url), self.conns[conn].name.clone());
        let label = format!("{COPY_LABEL} {schema}.{table} to {name}");
        let (tx, rx) = mpsc::channel();
        let sql = label.clone();
        std::thread::spawn(move || {
            let done = db::open_with_notes(&url).map(|(dst, _)| dst).and_then(|mut dst| db::copy_table(&mut *db, &schema, &table, &mut *dst));
            let (tables, err) = match done {
                Ok(n) => (vec![(label, Table::status(format!("copied {n} rows of {table} to {name}")))], None),
                Err(e) => (vec![], Some(e)),
            };
            _ = tx.send((db, tables, err));
        });
        self.status = Ok(sql.replace(COPY_LABEL, "copying"));
        self.running = Some(Running { rx, cancel: None, started: Instant::now(), sql, conn: i, atomic: false });
    }

    fn execute(&mut self, sql: Option<String>) {
        self.run_sql(sql, false);
    }

    /// Runs the SQL as one transaction: it all commits, or a failure rolls it all back (sqlit's `gt`).
    fn execute_atomic(&mut self, sql: Option<String>) {
        if self.db.as_ref().is_some_and(|db| !db.transactions()) {
            self.status = Err("this database can't run a script as one transaction".into());
            return;
        }
        self.run_sql(sql, true);
    }

    fn run_sql(&mut self, sql: Option<String>, atomic: bool) {
        let sql = sql.unwrap_or_else(|| self.editor.lines().join("\n"));
        if sql.trim().is_empty() {
            return;
        }
        if self.running.is_some() {
            self.status = Err("a query is already running (esc to cancel)".into());
            return;
        }
        let (Some(i), Some(mut db)) = (self.active, self.db.take()) else {
            self.status = Err("not connected: pick a connection in the explorer or press space d c".into());
            return;
        };
        let cancel = db.canceller();
        let (tx, rx) = mpsc::channel();
        let q = sql.clone();
        let max_rows = self.settings.max_rows;
        std::thread::spawn(move || {
            db::set_row_limit(max_rows);
            let (tables, err) = if atomic { db::run_script_atomic(&mut *db, &q) } else { db::run_script(&mut *db, &q) };
            _ = tx.send((db, tables, err));
        });
        self.running = Some(Running { rx, cancel, started: Instant::now(), sql, conn: i, atomic });
        self.status = Ok(String::new());
    }

    fn poll_query(&mut self) {
        let Some(run) = &self.running else { return };
        let (db, tables, err) = match run.rx.try_recv() {
            Ok(done) => done,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                let conn = self.running.take().unwrap().conn;
                self.status = Err("query thread crashed; reconnecting".into());
                self.connect(conn);
                return;
            }
        };
        let run = self.running.take().unwrap();
        // The user may have disconnected or switched connections while it ran.
        if self.active == Some(run.conn) && self.db.is_none() {
            self.db = Some(db);
        }
        let elapsed = run.started.elapsed();
        let (n, rows) = (tables.len(), tables.iter().map(|(_, t)| t.rows.len()).sum::<usize>());
        // SQL Server's sp_rename and SELECT INTO don't look like DDL, so explorer changes reload regardless.
        let reselect = self.reselect.take().filter(|_| err.is_none());
        let ddl = reselect.is_some() || tables.iter().any(|(sql, _)| is_ddl(sql));
        // A failed single statement keeps the previous result, as before scripts had tabs.
        if n > 0 {
            let max = self.settings.max_rows;
            self.res_sizing = None;
            self.results = tables
                .into_iter()
                .map(|(sql, mut table)| {
                    // Drivers keep one row past the limit to show there are more; HTTP ones return them all.
                    let more = table.rows.len() > max;
                    table.rows.truncate(max);
                    ResultSet { kinds: table.column_kinds(), widths: vec![None; table.headers.len()], fit: false, frozen: 0, sql, table, more }
                })
                .collect();
            self.select_tab(n - 1);
        }
        self.error = err.as_ref().map(db::error_text);
        self.status = match (err, n) {
            (Some(_), 0) => Err("query failed".into()),
            (Some(_), n) => Err(format!("statement {} failed", n + 1)),
            (None, 1) => Ok(format!("{rows} rows in {elapsed:.0?}")),
            (None, n) => Ok(format!("{n} statements · {rows} rows in {elapsed:.0?}")),
        };
        if n > 0 && self.error.is_none() && self.results.iter().any(|r| r.more) {
            let max = self.settings.max_rows;
            self.status = Ok(format!("showing the first {max} rows; the rest weren't loaded (max_rows in settings.json, or sqlterm -e for all)"));
        }
        if run.atomic {
            self.status = match &self.status {
                Err(e) => Err(format!("{e} · rolled back")),
                Ok(s) => Ok(format!("{s} · committed")),
            };
        }
        if self.error.is_none() && !run.sql.starts_with(COPY_LABEL) {
            self.remember(run.conn, run.sql.clone());
        }
        if ddl
            && self.db.is_some()
            && self.reload_objects()
            && let Some((kind, name, column)) = reselect
        {
            self.reselect_object(kind, &name, column.as_deref());
        }
    }

    /// Puts the explorer cursor on an object, or on one of its columns (expanding them), after a change reloaded the list.
    fn reselect_object(&mut self, kind: Kind, name: &str, column: Option<&str>) {
        let Some(t) = self.objects.iter().position(|o| o.kind == kind && o.name == name) else { return };
        self.reveal(t);
        let Some(column) = column else { return };
        let (schema, table) = (self.objects[t].schema.clone(), self.objects[t].name.clone());
        let Some(db) = self.db.as_mut() else { return };
        match db.columns(&schema, &table) {
            Ok(cols) => {
                // An added column's name was typed unquoted, so the database may have folded its case.
                let c = cols.iter().position(|(n, _)| n.eq_ignore_ascii_case(column.trim_matches('"')));
                self.objects[t].pk = db.primary_key(&schema, &table).unwrap_or_default();
                self.objects[t].columns = Some(cols);
                if let Some(c) = c {
                    self.select_item(Item::Column(t, c));
                }
            }
            Err(e) => self.status = err(e),
        }
    }

    fn cancel_query(&mut self) {
        let Some(run) = &self.running else {
            self.status = Ok("no query running".into());
            return;
        };
        match &run.cancel {
            Some(cancel) => {
                cancel();
                self.status = Ok("cancelling…".into());
            }
            None => {
                // SQL Server: no cancel API, so abandon the busy connection and open a fresh one.
                let conn = self.running.take().unwrap().conn;
                self.connect(conn);
                self.status = Ok("stopped waiting; reconnected".into());
            }
        }
    }

    fn remember(&mut self, conn: usize, sql: String) {
        let h = self.history.entry(self.conns[conn].name.clone()).or_default();
        let starred = h.iter().any(|e| e.sql == sql && e.starred);
        h.retain(|e| e.sql != sql);
        h.insert(0, HistoryEntry { sql, at: now(), starred });
        h.truncate(500);
        if let Err(e) = crate::save_history(&self.history) {
            self.status = err(e);
        }
    }

    /// The `;`-separated statement under the cursor.
    fn statement_at_cursor(&self) -> String {
        let (row, col) = self.editor.cursor();
        let lines = self.editor.lines();
        let offset: usize = lines[..row].iter().map(|l| l.chars().count() + 1).sum::<usize>() + col;
        let stmts = db::split_statements(&lines.join("\n"));
        stmts.into_iter().rev().find(|(start, _)| *start <= offset).map(|(_, s)| s).unwrap_or_default()
    }

    fn format_query(&mut self) {
        let sql = self.editor.lines().join("\n");
        if sql.trim().is_empty() {
            return;
        }
        self.replace_editor(format_sql(&sql));
        self.status = Ok("formatted".into());
    }

    /// Replaces the whole editor through a selection, so the change lands on the undo stack.
    fn replace_editor(&mut self, text: String) {
        self.editor.select_all();
        self.editor.insert_str(text);
        self.editor.move_cursor(CursorMove::Jump(0, 0));
        self.replaced = Some(self.editor.lines().to_vec());
    }

    /// Undo; a whole-editor replacement is two steps in the editor (delete, insert), undone together.
    fn undo(&mut self) {
        if self.replaced.take().is_some_and(|text| text == self.editor.lines()) {
            self.editor.undo();
        }
        self.editor.undo();
    }

    /// Rewrites the editor from dialect `SOURCE_DIALECTS[from]` into the connection's, undoable like formatting.
    fn translate_editor(&mut self, from: usize) {
        self.translate_from = from;
        let sql = self.editor.lines().join("\n");
        let Some(to) = self.sql_dialect else { return };
        if sql.trim().is_empty() {
            self.status = Err("nothing to translate".into());
            return;
        }
        match translate_sql(&sql, SOURCE_DIALECTS[from].1, to) {
            Ok(out) => {
                self.replace_editor(out);
                self.status = Ok(format!("translated from {}; review it before running (u undoes)", SOURCE_DIALECTS[from].0));
            }
            Err(e) => self.status = Err(format!("can't translate from {}: {e}", SOURCE_DIALECTS[from].0)),
        }
    }

    fn set_query(&mut self, sql: &str) {
        // In a split, a new query fills the blank side rather than replacing the other one.
        let blank = |e: &TextArea| e.lines().iter().all(|l| l.trim().is_empty());
        if !sql.is_empty() && !blank(&self.editor) && self.split.as_ref().is_some_and(|(s, _)| blank(&s.editor)) {
            self.swap_side();
        }
        self.editor = TextArea::new(sql.lines().map(String::from).collect());
        self.editor_top = (0, 0);
        self.editor.move_cursor(CursorMove::Bottom);
        self.editor.move_cursor(CursorMove::End);
        self.mode = Mode::Normal;
        self.completion = None;
        self.snippet = None;
    }

    fn new_query(&mut self) {
        self.set_query("");
        self.doc_name = None;
        self.focus(Pane::Query);
    }

    fn select_object(&mut self, t: usize) {
        let node = &self.objects[t];
        if !node.kind.is_relation() {
            self.status = Err(format!("{} is not a table or view", node.name));
            return;
        }
        let (schema, name) = (node.schema.clone(), node.name.clone());
        let Some(db) = self.idle_db() else { return };
        let sql = db.preview_sql(&schema, &name);
        self.set_query(&sql);
        self.doc_name = None;
        self.execute(Some(sql));
    }

    fn summarize(&mut self, t: usize) {
        let node = &self.objects[t];
        if !node.kind.is_relation() {
            self.status = Err(format!("{} is not a table or view", node.name));
            return;
        }
        let sql = format!("SUMMARIZE {}.{}", db::ident(&node.schema), db::ident(&node.name));
        self.set_query(&sql);
        self.doc_name = None;
        self.execute(Some(sql));
    }

    // ---- saved queries ----

    fn save(&mut self) {
        match self.doc_name.clone() {
            Some(name) => self.save_doc(name),
            None => self.popup = Some(Popup::SaveAs(input(""))),
        }
    }

    fn save_doc(&mut self, name: String) {
        let Some(conn) = self.conn_name() else {
            self.status = Err("connect first: saved queries belong to a connection".into());
            return;
        };
        let sql = self.editor.lines().join("\n");
        if sql.trim().is_empty() {
            self.status = Err("there is no query to save".into());
            return;
        }
        self.saved.entry(conn).or_default().insert(name.clone(), sql);
        self.status = match crate::save_saved(&self.saved) {
            Ok(()) => Ok(format!("saved as {name}")),
            Err(e) => err(e),
        };
        self.doc_name = Some(name);
    }

    fn query_items(&self, library: bool, filter: &str) -> Vec<QItem> {
        let Some(conn) = self.conn_name() else { return vec![] };
        let mut items: Vec<QItem> = if library {
            let saved = self.saved.get(&conn);
            saved.into_iter().flatten().map(|(name, sql)| QItem { key: name.clone(), label: name.clone(), sql: sql.clone() }).collect()
        } else {
            let mut h: Vec<&HistoryEntry> = self.history.get(&conn).into_iter().flatten().collect();
            h.sort_by_key(|e| !e.starred); // stable: starred first, then most recent
            h.into_iter()
                .map(|e| QItem { key: e.sql.clone(), label: format!("{} {:>9}", if e.starred { "★" } else { " " }, ago(e.at)), sql: e.sql.clone() })
                .collect()
        };
        let needle = filter.to_lowercase();
        items.retain(|q| q.sql.to_lowercase().contains(&needle) || q.label.to_lowercase().contains(&needle));
        items
    }

    fn open_queries(&mut self, library: bool) {
        if self.active.is_none() {
            self.status = Err("connect first: history and saved queries belong to a connection".into());
        } else if self.query_items(library, "").is_empty() {
            self.status = Ok(if library { "no saved queries yet (ctrl+s or space c w saves the editor)" } else { "no history for this connection yet" }.into());
        } else {
            self.popup = Some(Popup::Queries { library, sel: 0, filter: String::new(), filtering: false });
        }
    }

    fn open_finder(&mut self) {
        if self.active.is_none() {
            self.status = Err("connect first".into());
        } else {
            self.popup = Some(Popup::Finder { input: input(""), sel: 0 });
        }
    }

    fn finder_matches(&self, needle: &str) -> Vec<usize> {
        (0..self.objects.len()).filter(|&t| fuzzy(needle, &self.objects[t].name)).take(200).collect()
    }

    // ---- clipboard ----

    fn copy(&mut self, text: String) {
        let n = text.chars().count();
        // One register like LazyVim's clipboard=unnamedplus: `p` in the editor pastes what `y` copied anywhere.
        self.editor.set_yank_text(text.clone());
        self.status = match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
            Ok(()) => Ok(format!("copied {n} chars")),
            Err(e) => Err(format!("clipboard: {e}")),
        };
    }

    fn paste_system(&mut self) {
        match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(t) => _ = self.editor.insert_str(t),
            Err(e) => self.status = Err(format!("clipboard: {e}")),
        }
    }

    // ---- keys ----

    fn on_key(&mut self, mut key: KeyEvent) {
        if key.code == KeyCode::Esc
            && let Some((i, _)) = self.connecting.take()
        {
            // The worker finishes on its own; its connection is dropped unused.
            self.status = Ok(format!("cancelled connecting to {}", self.conns[i].name));
            return;
        }
        // Windows consoles can report ctrl+letter as the raw control char (ctrl+l = '\x0c') or uppercase; fold back to 'l'.
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && let KeyCode::Char(c) = key.code
        {
            if (c as u32) < 0x20 {
                key.code = KeyCode::Char((c as u8 + 0x60) as char);
            } else if c.is_ascii_uppercase() && !key.modifiers.contains(KeyModifiers::SHIFT) {
                key.code = KeyCode::Char(c.to_ascii_lowercase());
            }
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('q') {
            self.quit = true;
            return;
        }
        if let Some(p) = self.popup.take() {
            return self.on_popup(p, key);
        }
        // Your mappings, like vim's noremap: the keys they stand for skip the mappings.
        if !self.tree_filtering
            && !self.res_filtering
            && self.pending.is_none()
            && self.flash.is_none()
            && let Some(keys) = self.keymap.lookup(self.key_context(), &key).map(<[KeyEvent]>::to_vec)
        {
            return keys.into_iter().for_each(|k| self.on_builtin_key(k));
        }
        self.on_builtin_key(key);
    }

    fn on_builtin_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(p) = self.popup.take() {
            return self.on_popup(p, key);
        }
        if key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::SUPER) {
            return self.format_query();
        }
        if key.code == KeyCode::F(5) || (key.code == KeyCode::Enter && key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)) {
            return self.execute(None);
        }
        if ctrl && key.code == KeyCode::Char('s') {
            return self.save();
        }
        // Alt+e/q/r jump panes from any mode, including insert.
        if key.modifiers.contains(KeyModifiers::ALT)
            && let KeyCode::Char(c @ ('e' | 'q' | 'r')) = key.code
        {
            (self.tree_filtering, self.res_filtering, self.pending) = (false, false, None);
            return self.focus([Pane::Explorer, Pane::Query, Pane::Results]["eqr".find(c).unwrap()]);
        }
        if self.tree_filtering || self.res_filtering {
            return self.on_filter(key);
        }
        if let Some(p) = self.pending.take() {
            return self.on_pending(p, key);
        }
        if self.flash.is_some() {
            return self.on_flash(key);
        }
        // LazyVim window moves; insert mode keeps ctrl keys for editing, like vim.
        if ctrl && self.mode != Mode::Insert {
            match key.code {
                KeyCode::Char(c @ ('h' | 'j' | 'k' | 'l')) => return self.move_window(c),
                KeyCode::Char('w') => return self.pending = Some(Pending::Window),
                _ => {}
            }
        }
        let consumed = match self.pane {
            Pane::Explorer => self.on_explorer(key),
            Pane::Query => self.on_query(key),
            Pane::Results => self.on_results(key),
        };
        if !consumed {
            self.on_global(key);
        }
    }

    fn focus(&mut self, pane: Pane) {
        if self.pane == Pane::Query && pane != Pane::Query {
            self.flash = None;
            self.editor.cancel_selection();
            self.mode = Mode::Normal;
            self.completion = None;
            self.snippet = None;
        }
        if pane == Pane::Explorer {
            self.show_explorer = true;
        }
        self.pane = pane;
    }

    /// Spatial pane moves: explorer is left, query top-right, results bottom-right.
    /// Swaps the inactive split side into `App`; refused while a query runs, since its result lands on the active side.
    fn swap_side(&mut self) -> bool {
        if self.running.is_some() {
            self.status = Err("wait for the query to finish".into());
            return false;
        }
        let Some((s, right)) = &mut self.split else { return false };
        std::mem::swap(&mut self.editor, &mut s.editor);
        std::mem::swap(&mut self.editor_top, &mut s.editor_top);
        std::mem::swap(&mut self.doc_name, &mut s.doc_name);
        std::mem::swap(&mut self.replaced, &mut s.replaced);
        std::mem::swap(&mut self.results, &mut s.results);
        std::mem::swap(&mut self.res_tab, &mut s.res_tab);
        std::mem::swap(&mut self.res_rows, &mut s.res_rows);
        std::mem::swap(&mut self.res_sel, &mut s.res_sel);
        std::mem::swap(&mut self.res_off, &mut s.res_off);
        std::mem::swap(&mut self.res_col, &mut s.res_col);
        std::mem::swap(&mut self.res_col_off, &mut s.res_col_off);
        std::mem::swap(&mut self.error, &mut s.error);
        std::mem::swap(&mut self.sort, &mut s.sort);
        *right = !*right;
        (self.completion, self.flash) = (None, None);
        true
    }

    fn move_window(&mut self, dir: char) {
        match (dir, self.split.as_ref().map(|s| s.1), self.pane) {
            ('l', Some(false), Pane::Query | Pane::Results) | ('h', Some(true), Pane::Query | Pane::Results) => {
                self.swap_side();
                return;
            }
            _ => {}
        }
        let to = match (dir, self.pane) {
            ('h', Pane::Query | Pane::Results) => Pane::Explorer,
            ('l', Pane::Explorer) => Pane::Query,
            ('j', Pane::Query) => Pane::Results,
            ('k', Pane::Results) => Pane::Query,
            _ => return,
        };
        self.focus(to);
    }

    fn toggle_explorer(&mut self) {
        if self.pane == Pane::Explorer {
            self.show_explorer = false;
            self.focus(Pane::Query);
        } else {
            self.focus(Pane::Explorer);
        }
    }

    fn on_global(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('c') if ctrl => self.quit = true,
            KeyCode::Char(' ') => self.pending = Some(Pending::Leader),
            KeyCode::Char('e') => self.focus(Pane::Explorer),
            KeyCode::Char('q') => self.focus(Pane::Query),
            KeyCode::Char('r') => self.focus(Pane::Results),
            KeyCode::Char('?') => {
                let section = match self.pane {
                    Pane::Explorer => 2,
                    Pane::Query => 3,
                    Pane::Results => 4,
                };
                self.popup = Some(Popup::Help { section, scroll: 0 });
            }
            KeyCode::Char(':') => self.popup = Some(Popup::Command(input(""))),
            KeyCode::Tab | KeyCode::BackTab => {
                let mut order = vec![Pane::Query, Pane::Results];
                if self.show_explorer {
                    order.insert(0, Pane::Explorer);
                }
                let i = order.iter().position(|p| *p == self.pane).unwrap_or(0);
                let n = order.len();
                self.focus(order[if key.code == KeyCode::Tab { (i + 1) % n } else { (i + n - 1) % n }]);
            }
            KeyCode::Esc if self.running.is_some() => self.cancel_query(),
            KeyCode::Esc => self.status = Ok(String::new()),
            _ => {}
        }
    }

    fn on_pending(&mut self, p: Pending, key: KeyEvent) {
        let c = match key.code {
            KeyCode::Char(c) => c,
            _ => {
                if p == Pending::Surround && self.mode == Mode::Normal {
                    self.editor.cancel_selection();
                }
                return;
            }
        };
        match p {
            Pending::Leader => match c {
                ' ' => self.open_finder(),
                'e' => self.toggle_explorer(),
                '/' => {
                    self.focus(Pane::Results);
                    self.res_filtering = true;
                }
                '?' => self.popup = Some(Popup::Help { section: 0, scroll: 0 }),
                'o' => self.edit_external = true,
                'f' | 'c' | 'd' | 's' | 'w' | 'x' | 'k' | 'u' | 'q' => self.pending = Some(Pending::Group(c)),
                _ => {}
            },
            Pending::Group(g) => match (g, c) {
                ('f', 'f') => self.open_finder(),
                ('f' | 's', 'r') if g == 'f' => self.open_queries(false),
                ('f' | 's', 's') => self.open_queries(true),
                ('f', 'n') => self.new_query(),
                ('f' | 'd', 'c') => self.open_picker(),
                ('u', 'C') => self.popup = Some(Popup::Themes { sel: theme::index(), before: theme::index() }),
                ('u', 'v') => self.toggle_vim(),
                ('u', 'k') => self.popup = Some(Popup::Keymaps { input: input(""), sel: 0, capture: None }),
                ('u', 't') => self.next_layout(),
                ('c', 'f') => self.format_query(),
                ('c', 'r') => self.execute(None),
                ('c', 's') => self.execute(Some(self.statement_at_cursor())),
                ('c', 't') => self.execute_atomic(None),
                ('c', 'd') => match self.sql_dialect {
                    Some(_) if self.active.is_some() => self.popup = Some(Popup::Translate { sel: self.translate_from }),
                    Some(_) => self.status = Err("connect first: the query is translated into the connection's dialect".into()),
                    None => self.status = Err("translating isn't available for this database".into()),
                },
                ('c', 'w') => self.save(),
                ('c', 'W') => self.popup = Some(Popup::SaveAs(input(self.doc_name.as_deref().unwrap_or("")))),
                ('c', 'x') => self.cancel_query(),
                ('d', 'n') => self.new_connection(),
                ('d', 'x') => self.disconnect(),
                ('d', 'r') => self.refresh(),
                ('d', 'i') if self.can_import() => self.popup = Some(Popup::ImportPath(input(""))),
                ('x', _) => self.open_export(c),
                ('k', 'h') => self.popup = Some(Popup::Help { section: 3, scroll: 0 }),
                ('k', _) => {
                    let Some(&(_, _, keys)) = KEYS_GROUP.iter().find(|g| g.0.starts_with(c)) else { return };
                    self.focus(Pane::Query);
                    crate::keymap::parse(keys).unwrap().into_iter().for_each(|k| self.on_builtin_key(k));
                }
                ('s', 'h') => self.popup = Some(Popup::Help { section: 0, scroll: 0 }),
                ('s', 'k') => self.popup = Some(Popup::Help { section: 6, scroll: 0 }),
                ('s', 'r') => {
                    self.focus(Pane::Results);
                    self.res_filtering = true;
                }
                ('w', 'h' | 'j' | 'k' | 'l') => self.move_window(c),
                ('w', 'm') => self.maximized = !self.maximized,
                ('w', 'e') => self.toggle_explorer(),
                ('w', 'd' | 'q') if self.split.is_some() && self.swap_side() => self.split = None,
                ('q', 'q') => self.quit = true,
                _ => {}
            },
            Pending::Window => match c {
                'h' | 'j' | 'k' | 'l' => self.move_window(c),
                'w' => self.on_global(KeyEvent::from(KeyCode::Tab)),
                'o' => self.maximized = !self.maximized,
                // Closes the focused split side, keeping the other.
                'q' | 'c' if self.split.is_some() && self.swap_side() => self.split = None,
                _ => {}
            },
            Pending::G => match c {
                'g' => self.editor.move_cursor(CursorMove::Top),
                'c' if self.editor.is_selecting() => self.comment_selection(),
                'c' => self.pending = Some(Pending::Gc),
                'r' => self.execute(self.selected_text()),
                's' => self.execute(Some(self.statement_at_cursor())),
                't' => self.execute_atomic(self.selected_text()),
                _ => {}
            },
            Pending::Gc if c == 'c' => {
                let row = self.editor.cursor().0;
                rewrite_lines(&mut self.editor, |l| toggle_comment(&mut l[row..=row]));
            }
            Pending::Gc => {}
            Pending::Op(op) => self.on_operator(op, key),
            Pending::Object(op, around) => {
                if let Some((s, e)) = self.object_range(c, around) {
                    self.editor.move_cursor(CursorMove::Jump(s.0, s.1));
                    self.editor.start_selection();
                    self.editor.move_cursor(CursorMove::Jump(e.0, e.1));
                    self.apply_op(op);
                }
            }
            Pending::Surround => {
                let Some(((r1, c1), (r2, mut c2))) = self.editor.selection_range() else { return };
                // Vim's v selection includes the char under the cursor; the editor's ends before it.
                if self.mode == Mode::Visual {
                    c2 = (c2 + 1).min(self.editor.lines()[r2].chars().count());
                }
                self.editor.cancel_selection();
                rewrite_lines(&mut self.editor, |l| surround(l, (r1, c1), (r2, c2), false, Some(surround_pair(c))));
                self.replaced = Some(self.editor.lines().to_vec());
                self.editor.move_cursor(CursorMove::Jump(r1 as u16, c1 as u16));
                self.mode = Mode::Normal;
            }
            Pending::Unwrap(true) => self.pending = Some(Pending::Rewrap(c)),
            Pending::Unwrap(false) => self.rewrap(c, None),
            Pending::Rewrap(old) => self.rewrap(old, Some(surround_pair(c))),
            Pending::Find(kind, op) => {
                self.last_find = Some((kind, c));
                self.find(kind, c, op);
            }
            Pending::Replace => {
                let e = &mut self.editor;
                let (row, col) = e.cursor();
                if col < e.lines()[row].chars().count() {
                    e.delete_next_char();
                    e.insert_char(c);
                    e.move_cursor(CursorMove::Back);
                }
            }
            Pending::Comma if c == 'f' => {
                self.flash = Some(String::new());
                self.status = Ok("jump to: type a few letters, then a label".into());
            }
            Pending::Comma => {
                if let Some((kind, ch)) = self.last_find {
                    self.find(flip_find(kind), ch, None);
                }
                self.on_builtin_key(key);
            }
            Pending::Indent(right) if c == if right { '>' } else { '<' } => {
                let row = self.editor.cursor().0;
                rewrite_lines(&mut self.editor, |l| indent(&mut l[row..=row], right));
            }
            Pending::Indent(_) => {}
            Pending::ResultsG => {
                if c == 'g' {
                    self.res_sel = 0;
                }
            }
            Pending::ResultsY => {
                let Some(&r) = self.res_rows.get(self.res_sel) else { return };
                let t = self.table();
                let row = &t.rows[r];
                let text = match c {
                    'c' => row.get(self.res_col).map_or("", |v| db::shown(v)).to_string(),
                    'y' => row.iter().map(|v| db::shown(v)).collect::<Vec<_>>().join("\t"),
                    'a' => std::iter::once(&t.headers)
                        .chain(self.res_rows.iter().map(|&i| &t.rows[i]))
                        .map(|r| r.iter().map(|v| db::shown(v)).collect::<Vec<_>>().join("\t"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    'f' => return self.pending = Some(Pending::ResultsYF),
                    'e' => return self.pending = Some(Pending::Group('x')),
                    _ => return,
                };
                self.copy(text);
            }
            Pending::ResultsYF => {
                if let Some(text) = self.export_text(c) {
                    self.copy(text);
                }
            }
        }
    }

    fn on_filter(&mut self, key: KeyEvent) {
        let tree = self.tree_filtering;
        let filter = if tree { &mut self.tree_filter } else { &mut self.res_filter };
        match key.code {
            KeyCode::Char(c) => filter.push(c),
            KeyCode::Backspace => _ = filter.pop(),
            KeyCode::Enter => (self.tree_filtering, self.res_filtering) = (false, false),
            KeyCode::Esc => {
                filter.clear();
                (self.tree_filtering, self.res_filtering) = (false, false);
            }
            _ => return,
        }
        if tree {
            self.tree_sel = self.tree_items().iter().position(|it| matches!(it, Item::Obj(_))).unwrap_or(0);
        } else {
            self.apply_res_filter();
        }
    }

    // ---- explorer ----

    fn tree_items(&self) -> Vec<Item> {
        let mut out = vec![];
        self.push_tree(&self.conn_folders(), "", &mut out);
        out
    }

    /// Every connection folder, parents included, sorted so a parent comes before its children.
    fn conn_folders(&self) -> Vec<String> {
        let mut all = BTreeSet::new();
        for path in self.settings.folders.values() {
            let mut at = path.as_str();
            while !at.is_empty() {
                all.insert(at.to_string());
                at = parent_folder(at);
            }
        }
        all.into_iter().collect()
    }

    fn folder_of(&self, i: usize) -> &str {
        self.settings.folders.get(&self.conns[i].name).map_or("", String::as_str)
    }

    /// The folders, then the connections, in `parent`, and what's open beneath them.
    fn push_tree(&self, folders: &[String], parent: &str, out: &mut Vec<Item>) {
        for (f, path) in folders.iter().enumerate().filter(|(_, p)| parent_folder(p) == parent) {
            out.push(Item::ConnFolder(f));
            if !self.closed_conn_folders.contains(path) {
                self.push_tree(folders, path, out);
            }
        }
        let needle = self.tree_filter.to_lowercase();
        for i in (0..self.conns.len()).filter(|&i| self.folder_of(i) == parent) {
            out.push(Item::Conn(i));
            if self.active != Some(i) || !(self.expanded || !needle.is_empty()) {
                continue;
            }
            if !self.databases.0.is_empty() && needle.is_empty() {
                out.push(Item::Databases);
                if self.databases_open {
                    out.extend((0..self.databases.0.len()).map(Item::Database));
                }
            }
            for kind in Kind::ALL {
                let objs: Vec<usize> =
                    (0..self.objects.len()).filter(|&t| self.objects[t].kind == kind && self.objects[t].name.to_lowercase().contains(&needle)).collect();
                // Tables shows even when empty: a on it opens the new-table form.
                if objs.is_empty() && !(kind == Kind::Table && needle.is_empty()) {
                    continue;
                }
                out.push(Item::Folder(kind));
                if !self.open_folders.contains(&kind) && needle.is_empty() {
                    continue;
                }
                for t in objs {
                    out.push(Item::Obj(t));
                    out.extend((0..self.objects[t].columns.as_ref().map_or(0, Vec::len)).map(|c| Item::Column(t, c)));
                }
            }
        }
    }

    /// The connections in the explorer's visual selection, in tree order.
    fn selected_conns(&self) -> Vec<usize> {
        let Some(anchor) = self.tree_visual else { return vec![] };
        let items = self.tree_items();
        let Some(a) = items.iter().position(|it| *it == Item::Conn(anchor)) else { return vec![] };
        let (lo, hi) = (a.min(self.tree_sel), a.max(self.tree_sel).min(items.len().saturating_sub(1)));
        // Connections given on the command line aren't saved, so there's nothing to delete or move.
        items[lo..=hi].iter().filter_map(|it| if let Item::Conn(i) = *it { self.conns[i].saved.then_some(i) } else { None }).collect()
    }

    /// Switches the results grid to the next layout and remembers it.
    fn next_layout(&mut self) {
        self.layout = self.layout.next();
        self.settings.table_layout = self.layout.name().into();
        self.save_settings();
        self.status = Ok(format!("table layout: {} (t in the results, or space u t, for the next one)", self.layout.name()));
    }

    /// Saves settings.json (folders, table layout, number formatting).
    fn save_settings(&mut self) {
        if let Err(e) = crate::save_settings(&self.settings) {
            self.status = err(e);
        }
    }

    fn move_to_folder_prompt(&mut self, names: Vec<String>) {
        let current = self.settings.folders.get(&names[0]).cloned().unwrap_or_default();
        let what = if names.len() == 1 { names[0].clone() } else { format!("{} connections", names.len()) };
        let title = format!(" Folder for {what} (a/b nests, empty: top level) ");
        self.popup = Some(Popup::ObjectPrompt { title, input: input(&current), op: PendingOp::MoveToFolder(names) });
    }

    /// Moves everything in folder `old` (subfolders too) to `new`; `new` empty puts it at the top level.
    fn rename_folder(&mut self, old: &str, new: &str) {
        let under = format!("{old}/");
        for path in self.settings.folders.values_mut() {
            if path == old || path.starts_with(&under) {
                *path = format!("{new}/{}", &path[old.len()..]).trim_matches('/').replace("//", "/");
            }
        }
        self.settings.folders.retain(|_, p| !p.is_empty());
        self.save_settings();
    }

    fn select_folder(&mut self, path: &str) {
        if let Some(f) = self.conn_folders().iter().position(|p| p == path) {
            self.select_item(Item::ConnFolder(f));
        }
    }

    /// Opens the folders on the way to connection `i`.
    fn reveal_conn(&mut self, i: usize) {
        let mut at = self.folder_of(i).to_string();
        while !at.is_empty() {
            self.closed_conn_folders.remove(&at);
            at = parent_folder(&at).to_string();
        }
    }

    fn select_item(&mut self, item: Item) {
        self.tree_sel = self.tree_items().iter().position(|it| *it == item).unwrap_or(0);
    }

    /// Opens the path to an object and puts the explorer cursor on it.
    fn reveal(&mut self, t: usize) {
        self.expanded = true;
        self.tree_filter.clear();
        self.open_folders.insert(self.objects[t].kind);
        self.select_item(Item::Obj(t));
        self.focus(Pane::Explorer);
    }

    fn on_explorer(&mut self, key: KeyEvent) -> bool {
        // Explorer keys are plain letters; ctrl+d must not open the delete prompt.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        let items = self.tree_items();
        let item = items.get(self.tree_sel).copied();
        if self.tree_visual.is_some() {
            match key.code {
                KeyCode::Char('j' | 'k' | 'g' | 'G') | KeyCode::Down | KeyCode::Up | KeyCode::Home | KeyCode::End => {}
                KeyCode::Char('d') | KeyCode::Delete => {
                    let names: Vec<String> = self.selected_conns().into_iter().map(|i| self.conns[i].name.clone()).collect();
                    let message = format!("Delete {} connections: {}? (y/n)", names.len(), names.join(", "));
                    self.popup = Some(Popup::Confirm { message, action: ConfirmAction::DeleteConnections(names) });
                    self.tree_visual = None;
                    return true;
                }
                KeyCode::Char('m') => {
                    let names: Vec<String> = self.selected_conns().into_iter().map(|i| self.conns[i].name.clone()).collect();
                    self.move_to_folder_prompt(names);
                    self.tree_visual = None;
                    return true;
                }
                _ => {
                    self.tree_visual = None;
                    return true;
                }
            }
        }
        if let Some(it @ (Item::Obj(_) | Item::Column(..) | Item::Folder(Kind::Table))) = item
            && self.on_object_key(it, key)
        {
            return true;
        }
        if let Some(it @ (Item::Databases | Item::Database(_))) = item
            && self.on_database_key(it, key)
        {
            return true;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.tree_sel = (self.tree_sel + 1).min(items.len().saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => self.tree_sel = self.tree_sel.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => self.tree_sel = 0,
            KeyCode::Char('G') | KeyCode::End => self.tree_sel = items.len().saturating_sub(1),
            KeyCode::Char('n' | 'a') => self.new_connection(),
            KeyCode::Char('/') => self.tree_filtering = true,
            KeyCode::Char('f' | 'R') => self.refresh(),
            KeyCode::Char('x') => self.disconnect(),
            KeyCode::Char('z') => {
                self.objects.iter_mut().for_each(|n| n.columns = None);
                self.open_folders.clear();
                self.expanded = false;
                if let Some(i) = self.active {
                    self.select_item(Item::Conn(i));
                }
            }
            KeyCode::Esc if !self.tree_filter.is_empty() => self.tree_filter.clear(),
            _ => {
                let Some(item) = item else { return false };
                return self.on_tree_item(item, key);
            }
        }
        true
    }

    fn on_tree_item(&mut self, item: Item, key: KeyEvent) -> bool {
        let open = matches!(key.code, KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right);
        let expand = matches!(key.code, KeyCode::Char('l') | KeyCode::Right);
        let close = matches!(key.code, KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace);
        match item {
            Item::Conn(i) if open => {
                if self.active == Some(i) {
                    self.expanded = !self.expanded;
                } else {
                    self.disconnect();
                    self.connect(i);
                }
            }
            Item::Conn(i) if close && self.active == Some(i) && self.expanded => self.expanded = false,
            Item::Conn(i) if close && !self.folder_of(i).is_empty() => {
                let path = self.folder_of(i).to_string();
                self.select_folder(&path);
            }
            Item::Conn(i) if key.code == KeyCode::Char('v') && self.conns[i].saved => self.tree_visual = Some(i),
            Item::Conn(i) if key.code == KeyCode::Char('m') && self.conns[i].saved => self.move_to_folder_prompt(vec![self.conns[i].name.clone()]),
            Item::ConnFolder(f) => {
                let path = self.conn_folders()[f].clone();
                match key.code {
                    _ if open => {
                        if !self.closed_conn_folders.remove(&path) {
                            self.closed_conn_folders.insert(path);
                        }
                    }
                    _ if close && !self.closed_conn_folders.contains(&path) => _ = self.closed_conn_folders.insert(path),
                    _ if close => self.select_folder(parent_folder(&path).to_string().as_str()),
                    KeyCode::Char('M' | 'r') => {
                        let title = format!(" Rename folder {path} (a/b nests) ");
                        self.popup = Some(Popup::ObjectPrompt { title, input: input(&path), op: PendingOp::RenameFolder(path) });
                    }
                    KeyCode::Char('d') | KeyCode::Delete => {
                        let up = match parent_folder(&path) {
                            "" => "the top level".to_string(),
                            p => p.to_string(),
                        };
                        let message = format!("Delete folder {path}? Its connections move to {up}. (y/n)");
                        self.popup = Some(Popup::Confirm { message, action: ConfirmAction::DeleteFolder(path) });
                    }
                    _ => return false,
                }
            }
            Item::Conn(i) if matches!(key.code, KeyCode::Char('e' | 'r')) => {
                let url = crate::secrets::load(&self.conns[i].name, &self.conns[i].url);
                self.popup = Some(Popup::ConnForm(Box::new(crate::connform::ConnForm::new(&self.conns[i].name, &url, Some(i)))));
            }
            Item::Conn(i) if matches!(key.code, KeyCode::Char('d') | KeyCode::Delete) => {
                let message = format!("Delete connection {}? (y/n)", self.conns[i].name);
                self.popup = Some(Popup::Confirm { message, action: ConfirmAction::DeleteConnections(vec![self.conns[i].name.clone()]) });
            }
            Item::Conn(i) if key.code == KeyCode::Char('D') => {
                let c = &self.conns[i];
                let name = (2..).map(|n| format!("{} {n}", c.name)).find(|n| !self.conns.iter().any(|c| c.name == *n)).unwrap();
                // The copy's secrets go to the keyring under its own name, so read the original's.
                let folder = self.settings.folders.get(&c.name).cloned();
                self.conns.push(Conn { name: name.clone(), url: crate::secrets::load(&c.name, &c.url), saved: true });
                self.save_conns();
                if let Some(folder) = folder {
                    self.settings.folders.insert(name.clone(), folder);
                    self.save_settings();
                }
                self.status = Ok(format!("duplicated as {name}"));
            }
            Item::Databases if open => self.databases_open = !self.databases_open,
            Item::Databases if close => {
                if !std::mem::take(&mut self.databases_open) {
                    self.select_item(Item::Conn(self.active.unwrap()));
                }
            }
            Item::Database(_) if close => {
                self.databases_open = false;
                self.select_item(Item::Databases);
            }
            Item::Database(d) if key.code == KeyCode::Enter => {
                self.use_database(d);
            }
            Item::Folder(k) if open => {
                if !self.open_folders.remove(&k) {
                    self.open_folders.insert(k);
                }
            }
            Item::Folder(k) if close => {
                if !self.open_folders.remove(&k) {
                    self.select_item(Item::Conn(self.active.unwrap()));
                }
            }
            Item::Obj(t) | Item::Column(t, _) if matches!(key.code, KeyCode::Char('s' | 'P')) => self.select_object(t),
            Item::Obj(t) | Item::Column(t, _) if key.code == KeyCode::Enter && self.objects[t].kind.is_relation() => self.select_object(t),
            Item::Obj(t) | Item::Column(t, _) if key.code == KeyCode::Char('S') => self.summarize(t),
            Item::Obj(t) if expand && self.objects[t].kind.is_relation() => {
                if self.objects[t].columns.take().is_none() {
                    let (schema, name) = (self.objects[t].schema.clone(), self.objects[t].name.clone());
                    self.spawn_job("loading columns", move |db| {
                        let cols = db.columns(&schema, &name).map(|c| (c, db.primary_key(&schema, &name).unwrap_or_default()));
                        JobOut::Columns(t, schema, name, cols)
                    });
                }
            }
            Item::Obj(t) if close => {
                if self.objects[t].columns.take().is_none() {
                    self.select_item(Item::Folder(self.objects[t].kind));
                }
            }
            Item::Column(t, _) if close => {
                self.objects[t].columns = None;
                self.select_item(Item::Obj(t));
            }
            _ => return false,
        }
        true
    }

    /// neo-tree style changes to the object or column under the cursor.
    fn on_object_key(&mut self, item: Item, key: KeyEvent) -> bool {
        let c = match key.code {
            KeyCode::Char(c) => c,
            KeyCode::Delete => 'd',
            _ => return false,
        };
        let (t, column) = match item {
            Item::Folder(Kind::Table) if c == 'a' => {
                self.table_form(None);
                return true;
            }
            Item::Obj(t) => (t, None),
            Item::Column(t, c) => (t, self.objects[t].columns.as_ref().map(|cols| cols[c].clone())),
            _ => return false,
        };
        let Node { kind, schema, name, .. } = &self.objects[t];
        let (kind, schema, name) = (*kind, schema.clone(), name.clone());
        let table = kind == Kind::Table;
        let prompt = |title: String, text: String, op| Some(Popup::ObjectPrompt { title, input: input(&text), op });
        // Say up front when this database can't rename or retype, rather than after the user has typed.
        let unsupported = match (c, &column) {
            ('r', None) => Some(db::Ddl::Rename { kind, schema: &schema, name: &name, to: &name }),
            ('t', Some((col, ty))) if table => Some(db::Ddl::SetType { schema: &schema, table: &name, column: col, ty }),
            _ => None,
        }
        .and_then(|op| self.db.as_ref()?.ddl_sql(&op).err());
        if let Some(e) = unsupported {
            self.status = err(e);
            return true;
        }
        match (c, column) {
            ('y', None) => self.copy(name),
            ('y', Some((col, _))) => self.copy(col),
            ('Y', None) => self.copy(format!("{}.{}", db::quote_ident(self.quote, &schema), db::quote_ident(self.quote, &name))),
            ('Y', Some((col, _))) => self.copy(format!("{}.{}", db::quote_ident(self.quote, &name), db::quote_ident(self.quote, &col))),
            ('r', None) => {
                self.popup = prompt(format!("Rename {} {name} to:", kind.sql().to_lowercase()), name.clone(), PendingOp::Rename { kind, schema, name })
            }
            ('r', Some((column, _))) if table => {
                self.popup = prompt(format!("Rename column {column} to:"), column.clone(), PendingOp::RenameColumn { schema, table: name, column })
            }
            ('t', Some((column, ty))) if table => {
                self.popup = prompt(format!("Change type of {column}:"), ty, PendingOp::SetType { schema, table: name, column })
            }
            ('c', None) if table => self.popup = prompt(format!("Copy {name} to new table:"), format!("{name}_copy"), PendingOp::Copy { schema, name }),
            ('a', _) if table => self.table_form(Some((schema, name))),
            ('p', Some((col, ty))) if table => {
                let Some(db) = self.idle_db() else { return true };
                match db.primary_key_sql(&schema, &name, &[(col, ty)]) {
                    Ok(sql) => self.popup = Some(Popup::Confirm { message: format!("{sql}\n\nRun it? (y/n)"), action: ConfirmAction::RunSql(sql) }),
                    Err(e) => self.status = err(e),
                }
            }
            ('m', None) if table => {
                let Some(db) = self.idle_db() else { return true };
                let mut dests: Vec<(String, Dest)> =
                    db.move_targets(&schema).unwrap_or_default().into_iter().map(|d| (format!("move to database {d}"), Dest::Database(d))).collect();
                dests.extend(
                    (0..self.conns.len())
                        .filter(|&i| Some(i) != self.active)
                        .map(|i| (format!("copy to {} (original stays)", self.conns[i].name), Dest::Conn(i))),
                );
                if dests.is_empty() {
                    self.status = Err("no other database or connection to move it to".into());
                } else {
                    self.popup = Some(Popup::MoveTo { schema, table: name, dests, sel: 0 });
                }
            }
            ('F', Some((column, _))) if table => {
                // Say up front when this database can't, rather than after the table is typed.
                if let Some(Err(e)) = self.db.as_ref().map(|db| db.foreign_key_sql(&schema, &name, &column, "t")) {
                    self.status = err(e);
                    return true;
                }
                self.popup =
                    prompt(format!("{column} references (table or table(column)):"), String::new(), PendingOp::ForeignKey { schema, table: name, column })
            }
            ('d', column) if column.is_none() || table => {
                let Some(db) = self.idle_db() else { return true };
                let op = match &column {
                    None => db::Ddl::Drop { kind, schema: &schema, name: &name },
                    Some((col, _)) => db::Ddl::DropColumn { schema: &schema, table: &name, column: col },
                };
                match db.ddl_sql(&op) {
                    Ok(sql) => self.popup = Some(Popup::Confirm { message: format!("{sql}\n\nRun it? (y/n)"), action: ConfirmAction::RunSql(sql) }),
                    Err(e) => self.status = err(e),
                }
            }
            ('i', None) if table => {
                let Some(db) = self.idle_db() else { return true };
                match db.columns(&schema, &name) {
                    Ok(cols) => {
                        let names: Vec<String> = cols.into_iter().map(|(n, _)| n).collect();
                        let (sql, cursor) =
                            insert_sql(self.quote, &format!("{}.{}", db::quote_ident(self.quote, &schema), db::quote_ident(self.quote, &name)), &names);
                        self.edit_template(&sql, cursor);
                    }
                    Err(e) => self.status = err(e),
                }
            }
            ('K', None) => {
                let Some(db) = self.idle_db() else { return true };
                match db.object_ddl(kind, &schema, &name) {
                    Ok(value) => self.popup = Some(Popup::Value { column: name, value, tree: None }),
                    Err(e) => self.status = err(e),
                }
            }
            _ => return false,
        }
        true
    }

    /// Opens the new-table form, or the add-columns form for `adding` (schema, table).
    fn table_form(&mut self, adding: Option<(String, String)>) {
        let Some(db) = self.idle_db() else { return };
        let types = db.column_types();
        if types.is_empty() {
            self.status = Err("no table form for this database; write the statement in the editor".into());
            return;
        }
        let tables = self.objects.iter().filter(|o| o.kind == Kind::Table).map(|o| o.name.clone()).collect();
        self.popup = Some(Popup::TableForm(Box::new(TableForm::new(adding, types, tables))));
    }

    /// Switches the connection to database `d` (SQL Server's USE) and reloads the explorer.
    fn use_database(&mut self, d: usize) -> bool {
        let name = self.databases.0[d].clone();
        let Some(db) = self.idle_db() else { return false };
        let sql = format!("USE {}", db::quote_ident(db.quote(), &name));
        if let Err(e) = db.query(&sql) {
            self.status = err(e);
            return false;
        }
        if !self.reload_objects() {
            return false;
        }
        self.open_folders = BTreeSet::from([Kind::Table, Kind::View]);
        self.select_item(Item::Database(d));
        self.status = Ok(if self.objects.is_empty() {
            format!("using {name}: no tables yet (space d r refreshes after you create one)")
        } else {
            format!("using {name}")
        });
        true
    }

    /// a, r and d on the Databases folder or a database, like the object keys.
    fn on_database_key(&mut self, item: Item, key: KeyEvent) -> bool {
        let KeyCode::Char(c) = key.code else { return false };
        let prompt = |title: &str, text: &str, op| Some(Popup::ObjectPrompt { title: title.into(), input: input(text), op });
        match (item, c) {
            (Item::Databases, 'a') => self.popup = prompt("New database name:", "", PendingOp::CreateDatabase),
            (Item::Database(d), 'a') => {
                if self.databases.0[d] != self.databases.1 && !self.use_database(d) {
                    return true;
                }
                self.table_form(None);
            }
            (Item::Database(d), 'r') => {
                let name = self.databases.0[d].clone();
                self.popup = prompt(&format!("Rename database {name} to:"), &name, PendingOp::RenameDatabase { name: name.clone() });
            }
            (Item::Database(d), 'd') => {
                let name = &self.databases.0[d];
                let q = db::quote_ident(self.quote, name);
                // SQL Server won't drop the database a session is using.
                let sql = if *name == self.databases.1 { format!("USE master;\nDROP DATABASE {q}") } else { format!("DROP DATABASE {q}") };
                self.popup = Some(Popup::Confirm { message: format!("{sql}\n\nRun it? (y/n)"), action: ConfirmAction::RunSql(sql) });
            }
            _ => return false,
        }
        true
    }

    /// Runs the change a prompt asked for, `text` being what was typed.
    fn run_object_op(&mut self, op: &PendingOp, text: &str) {
        match op {
            PendingOp::MoveToFolder(names) => {
                let path = normalize_folder(text);
                for name in names {
                    match path.as_str() {
                        "" => self.settings.folders.remove(name),
                        p => self.settings.folders.insert(name.clone(), p.to_string()),
                    };
                }
                self.save_settings();
                let to = if path.is_empty() { "the top level".to_string() } else { path };
                self.status = Ok(format!("moved {} to {to}", names.join(", ")));
                if let Some(i) = self.conns.iter().position(|c| c.name == names[0]) {
                    self.reveal_conn(i);
                    self.select_item(Item::Conn(i));
                }
                return;
            }
            PendingOp::RenameFolder(old) => {
                self.rename_folder(old, &normalize_folder(text));
                return;
            }
            _ => {}
        }
        let q = |s: &str| db::quote_ident(self.quote, s);
        let database_sql = match op {
            PendingOp::CreateDatabase => Some(format!("CREATE DATABASE {}", q(text))),
            PendingOp::RenameDatabase { name } => Some(format!("ALTER DATABASE {} MODIFY NAME = {}", q(name), q(text))),
            PendingOp::ForeignKey { schema, table, column } => {
                let Some(db) = self.idle_db() else { return };
                match db.foreign_key_sql(schema, table, column, text) {
                    Ok(sql) => Some(sql),
                    Err(e) => {
                        self.status = err(e);
                        return;
                    }
                }
            }
            _ => None,
        };
        if let Some(sql) = database_sql {
            if self.idle_db().is_some() {
                self.execute(Some(sql));
            }
            return;
        }
        let (ddl, reselect) = match op {
            PendingOp::Rename { kind, schema, name } => (db::Ddl::Rename { kind: *kind, schema, name, to: text }, (*kind, text.into(), None)),
            PendingOp::RenameColumn { schema, table, column } => {
                (db::Ddl::RenameColumn { schema, table, column, to: text }, (Kind::Table, table.clone(), Some(text.into())))
            }
            PendingOp::Copy { schema, name } => (db::Ddl::Copy { schema, name, to: text }, (Kind::Table, text.into(), None)),
            PendingOp::CreateDatabase
            | PendingOp::RenameDatabase { .. }
            | PendingOp::ForeignKey { .. }
            | PendingOp::MoveToFolder(_)
            | PendingOp::RenameFolder(_) => unreachable!("handled above"),
            PendingOp::SetType { schema, table, column } => {
                (db::Ddl::SetType { schema, table, column, ty: text }, (Kind::Table, table.clone(), Some(column.clone())))
            }
        };
        let Some(db) = self.idle_db() else { return };
        match db.ddl_sql(&ddl) {
            Ok(sql) => {
                self.execute(Some(sql));
                if self.running.is_some() {
                    self.reselect = Some(reselect);
                }
            }
            Err(e) => self.status = err(e),
        }
    }

    // ---- query editor ----

    fn on_query(&mut self, key: KeyEvent) -> bool {
        if !self.settings.vim {
            // Plain editing: always insert; esc leaves the completion menu, else does what it does outside the editor.
            self.mode = Mode::Insert;
            if key.code == KeyCode::Esc && self.completion.is_none() {
                return false;
            }
            return self.on_insert(key);
        }
        if let Some(c) = self.completion.as_mut().filter(|c| c.nav) {
            let n = c.items.len();
            match key.code {
                KeyCode::Char('j') | KeyCode::Down => c.sel = (c.sel + 1) % n,
                KeyCode::Char('k') | KeyCode::Up => c.sel = (c.sel + n - 1) % n,
                KeyCode::Char('l') | KeyCode::Enter | KeyCode::Tab => {
                    self.mode = Mode::Insert;
                    return self.on_insert(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
                }
                KeyCode::Char('h') | KeyCode::Esc => self.completion = None,
                _ => {
                    self.completion = None;
                    return self.on_normal(key);
                }
            }
            return true;
        }
        match self.mode {
            Mode::Insert => self.on_insert(key),
            Mode::Visual | Mode::VisualLine => self.on_visual(key),
            Mode::Normal => self.on_normal(key),
        }
    }

    fn on_insert(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(c) = &mut self.completion {
            let n = c.items.len();
            match key.code {
                KeyCode::Tab | KeyCode::Enter => {
                    let (item, kind, prefix) = (c.items[c.sel].clone(), c.kinds[c.sel], c.prefix);
                    self.completion = None;
                    match kind {
                        CItem::Template(t) => self.expand_template(t, prefix),
                        CItem::Postfix(key) => _ = self.expand_postfix(key),
                        CItem::Word => {
                            (0..prefix).for_each(|_| _ = self.editor.delete_char());
                            self.editor.insert_str(item);
                            // Picking a table for a template variable moves on to the next one, like DataGrip.
                            if self.snippet.is_some() {
                                self.next_stop(true);
                            }
                        }
                    }
                    return true;
                }
                KeyCode::Down => c.sel = (c.sel + 1) % n,
                KeyCode::Char('j' | 'n') if ctrl => c.sel = (c.sel + 1) % n,
                KeyCode::Up => c.sel = (c.sel + n - 1) % n,
                KeyCode::Char('k' | 'p') if ctrl => c.sel = (c.sel + n - 1) % n,
                // vim: leave insert but keep the menu, so hjkl / enter drive it.
                KeyCode::Esc if self.settings.vim => {
                    c.nav = true;
                    self.mode = Mode::Normal;
                }
                KeyCode::Esc => self.completion = None,
                _ => return self.insert_key(key),
            }
            return true;
        }
        match key.code {
            // Tab / shift+Tab / enter move between a template's variables; esc ends it.
            KeyCode::Tab | KeyCode::Enter if self.snippet.is_some() => self.next_stop(true),
            KeyCode::BackTab if self.snippet.is_some() => self.next_stop(false),
            KeyCode::Tab if self.try_expand() => {}
            _ => {
                if key.code == KeyCode::Esc {
                    self.snippet = None;
                }
                return self.insert_key(key);
            }
        }
        true
    }

    /// Tab after a template abbreviation (`sel`) or a postfix (`orders.from`): expands it.
    fn try_expand(&mut self) -> bool {
        let (row, col) = self.editor.cursor();
        let line: Vec<char> = self.editor.lines()[row].chars().collect();
        let start = (0..col).rev().take_while(|&i| line[i].is_alphanumeric() || line[i] == '_' || line[i] == '.').last().unwrap_or(col);
        let word: String = line[start..col].iter().collect();
        if let Some(t) = snippet::TEMPLATES.iter().position(|t| t.abbr == word.to_lowercase() && t.offered(self.dialect, self.sql_dialect == Some("duckdb"))) {
            self.expand_template(t, word.chars().count());
            return true;
        }
        match word.rsplit_once('.') {
            Some((_, key)) if snippet::POSTFIX.iter().any(|(k, _)| *k == key) => {
                let key = snippet::POSTFIX.iter().find(|(k, _)| *k == key).map(|(k, _)| *k).unwrap_or("from");
                self.expand_postfix(key)
            }
            _ => false,
        }
    }

    /// Replaces `prefix` chars before the cursor with template `t` and starts filling its variables.
    fn expand_template(&mut self, t: usize, prefix: usize) {
        (0..prefix).for_each(|_| _ = self.editor.delete_char());
        let (r0, c0) = self.editor.cursor();
        let (text, mut stops, end) = snippet::expand(&snippet::TEMPLATES[t]);
        self.editor.insert_str(&text);
        let abs = |(dr, dc): (usize, usize)| (r0 + dr, if dr == 0 { c0 + dc } else { dc });
        stops.iter_mut().for_each(|s| s.spots.iter_mut().for_each(|p| *p = abs(*p)));
        stops.retain(|s| !s.spots.is_empty());
        self.snippet = Some(Snippet { stops, cur: 0, end: abs(end), entry_len: 0 });
        if self.snippet.as_ref().is_some_and(|s| s.stops.is_empty()) {
            self.next_stop(true);
        } else {
            self.enter_stop(0);
        }
    }

    /// `table.from|cfrom|afrom` before the cursor becomes a select from that table.
    fn expand_postfix(&mut self, key: &str) -> bool {
        let (row, col) = self.editor.cursor();
        let line: Vec<char> = self.editor.lines()[row].chars().collect();
        let start = (0..col).rev().take_while(|&i| line[i].is_alphanumeric() || line[i] == '_' || line[i] == '.').last().unwrap_or(col);
        let word: String = line[start..col].iter().collect();
        let Some((table, _)) = word.rsplit_once('.') else { return false };
        let short = table.rsplit('.').next().unwrap_or(table).to_lowercase();
        let columns: Vec<String> = self.column_index().iter().find(|(t, _)| t.to_lowercase() == short).map(|(_, c)| c.clone()).unwrap_or_default();
        let Some((text, at)) = snippet::postfix(key, table, &columns) else { return false };
        // `select orders.from` already has its select.
        let before: String = line[..start].iter().collect();
        let (text, at, start) = match before.trim_end().to_lowercase().ends_with("select") {
            true => {
                let keep = before.trim_end().len() - "select".len();
                (text, at, before[..keep].chars().count())
            }
            false => (text, at, start),
        };
        (0..col - start).for_each(|_| _ = self.editor.delete_char());
        self.editor.insert_str(&text);
        self.editor.move_cursor(CursorMove::Jump(row as u16, (start + at) as u16));
        true
    }

    fn line_len(&self, row: usize) -> usize {
        self.editor.lines().get(row).map_or(0, |l| l.chars().count())
    }

    /// Moves every template position on `row` at or after `from` by `delta`, except the variable spot `except`.
    fn shift_spots(&mut self, row: usize, from: usize, delta: isize, except: (usize, usize)) {
        let Some(s) = &mut self.snippet else { return };
        let mv = |p: &mut (usize, usize)| {
            if p.0 == row && p.1 >= from {
                p.1 = (p.1 as isize + delta).max(0) as usize;
            }
        };
        for (si, stop) in s.stops.iter_mut().enumerate() {
            for (k, p) in stop.spots.iter_mut().enumerate() {
                if (si, k) != except {
                    mv(p);
                }
            }
        }
        mv(&mut s.end);
    }

    /// Writes `value` over the `old` chars at spot `k` of variable `si`.
    fn replace_spot(&mut self, si: usize, k: usize, old: usize, value: &str) {
        let Some((row, col)) = self.snippet.as_ref().map(|s| s.stops[si].spots[k]) else { return };
        self.editor.cancel_selection();
        self.editor.move_cursor(CursorMove::Jump(row as u16, col as u16));
        if old > 0 {
            self.editor.start_selection();
            (0..old).for_each(|_| self.editor.move_cursor(CursorMove::Forward));
        }
        self.editor.insert_str(value);
        self.shift_spots(row, col + old, value.chars().count() as isize - old as isize, (si, k));
    }

    /// The current text of variable `name`, if the template has it.
    fn stop_value(&self, name: &str) -> Option<String> {
        let s = self.snippet.as_ref()?;
        let stop = s.stops.iter().find(|st| st.name == name)?;
        let (row, col) = *stop.spots.first()?;
        Some(self.editor.lines().get(row)?.chars().skip(col).take(stop.len).collect())
    }

    /// Puts the cursor on variable `i`: its default selected, or the list of tables or columns it takes.
    fn enter_stop(&mut self, i: usize) {
        let Some((fill, n)) = self.snippet.as_mut().map(|s| {
            s.cur = i;
            (s.stops[i].fill, s.stops[i].spots.len())
        }) else {
            return;
        };
        let table = ["table", "table_name"].iter().find_map(|n| self.stop_value(n)).filter(|t| !t.is_empty());
        let columns = |me: &mut Self| -> Vec<String> {
            let t = table.as_deref().map(|t| t.rsplit('.').next().unwrap_or(t).trim_matches('"').to_lowercase()).unwrap_or_default();
            me.column_index().iter().find(|(name, _)| name.to_lowercase() == t).map(|(_, c)| c.clone()).unwrap_or_default()
        };
        if fill == snippet::Fill::Columns {
            let value = columns(self).join(", ");
            let old = self.snippet.as_ref().map_or(0, |s| s.stops[i].len);
            for k in 0..n {
                self.replace_spot(i, k, old, &value);
            }
            if let Some(s) = &mut self.snippet {
                s.stops[i].len = value.chars().count();
            }
        }
        let Some(((row, col), len)) = self.snippet.as_ref().map(|s| (s.stops[i].spots[0], s.stops[i].len)) else { return };
        self.editor.cancel_selection();
        self.editor.move_cursor(CursorMove::Jump(row as u16, col as u16));
        if len > 0 {
            self.editor.start_selection();
            (0..len).for_each(|_| self.editor.move_cursor(CursorMove::Forward));
        }
        let line = self.line_len(row);
        if let Some(s) = &mut self.snippet {
            s.entry_len = line;
        }
        let items: Vec<String> = match fill {
            snippet::Fill::Table => self.objects.iter().filter(|o| o.kind.is_relation()).map(|o| o.name.clone()).collect(),
            snippet::Fill::Complete => columns(self),
            _ => vec![],
        };
        self.completion = (!items.is_empty()).then(|| Completion { kinds: vec![CItem::Word; items.len()], items, sel: 0, prefix: 0, nav: false });
    }

    /// Takes what was typed into the current variable (copying it to its other spots) and goes to the next or
    /// previous one; past the last, the cursor goes to the template's end and filling in is over.
    fn next_stop(&mut self, forward: bool) {
        let Some((i, (row, col), old, entry, n)) = self
            .snippet
            .as_ref()
            .map(|s| (s.cur, s.stops.get(s.cur).map_or(s.end, |st| st.spots[0]), s.stops.get(s.cur).map_or(0, |st| st.len), s.entry_len, s.stops.len()))
        else {
            return;
        };
        self.editor.cancel_selection();
        self.completion = None;
        if i < n {
            let new = (old as isize + self.line_len(row) as isize - entry as isize).max(0) as usize;
            let value: String = self.editor.lines()[row].chars().skip(col).take(new).collect();
            self.shift_spots(row, col + old, new as isize - old as isize, (i, 0));
            let spots = self.snippet.as_ref().map_or(0, |s| s.stops[i].spots.len());
            for k in 1..spots {
                self.replace_spot(i, k, old, &value);
            }
            if let Some(s) = &mut self.snippet {
                s.stops[i].len = new;
            }
        }
        match (forward, i + 1 < n) {
            (true, true) => self.enter_stop(i + 1),
            (false, _) => self.enter_stop(i.saturating_sub(1)),
            (true, false) => {
                let end = self.snippet.take().map_or((row, col), |s| s.end);
                self.editor.move_cursor(CursorMove::Jump(end.0 as u16, end.1 as u16));
            }
        }
    }

    fn insert_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let plain_j = key.code == KeyCode::Char('j') && key.modifiers.is_empty() && self.settings.vim;
        if plain_j && self.insert_j.take().is_some_and(|t| t.elapsed() <= JJ_TIMEOUT) {
            _ = self.editor.delete_char();
            self.mode = Mode::Normal;
            self.completion = None;
            self.snippet = None;
            return true;
        }
        self.insert_j = plain_j.then(Instant::now);
        match key.code {
            KeyCode::Esc if self.settings.vim => self.mode = Mode::Normal,
            KeyCode::Char('a') if ctrl => self.editor.select_all(),
            KeyCode::Char('c') if ctrl => {
                self.editor.copy();
                let text = self.editor.yank_text();
                self.copy(text);
            }
            KeyCode::Char('v') if ctrl => self.paste_system(),
            _ => _ = self.editor.input(key),
        }
        let typed = matches!(key.code, KeyCode::Char(_) if !ctrl) || key.code == KeyCode::Backspace;
        self.completion = if typed { self.complete() } else { None };
        true
    }

    /// Column names per relation, loaded once per connection for autocomplete.
    fn column_index(&mut self) -> &[(String, Vec<String>)] {
        if self.all_columns.is_none()
            && let Some(db) = self.db.as_mut()
        {
            self.all_columns = Some(load_columns(&mut **db, &self.objects));
        }
        self.all_columns.as_deref().unwrap_or_default()
    }

    fn complete(&mut self) -> Option<Completion> {
        let (row, col) = self.editor.cursor();
        let line: Vec<char> = self.editor.lines()[row].chars().collect();
        let start = (0..col).rev().take_while(|&i| line[i].is_alphanumeric() || line[i] == '_' || line[i] == '.').last().unwrap_or(col);
        let word: String = line[start..col].iter().collect();
        let (qual, prefix) = match word.rsplit_once('.') {
            Some((q, p)) => (Some(q.rsplit('.').next().unwrap().to_lowercase()), p.to_string()),
            None => (None, word),
        };
        if qual.is_none() && prefix.chars().count() < 2 {
            return None;
        }
        let lower = prefix.to_lowercase();
        let lowercase_kw = prefix.chars().all(|c| !c.is_uppercase());
        let mut cands: Vec<String> = vec![];
        let names: Vec<String> = self.objects.iter().filter(|n| n.kind.is_relation() || n.kind == Kind::Function).map(|n| n.name.clone()).collect();
        let sql = self.editor.lines().join(" ").to_lowercase();
        let used: BTreeSet<&str> = sql.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
        // Aliases: `invoice i` / `invoice as i` makes `i.` complete invoice's columns.
        let toks: Vec<&str> = sql.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|t| !t.is_empty()).collect();
        let is_table = |t: &str| self.objects.iter().any(|o| o.kind.is_relation() && o.name.to_lowercase() == t);
        let qual = qual.map(|q| {
            (1..toks.len())
                .filter(|&i| toks[i] == q)
                .find_map(|i| [i - 1, i.wrapping_sub(2)].into_iter().find(|&j| j < i && (j + 1 == i || toks[j + 1] == "as") && is_table(toks[j])))
                .map_or(q.clone(), |j| toks[j].to_string())
        });
        let index = self.column_index();
        // Only columns of tables the query names; every table's when it names none yet.
        let in_query = |t: &String| used.contains(t.to_lowercase().as_str());
        let any_used = index.iter().any(|(t, _)| in_query(t));
        match &qual {
            Some(q) => cands.extend(index.iter().filter(|(t, _)| t.to_lowercase() == *q).flat_map(|(_, c)| c.iter().cloned())),
            None => {
                cands.extend(index.iter().filter(|(t, _)| !any_used || in_query(t)).flat_map(|(_, c)| c.iter().cloned()));
                cands.extend(names);
                cands.extend(KEYWORDS.iter().map(|k| if lowercase_kw { k.to_lowercase() } else { k.to_string() }));
            }
        }
        let mut seen = BTreeSet::new();
        let words: Vec<String> =
            cands.into_iter().filter(|c| c.to_lowercase().starts_with(&lower) && c.to_lowercase() != lower && seen.insert(c.clone())).take(50).collect();
        // Templates first (an exact abbreviation on top, so Tab expands it), like snippets in LazyVim's menu.
        let mut items = vec![];
        let mut kinds = vec![];
        match &qual {
            None => {
                let mut ts: Vec<usize> = (0..snippet::TEMPLATES.len())
                    .filter(|&i| {
                        snippet::TEMPLATES[i].abbr.starts_with(&lower) && snippet::TEMPLATES[i].offered(self.dialect, self.sql_dialect == Some("duckdb"))
                    })
                    .collect();
                ts.sort_by_key(|&i| snippet::TEMPLATES[i].abbr != lower);
                for i in ts {
                    items.push(format!("{}  {}", snippet::TEMPLATES[i].abbr, snippet::TEMPLATES[i].desc));
                    kinds.push(CItem::Template(i));
                }
            }
            Some(q) if self.objects.iter().any(|o| o.kind.is_relation() && o.name.to_lowercase() == *q) => {
                for (k, desc) in snippet::POSTFIX.iter().filter(|(k, _)| k.starts_with(&lower)) {
                    items.push(format!("{k}  {}", desc.replace("TABLE", q)));
                    kinds.push(CItem::Postfix(k));
                }
            }
            _ => {}
        }
        kinds.extend(words.iter().map(|_| CItem::Word));
        items.extend(words);
        (!items.is_empty()).then(|| Completion { items, kinds, sel: 0, prefix: prefix.chars().count(), nav: false })
    }

    /// Cursor motions shared by normal, visual and operator-pending modes. Returns false if `key` isn't one.
    fn motion(&mut self, key: KeyEvent) -> bool {
        let e = &mut self.editor;
        let m = match key.code {
            KeyCode::Char('h') | KeyCode::Left => CursorMove::Back,
            KeyCode::Char('j') | KeyCode::Down => CursorMove::Down,
            KeyCode::Char('k') | KeyCode::Up => CursorMove::Up,
            KeyCode::Char('l') | KeyCode::Right => CursorMove::Forward,
            KeyCode::Char('w' | 'W') => CursorMove::WordForward,
            KeyCode::Char('b' | 'B') => CursorMove::WordBack,
            KeyCode::Char('e' | 'E') => CursorMove::WordEnd,
            KeyCode::Char('0') | KeyCode::Home => CursorMove::Head,
            KeyCode::Char('$') | KeyCode::End => CursorMove::End,
            KeyCode::Char('G') => CursorMove::Bottom,
            KeyCode::Char('}') => CursorMove::ParagraphForward,
            KeyCode::Char('{') => CursorMove::ParagraphBack,
            KeyCode::Char('^') => {
                first_non_blank(e);
                return true;
            }
            KeyCode::Char(c @ (';' | ',')) => {
                if let Some((kind, ch)) = self.last_find {
                    let kind = if c == ',' { flip_find(kind) } else { kind };
                    self.find(kind, ch, None);
                }
                return true;
            }
            _ => return false,
        };
        e.move_cursor(m);
        true
    }

    /// f/F/t/T on the current line, moving the cursor or applying an operator up to the target.
    fn find(&mut self, kind: char, c: char, op: Option<Op>) {
        let (row, col) = self.editor.cursor();
        let line: Vec<char> = self.editor.lines()[row].chars().collect();
        let Some(target) = find_char(&line, col, c, kind) else { return };
        let Some(op) = op else {
            return self.editor.move_cursor(CursorMove::Jump(row as u16, target as u16));
        };
        self.editor.start_selection();
        // Forward finds include the target char; backward ones stop before the cursor.
        let end = if matches!(kind, 'f' | 't') { target + 1 } else { target };
        self.editor.move_cursor(CursorMove::Jump(row as u16, end as u16));
        self.apply_op(op);
    }

    /// Ends of the text object `c` (around or inner) at the cursor, as (row, col), the end exclusive.
    fn object_range(&self, c: char, around: bool) -> Option<((u16, u16), (u16, u16))> {
        let (row, col) = self.editor.cursor();
        let lines = self.editor.lines();
        // Brackets may span lines, so they search the whole buffer; words and quotes stay on the line, as in vim.
        let (text, first_row) = if matches!(c, '(' | ')' | 'b' | '[' | ']' | '{' | '}' | 'B') {
            (lines.join("\n").chars().collect::<Vec<char>>(), 0)
        } else {
            (lines[row].chars().collect(), row)
        };
        let start: usize = lines[first_row..row].iter().map(|l| l.chars().count() + 1).sum();
        // A char offset into `text` as (row, col).
        let pos = |mut at: usize| {
            let mut r = first_row;
            while r + 1 < lines.len() && at > lines[r].chars().count() {
                at -= lines[r].chars().count() + 1;
                r += 1;
            }
            (r as u16, at as u16)
        };
        text_object(&text, start + col, c, around).map(|(s, e)| (pos(s), pos(e)))
    }

    /// `ds` (new = None) or `cs`: removes the pair `old` around the cursor, putting `new` in its place.
    fn rewrap(&mut self, old: char, new: Option<(char, char)>) {
        let Some((s, e)) = self.object_range(old, true) else { return };
        let (s, e) = ((s.0 as usize, s.1 as usize), (e.0 as usize, e.1 as usize));
        rewrite_lines(&mut self.editor, |l| surround(l, s, e, true, new));
        self.replaced = Some(self.editor.lines().to_vec());
        self.editor.move_cursor(CursorMove::Jump(s.0 as u16, s.1 as u16));
    }

    fn apply_op(&mut self, op: Op) {
        let e = &mut self.editor;
        match op {
            Op::Delete => _ = e.cut(),
            Op::Change => {
                e.cut();
                self.mode = Mode::Insert;
            }
            Op::Surround => self.pending = Some(Pending::Surround),
            Op::Yank => {
                let start = e.selection_range().map(|(s, _)| s);
                e.copy();
                e.cancel_selection();
                if let Some((r, c)) = start {
                    e.move_cursor(CursorMove::Jump(r as u16, c as u16));
                }
                let text = e.yank_text();
                self.copy(text);
            }
        }
    }

    fn on_operator(&mut self, op: Op, key: KeyEvent) {
        let KeyCode::Char(c) = key.code else { return };
        let e = &mut self.editor;
        let last_row = e.lines().len() - 1;
        match c {
            's' if op == Op::Yank => self.pending = Some(Pending::Op(Op::Surround)),
            's' if op != Op::Surround => self.pending = Some(Pending::Unwrap(op == Op::Change)),
            _ if c == ['d', 'c', 'y', 's'][op as usize] => {
                if matches!(op, Op::Change | Op::Surround) {
                    first_non_blank(e);
                    e.start_selection();
                    e.move_cursor(CursorMove::End);
                } else {
                    select_line(e);
                }
                self.apply_op(op);
            }
            'j' | 'k' => {
                if c == 'k' {
                    e.move_cursor(CursorMove::Up);
                }
                e.move_cursor(CursorMove::Head);
                e.start_selection();
                e.move_cursor(CursorMove::Down);
                e.move_cursor(CursorMove::End);
                if e.cursor().0 < last_row {
                    e.move_cursor(CursorMove::Forward);
                }
                self.apply_op(op);
            }
            'G' => {
                e.move_cursor(CursorMove::Head);
                e.start_selection();
                e.move_cursor(CursorMove::Bottom);
                e.move_cursor(CursorMove::End);
                self.apply_op(op);
            }
            'i' | 'a' => self.pending = Some(Pending::Object(op, c == 'a')),
            'f' | 'F' | 't' | 'T' => self.pending = Some(Pending::Find(c, Some(op))),
            _ => {
                self.editor.start_selection();
                if !self.motion(key) {
                    self.editor.cancel_selection();
                    return;
                }
                // `e` is inclusive in vim; `cw` behaves like `ce`.
                if matches!(c, 'e' | 'E') {
                    self.editor.move_cursor(CursorMove::Forward);
                }
                self.apply_op(op);
            }
        }
    }

    fn on_normal(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if !ctrl && key.code == KeyCode::Char('u') {
            self.undo();
            return true;
        }
        if ctrl {
            match key.code {
                KeyCode::Char('r' | 'y') => _ = self.editor.redo(),
                KeyCode::Char('z') => self.undo(),
                _ => return false,
            }
            return true;
        }
        if key.code == KeyCode::Char(',') {
            self.pending = Some(Pending::Comma);
            return true;
        }
        if self.motion(key) {
            return true;
        }
        let e = &mut self.editor;
        match key.code {
            KeyCode::Char('i') => {}
            KeyCode::Char('a') => e.move_cursor(CursorMove::Forward),
            KeyCode::Char('I') => first_non_blank(e),
            KeyCode::Char('A') => e.move_cursor(CursorMove::End),
            KeyCode::Char('o') => {
                e.move_cursor(CursorMove::End);
                e.insert_newline();
            }
            KeyCode::Char('O') => {
                e.move_cursor(CursorMove::Head);
                e.insert_newline();
                e.move_cursor(CursorMove::Up);
            }
            KeyCode::Char('C') => _ = e.delete_line_by_end(),
            KeyCode::Char('s') => _ = e.delete_next_char(),
            _ => {
                match key.code {
                    KeyCode::Char('x') | KeyCode::Delete => _ = e.delete_next_char(),
                    KeyCode::Char('X') => _ = e.delete_char(),
                    KeyCode::Char('D') => _ = e.delete_line_by_end(),
                    KeyCode::Char('p') => {
                        e.move_cursor(CursorMove::Forward);
                        e.paste();
                    }
                    KeyCode::Char('P') => _ = e.paste(),
                    KeyCode::Char('J') => {
                        let row = e.cursor().0;
                        rewrite_lines(e, |l| {
                            if row + 1 < l.len() {
                                let next = l.remove(row + 1);
                                l[row] = format!("{} {}", l[row].trim_end(), next.trim_start());
                            }
                        });
                    }
                    KeyCode::Char('~') => {
                        let (row, col) = e.cursor();
                        rewrite_lines(e, |l| {
                            l[row] = l[row].chars().enumerate().map(|(i, c)| if i == col { toggle_case(c) } else { c }).collect();
                        });
                        e.move_cursor(CursorMove::Forward);
                    }
                    KeyCode::Char('v') => {
                        e.start_selection();
                        self.mode = Mode::Visual;
                    }
                    KeyCode::Char('V') => {
                        self.line_anchor = e.cursor().0;
                        self.mode = Mode::VisualLine;
                        self.select_lines();
                    }
                    KeyCode::Char('g') => self.pending = Some(Pending::G),
                    KeyCode::Char('d') => self.pending = Some(Pending::Op(Op::Delete)),
                    KeyCode::Char('c') => self.pending = Some(Pending::Op(Op::Change)),
                    KeyCode::Char('y') => self.pending = Some(Pending::Op(Op::Yank)),
                    KeyCode::Char(c @ ('f' | 'F' | 't' | 'T')) => self.pending = Some(Pending::Find(c, None)),
                    KeyCode::Char('r') => self.pending = Some(Pending::Replace),
                    KeyCode::Char('>') => self.pending = Some(Pending::Indent(true)),
                    KeyCode::Char('<') => self.pending = Some(Pending::Indent(false)),
                    KeyCode::Char('/') => self.popup = Some(Popup::Search(input(""))),
                    KeyCode::Char('n') => self.search_next(true),
                    KeyCode::Char('N') => self.search_next(false),
                    KeyCode::Char('*') => {
                        let (row, col) = e.cursor();
                        let line: Vec<char> = e.lines()[row].chars().collect();
                        if let Some((s, end)) = text_object(&line, col, 'w', false) {
                            let word: String = line[s..end].iter().collect();
                            self.search(&format!(r"\b{}\b", regex_escape(&word)));
                        }
                    }
                    KeyCode::Enter => self.execute(None),
                    KeyCode::Backspace => self.open_queries(false),
                    _ => return false,
                }
                return true;
            }
        }
        // Every arm above that falls through here enters insert mode.
        self.mode = Mode::Insert;
        true
    }

    fn search(&mut self, pattern: &str) {
        if let Err(e) = self.editor.set_search_pattern(pattern) {
            self.status = Err(format!("bad pattern: {e}"));
            return;
        }
        self.search_next(true);
    }

    fn search_next(&mut self, forward: bool) {
        if self.editor.search_pattern().is_none() {
            return;
        }
        let found = if forward { self.editor.search_forward(false) } else { self.editor.search_back(false) };
        if !found {
            self.status = Err("pattern not found".into());
        }
    }

    fn selected_rows(&self) -> Option<(usize, usize)> {
        self.editor.selection_range().map(|((r1, _), (r2, _))| (r1, r2))
    }

    /// Selects whole lines from `line_anchor` to the cursor's line, in either direction, like vim's V.
    fn select_lines(&mut self) {
        let (anchor, row) = (self.line_anchor, self.editor.cursor().0);
        let len = |r: usize| self.editor.lines().get(r).map_or(0, |l| l.chars().count()) as u16;
        let (from, to) = if row >= anchor { ((anchor, 0), (row, len(row))) } else { ((anchor, len(anchor)), (row, 0)) };
        self.editor.cancel_selection();
        self.editor.move_cursor(CursorMove::Jump(from.0 as u16, from.1));
        self.editor.start_selection();
        self.editor.move_cursor(CursorMove::Jump(to.0 as u16, to.1));
    }

    fn comment_selection(&mut self) {
        if let Some((r1, r2)) = self.selected_rows() {
            self.editor.cancel_selection();
            rewrite_lines(&mut self.editor, |l| toggle_comment(&mut l[r1..=r2]));
            self.mode = Mode::Normal;
        }
    }

    fn on_visual(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            // ctrl+c leaves visual mode like vim's; other ctrl keys must not act as their plain letter (ctrl+c was `c`, change).
            if key.code != KeyCode::Char('c') {
                return false;
            }
            self.editor.cancel_selection();
            self.mode = Mode::Normal;
            return true;
        }
        let line = self.mode == Mode::VisualLine;
        if key.code == KeyCode::Char(',') {
            self.pending = Some(Pending::Comma);
            return true;
        }
        if self.motion(key) {
            if line {
                self.select_lines();
            }
            return true;
        }
        match key.code {
            KeyCode::Esc => self.editor.cancel_selection(),
            KeyCode::Char('v') if !line => self.editor.cancel_selection(),
            KeyCode::Char('V') if line => self.editor.cancel_selection(),
            KeyCode::Char('v') => self.mode = Mode::Visual,
            // `vs`: split the query and results side by side, focusing the new empty right half.
            KeyCode::Char('s') if !line && self.split.is_none() && self.running.is_none() => {
                self.editor.cancel_selection();
                self.mode = Mode::Normal;
                self.split = Some((Side::default(), false));
                self.swap_side();
                return true;
            }
            KeyCode::Char('V') => {
                // From v, the line the selection started on is the end the cursor isn't on.
                let cur = self.editor.cursor().0;
                self.line_anchor = self.selected_rows().map_or(cur, |(r1, r2)| if cur == r1 { r2 } else { r1 });
                self.mode = Mode::VisualLine;
                self.select_lines();
            }
            KeyCode::Char('y') => self.apply_op(Op::Yank),
            KeyCode::Char('d' | 'x') => self.apply_op(Op::Delete),
            KeyCode::Char('c') => {
                self.apply_op(Op::Change);
                return true;
            }
            KeyCode::Char(c @ ('>' | '<')) => {
                if let Some((r1, r2)) = self.selected_rows() {
                    self.editor.cancel_selection();
                    rewrite_lines(&mut self.editor, |l| indent(&mut l[r1..=r2], c == '>'));
                }
            }
            KeyCode::Char('g') => {
                self.pending = Some(Pending::G);
                return true;
            }
            KeyCode::Char('S') => {
                self.pending = Some(Pending::Surround);
                return true;
            }
            KeyCode::Enter => {
                let sql = self.selected_text();
                self.editor.cancel_selection();
                self.execute(sql);
            }
            _ => return matches!(key.code, KeyCode::Char(_)), // swallow stray letters so they don't jump panes
        }
        if !self.editor.is_selecting() {
            self.mode = Mode::Normal;
        }
        true
    }

    fn selected_text(&self) -> Option<String> {
        let ((r1, c1), (r2, c2)) = self.editor.selection_range()?;
        let lines = self.editor.lines();
        let mut out = String::new();
        for (r, line) in lines.iter().enumerate().take(r2 + 1).skip(r1) {
            let start = if r == r1 { c1 } else { 0 };
            let end = if r == r2 { c2 } else { line.chars().count() };
            out.extend(line.chars().skip(start).take(end.saturating_sub(start)));
            if r != r2 {
                out.push('\n');
            }
        }
        Some(out)
    }

    // ---- results ----

    fn result(&self) -> Option<&ResultSet> {
        self.results.get(self.res_tab)
    }

    fn table(&self) -> &Table {
        self.result().map_or(&NO_TABLE, |r| &r.table)
    }

    /// Shows result tab `i` with fresh view state.
    fn select_tab(&mut self, i: usize) {
        self.res_tab = i;
        self.sort = None;
        self.res_filter.clear();
        self.res_filtering = false;
        self.apply_res_filter();
        (self.res_col, self.res_col_off) = (0, 0);
    }

    fn apply_res_filter(&mut self) {
        let needle = self.res_filter.to_lowercase();
        let rows = &self.table().rows;
        let mut res_rows: Vec<usize> =
            (0..rows.len()).filter(|&i| needle.is_empty() || rows[i].iter().any(|c| db::shown(c).to_lowercase().contains(&needle))).collect();
        if let Some((col, asc)) = self.sort {
            res_rows.sort_by(|&a, &b| {
                let (x, y) = (&rows[a][col], &rows[b][col]);
                let ord = match (x.parse::<f64>(), y.parse::<f64>()) {
                    (Ok(x), Ok(y)) => x.total_cmp(&y),
                    _ => x.cmp(y),
                };
                if asc { ord } else { ord.reverse() }
            });
        }
        self.res_rows = res_rows;
        (self.res_sel, self.res_off) = (0, 0);
    }

    fn column_matches(&self, needle: &str) -> Vec<usize> {
        let headers = &self.table().headers;
        (0..headers.len()).filter(|&i| fuzzy(needle, &headers[i])).collect()
    }

    /// The table the current result came from: the relation after the first FROM, if it is in the explorer.
    fn result_source(&self) -> Option<(String, String)> {
        let sql = &self.result()?.sql;
        // The parser knows aliases, joins and subqueries; the word after FROM is the fallback where it can't parse.
        let (schema, name) = match self.sql_dialect.and_then(|d| select_source(sql, d)) {
            Some(found) => found?,
            None => {
                let tokens: Vec<&str> = sql.split_whitespace().collect();
                let from = tokens.iter().position(|t| t.eq_ignore_ascii_case("from"))?;
                let parts: Vec<String> =
                    tokens.get(from + 1)?.trim_end_matches([';', ',', ')']).split('.').map(|p| p.trim_matches(['"', '`', '[', ']']).to_string()).collect();
                match parts.as_slice() {
                    [name] => (None, name.clone()),
                    [.., schema, name] => (Some(schema.clone()), name.clone()),
                    [] => return None,
                }
            }
        };
        let (schema, name) = (schema.map(|s| s.to_lowercase()), name.to_lowercase());
        let o = self
            .objects
            .iter()
            .find(|o| o.kind.is_relation() && o.name.to_lowercase() == *name && schema.as_ref().is_none_or(|s| o.schema.to_lowercase() == *s))?;
        Some((o.schema.clone(), o.name.clone()))
    }

    /// Selects the row the cursor's foreign key points to (o), or the rows whose keys point at this cell (O), like sqlit.
    fn follow_key(&mut self, incoming: bool) {
        let Some(&r) = self.res_rows.get(self.res_sel) else {
            self.status = Err("no results".into());
            return;
        };
        let Some((schema, table)) = self.result_source() else {
            self.status = Err("can't tell which table these rows come from".into());
            return;
        };
        let Some(db) = self.idle_db() else { return };
        let keys = match db.foreign_keys() {
            Ok(k) => k,
            Err(e) => return self.status = err(e),
        };
        let q = self.quote;
        let t = self.table();
        let (headers, row, column) = (&t.headers, &t.rows[r], &t.headers[self.res_col]);
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let mut choices = vec![];
        // Composite keys come as consecutive rows sharing a name.
        for key in keys.chunk_by(|a, b| a.name == b.name && a.schema == b.schema && a.table == b.table) {
            let (here, there) = key_ends(&key[0], incoming);
            if !same(here.0, &schema) || !same(here.1, &table) || !key.iter().any(|k| same(key_ends(k, incoming).0.2, column)) {
                continue;
            }
            let mut conds = vec![];
            for k in key {
                let (here, there) = key_ends(k, incoming);
                match headers.iter().position(|h| same(h, here.2)).map(|i| row[i].as_str()) {
                    Some(db::NULL) => return self.status = Err(format!("{} is NULL: no row to go to", here.2)),
                    Some(v) => conds.push(format!("{} = {}", db::quote_ident(q, there.2), db::lit(v))),
                    None => return self.status = Err(format!("the results lack {}, part of the key", here.2)),
                }
            }
            let target = format!("{}.{}", db::quote_ident(q, there.0), db::quote_ident(q, there.1));
            let cols: Vec<&str> = key.iter().map(|k| key_ends(k, incoming).1.2).collect();
            choices.push((format!("{} ({})", there.1, cols.join(", ")), format!("SELECT * FROM {target} WHERE {}", conds.join(" AND "))));
        }
        match choices.len() {
            0 if incoming => self.status = Err(format!("no foreign key references {table}.{column}")),
            0 => self.status = Err(format!("{column} is not a foreign key")),
            1 => self.run_follow(choices.remove(0).1),
            _ => self.popup = Some(Popup::Follow { title: format!(" Rows referencing {column} "), choices, sel: 0 }),
        }
    }

    fn run_follow(&mut self, sql: String) {
        self.set_query(&sql);
        self.doc_name = None;
        self.execute(Some(sql));
    }

    /// Writes an UPDATE (u), DELETE (d) or INSERT (i) for the cursor row into the editor for review, like sqlit.
    fn write_dml(&mut self, kind: char) {
        let Some(&r) = self.res_rows.get(self.res_sel) else {
            self.status = Err("no results".into());
            return;
        };
        let source = self.result_source();
        let pk = match (&source, self.db.as_mut()) {
            (Some((schema, name)), Some(db)) => db.primary_key(schema, name).unwrap_or_default(),
            _ => vec![],
        };
        let t = self.table();
        let headers = &t.headers;
        let column = &headers[self.res_col];
        if kind == 'u' && pk.iter().any(|k| k.eq_ignore_ascii_case(column)) {
            self.status = Err("cannot edit a primary key column".into());
            return;
        }
        let q = self.quote;
        let table = source.as_ref().map_or("<table>".into(), |(s, n)| format!("{}.{}", db::quote_ident(q, s), db::quote_ident(q, n)));
        // Match on the primary key when the result has all of it, else on every column.
        let key_cols: Vec<usize> = pk.iter().filter_map(|k| headers.iter().position(|h| h.eq_ignore_ascii_case(k))).collect();
        let key_cols = if !key_cols.is_empty() && key_cols.len() == pk.len() { key_cols } else { (0..headers.len()).collect() };
        let row = &t.rows[r];
        let cond = |i: usize| match row[i].as_str() {
            db::NULL => format!("{} IS NULL", db::quote_ident(q, &headers[i])),
            v => format!("{} = {}", db::quote_ident(q, &headers[i]), db::lit(v)),
        };
        let wh = key_cols.into_iter().map(cond).collect::<Vec<_>>().join(" AND ");
        let (sql, cursor) = match kind {
            'u' => {
                let head = format!("UPDATE {table} SET {} = '", db::quote_ident(q, column));
                (format!("{head}' WHERE {wh};"), head.chars().count())
            }
            'd' => {
                let sql = format!("DELETE FROM {table} WHERE {wh};");
                let n = sql.chars().count() - 1;
                (sql, n)
            }
            _ => insert_sql(q, &table, headers),
        };
        let found = source.is_some();
        self.edit_template(&sql, cursor);
        if !found {
            self.status = Ok("couldn't tell the table: replace <table>, then run".into());
        }
    }

    /// Puts generated DML into the editor in insert mode, with the cursor at char `cursor` of its first line, for review.
    fn edit_template(&mut self, sql: &str, cursor: usize) {
        self.set_query(sql);
        self.doc_name = None;
        self.editor.move_cursor(CursorMove::Jump(0, cursor as u16));
        self.focus(Pane::Query);
        self.mode = Mode::Insert;
        self.status = Ok("review, then ctrl+enter (or esc, enter) to run".into());
    }

    /// The visible (filtered, sorted) rows as CSV (c), JSON (j) or Markdown (m).
    fn export_text(&self, fmt: char) -> Option<String> {
        let t = self.table();
        table_text(&t.headers, self.res_rows.iter().map(|&i| &t.rows[i]), fmt)
    }

    /// Asks where to export the results in the format with menu key `key`.
    fn open_export(&mut self, key: char) {
        let ext = match db::FORMATS.iter().find(|f| f.key == key) {
            Some(f) => f.ext,
            None if key == 'm' => "md",
            None => return,
        };
        if self.result().is_none() {
            self.status = Err("nothing to export".into());
            return;
        }
        let name = self.result_source().map_or("results".into(), |(_, n)| n);
        let path = format!("{name}-{}.{ext}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
        self.popup = Some(Popup::Export { fmt_key: key, input: input(&path) });
    }

    /// Writes the visible (filtered, sorted) rows to `path`.
    fn export(&mut self, key: char, path: &str) {
        let Some(r) = self.result() else { return };
        let rows = self.res_rows.iter().map(|&i| &r.table.rows[i]);
        let res = match db::FORMATS.iter().find(|f| f.key == key) {
            Some(fmt) => db::export(&r.table, &r.kinds, rows, fmt, path),
            None => std::fs::write(path, self.export_text('m').unwrap_or_default()).map(|()| self.res_rows.len()).map_err(Into::into),
        };
        self.status = match res {
            Ok(n) if r.more => {
                Ok(format!("exported the {n} loaded rows to {path}; the query returned more (sqlterm <connection> -f query.sql --format csv exports all)"))
            }
            Ok(n) => Ok(format!("exported {n} rows to {path}")),
            Err(e) => err(e),
        };
    }

    /// Bracketed paste: text for the focused input, else dropped files to import.
    fn on_paste(&mut self, text: String) {
        if let Some(Popup::ConnForm(form)) = &mut self.popup {
            let f = form.field();
            if let Some(v) = form.value_mut(f) {
                v.push_str(text.trim());
            }
            return;
        }
        if let Some(Popup::TableForm(form)) = &mut self.popup {
            // Tabs move between fields as typed; line breaks are dropped.
            for c in text.chars().filter(|c| !matches!(c, '\r' | '\n')) {
                form.on_key(KeyEvent::from(if c == '\t' { KeyCode::Tab } else { KeyCode::Char(c) }));
            }
            return;
        }
        if let Some(inp) = self.popup.as_mut().and_then(Popup::input_mut) {
            inp.insert_str(text.replace(['\r', '\n'], ""));
        } else if self.popup.is_none() && self.pane == Pane::Query && self.mode == Mode::Insert {
            // Terminals often paste line breaks as \r, which the editor would keep inside one line.
            self.editor.insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
        } else {
            self.import_files(&text);
        }
    }

    /// Whether the connection can import files: idle and DuckDB.
    fn can_import(&mut self) -> bool {
        let Some(db) = self.idle_db() else { return false };
        let duck = db.is_duckdb();
        if !duck {
            self.status = Err("importing files needs a DuckDB connection".into());
        }
        duck
    }

    /// Queues the data files among dropped or typed paths and asks for the first one's table name.
    fn import_files(&mut self, text: &str) {
        let paths = dropped_paths(text);
        let files: VecDeque<String> = paths.iter().filter(|p| std::path::Path::new(p).is_file() && db::format_for_path(p).is_some()).cloned().collect();
        if files.is_empty() {
            self.status = Err("pasted text isn't a data file (csv/tsv/json/ndjson/parquet/xlsx)".into());
        } else if self.can_import() {
            let skipped = paths.len() - files.len();
            self.import_queue = files;
            self.import_plan.clear();
            self.next_import();
            if skipped > 0 {
                self.status = Ok(format!("skipped {skipped} dropped path(s) that aren't data files"));
            }
        }
    }

    /// Asks for the next queued file's table name, or imports every named file once none are left.
    fn next_import(&mut self) {
        if let Some(path) = self.import_queue.front() {
            self.popup = Some(Popup::ImportName(input(&table_name(path))));
            return;
        }
        let plan = std::mem::take(&mut self.import_plan);
        let fmts: Vec<_> = plan.iter().filter_map(|(path, name)| Some((path, name, db::format_for_path(path)?))).collect();
        let exts: BTreeSet<&str> = fmts.iter().filter_map(|(_, _, fmt)| fmt.extension).collect();
        for ext in exts {
            let Some(db) = self.idle_db() else { return };
            if let Err(e) = db.query(&format!("INSTALL {ext}")).and_then(|_| db.query(&format!("LOAD {ext}"))) {
                self.status = err(e);
                return;
            }
        }
        let script: Vec<String> =
            fmts.iter().map(|(path, name, fmt)| format!("CREATE TABLE {} AS SELECT * FROM {}({})", db::ident(name), fmt.reader, db::lit(path))).collect();
        self.execute(Some(script.join(";\n")));
    }

    fn on_results(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // The record layout shows one row: j/k move between its fields, h/l between rows.
        if self.layout == TableLayout::Record && !ctrl {
            let fields = self.table().headers.len().saturating_sub(1);
            let rows = self.res_rows.len().saturating_sub(1);
            let moved = match key.code {
                KeyCode::Char('j') | KeyCode::Down => Some((self.res_sel, (self.res_col + 1).min(fields))),
                KeyCode::Char('k') | KeyCode::Up => Some((self.res_sel, self.res_col.saturating_sub(1))),
                KeyCode::Char('l') | KeyCode::Right => Some(((self.res_sel + 1).min(rows), self.res_col)),
                KeyCode::Char('h') | KeyCode::Left => Some((self.res_sel.saturating_sub(1), self.res_col)),
                _ => None,
            };
            if let Some((row, col)) = moved {
                (self.res_sel, self.res_col) = (row, col);
                return true;
            }
        }
        let last = self.res_rows.len().saturating_sub(1);
        let last_col = self.table().headers.len().saturating_sub(1);
        let tabs = self.results.len();
        let (page, half) = (self.res_height.max(1), (self.res_height / 2).max(1));
        match key.code {
            KeyCode::Char('d') if ctrl => self.res_sel = (self.res_sel + half).min(last),
            KeyCode::Char('u') if ctrl => self.res_sel = self.res_sel.saturating_sub(half),
            KeyCode::Char('f') if ctrl => self.res_sel = (self.res_sel + page).min(last),
            KeyCode::Char('b') if ctrl => self.res_sel = self.res_sel.saturating_sub(page),
            _ if ctrl => return false,
            KeyCode::Char('L' | ']') | KeyCode::Tab if tabs > 1 => self.select_tab((self.res_tab + 1) % tabs),
            KeyCode::Char('H' | '[') | KeyCode::BackTab if tabs > 1 => self.select_tab((self.res_tab + tabs - 1) % tabs),
            KeyCode::Char('j') | KeyCode::Down => self.res_sel = (self.res_sel + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => self.res_sel = self.res_sel.saturating_sub(1),
            KeyCode::Char('l' | 'w') | KeyCode::Right => self.res_col = (self.res_col + 1).min(last_col),
            KeyCode::Char('h' | 'b') | KeyCode::Left => self.res_col = self.res_col.saturating_sub(1),
            KeyCode::PageDown => self.res_sel = (self.res_sel + page).min(last),
            KeyCode::PageUp => self.res_sel = self.res_sel.saturating_sub(page),
            KeyCode::Char('G') | KeyCode::End => self.res_sel = last,
            KeyCode::Home => self.res_sel = 0,
            KeyCode::Char('0' | '^') => self.res_col = 0,
            KeyCode::Char('$') => self.res_col = last_col,
            KeyCode::Char('g') => self.pending = Some(Pending::ResultsG),
            KeyCode::Char('y') => self.pending = Some(Pending::ResultsY),
            KeyCode::Char('/') => self.res_filtering = true,
            KeyCode::Char('u') => self.write_dml('u'),
            KeyCode::Char('d') => self.write_dml('d'),
            KeyCode::Char('i') => self.write_dml('i'),
            KeyCode::Char('t') => self.next_layout(),
            KeyCode::Char('#') => {
                self.settings.number_format = !self.settings.number_format;
                self.save_settings();
                self.status = Ok(format!("number formatting {}", if self.settings.number_format { "on" } else { "off" }));
            }
            KeyCode::Char(c @ ('<' | '>')) => {
                let (col, step) = (self.res_col, if c == '>' { 2 } else { -2 });
                let drawn = self.res_widths.get(col).copied().unwrap_or(10);
                if let Some(r) = self.results.get_mut(self.res_tab)
                    && let Some(w) = r.widths.get_mut(col)
                {
                    // From the width set before, so presses between two redraws all count.
                    *w = Some((w.unwrap_or(drawn) as i64 + step).clamp(3, 200) as usize);
                }
            }
            KeyCode::Char('=') => {
                if let Some(r) = self.results.get_mut(self.res_tab) {
                    r.widths.iter_mut().for_each(|w| *w = None);
                    r.fit = !r.fit;
                    self.status = Ok(if r.fit { "columns fit their content (= again: back to at most 40 wide)" } else { "columns at most 40 wide" }.into());
                }
            }
            KeyCode::Char('|') => {
                let col = self.res_col;
                if let Some(r) = self.results.get_mut(self.res_tab) {
                    r.frozen = if r.frozen == col + 1 { 0 } else { col + 1 };
                    self.status = Ok(match r.frozen {
                        0 => "columns unfrozen".into(),
                        n => format!("first {n} column(s) frozen (| on the last of them unfreezes)"),
                    });
                }
            }
            KeyCode::Char('o') => self.follow_key(false),
            KeyCode::Char('O') => self.follow_key(true),
            KeyCode::Char('f' | 'F') if !self.table().headers.is_empty() => self.popup = Some(Popup::Columns { input: input(""), sel: 0 }),
            KeyCode::Char('s') if !self.table().headers.is_empty() => {
                let asc = self.sort != Some((self.res_col, true));
                self.sort = Some((self.res_col, asc));
                self.apply_res_filter();
            }
            KeyCode::Char('S') => {
                self.sort = None;
                self.apply_res_filter();
            }
            // First clears an error, revealing the tabs that ran before it, then the results.
            KeyCode::Char('x') if self.error.is_some() => self.error = None,
            KeyCode::Char('x') => {
                self.results.clear();
                self.res_sizing = None;
                self.select_tab(0);
            }
            KeyCode::Char('v' | 'V') | KeyCode::Enter => {
                let Some(&r) = self.res_rows.get(self.res_sel) else { return true };
                let t = self.table();
                let Some(value) = t.rows[r].get(self.res_col).map(|v| db::shown(v).to_string()) else { return true };
                let tree = JsonTree::parse(&value);
                self.popup = Some(Popup::Value { column: t.headers[self.res_col].clone(), value, tree });
            }
            KeyCode::Esc if !self.res_filter.is_empty() => {
                self.res_filter.clear();
                self.apply_res_filter();
            }
            _ => return false,
        }
        true
    }

    // ---- popups ----

    fn on_popup(&mut self, mut p: Popup, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let up = matches!(key.code, KeyCode::Up) || (ctrl && matches!(key.code, KeyCode::Char('k' | 'p')));
        let down = matches!(key.code, KeyCode::Down) || (ctrl && matches!(key.code, KeyCode::Char('j' | 'n')));
        if let Popup::Keymaps { capture: capture @ Some(_), .. } = &mut p {
            let (ctx, rhs) = capture.take().unwrap_or_default();
            if key.code != KeyCode::Esc {
                self.status = match self.keymap.set(&ctx, &key, &rhs) {
                    Ok(()) => Ok(format!("{ctx}: {} now does {rhs}", crate::keymap::show(&key))),
                    Err(e) => err(e),
                };
            }
            self.popup = Some(p);
            return;
        }
        if key.code == KeyCode::Esc && !matches!(p, Popup::Queries { filtering: true, .. }) {
            if let Popup::Themes { before, .. } = p {
                theme::set(before);
            }
            if matches!(p, Popup::ImportName(_)) {
                self.import_queue.clear();
                self.import_plan.clear();
                self.status = Ok("import cancelled".into());
            }
            return;
        }
        if let Popup::TableForm(form) = &mut p {
            if key.code != KeyCode::Enter {
                form.on_key(key);
                self.popup = Some(p);
                return;
            }
            let Some(db) = self.idle_db() else { return };
            match form.sql(&**db) {
                Ok(sql) => self.popup = Some(Popup::Confirm { message: format!("{sql}\n\nRun it? (y/n)"), action: ConfirmAction::RunSql(sql) }),
                Err(e) => {
                    form.error = Some(e);
                    self.popup = Some(p);
                }
            }
            return;
        }
        match &mut p {
            Popup::Keymaps { input: inp, sel, capture } => {
                let needle = inp.lines()[0].clone();
                let rows = self.keymap_rows(&needle);
                match key.code {
                    _ if down => *sel = (*sel + 1).min(rows.len().saturating_sub(1)),
                    _ if up => *sel = sel.saturating_sub(1),
                    KeyCode::Enter => match rows.get(*sel) {
                        Some(KeyRow { ctx, keys, rhs: Some(rhs), .. }) => {
                            *capture = Some((ctx.clone(), rhs.clone()));
                            self.status = Ok(format!("press the new key for {keys} ({ctx}); esc cancels"));
                        }
                        Some(_) => self.status = Ok("ctrl+x removes this mapping".into()),
                        None => {}
                    },
                    KeyCode::Char('x') if ctrl => {
                        if let Some(KeyRow { ctx, keys, rhs: None, .. }) = rows.get(*sel) {
                            self.status = match self.keymap.remove(ctx, keys) {
                                Ok(()) => Ok(format!("removed {ctx} mapping {keys}")),
                                Err(e) => err(e),
                            };
                        }
                    }
                    _ => {
                        inp.input(key);
                        *sel = 0;
                    }
                }
            }
            Popup::Translate { sel } => match key.code {
                _ if down || key.code == KeyCode::Char('j') => *sel = (*sel + 1).min(SOURCE_DIALECTS.len() - 1),
                _ if up || key.code == KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                KeyCode::Enter => return self.translate_editor(*sel),
                _ => {}
            },
            Popup::Follow { choices, sel, .. } => match key.code {
                _ if down || key.code == KeyCode::Char('j') => *sel = (*sel + 1).min(choices.len() - 1),
                _ if up || key.code == KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                KeyCode::Enter => return self.run_follow(std::mem::take(&mut choices[*sel].1)),
                _ => {}
            },
            Popup::MoveTo { schema, table, dests, sel } => match key.code {
                _ if down || key.code == KeyCode::Char('j') => *sel = (*sel + 1).min(dests.len() - 1),
                _ if up || key.code == KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                KeyCode::Enter => {
                    let (schema, table) = (schema.clone(), table.clone());
                    match dests[*sel].1.clone() {
                        Dest::Database(to) => {
                            let Some(db) = self.idle_db() else { return };
                            match db.move_table_sql(&schema, &table, &to) {
                                Ok(sql) => self.popup = Some(Popup::Confirm { message: format!("{sql}\n\nRun it? (y/n)"), action: ConfirmAction::RunSql(sql) }),
                                Err(e) => self.status = err(e),
                            }
                        }
                        Dest::Conn(conn) => {
                            let message = format!(
                                "Copy {schema}.{table} to {}?\n\nCreates {table} there with the nearest column types and the primary key, and copies every row. The original stays.\n\nRun it? (y/n)",
                                self.conns[conn].name
                            );
                            self.popup = Some(Popup::Confirm { message, action: ConfirmAction::CopyTo { schema, table, conn } });
                        }
                    }
                    return;
                }
                _ => {}
            },
            Popup::Themes { sel, .. } => {
                match key.code {
                    KeyCode::Char('j') | KeyCode::Down => *sel = (*sel + 1).min(theme::THEMES.len() - 1),
                    KeyCode::Char('k') | KeyCode::Up => *sel = sel.saturating_sub(1),
                    KeyCode::Char('g') => *sel = 0,
                    KeyCode::Char('G') => *sel = theme::THEMES.len() - 1,
                    KeyCode::Enter => return self.set_theme(*sel),
                    _ => {}
                }
                theme::set(*sel);
            }
            Popup::Help { section, scroll } => {
                let n = HELP_SECTIONS.len();
                let half = (self.help_height / 2).max(1);
                match key.code {
                    KeyCode::Char('q') => return,
                    KeyCode::Char('d') if ctrl => *scroll = scroll.saturating_add(half),
                    KeyCode::Char('u') if ctrl => *scroll = scroll.saturating_sub(half),
                    KeyCode::Char('j') | KeyCode::Down => *scroll = scroll.saturating_add(1),
                    KeyCode::Char('k') | KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Char('g') => *scroll = 0,
                    // Drawing clamps this to the last screenful.
                    KeyCode::Char('G') => *scroll = u16::MAX,
                    KeyCode::Char('l' | ']') | KeyCode::Right | KeyCode::Tab => (*section, *scroll) = ((*section + 1) % n, 0),
                    KeyCode::Char('h' | '[') | KeyCode::Left | KeyCode::BackTab => (*section, *scroll) = ((*section + n - 1) % n, 0),
                    KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < n => (*section, *scroll) = (c as usize - '1' as usize, 0),
                    _ => {}
                }
            }
            Popup::Value { value, tree, .. } => match key.code {
                KeyCode::Char('y') => return self.copy(value.clone()),
                KeyCode::Char('q') => return,
                KeyCode::Char('t') if let Some(tree) = tree => tree.text = !tree.text,
                code => {
                    if let Some(tree) = tree.as_mut().filter(|t| !t.text) {
                        tree.on_key(code);
                    }
                }
            },
            Popup::Confirm { action, .. } => {
                if key.code != KeyCode::Char('y') {
                    return;
                }
                match action {
                    ConfirmAction::RunSql(sql) => {
                        let sql = std::mem::take(sql);
                        if self.idle_db().is_some() {
                            self.execute(Some(sql));
                        }
                    }
                    ConfirmAction::CopyTo { schema, table, conn } => {
                        let (schema, table, conn) = (std::mem::take(schema), std::mem::take(table), *conn);
                        self.copy_to(schema, table, conn);
                    }
                    ConfirmAction::DeleteConnections(names) => {
                        for name in names.iter() {
                            let Some(i) = self.conns.iter().position(|c| c.name == *name) else { continue };
                            if self.active == Some(i) {
                                self.disconnect();
                            }
                            if let Some(a) = self.active.as_mut().filter(|a| **a > i) {
                                *a -= 1;
                            }
                            self.conns.remove(i);
                            self.settings.folders.remove(name);
                        }
                        self.save_conns();
                        self.save_settings();
                        self.status = Ok(format!("deleted {}", names.join(", ")));
                        self.tree_sel = self.tree_sel.min(self.tree_items().len().saturating_sub(1));
                    }
                    ConfirmAction::DeleteFolder(path) => {
                        let up = parent_folder(path).to_string();
                        self.rename_folder(path, &up);
                        self.status = Ok(format!("deleted folder {path}"));
                    }
                }
                return;
            }
            Popup::TableForm(_) => {} // handled above
            Popup::ObjectPrompt { input: inp, op, .. } => {
                if key.code != KeyCode::Enter {
                    inp.input(key);
                } else {
                    let text = inp.lines()[0].trim().to_string();
                    if !text.is_empty() || matches!(op, PendingOp::MoveToFolder(_)) {
                        self.run_object_op(op, &text);
                    }
                    return;
                }
            }
            Popup::Queries { library, sel, filter, filtering } => {
                let library = *library;
                if *filtering {
                    match key.code {
                        KeyCode::Char(c) => filter.push(c),
                        KeyCode::Backspace => _ = filter.pop(),
                        KeyCode::Esc => {
                            filter.clear();
                            *filtering = false;
                        }
                        KeyCode::Enter => *filtering = false,
                        _ => {}
                    }
                    *sel = 0;
                } else {
                    let items = self.query_items(library, filter);
                    let Some(item) = items.get(*sel) else {
                        if key.code == KeyCode::Char('/') {
                            *filtering = true;
                            self.popup = Some(p);
                        }
                        return;
                    };
                    match key.code {
                        KeyCode::Char('q') => return,
                        KeyCode::Char('j') => *sel = (*sel + 1).min(items.len() - 1),
                        KeyCode::Char('k') => *sel = sel.saturating_sub(1),
                        _ if down => *sel = (*sel + 1).min(items.len() - 1),
                        _ if up => *sel = sel.saturating_sub(1),
                        KeyCode::Char('/') => *filtering = true,
                        KeyCode::Enter => {
                            let (sql, name) = (item.sql.clone(), item.key.clone());
                            self.set_query(&sql);
                            self.doc_name = library.then_some(name);
                            self.focus(Pane::Query);
                            return;
                        }
                        KeyCode::Char('d') => {
                            let conn = self.conn_name().unwrap_or_default();
                            let key = item.key.clone();
                            let res = if library {
                                self.saved.entry(conn).or_default().remove(&key);
                                crate::save_saved(&self.saved)
                            } else {
                                self.history.entry(conn).or_default().retain(|e| e.sql != key);
                                crate::save_history(&self.history)
                            };
                            if let Err(e) = res {
                                self.status = err(e);
                            }
                            if items.len() == 1 {
                                return;
                            }
                            *sel = (*sel).min(items.len() - 2);
                        }
                        KeyCode::Char('*') if !library => {
                            let conn = self.conn_name().unwrap_or_default();
                            if let Some(e) = self.history.entry(conn).or_default().iter_mut().find(|e| e.sql == item.key) {
                                e.starred = !e.starred;
                            }
                            if let Err(e) = crate::save_history(&self.history) {
                                self.status = err(e);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Popup::SaveAs(inp) | Popup::Search(inp) if key.code == KeyCode::Enter => {
                let text = inp.lines()[0].trim().to_string();
                let search = matches!(p, Popup::Search(_));
                if text.is_empty() {
                } else if search {
                    self.search(&text);
                } else {
                    self.save_doc(text);
                }
                return;
            }
            Popup::SaveAs(inp) | Popup::Search(inp) => _ = inp.input(key),
            Popup::Export { input: inp, .. } | Popup::ImportName(inp) | Popup::ImportPath(inp) if key.code != KeyCode::Enter => _ = inp.input(key),
            Popup::Export { fmt_key, input: inp } => {
                let path = dropped_path(&inp.lines()[0]);
                if !path.is_empty() {
                    self.export(*fmt_key, &path);
                }
                return;
            }
            Popup::ImportName(inp) => {
                let name = inp.lines()[0].trim().to_string();
                if !name.is_empty()
                    && let Some(path) = self.import_queue.pop_front()
                {
                    self.import_plan.push((path, name));
                    return self.next_import();
                }
            }
            Popup::ImportPath(inp) => {
                let text = inp.lines()[0].clone();
                if !text.trim().is_empty() {
                    self.import_files(&text);
                }
                return;
            }
            Popup::Columns { input: inp, sel } => match key.code {
                _ if down => *sel += 1,
                _ if up => *sel = sel.saturating_sub(1),
                KeyCode::Enter => {
                    if let Some(&c) = self.column_matches(&inp.lines()[0]).get(*sel) {
                        self.res_col = c;
                    }
                    return;
                }
                _ => {
                    inp.input(key);
                    *sel = 0;
                }
            },
            Popup::Finder { input: inp, sel } => match key.code {
                _ if down => *sel += 1,
                _ if up => *sel = sel.saturating_sub(1),
                KeyCode::Enter => {
                    if let Some(&t) = self.finder_matches(&inp.lines()[0]).get(*sel) {
                        self.reveal(t);
                    }
                    return;
                }
                _ => {
                    inp.input(key);
                    *sel = 0;
                }
            },
            Popup::Picker { input: inp, sel } => match key.code {
                _ if down => *sel += 1,
                _ if up => *sel = sel.saturating_sub(1),
                KeyCode::Enter => {
                    let text = inp.lines()[0].trim().to_string();
                    let saved = self.picker_matches(&text);
                    let found = self.found_matches(&text);
                    if let Some(&i) = saved.get(*sel) {
                        self.disconnect();
                        self.connect(i);
                        return;
                    }
                    if let Some(&i) = found.get(*sel - saved.len()) {
                        let f = &self.found[i];
                        if f.ready {
                            return self.connect_new(f.url.clone(), f.label.clone());
                        }
                        // Cloud listings have no password: put the URL in the input to finish, then pick Connect to.
                        *inp = input(&f.url);
                        *sel = usize::MAX;
                        self.status = Ok("add the password to the URL, then pick Connect to".into());
                    } else if !text.is_empty() {
                        // The extra "Connect to:" row: open the typed address and save it, like the add prompt.
                        let name = conn_name(&text);
                        return self.connect_new(text, name);
                    }
                }
                _ => {
                    inp.input(key);
                    *sel = 0;
                }
            },
            Popup::Command(inp) => {
                if key.code != KeyCode::Enter {
                    inp.input(key);
                } else {
                    match inp.lines()[0].trim() {
                        "q" | "q!" | "qa" | "qa!" | "quit" => self.quit = true,
                        "w" => self.save(),
                        "wq" => {
                            self.save();
                            self.quit = true;
                        }
                        "help" | "h" => self.popup = Some(Popup::Help { section: 0, scroll: 0 }),
                        "colorscheme" | "colo" => self.popup = Some(Popup::Themes { sel: theme::index(), before: theme::index() }),
                        cmd if cmd.starts_with("colo") && cmd.contains(' ') => {
                            let name = cmd.split_once(' ').map_or("", |(_, n)| n);
                            match theme::find(name) {
                                Some(i) => self.set_theme(i),
                                None => self.status = Err(format!("no colorscheme {name:?}; :colorscheme lists them")),
                            }
                        }
                        "" => {}
                        other => self.status = Err(format!("unknown command :{other}")),
                    }
                    return;
                }
            }
            Popup::ConnForm(form) => {
                use crate::connform::Field;
                let field = form.field();
                let n = form.fields().len();
                let shift = key.modifiers.contains(KeyModifiers::SHIFT);
                match key.code {
                    KeyCode::Tab | KeyCode::Down => form.at = (form.at + 1) % n,
                    KeyCode::Char('n' | 'j') if ctrl => form.at = (form.at + 1) % n,
                    KeyCode::BackTab | KeyCode::Up => form.at = (form.at + n - 1) % n,
                    KeyCode::Char('p' | 'k') if ctrl => form.at = (form.at + n - 1) % n,
                    KeyCode::Left | KeyCode::Char('h') if field == Field::Type => form.cycle_kind(-1),
                    KeyCode::Right | KeyCode::Char('l' | ' ') if field == Field::Type => form.cycle_kind(1),
                    KeyCode::Char('t') if ctrl => {
                        form.error = None;
                        match form
                            .validate()
                            .map_err(|(f, e)| (Some(f), e))
                            .and_then(|_| db::open_with_notes(&form.url()).map_err(|e| (Some(form.blame(&format!("{e:#}"))), format!("{e:#}"))))
                        {
                            Ok(_) => (form.bad, self.status) = (None, Ok("the connection works (enter saves it)".into())),
                            Err((f, e)) => (form.bad, form.error) = (f, Some(e)),
                        }
                    }
                    KeyCode::Enter => {
                        form.error = None;
                        if let Err((f, e)) = form.validate() {
                            (form.bad, form.error) = (Some(f), Some(e));
                        } else {
                            let text = form.url();
                            // Only store connections that actually open, so typos don't get saved.
                            match db::open_with_notes(&text) {
                                Ok((db, notes)) => {
                                    let conn = Conn { name: form.name.trim().to_string(), url: text, saved: true };
                                    let i = match form.editing {
                                        Some(i) => {
                                            if let Some(folder) = self.settings.folders.remove(&self.conns[i].name) {
                                                self.settings.folders.insert(conn.name.clone(), folder);
                                                self.save_settings();
                                            }
                                            self.conns[i] = conn;
                                            i
                                        }
                                        None => {
                                            self.conns.push(conn);
                                            self.conns.len() - 1
                                        }
                                    };
                                    self.save_conns();
                                    self.disconnect();
                                    self.adopt(i, db, &notes);
                                    return;
                                }
                                Err(e) => {
                                    let e = format!("{e:#}");
                                    (form.bad, form.error) = (Some(form.blame(&e)), Some(e));
                                }
                            }
                        }
                    }
                    KeyCode::Backspace => _ = form.value_mut(field).and_then(|v| v.pop()),
                    KeyCode::Char('u') if ctrl => _ = form.value_mut(field).map(String::clear),
                    KeyCode::Char(c) if !ctrl => {
                        if let Some(v) = form.value_mut(field) {
                            v.push(if shift { c.to_ascii_uppercase() } else { c });
                            if form.bad == Some(field) {
                                form.bad = None;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        self.popup = Some(p);
    }

    fn picker_matches(&self, needle: &str) -> Vec<usize> {
        (0..self.conns.len()).filter(|&i| fuzzy(needle, &self.conns[i].name)).collect()
    }

    /// Found databases matching the filter, leaving out ones already saved.
    fn found_matches(&self, needle: &str) -> Vec<usize> {
        (0..self.found.len())
            .filter(|&i| {
                let f = &self.found[i];
                fuzzy(needle, &format!("{} {}", f.source, f.label))
                    && self.conns.iter().all(|c| crate::secrets::strip(&c.url).0 != crate::secrets::strip(&f.url).0)
            })
            .collect()
    }

    /// Switches to theme `i` and remembers it.
    fn set_theme(&mut self, i: usize) {
        theme::set(i);
        let name = theme::get().name;
        self.settings.theme = name.into();
        self.status = match crate::save_settings(&self.settings) {
            Ok(()) => Ok(format!("colorscheme {name}")),
            Err(e) => err(e),
        };
    }

    fn toggle_vim(&mut self) {
        self.settings.vim = !self.settings.vim;
        self.mode = if self.settings.vim { Mode::Normal } else { Mode::Insert };
        let state = if self.settings.vim { "on" } else { "off: the query editor always types; alt+e/r leave it, ctrl+enter runs" };
        self.status = match crate::save_settings(&self.settings) {
            Ok(()) => Ok(format!("vim mode {state}")),
            Err(e) => err(e),
        };
    }

    /// Which keymaps.json context a key arrives in.
    fn key_context(&self) -> &'static str {
        match (self.pane, self.mode) {
            (Pane::Explorer, _) => "explorer",
            (Pane::Results, _) => "results",
            (Pane::Query, _) if !self.settings.vim => "insert",
            (Pane::Query, Mode::Insert) => "insert",
            (Pane::Query, Mode::Visual | Mode::VisualLine) => "visual",
            (Pane::Query, Mode::Normal) => "normal",
        }
    }

    /// Rows of the keymaps screen: your mappings, then every built-in key the help pages list that can be mapped.
    fn keymap_rows(&self, needle: &str) -> Vec<KeyRow> {
        let mut rows = vec![];
        for (ctx, keys) in &self.keymap.file {
            for (lhs, rhs) in keys {
                rows.push(KeyRow { ctx: ctx.clone(), keys: lhs.clone(), desc: format!("mapped to {rhs}"), rhs: None });
            }
        }
        for section in HELP_SECTIONS {
            let ctx = match section.title {
                "Explorer" => "explorer",
                "Results" => "results",
                "Query editor" => "normal",
                "Getting started" | "Leader menu" => "global",
                _ => continue,
            };
            for line in section.lines {
                let HelpLine::Key(keys, desc) = line else { continue };
                for alt in keys.split("  ") {
                    if let Some(rhs) = crate::keymap::from_help(alt) {
                        rows.push(KeyRow { ctx: ctx.into(), keys: alt.into(), desc: desc.to_string(), rhs: Some(rhs) });
                    }
                }
            }
        }
        rows.retain(|r| fuzzy(needle, &format!("{} {} {}", r.ctx, r.keys, r.desc)));
        rows
    }

    fn open_picker(&mut self) {
        self.popup = Some(Popup::Picker { input: input(""), sel: 0 });
        // Docker answers fast; the cloud CLIs can take seconds, so their rows arrive later.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            _ = tx.send(crate::discover::docker());
            _ = tx.send(crate::discover::cloud());
        });
        self.found.clear();
        self.found_rx = Some(rx);
    }

    /// Opens a URL that isn't saved yet and, if it works, saves it under `base` (made unique) and switches to it.
    fn connect_new(&mut self, url: String, base: String) {
        match db::open_with_notes(&url) {
            Ok((db, notes)) => {
                let name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base} {n}") }).find(|n| self.conns.iter().all(|c| &c.name != n)).unwrap();
                self.conns.push(Conn { name, url, saved: true });
                self.save_conns();
                self.disconnect();
                self.adopt(self.conns.len() - 1, db, &notes);
            }
            Err(e) => self.status = err(e),
        }
    }

    // ---- drawing ----

    fn draw(&mut self, f: &mut Frame) {
        f.render_widget(Block::new().style(base_style()), f.area());
        let [main, status, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());
        if self.maximized {
            match self.pane {
                Pane::Explorer => self.draw_tree(f, main),
                Pane::Query => self.draw_editor(f, main),
                Pane::Results => self.draw_results(f, main),
            }
        } else {
            let right = if self.show_explorer {
                let [left, right] = Layout::horizontal([Constraint::Percentage(25), Constraint::Percentage(75)]).areas(main);
                self.draw_tree(f, left);
                right
            } else {
                main
            };
            let halves = |area| Layout::vertical([Constraint::Percentage(35), Constraint::Percentage(65)]).areas::<2>(area);
            if let Some(right_active) = self.split.as_ref().map(|s| s.1) {
                let [l, r] = Layout::horizontal([Constraint::Percentage(50); 2]).areas(right);
                let (active, other) = if right_active { (r, l) } else { (l, r) };
                // The inactive side draws first, unfocused, so the active one's areas and widths are what stay.
                let (pane, running) = (self.pane, self.running.take());
                self.pane = Pane::Explorer;
                self.swap_side();
                let [ed, res] = halves(other);
                self.draw_editor(f, ed);
                self.draw_results(f, res);
                self.swap_side();
                (self.pane, self.running) = (pane, running);
                let [ed, res] = halves(active);
                self.draw_editor(f, ed);
                self.draw_results(f, res);
            } else {
                let [ed, res] = halves(right);
                self.draw_editor(f, ed);
                self.draw_results(f, res);
            }
        }
        self.draw_completion(f);
        self.draw_status(f, status);
        self.draw_footer(f, footer);
        if let Some((title, items)) = self.pending.and_then(Pending::menu) {
            let labels: Vec<String> = items.iter().map(|&(k, l)| self.menu_label(k, l)).collect();
            let items: Vec<(&str, &str)> = items.iter().zip(&labels).map(|(&(k, _), l)| (k, l.as_str())).collect();
            draw_menu(f, main, (title, &items));
        }
        self.draw_popup(f, main);
        scrub_controls(f.buffer_mut());
    }

    /// A which-key label, with your own key in front of the built-in one when you've mapped one to it in `space k`.
    fn menu_label(&self, key: &str, label: &str) -> String {
        let keys = match self.pending {
            Some(Pending::Group('k')) => KEYS_GROUP.iter().find(|g| g.0 == key).map_or("", |g| g.2),
            _ => "",
        };
        let mine = ["normal", "global"].iter().find_map(|c| self.keymap.file.get(*c)?.iter().find(|(_, rhs)| !keys.is_empty() && *rhs == keys));
        match mine {
            Some((lhs, _)) => label.replacen("  ", &format!("  {lhs} · "), 1),
            None => label.to_string(),
        }
    }

    fn draw_status(&self, f: &mut Frame, area: Rect) {
        let (badge, color) = match (self.pane, self.mode) {
            (Pane::Query, _) if !self.settings.vim => ("EDIT", theme::get().ok),
            (Pane::Query, Mode::Normal) => ("NORMAL", theme::get().normal),
            (Pane::Query, Mode::Insert) => ("INSERT", theme::get().ok),
            (Pane::Query, _) => ("VISUAL", theme::get().special),
            (Pane::Explorer, _) => ("EXPLORER", theme::get().accent),
            (Pane::Results, _) => ("RESULTS", theme::get().warn),
        };
        let conn = self.conn_name().unwrap_or("not connected".into());
        let mut spans = vec![Span::styled(format!(" {badge} "), Style::new().fg(theme::get().on_badge).bg(color).bold()), format!(" {conn} ").bold()];
        if let Some(name) = &self.doc_name {
            spans.push(format!("[{name}] ").fg(theme::get().muted));
        }
        if let Some(run) = &self.running {
            let secs = run.started.elapsed().as_secs_f32();
            let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][(secs * 10.0) as usize % 10];
            spans.push(format!("{spin} running {secs:.1}s · esc to cancel").fg(theme::get().warn));
        } else {
            match &self.status {
                Ok(s) if !s.is_empty() => spans.push(s.clone().fg(theme::get().ok)),
                Err(e) => spans.push(e.clone().fg(theme::get().error)),
                _ => {}
            }
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn hints(&self) -> &'static [(&'static str, &'static str)] {
        if self.tree_filtering || self.res_filtering {
            return &[("type", "filter"), ("enter", "keep"), ("esc", "clear")];
        }
        match (self.pane, self.mode) {
            (Pane::Explorer, _) if self.tree_visual.is_some() => &[("j/k", "extend"), ("d", "delete"), ("m", "move to folder"), ("esc", "cancel")],
            (Pane::Explorer, _) if matches!(self.tree_items().get(self.tree_sel), Some(Item::ConnFolder(_))) => {
                &[("l/h", "open/close"), ("M", "rename"), ("d", "delete folder"), ("?", "help")]
            }
            (Pane::Explorer, _) if matches!(self.tree_items().get(self.tree_sel), Some(Item::Obj(_))) => &[
                ("enter", "preview"),
                ("l", "expand"),
                ("r", "rename"),
                ("d", "drop"),
                ("c", "copy"),
                ("m", "move"),
                ("a", "add col"),
                ("y/Y", "copy name"),
                ("K", "ddl"),
                ("S", "summarize"),
                ("?", "help"),
            ],
            (Pane::Explorer, _) if matches!(self.tree_items().get(self.tree_sel), Some(Item::Column(..))) => {
                &[("r", "rename"), ("d", "drop"), ("t", "type"), ("y/Y", "copy name"), ("h", "back"), ("?", "help")]
            }
            (Pane::Explorer, _) => &[
                ("enter", "preview"),
                ("l", "expand"),
                ("h", "back"),
                ("s", "select"),
                ("S", "summarize"),
                ("/", "filter"),
                ("a", "add conn"),
                ("r", "rename"),
                ("d", "delete"),
                ("R", "refresh"),
                ("ctrl+l", "→ query"),
                ("space", "menu"),
                ("?", "help"),
            ],
            (Pane::Query, Mode::Normal) => &[
                ("i", "insert"),
                ("enter", "run"),
                ("space cf", "format"),
                ("/", "search"),
                ("gcc", "comment"),
                ("⌫", "history"),
                ("ctrl+s", "save"),
                ("ctrl+h", "← explorer"),
                ("ctrl+j", "↓ results"),
                ("space", "menu"),
            ],
            (Pane::Query, Mode::Insert) => &[("esc/jj", "normal"), ("ctrl+enter", "run"), ("cmd+enter", "format"), ("tab", "complete"), ("ctrl+s", "save")],
            (Pane::Query, _) => {
                &[("y", "copy"), ("d", "cut"), ("c", "change"), ("> <", "indent"), ("gc", "comment"), ("enter", "run selection"), ("esc", "cancel")]
            }
            (Pane::Results, _) => &[
                ("hjkl", "move"),
                ("H/L", "result tab"),
                ("u", "update"),
                ("d", "delete"),
                ("i", "insert"),
                ("/", "filter"),
                ("s", "sort"),
                ("f", "column"),
                ("v", "view"),
                ("t", "layout"),
                ("y", "copy/export…"),
                ("space x", "export"),
                ("ctrl+k", "↑ query"),
                ("?", "help"),
            ],
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![];
        for (k, label) in self.hints() {
            spans.push(Span::styled(format!(" {k} "), Style::new().fg(theme::get().on_badge).bg(theme::get().key_bg)));
            spans.push(format!(" {label}  ").fg(theme::get().muted));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_tree(&self, f: &mut Frame, area: Rect) {
        let focused = self.pane == Pane::Explorer;
        let title = if self.tree_filtering || !self.tree_filter.is_empty() { format!(" Explorer /{} ", self.tree_filter) } else { " Explorer ".into() };
        let block = Block::bordered().title(title).border_style(border(focused));
        if self.conns.is_empty() {
            let text = "No connections.\n\nPress a to add one\n(DuckDB, SQLite, PostgreSQL,\nMySQL, SQL Server, ... or any URL),\nor space d c to pick a Docker container.";
            f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(block), area);
            return;
        }
        let folders = self.conn_folders();
        let selected = self.selected_conns();
        // Everything under a connection is indented by its folder depth.
        let mut depth = 0;
        let items: Vec<Line> = self
            .tree_items()
            .into_iter()
            .map(|it| {
                let mut line = match it {
                    Item::ConnFolder(f) => {
                        let path = &folders[f];
                        depth = path.matches('/').count();
                        let arrow = if self.closed_conn_folders.contains(path) { "▸" } else { "▾" };
                        let name = path.rsplit('/').next().unwrap_or(path);
                        let n = self.settings.folders.values().filter(|p| *p == path || p.starts_with(&format!("{path}/"))).count();
                        Line::from(vec![format!("{arrow} {name}/").fg(theme::get().accent).bold(), format!(" {n}").fg(theme::get().muted)])
                    }
                    Item::Conn(i) => {
                        let folder = self.folder_of(i);
                        depth = if folder.is_empty() { 0 } else { folder.matches('/').count() + 1 };
                        let active = self.active == Some(i);
                        let icon = if active { if self.expanded { "▾ ● " } else { "▸ ● " } } else { "  ○ " };
                        let mut style = if active { Style::new().fg(theme::get().ok).bold() } else { Style::new() };
                        if selected.contains(&i) {
                            style = style.bg(theme::get().key_bg).fg(theme::get().on_badge);
                        }
                        Line::from(vec![Span::styled(icon, style), Span::styled(self.conns[i].name.clone(), style)])
                    }
                    Item::Databases => {
                        let arrow = if self.databases_open { "▾" } else { "▸" };
                        Line::from(vec![
                            format!("  {arrow} Databases").fg(theme::get().warn),
                            format!(" {} · {}", self.databases.0.len(), self.databases.1).fg(theme::get().muted),
                        ])
                    }
                    Item::Database(d) => {
                        let name = &self.databases.0[d];
                        if *name == self.databases.1 { Line::from(format!("    ● {name}")).fg(theme::get().ok) } else { Line::from(format!("    · {name}")) }
                    }
                    Item::Folder(k) => {
                        let n = self.objects.iter().filter(|o| o.kind == k).count();
                        let arrow = if self.open_folders.contains(&k) || !self.tree_filter.is_empty() { "▾" } else { "▸" };
                        Line::from(vec![format!("  {arrow} {}", k.folder()).fg(theme::get().warn), format!(" {n}").fg(theme::get().muted)])
                    }
                    Item::Obj(t) => {
                        let n = &self.objects[t];
                        let arrow = match (n.kind.is_relation(), n.columns.is_some()) {
                            (false, _) => "·",
                            (true, true) => "▾",
                            (true, false) => "▸",
                        };
                        let name = if matches!(n.schema.as_str(), "main" | "public" | "dbo") { n.name.clone() } else { format!("{}.{}", n.schema, n.name) };
                        Line::from(format!("    {arrow} {name}"))
                    }
                    Item::Column(t, c) => {
                        let (name, ty) = &self.objects[t].columns.as_ref().unwrap()[c];
                        let mut line = Line::from(format!("        {name} {ty}")).fg(theme::get().muted);
                        if self.objects[t].pk.contains(name) {
                            line.push_span(" pk".fg(theme::get().warn));
                        }
                        line
                    }
                };
                line.spans.insert(0, Span::raw("  ".repeat(depth)));
                line
            })
            .collect();
        let hl = if focused { Style::new().reversed() } else { Style::new() };
        let mut state = ListState::default().with_selected(Some(self.tree_sel.min(items.len().saturating_sub(1))));
        f.render_stateful_widget(List::new(items).block(block).highlight_style(hl), area, &mut state);
    }

    fn draw_editor(&mut self, f: &mut Frame, area: Rect) {
        let focused = self.pane == Pane::Query;
        self.editor_area = area;
        let title = match &self.doc_name {
            Some(n) => format!(" Query — {n} "),
            None => " Query ".into(),
        };
        self.editor.set_block(Block::bordered().title(title).border_style(border(focused)));
        let cursor = match (focused, self.mode) {
            (false, _) => Style::new(),
            (true, Mode::Insert) => Style::new().add_modifier(Modifier::UNDERLINED | Modifier::REVERSED),
            (true, _) => Style::new().reversed(),
        };
        self.editor.set_cursor_style(cursor);
        self.editor.set_cursor_line_style(Style::new());
        f.render_widget(&self.editor, area);
        // The same scrolling rule tui-textarea applies while rendering, so popups can find the cursor on screen.
        let (row, col) = self.editor.cursor();
        let inner = Block::bordered().inner(area);
        self.editor_top = (next_scroll_top(self.editor_top.0, row as u16, inner.height), next_scroll_top(self.editor_top.1, col as u16, inner.width));
        let style = Style::new().fg(theme::get().warn).add_modifier(Modifier::REVERSED | Modifier::BOLD);
        for ((r, c), label) in self.flash_targets() {
            let at = (inner.x + c as u16 - self.editor_top.1, inner.y + r as u16 - self.editor_top.0);
            if let Some(cell) = f.buffer_mut().cell_mut(at) {
                cell.set_char(label).set_style(style);
            }
        }
    }

    /// The flash matches on screen, nearest the cursor first, each with its label. Letters that could
    /// continue a match aren't labels, so typing more of the word keeps narrowing.
    fn flash_targets(&self) -> Vec<((usize, usize), char)> {
        let Some(pat) = self.flash.as_deref().filter(|p| !p.is_empty()) else { return vec![] };
        let low = |s: &str| s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect::<Vec<char>>();
        let pat = low(pat);
        let inner = Block::bordered().inner(self.editor_area);
        let (top, left) = (self.editor_top.0 as usize, self.editor_top.1 as usize);
        let (mut hits, mut next) = (vec![], BTreeSet::new());
        for (r, line) in self.editor.lines().iter().enumerate().skip(top).take(inner.height as usize) {
            let l = low(line);
            for c in (0..l.len()).filter(|&c| l[c..].starts_with(&pat)) {
                next.extend(l.get(c + pat.len()).copied());
                if (left..left + inner.width as usize).contains(&c) {
                    hits.push((r, c));
                }
            }
        }
        let (cr, cc) = self.editor.cursor();
        hits.sort_by_key(|&(r, c)| (r.abs_diff(cr), c.abs_diff(cc)));
        hits.into_iter().zip("asdfghjklqwertyuiopzxcvbnm".chars().filter(|l| !next.contains(l))).collect()
    }

    fn on_flash(&mut self, key: KeyEvent) {
        let targets = self.flash_targets();
        let to = match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => match targets.iter().find(|t| t.1 == c) {
                Some(&(at, _)) => Some(at),
                None => {
                    self.flash.as_mut().unwrap().push(c);
                    self.status = Ok(format!("jump to: {}", self.flash.as_ref().unwrap()));
                    return;
                }
            },
            KeyCode::Backspace => {
                self.flash.as_mut().unwrap().pop();
                return;
            }
            KeyCode::Enter => targets.first().map(|t| t.0),
            _ => None,
        };
        self.flash = None;
        self.status = Ok(String::new());
        if let Some((r, c)) = to {
            self.editor.move_cursor(CursorMove::Jump(r as u16, c as u16));
            if self.mode == Mode::VisualLine {
                self.select_lines();
            }
        }
    }

    fn draw_completion(&self, f: &mut Frame) {
        let Some(c) = &self.completion else { return };
        if self.pane != Pane::Query || self.mode != Mode::Insert {
            return;
        }
        let (row, col) = self.editor.cursor();
        // On-screen position inside the editor's border.
        let (row, col) = (row.saturating_sub(self.editor_top.0 as usize), col.saturating_sub(self.editor_top.1 as usize));
        let area = self.editor_area;
        let screen = f.area();
        let h = c.items.len().min(8) as u16 + 2;
        let w = c.items.iter().map(|s| s.chars().count()).max().unwrap_or(0).clamp(12, 60) as u16 + 3; // leading space + borders
        let x = (area.x + 1 + col.saturating_sub(c.prefix) as u16).min(screen.width.saturating_sub(w));
        let below = area.y + 2 + row as u16;
        let y = if below + h <= screen.height { below } else { (area.y + row as u16).saturating_sub(h) };
        let r = Rect { x, y, width: w.min(screen.width), height: h.min(screen.height) };
        let off = c.sel.saturating_sub(7);
        let lines: Vec<Line> = c
            .items
            .iter()
            .enumerate()
            .skip(off)
            .take(8)
            .map(|(i, s)| {
                let line = Line::from(format!(" {s}"));
                if i == c.sel { line.reversed() } else { line }
            })
            .collect();
        clear(f, r);
        f.render_widget(Paragraph::new(lines).block(Block::bordered().border_style(border(true))), r);
    }

    fn draw_results(&mut self, f: &mut Frame, area: Rect) {
        let focused = self.pane == Pane::Results;
        if let Some(e) = &self.error {
            let block = Block::bordered().title(" Error — x clear ").border_style(Style::new().fg(theme::get().error));
            f.render_widget(Paragraph::new(e.as_str()).fg(theme::get().error).wrap(Wrap { trim: false }).block(block), area);
            return;
        }
        let layout = self.layout;
        if layout == TableLayout::Record {
            return self.draw_record(f, area, focused);
        }
        let current = self.results.get(self.res_tab);
        let t = current.map_or(&NO_TABLE, |r| &r.table);
        let n = t.headers.len();
        let kinds = current.map_or(&[][..], |r| &r.kinds);
        let kind = |i: usize| kinds.get(i).map_or(ValueKind::Other, |c| c.1);
        let numeric = |i| matches!(kind(i), ValueKind::Integer | ValueKind::Float | ValueKind::Decimal);
        let clean = layout == TableLayout::Clean;
        let grid = layout == TableLayout::Grid;
        let types_line = matches!(layout, TableLayout::Boxed | TableLayout::Grid);
        let header_rule = matches!(layout, TableLayout::Clean | TableLayout::Minimal);
        let pad = if layout == TableLayout::Compact { 0 } else { 1 };
        let row_h = if grid { 2 } else { 1 };
        let head_h: u16 = if layout == TableLayout::Compact { 1 } else { 2 };
        self.res_height = (area.height.saturating_sub(2 + head_h) as usize / row_h).max(1);
        let height = self.res_height;
        self.res_sel = self.res_sel.min(self.res_rows.len().saturating_sub(1));
        if self.res_sel < self.res_off {
            self.res_off = self.res_sel;
        } else if self.res_sel >= self.res_off + height {
            self.res_off = self.res_sel + 1 - height;
        }
        // Numbers are shown formatted (copies and exports keep the raw text); decimals pad to the column's longest fraction.
        // Ids keep their digits together: 1,001 reads wrong for a key.
        let fmt = self.settings.number_format;
        let is_id = |i: usize| {
            let h = &t.headers[i];
            h.eq_ignore_ascii_case("id") || h.to_ascii_lowercase().ends_with("_id") || h.ends_with("Id")
        };
        let grouped = |i: usize| fmt && numeric(i) && !is_id(i);
        let sample = || t.rows.iter().take(1000);
        let fit_all = current.is_some_and(|r| r.fit);
        // Sizing scans 1000 rows × every column; it only changes with the result and these settings, so it's cached
        // (re-measuring made each scroll key cost 9 ms on 200 columns).
        let key = (t.rows.as_ptr() as usize, t.rows.len(), n, layout as u8, fmt, self.sort, fit_all);
        let cached = self.res_sizing.as_ref().filter(|(k, ..)| *k == key).map(|(_, f, w)| (f.clone(), w.clone()));
        let (frac, want) = match cached {
            Some(fw) => fw,
            None => {
                let frac: Vec<usize> = (0..n)
                    .map(|i| match grouped(i) {
                        true => {
                            sample().filter(|r| show_number(&r[i], 0).is_some()).filter_map(|r| r[i].split_once('.').map(|(_, d)| d.len())).max().unwrap_or(0)
                        }
                        false => 0,
                    })
                    .collect();
                let show = |i: usize, v: &str| show_value(v, kind(i), grouped(i).then_some(frac[i]));
                let suffix = |i: usize| {
                    let glyph = if clean { type_glyph(kind(i), kinds.get(i).map_or("", |c| c.0.as_str())) } else { "" };
                    let sort = match self.sort {
                        Some((c, true)) if c == i => "▴",
                        Some((c, false)) if c == i => "▾",
                        _ => "",
                    };
                    [glyph, sort].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
                };
                let want: Vec<usize> = (0..n)
                    .map(|i| {
                        let label = if types_line { kinds.get(i).map_or(0, |c| c.0.width()) } else { 0 };
                        let head = t.headers[i].width() + suffix(i).width() + usize::from(!suffix(i).is_empty());
                        // A multi-line value shows its first line and …⏎.
                        let shown_w = |v: String| v.split_once('\n').map_or(v.width(), |(a, _)| a.width() + 2);
                        sample().map(|r| shown_w(show(i, &clip(&r[i], 201)))).chain([head, label]).max().unwrap_or(0).clamp(3, 200)
                    })
                    .collect();
                self.res_sizing = Some((key, frac.clone(), want.clone()));
                (frac, want)
            }
        };
        let show = |i: usize, v: &str| show_value(v, kind(i), grouped(i).then_some(frac[i]));
        // The header's muted suffix: the type glyph (clean), the sort mark.
        let suffix = |i: usize| {
            let glyph = if clean { type_glyph(kind(i), kinds.get(i).map_or("", |c| c.0.as_str())) } else { "" };
            let sort = match self.sort {
                Some((c, true)) if c == i => "▴",
                Some((c, false)) if c == i => "▾",
                _ => "",
            };
            [glyph, sort].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
        };
        // Size each column from a sample of rows, its header and its type label: at most 30% of the screen
        // (40% at least 20 wide), as wide as its content with =, or as set with < >.
        let cap = if fit_all { 200 } else { (area.width as usize * 3 / 10).max(20) };
        let set = |i: usize| current.and_then(|r| r.widths.get(i).copied().flatten());
        let mut widths: Vec<usize> = (0..n).map(|i| set(i).unwrap_or(want[i].min(cap))).collect();
        // Frozen columns stay on the left; the rest scroll so the cursor column is on screen.
        let frozen = current.map_or(0, |r| r.frozen).min(n);
        // The clean layout has no line between columns, only the padding; frozen columns end with ║.
        let sep_w = |i: usize| usize::from(!(clean && i + 1 != frozen));
        let col_w = |w: &[usize], i: usize| w[i] + 2 * pad + sep_w(i);
        let gutter = t.rows.len().max(1).to_string().len() + 1;
        let room_all = (area.width as usize).saturating_sub(2 + gutter + 1);
        let room = room_all.saturating_sub((0..frozen).map(|i| col_w(&widths, i)).sum::<usize>());
        self.res_col_off = self.res_col_off.max(frozen).min(self.res_col.max(frozen));
        while self.res_col_off < self.res_col && (self.res_col_off..=self.res_col).map(|i| col_w(&widths, i)).sum::<usize>() > room {
            self.res_col_off += 1;
        }
        let first = self.res_col_off.min(n);
        // Render only the columns that fit: overflowing Length constraints make ratatui squeeze the leading ones to zero.
        let mut used = 0;
        let fits = (first..n).take_while(|&i| {
            used += col_w(&widths, i);
            used <= room
        });
        let mut last = fits.last().map_or(first + 1, |i| i + 1).min(n);
        let rest = room.saturating_sub((first..last).map(|i| col_w(&widths, i)).sum::<usize>());
        if last < n && rest >= 3 + 2 * pad + sep_w(last) {
            // Show the next column cut down to the leftover space, so it's clear more columns follow.
            widths[last] = rest - 2 * pad - sep_w(last);
            last += 1;
        } else if last == n {
            // Everything fits: give the room left to columns that were cut short, narrowest first.
            let mut left = rest;
            let mut cut: Vec<usize> = (first..last).filter(|&i| set(i).is_none() && want[i] > widths[i]).collect();
            cut.sort_by_key(|&i| widths[i]);
            for i in cut {
                let more = (want[i] - widths[i]).min(left);
                widths[i] += more;
                left -= more;
            }
        }
        self.res_widths = widths.clone();
        let visible: Vec<usize> = (0..frozen).chain(first..last).collect();
        let hidden = (first - frozen, n - last);

        let th = theme::get();
        let muted = Style::new().fg(th.muted);
        let sep = |i: usize| match (i + 1 == frozen, layout) {
            (true, _) => "║",
            (false, TableLayout::Clean) => "",
            (false, TableLayout::Minimal) => " ",
            _ => "│",
        };
        // Where a separator meets a horizontal rule.
        let joint = |s: &str, end: bool| match s {
            "║" => "╫",
            "" => "",
            " " => "─",
            _ if end => "┤",
            _ => "┼",
        };
        let text = |s: &str, w: usize, right: bool| {
            let padded = fit_cell(s, w, right);
            if pad == 0 { padded[1..padded.len() - 1].to_string() } else { padded }
        };
        // In the grid layout each row carries the line under it.
        let cell =
            |line: Line<'static>, under: &str| if grid { Cell::from(Text::from(vec![line, Line::styled(under.to_string(), muted)])) } else { Cell::from(line) };
        let row_cells = |values: &[String], num: usize, at_cursor: bool| {
            let num_style = if at_cursor { Style::new().fg(th.accent).bold() } else { muted };
            let mut cells = vec![cell(Line::styled(format!("{num:>w$}", w = gutter - 1), num_style), &"─".repeat(gutter)), cell(Line::styled("│", muted), "┼")];
            for &i in &visible {
                let v = &values[i];
                let style = if v == db::NULL { muted } else { kind_style(kind(i), v) };
                let shown = text(&show(i, &clip(v, widths[i] + 2)), widths[i], numeric(i));
                // ✓ / ✗ and the …⏎ of multi-line text are muted, the value keeps its color.
                let spans: Vec<Span> = match shown.find(['✓', '✗']) {
                    Some(at) => {
                        let (lead, rest) = shown.split_at(at);
                        let glyph_end = rest.char_indices().nth(1).map_or(rest.len(), |(j, _)| j);
                        vec![
                            Span::raw(lead.to_string()),
                            Span::styled(rest[..glyph_end].to_string(), muted),
                            Span::styled(rest[glyph_end..].to_string(), style),
                        ]
                    }
                    None => match shown.find("…⏎") {
                        Some(at) => vec![Span::styled(shown[..at].to_string(), style), Span::styled(shown[at..].to_string(), muted)],
                        None => vec![Span::styled(shown, style)],
                    },
                };
                let mut line = Line::from(spans);
                // Frozen columns read as row labels, in the header's shade.
                if i < frozen {
                    line = line.style(Style::new().bg(th.header_bg));
                }
                cells.push(cell(line, &"─".repeat(widths[i] + 2 * pad)));
                let s = sep(i);
                cells.push(cell(Line::styled(s, muted), joint(s, Some(&i) == visible.last())));
            }
            cells
        };
        // The header: name and muted suffix, over the type (boxed, grid) or a rule (clean, minimal).
        let mut header_cells = vec![
            Cell::from(Text::from(vec![
                Line::styled(format!("{:>w$}", if hidden.0 > 0 { "◂" } else { "" }, w = gutter - 1), muted),
                Line::styled(if header_rule { "─".repeat(gutter) } else { String::new() }, muted),
            ])),
            Cell::from(match layout {
                TableLayout::Compact => "│",
                _ if header_rule => "│\n┼",
                _ => "│\n│",
            })
            .style(muted),
        ];
        for &i in &visible {
            let at_cursor = i == self.res_col && !self.res_rows.is_empty();
            let (name_style, suffix_style) = match (at_cursor, focused) {
                (true, true) => (Style::new().bold().fg(th.on_badge).bg(th.accent), Style::new().fg(th.on_badge).bg(th.accent)),
                (true, false) => (Style::new().bold().fg(th.accent).underlined(), muted),
                _ => (Style::new().bold().fg(th.accent), muted),
            };
            let mut suffix = suffix(i);
            if hidden.1 > 0 && Some(&i) == visible.last() {
                suffix = format!("{suffix} ▸").trim_start().to_string();
            }
            let mut lines = vec![header_line(&t.headers[i], &suffix, widths[i], pad, numeric(i), name_style, suffix_style)];
            match layout {
                TableLayout::Clean | TableLayout::Minimal => lines.push(Line::styled("─".repeat(widths[i] + 2 * pad), muted)),
                TableLayout::Compact => {}
                _ => lines.push(Line::styled(text(kinds.get(i).map_or("", |c| c.0.as_str()), widths[i], false), muted.italic())),
            }
            let s = sep(i);
            let divider = match layout {
                TableLayout::Compact => s.to_string(),
                _ if header_rule => format!("{s}\n{}", joint(s, false)),
                _ => format!("{s}\n{s}"),
            };
            header_cells.extend([Cell::from(Text::from(lines)), Cell::from(divider).style(muted)]);
        }
        let header_bg = if header_rule { Style::new() } else { Style::new().bg(th.header_bg) };
        let header = Row::new(header_cells).height(head_h).style(header_bg);
        let end = (self.res_off + height).min(self.res_rows.len());
        let rows = (self.res_off.min(end)..end).map(|i| {
            let striped = matches!(layout, TableLayout::Clean | TableLayout::Boxed) && i % 2 == 1;
            let style = if striped { Style::new().bg(th.stripe_bg) } else { Style::new() };
            Row::new(row_cells(&t.rows[self.res_rows[i]], self.res_rows[i] + 1, i == self.res_sel)).height(row_h as u16).style(style)
        });
        let mut constraints = vec![Constraint::Length(gutter as u16), Constraint::Length(1)];
        for &i in &visible {
            constraints.extend([Constraint::Length((widths[i] + 2 * pad) as u16), Constraint::Length(sep_w(i) as u16)]);
        }

        let rows_text = match self.result().is_some_and(|r| r.more) {
            true => format!("first {} rows (more not loaded)", group_digits(self.res_rows.len())),
            false => format!("{} rows", group_digits(self.res_rows.len())),
        };
        let mut info = format!("· {rows_text} · {n} cols ");
        if frozen > 0 {
            info += &format!("· {frozen} frozen ");
        }
        if hidden != (0, 0) {
            info += &format!("· {}–{} of {n} shown ", first + 1, last);
        }
        let block = Block::bordered().title(self.results_title(info)).title_bottom(self.results_footer()).border_style(border(focused));
        let mut table = TableWidget::new(rows, constraints).header(header).block(block).column_spacing(0);
        let mut state = TableState::default();
        if !self.res_rows.is_empty() {
            // A crosshair: the cursor row, a tint down the cursor column, the cell itself. Unfocused, a quieter cursor stays.
            table = table.row_highlight_style(Style::new().bg(th.row_bg));
            table = match focused {
                true => table.column_highlight_style(Style::new().bg(column_tint(th))).cell_highlight_style(Style::new().reversed().bold()),
                false => table.cell_highlight_style(Style::new().bold()),
            };
            let col = visible.iter().position(|&i| i == self.res_col).unwrap_or(0);
            state.select_cell(Some((self.res_sel - self.res_off, 2 + 2 * col)));
        }
        f.render_stateful_widget(table, area, &mut state);
        if self.res_rows.len() > height {
            let mut bar = ScrollbarState::new(self.res_rows.len()).position(self.res_sel);
            let track = area.inner(Margin { vertical: 1, horizontal: 0 });
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight).track_symbol(Some("│")).style(muted);
            f.render_stateful_widget(scrollbar, track, &mut bar);
        }
    }

    /// The results title: the result tabs when a script made several, then `info` and the filter.
    fn results_title(&self, mut info: String) -> Line<'static> {
        if self.res_filtering || !self.res_filter.is_empty() {
            info += &format!("· /{} ", self.res_filter);
        }
        if self.results.len() > 1 {
            let mut spans: Vec<Span> = self
                .results
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let label = tab_label(i, &r.sql);
                    if i == self.res_tab { label.bold().reversed() } else { label.fg(theme::get().muted) }
                })
                .collect();
            spans.push(format!(" {info}").into());
            Line::from(spans)
        } else {
            Line::from(format!(" Results {info}"))
        }
    }

    /// The bottom border: where the cursor is, the cursor column's full type, and the sort.
    fn results_footer(&self) -> Line<'static> {
        let t = self.table();
        let Some(name) = t.headers.get(self.res_col) else { return Line::default() };
        let more = if self.result().is_some_and(|r| r.more) { "+" } else { "" };
        let pos = if self.res_rows.is_empty() { 0 } else { self.res_sel + 1 };
        let ty = self.result().and_then(|r| r.kinds.get(self.res_col)).map_or("", |k| k.0.as_str());
        let mut text =
            format!(" row {}/{}{more} · col {}/{} {name} {ty} ", group_digits(pos), group_digits(self.res_rows.len()), self.res_col + 1, t.headers.len());
        if let Some((c, asc)) = self.sort {
            text += &format!("· sorted by {} {} ", t.headers.get(c).map_or("", String::as_str), if asc { "↑" } else { "↓" });
        }
        Line::styled(text, Style::new().fg(theme::get().muted))
    }

    /// The record layout: the cursor row as one field per line, name, type and value; j/k move between fields, h/l between rows.
    fn draw_record(&mut self, f: &mut Frame, area: Rect, focused: bool) {
        let current = self.results.get(self.res_tab);
        let t = current.map_or(&NO_TABLE, |r| &r.table);
        let kinds = current.map_or(&[][..], |r| &r.kinds);
        let n = t.headers.len();
        let th = theme::get();
        self.res_sel = self.res_sel.min(self.res_rows.len().saturating_sub(1));
        self.res_col = self.res_col.min(n.saturating_sub(1));
        let height = (area.height.saturating_sub(2) as usize).max(1);
        self.res_height = height;
        // Scroll the fields so the cursor field is on screen.
        if self.res_col < self.res_col_off {
            self.res_col_off = self.res_col;
        } else if self.res_col >= self.res_col_off + height {
            self.res_col_off = self.res_col + 1 - height;
        }
        let name_w = t.headers.iter().map(|h| h.width()).max().unwrap_or(0).clamp(4, 30);
        let type_w = kinds.iter().map(|k| k.0.width()).max().unwrap_or(0).min(16);
        let value_w = (area.width as usize).saturating_sub(2 + name_w + type_w + 6).max(4);
        let record = self.res_rows.get(self.res_sel).map(|&r| &t.rows[r]);
        let fmt = self.settings.number_format;
        let rows = (self.res_col_off..n.min(self.res_col_off + height)).map(|i| {
            let kind = kinds.get(i).map_or(ValueKind::Other, |c| c.1);
            let v = record.map_or("", |r| r[i].as_str());
            let numeric = matches!(kind, ValueKind::Integer | ValueKind::Float | ValueKind::Decimal);
            let id = t.headers[i].eq_ignore_ascii_case("id") || t.headers[i].to_ascii_lowercase().ends_with("_id");
            let shown = show_value(v, kind, (fmt && numeric && !id).then_some(0));
            let style = if v == db::NULL { Style::new().fg(th.muted) } else { kind_style(kind, v) };
            Row::new(vec![
                Cell::from(fit_cell(&t.headers[i], name_w, false)).style(Style::new().fg(th.accent).bold()),
                Cell::from(fit_cell(kinds.get(i).map_or("", |c| c.0.as_str()), type_w, false)).style(Style::new().fg(th.muted).italic()),
                Cell::from(fit_cell(&shown, value_w, false)).style(style),
            ])
        });
        let constraints = [Constraint::Length(name_w as u16 + 2), Constraint::Length(type_w as u16 + 2), Constraint::Min(0)];
        let pos = if self.res_rows.is_empty() { 0 } else { self.res_sel + 1 };
        let more = if self.result().is_some_and(|r| r.more) { "+" } else { "" };
        let info = format!("record {pos}/{}{more} · field {}/{n} · h/l row, j/k field ", self.res_rows.len(), self.res_col + 1);
        let block = Block::bordered().title(self.results_title(info)).border_style(border(focused));
        let mut table = TableWidget::new(rows, constraints).block(block).column_spacing(1);
        let mut state = TableState::default();
        if focused && record.is_some() {
            table = table.row_highlight_style(Style::new().bg(th.row_bg)).cell_highlight_style(Style::new().reversed().bold());
            state.select_cell(Some((self.res_col - self.res_col_off, 2)));
        }
        f.render_stateful_widget(table, area, &mut state);
    }

    fn draw_popup(&mut self, f: &mut Frame, area: Rect) {
        let boxed = |title: String| Block::bordered().title(title).border_style(border(true));
        let matches = match &self.popup {
            Some(Popup::Picker { input, .. }) => self.picker_matches(&input.lines()[0]),
            Some(Popup::Finder { input, .. }) => self.finder_matches(&input.lines()[0]),
            Some(Popup::Columns { input, .. }) => self.column_matches(&input.lines()[0]),
            _ => vec![],
        };
        let found = match &self.popup {
            Some(Popup::Picker { input, .. }) => self.found_matches(&input.lines()[0]),
            _ => vec![],
        };
        let queries = match &self.popup {
            Some(Popup::Queries { library, filter, .. }) => self.query_items(*library, filter),
            _ => vec![],
        };
        let Some(p) = &mut self.popup else { return };
        match p {
            Popup::Keymaps { .. } => {
                let needle = match &self.popup {
                    Some(Popup::Keymaps { input, .. }) => input.lines()[0].clone(),
                    _ => String::new(),
                };
                let rows = self.keymap_rows(&needle);
                let Some(Popup::Keymaps { input: inp, sel, capture }) = &mut self.popup else { unreachable!() };
                *sel = (*sel).min(rows.len().saturating_sub(1));
                let r = centered(area, area.width.saturating_sub(8).min(110), area.height.saturating_sub(4));
                let [top, list] = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(r);
                clear(f, r);
                let title = match capture {
                    Some((ctx, rhs)) => format!(" Press the new key for {rhs} ({ctx}) — esc cancels "),
                    None => " Keymaps — type to filter · enter rebind · ctrl+x remove yours · esc close ".into(),
                };
                inp.set_block(boxed(title));
                f.render_widget(&*inp, top);
                let t = theme::get();
                let lines: Vec<Line> = rows
                    .iter()
                    .map(|row| {
                        let keys = Span::styled(format!("{:<16}", row.keys), Style::new().fg(t.warn).bold());
                        let mine = if row.rhs.is_none() { "yours ".fg(t.ok) } else { "      ".into() };
                        Line::from(vec![format!("{:<9}", row.ctx).fg(t.accent), mine, keys, row.desc.clone().fg(t.muted)])
                    })
                    .collect();
                let mut state = ListState::default().with_selected(Some(*sel));
                f.render_stateful_widget(
                    List::new(lines).block(Block::bordered().border_style(border(true))).highlight_style(Style::new().reversed()),
                    list,
                    &mut state,
                );
            }
            Popup::Translate { sel } => {
                let to = SOURCE_DIALECTS.iter().find(|d| Some(d.1) == self.sql_dialect).map_or("this connection", |d| d.0);
                let title = format!(" Translate from… into {to} — enter pick · esc cancel ");
                let r = centered(area, title.chars().count() as u16 + 2, SOURCE_DIALECTS.len() as u16 + 2);
                clear(f, r);
                let lines: Vec<Line> = SOURCE_DIALECTS.iter().map(|(label, _)| Line::from(format!(" {label} "))).collect();
                let mut state = ListState::default().with_selected(Some(*sel));
                f.render_stateful_widget(List::new(lines).block(boxed(title)).highlight_style(Style::new().reversed()), r, &mut state);
            }
            Popup::Follow { title, choices, sel } => {
                let title = format!("{title}— enter pick · esc cancel ");
                let w = choices.iter().map(|(l, _)| l.chars().count() + 4).max().unwrap_or(30).max(title.chars().count() + 2) as u16;
                let r = centered(area, w, choices.len() as u16 + 2);
                clear(f, r);
                let lines: Vec<Line> = choices.iter().map(|(l, _)| Line::from(format!(" {l} "))).collect();
                let mut state = ListState::default().with_selected(Some(*sel));
                let list = List::new(lines).block(boxed(title)).highlight_style(Style::new().reversed());
                f.render_stateful_widget(list, r, &mut state);
            }
            Popup::MoveTo { table, dests, sel, .. } => {
                let w = dests.iter().map(|(l, _)| l.chars().count() as u16 + 4).max().unwrap_or(30).max(44);
                let r = centered(area, w, dests.len() as u16 + 2);
                clear(f, r);
                let lines: Vec<Line> = dests.iter().map(|(l, _)| Line::from(format!(" {l} "))).collect();
                let mut state = ListState::default().with_selected(Some(*sel));
                let list = List::new(lines).block(boxed(format!(" Move {table} — enter pick · esc cancel "))).highlight_style(Style::new().reversed());
                f.render_stateful_widget(list, r, &mut state);
            }
            Popup::Themes { sel, .. } => {
                let r = centered(area, 40, theme::THEMES.len() as u16 + 2);
                clear(f, r);
                let lines: Vec<Line> = theme::THEMES.iter().map(|t| Line::from(format!(" {} ", t.name))).collect();
                let mut state = ListState::default().with_selected(Some(*sel));
                let list = List::new(lines).block(boxed(" Colorscheme — enter keep · esc back ".into())).highlight_style(Style::new().reversed());
                f.render_stateful_widget(list, r, &mut state);
            }
            Popup::Help { section, scroll } => {
                let r = area.inner(Margin::new(2, 2));
                let block = boxed(format!(" Help · j/k scroll · h/l or tab section · 1-{} jump · q close ", HELP_SECTIONS.len()));
                let [nav, page] = Layout::horizontal([Constraint::Length(24), Constraint::Min(0)]).spacing(1).areas(block.inner(r));
                clear(f, r);
                f.render_widget(block, r);
                let titles: Vec<Line> = HELP_SECTIONS
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let line = Line::from(format!(" {} {} ", i + 1, s.title));
                        if i == *section { line.bold().reversed() } else { line }
                    })
                    .collect();
                f.render_widget(Paragraph::new(titles), nav);
                let lines = help_lines(&HELP_SECTIONS[*section], page.width as usize);
                *scroll = (*scroll).min(lines.len().saturating_sub(page.height as usize) as u16);
                self.help_height = page.height;
                f.render_widget(Paragraph::new(lines).scroll((*scroll, 0)), page);
            }
            Popup::Value { column, value, tree } => {
                let r = centered(area, area.width * 3 / 4, area.height * 2 / 3);
                clear(f, r);
                match tree.as_ref().filter(|t| !t.text) {
                    Some(tree) => {
                        let title = format!(" {column} — h/l fold · z/Z fold all · t text · y copy · esc close ");
                        let mut state = ListState::default().with_selected(Some(tree.sel));
                        let list = List::new(tree.lines()).block(boxed(title)).highlight_style(Style::new().reversed());
                        f.render_stateful_widget(list, r, &mut state);
                    }
                    None => {
                        let hint = if tree.is_some() { "t tree · " } else { "" };
                        let title = format!(" {column} — {hint}y copy · esc close ");
                        f.render_widget(Paragraph::new(value.as_str()).wrap(Wrap { trim: false }).block(boxed(title)), r);
                    }
                }
            }
            Popup::Confirm { message, .. } => {
                let w = area.width.min(80);
                let h = message.lines().map(|l| wrap(l, w.saturating_sub(2) as usize).len() as u16).sum::<u16>() + 2;
                let r = centered(area, w, h);
                clear(f, r);
                f.render_widget(Paragraph::new(message.as_str()).wrap(Wrap { trim: false }).block(boxed(" Confirm ".into())), r);
            }
            Popup::TableForm(form) => {
                let t = theme::get();
                let focus = |i: usize, text: &str, w: usize| {
                    if i == form.at {
                        Span::styled(format!("{text}▏{}", " ".repeat(w.saturating_sub(text.chars().count() + 1))), Style::new().fg(t.accent).bold())
                    } else {
                        Span::raw(format!("{text:<w$}"))
                    }
                };
                let check = |i: usize, on: bool, w: usize| {
                    let s = format!("{:<w$}", if on { "[x]" } else { "[ ]" });
                    if i == form.at { Span::styled(s, Style::new().fg(t.accent).bold().reversed()) } else { Span::raw(s) }
                };
                let mut lines = vec![];
                let base = form.base();
                match &form.adding {
                    Some((_, table)) => lines.push(Line::from(vec!["Table   ".fg(t.muted), table.clone().bold()])),
                    None => lines.push(Line::from(vec!["Table   ".fg(t.muted), focus(0, &form.table, 30)])),
                }
                lines.push(Line::default());
                lines.push(Line::from(format!("  {:<20}{:<24}{:<5}{:<10}{:<14}{}", "Column", "Type", "PK", "Not null", "Default", "References")).fg(t.muted));
                for (r, c) in form.cols.iter().enumerate() {
                    let mark = if form.pos().is_some_and(|(row, _)| row == r) { "› " } else { "  " };
                    let at = base + FORM_FIELDS * r;
                    lines.push(Line::from(vec![
                        mark.fg(t.accent),
                        focus(at, &c.name, 20),
                        focus(at + 1, &c.ty, 24),
                        check(at + 2, c.pk, 5),
                        check(at + 3, c.pk || c.not_null, 10),
                        focus(at + 4, &c.default, 14),
                        focus(at + 5, &c.references, 20),
                    ]));
                }
                lines.push(Line::default());
                let sugg = form.suggestions();
                if !sugg.is_empty() {
                    let label = if matches!(form.pos(), Some((_, 5))) { "tables " } else { "types " };
                    let mut spans = vec![label.fg(t.muted)];
                    for (i, s) in sugg.iter().enumerate() {
                        let style = if i == form.sel % sugg.len() { Style::new().fg(t.on_badge).bg(t.accent) } else { Style::new().fg(t.fg) };
                        spans.extend([Span::styled(format!(" {s} "), style), " ".into()]);
                    }
                    lines.push(Line::from(spans));
                }
                match &form.error {
                    Some(e) => lines.push(Line::from(e.clone()).fg(t.error)),
                    None => lines.push(
                        Line::from("tab next field/accept type · space toggles [ ] · ↑↓ pick type or row · ctrl+d remove row · enter create · esc cancel")
                            .fg(t.muted),
                    ),
                }
                let title = match &form.adding {
                    Some((_, table)) => format!(" Add columns to {table} "),
                    None => " New table ".into(),
                };
                let w = area.width.saturating_sub(4).min(110);
                let h = lines.iter().map(|l| wrap(&l.to_string(), w.saturating_sub(2) as usize).len().max(1) as u16).sum::<u16>() + 2;
                let r = centered(area, w, h);
                clear(f, r);
                f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(boxed(title)), r);
            }
            Popup::ObjectPrompt { title, input: inp, .. } => {
                let r = centered(area, 80, 3);
                inp.set_block(boxed(format!(" {title} ")));
                clear(f, r);
                f.render_widget(&*inp, r);
            }
            Popup::Command(_) | Popup::Search(_) => {
                let title = if matches!(p, Popup::Search(_)) { " / search " } else { " : " };
                let Some(Popup::Command(inp) | Popup::Search(inp)) = &mut self.popup else { unreachable!() };
                let r = Rect { y: area.bottom().saturating_sub(3), height: 3, ..area };
                inp.set_block(boxed(title.into()));
                clear(f, r);
                f.render_widget(&*inp, r);
            }
            Popup::SaveAs(inp) => {
                let r = centered(area, 60, 3);
                inp.set_block(boxed(" Save query as ".into()));
                clear(f, r);
                f.render_widget(&*inp, r);
            }
            Popup::Export { .. } | Popup::ImportName(_) | Popup::ImportPath(_) => {
                let title = match p {
                    Popup::Export { fmt_key, .. } => {
                        format!(" Export {} to: ", db::FORMATS.iter().find(|f| f.key == *fmt_key).map_or("Markdown", |f| f.label))
                    }
                    Popup::ImportName(_) => {
                        let path = self.import_queue.front().map_or("", String::as_str);
                        let file = std::path::Path::new(path).file_name().map_or(path.into(), |n| n.to_string_lossy().into_owned());
                        let (n, total) = (self.import_plan.len() + 1, self.import_plan.len() + self.import_queue.len());
                        format!(" Import {file} as table ({n}/{total}): ")
                    }
                    _ => " Import file: path to a csv/tsv/json/ndjson/parquet/xlsx file ".into(),
                };
                let Some(Popup::Export { input: inp, .. } | Popup::ImportName(inp) | Popup::ImportPath(inp)) = &mut self.popup else { unreachable!() };
                let r = centered(area, 80, 3);
                inp.set_block(boxed(title));
                clear(f, r);
                f.render_widget(&*inp, r);
            }
            Popup::ConnForm(form) => {
                let t = theme::get();
                let kind = form.kind();
                let mut lines = vec![];
                for (i, fld) in form.fields().into_iter().enumerate() {
                    let at = i == form.at;
                    let val = form.value(fld);
                    let shown = match fld {
                        crate::connform::Field::Password => "•".repeat(val.chars().count()),
                        crate::connform::Field::Type => format!("‹ {val} ›"),
                        _ => val.to_string(),
                    };
                    let label = format!("{:>15}  ", fld.label(kind));
                    let label = if form.bad == Some(fld) {
                        label.fg(t.error).bold()
                    } else if at {
                        label.fg(t.accent).bold()
                    } else {
                        label.fg(t.muted)
                    };
                    let mut spans = vec![label];
                    if at {
                        spans.push(Span::styled(format!("{shown}▏"), Style::new().fg(t.accent).bold()));
                    } else {
                        spans.push(shown.into());
                    }
                    if val.is_empty() || at {
                        spans.push(format!("  {}", fld.hint(kind)).fg(t.muted));
                    }
                    lines.push(Line::from(spans));
                }
                lines.push(Line::default());
                lines.push(Line::from(vec!["            URL  ".fg(t.muted), conn_name(&form.url()).fg(t.muted)]));
                lines.push(Line::default());
                match &form.error {
                    Some(e) => lines.push(Line::from(e.clone()).fg(t.error)),
                    None => lines.push(Line::from("tab/↑↓ field · ←→ change type · ctrl+t test · enter connect & save · esc cancel").fg(t.muted)),
                }
                let title = if form.editing.is_some() { " Edit connection " } else { " New connection " };
                let w = area.width.saturating_sub(4).min(100);
                let h = lines.iter().map(|l| wrap(&l.to_string(), w.saturating_sub(2) as usize).len().max(1) as u16).sum::<u16>() + 2;
                let r = centered(area, w, h);
                clear(f, r);
                f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(boxed(title.into())), r);
            }
            Popup::Queries { library, sel, filter, filtering } => {
                *sel = (*sel).min(queries.len().saturating_sub(1));
                let r = centered(area, 100, area.height * 4 / 5);
                clear(f, r);
                let what = if *library { "Saved queries" } else { "History" };
                let keys =
                    if *library { "enter load · / filter · d delete · esc close" } else { "enter load · / filter · * star · d delete · esc close" };
                let title = if *filtering || !filter.is_empty() { format!(" {what} /{filter} ") } else { format!(" {what} — {keys} ") };
                let lines: Vec<Line> =
                    queries.iter().map(|q| Line::from(vec![format!("{}  ", q.label).fg(theme::get().warn), q.sql.replace('\n', " ").into()])).collect();
                let mut state = ListState::default().with_selected(Some(*sel));
                let list = List::new(lines).block(boxed(title)).highlight_style(Style::new().reversed());
                f.render_stateful_widget(list, r, &mut state);
            }
            Popup::Picker { .. } | Popup::Finder { .. } | Popup::Columns { .. } => {
                let finder = matches!(p, Popup::Finder { .. });
                let columns = matches!(p, Popup::Columns { .. });
                let Some(Popup::Picker { input: inp, sel } | Popup::Finder { input: inp, sel } | Popup::Columns { input: inp, sel }) = &mut self.popup else {
                    unreachable!()
                };
                let connect_to = (!finder && !columns).then(|| inp.lines()[0].trim().to_string()).filter(|t| !t.is_empty());
                *sel = (*sel).min((matches.len() + found.len() + connect_to.is_some() as usize).saturating_sub(1));
                let r = centered(area, 70, 20);
                let [top, list] = Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(r);
                clear(f, r);
                let title = match (finder, columns) {
                    (true, _) => " Find object — type to fuzzy match ",
                    (_, true) => " Jump to column — type to fuzzy match ",
                    _ => " Connect — type to filter ",
                };
                inp.set_block(boxed(title.into()));
                f.render_widget(&*inp, top);
                let mut lines: Vec<Line> = matches
                    .iter()
                    .map(|&i| {
                        if columns {
                            Line::from(self.results[self.res_tab].table.headers[i].clone())
                        } else if finder {
                            let o = &self.objects[i];
                            Line::from(vec![
                                format!("{:<11}", o.kind.folder()).fg(theme::get().warn),
                                format!("{}.", o.schema).fg(theme::get().muted),
                                o.name.clone().bold(),
                            ])
                        } else {
                            Line::from(vec![self.conns[i].name.clone().bold(), "  ".into(), conn_name(&self.conns[i].url).fg(theme::get().muted)])
                        }
                    })
                    .collect();
                lines.extend(found.iter().map(|&i| {
                    let f = &self.found[i];
                    Line::from(vec![
                        format!("{:<7}", f.source).fg(theme::get().accent),
                        f.label.clone().bold(),
                        "  ".into(),
                        conn_name(&f.url).fg(theme::get().muted),
                    ])
                }));
                lines.extend(connect_to.map(|t| Line::from(format!("Connect to: {t}")).fg(theme::get().ok)));
                let mut state = ListState::default().with_selected(Some(*sel));
                f.render_stateful_widget(
                    List::new(lines).block(Block::bordered().border_style(border(true))).highlight_style(Style::new().reversed()),
                    list,
                    &mut state,
                );
            }
        }
    }
}

/// A help page as screen lines `width` wide: the title, then paragraphs wrapped and keys in a column.
fn help_lines(section: &HelpSection, width: usize) -> Vec<Line<'static>> {
    let mut out = vec![Line::from(section.title).bold().underlined(), Line::default()];
    for line in section.lines {
        match line {
            HelpLine::Text(text) => out.extend(wrap(text, width).into_iter().map(Line::from)),
            HelpLine::Key(keys, desc) => {
                let style = Style::new().fg(theme::get().warn).bold();
                let mut desc = wrap(desc, width.saturating_sub(HELP_KEY_W)).into_iter();
                // Keys too long for the column get lines of their own.
                if keys.chars().count() >= HELP_KEY_W {
                    out.extend(wrap(keys, width).into_iter().map(|k| Line::styled(k, style)));
                } else {
                    out.push(Line::from(vec![Span::styled(format!("{keys:<HELP_KEY_W$}"), style), desc.next().unwrap_or_default().into()]));
                }
                out.extend(desc.map(|d| Line::from(vec![" ".repeat(HELP_KEY_W).into(), d.into()])));
            }
            HelpLine::Blank => out.push(Line::default()),
        }
    }
    out
}

/// `INSERT INTO table (cols) VALUES ('', ...);` and the char offset of the first value's inside.
fn insert_sql(q: char, table: &str, cols: &[String]) -> (String, usize) {
    let names = cols.iter().map(|h| db::quote_ident(q, h)).collect::<Vec<_>>().join(", ");
    let head = format!("INSERT INTO {table} ({names}) VALUES (");
    let vals = vec!["''"; cols.len()].join(", ");
    (format!("{head}{vals});"), head.chars().count() + 1)
}

/// Greedy word wrap to `width` chars; words longer than a line are split.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let (mut out, mut line) = (vec![], String::new());
    for word in text.split_whitespace() {
        let len = line.chars().count();
        if len > 0 && len + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        while line.chars().count() > width {
            out.push(line.chars().take(width).collect());
            line = line.chars().skip(width).collect();
        }
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

fn draw_menu(f: &mut Frame, area: Rect, (title, items): (&str, &[(&str, &str)])) {
    // Each row is " {key:>5} → {label}" plus the two borders.
    let w = items.iter().map(|(k, l)| k.chars().count().max(5) + 4 + l.chars().count()).max().unwrap_or(20).max(24) as u16 + 2;
    let h = items.len() as u16 + 2;
    let r = Rect { x: area.right().saturating_sub(w + 1), y: area.bottom().saturating_sub(h), width: w.min(area.width), height: h.min(area.height) };
    let lines: Vec<Line> = items
        .iter()
        .map(|(k, label)| {
            let label = if label.starts_with('+') { label.to_string().fg(theme::get().special) } else { label.to_string().into() };
            Line::from(vec![format!(" {k:>5} ").fg(theme::get().warn).bold(), "→ ".fg(theme::get().muted), label])
        })
        .collect();
    clear(f, r);
    f.render_widget(Paragraph::new(lines).block(Block::bordered().title(format!(" {title} ")).border_style(border(true))), r);
}

/// A file path as a terminal pastes a dropped file: maybe quoted, with escaped spaces, or under `~/`.
fn dropped_path(text: &str) -> String {
    let t = text.trim();
    let t = ['"', '\''].iter().find_map(|&q| t.strip_prefix(q)?.strip_suffix(q)).unwrap_or(t);
    let t = t.replace("\\ ", " ");
    match (t.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => t,
    }
}

/// Every path in dropped text: split on whitespace that isn't escaped or quoted, each piece as `dropped_path` reads it.
fn dropped_paths(text: &str) -> Vec<String> {
    let (mut pieces, mut piece, mut quote) = (vec![], String::new(), None);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', None) => piece.extend([Some(c), chars.next()].into_iter().flatten()),
            ('"' | '\'', None) => {
                quote = Some(c);
                piece.push(c);
            }
            (c, Some(q)) if c == q => {
                quote = None;
                piece.push(c);
            }
            (c, None) if c.is_whitespace() => pieces.push(std::mem::take(&mut piece)),
            _ => piece.push(c),
        }
    }
    pieces.push(piece);
    pieces.iter().map(|p| dropped_path(p)).filter(|p| !p.is_empty()).collect()
}

/// The text of a burst of plain key presses read at once, which only a terminal typing a dropped path produces.
fn burst_text(events: &[Event]) -> Option<String> {
    let mut text = String::new();
    for e in events {
        let Event::Key(key) = e else { return None };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return None;
        }
        text.push(match key.code {
            KeyCode::Char(c) => c,
            KeyCode::Enter => '\n',
            KeyCode::Tab => '\t',
            _ => return None,
        });
    }
    (text.chars().count() >= 8).then_some(text)
}

/// A table name from a file's stem: lowercase letters, digits and `_`, not starting with a digit.
fn table_name(path: &str) -> String {
    let file = std::path::Path::new(path).file_name().map_or(String::new(), |f| f.to_string_lossy().to_lowercase());
    let file = file.strip_suffix(".gz").unwrap_or(&file);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let name: String = stem.chars().map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' { c } else { '_' }).collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) { format!("t_{name}") } else { name }
}

/// Dialects a query can be translated from: (label, polyglot-sql name).
const SOURCE_DIALECTS: &[(&str, &str)] = &[
    ("PostgreSQL", "postgres"),
    ("MySQL / MariaDB", "mysql"),
    ("SQL Server", "tsql"),
    ("SQLite", "sqlite"),
    ("DuckDB", "duckdb"),
    ("Oracle", "oracle"),
    ("ClickHouse", "clickhouse"),
    ("Trino", "trino"),
    ("Presto", "presto"),
    ("Snowflake", "snowflake"),
    ("BigQuery", "bigquery"),
    ("Databricks", "databricks"),
    ("Redshift", "redshift"),
    ("Spark", "spark"),
];

/// `sql` rewritten from dialect `from` into `to` (polyglot-sql names), one statement per paragraph.
fn translate_sql(sql: &str, from: &str, to: &str) -> Result<String, String> {
    let opts = polyglot_sql::TranspileOptions::pretty();
    let stmts = polyglot_sql::transpile_with_by_name(sql, from, to, &opts).map_err(|e| e.to_string())?;
    Ok(stmts.join(";\n\n") + ";")
}

fn format_sql(sql: &str) -> String {
    let opts = sqlformat::FormatOptions { uppercase: Some(true), lines_between_queries: 2, ..Default::default() };
    sqlformat::format(sql, &sqlformat::QueryParams::None, &opts)
}

/// Rewrites the editor's lines through `f`, keeping the undo history and the cursor.
fn rewrite_lines(e: &mut TextArea<'static>, f: impl FnOnce(&mut Vec<String>)) {
    let (row, col) = e.cursor();
    let mut lines = e.lines().to_vec();
    f(&mut lines);
    if lines == e.lines() {
        return;
    }
    e.select_all();
    e.insert_str(lines.join("\n"));
    e.move_cursor(CursorMove::Jump(row as u16, col as u16));
}

/// The open and close chars `c` stands for when surrounding; any other char wraps both sides.
fn surround_pair(c: char) -> (char, char) {
    match c {
        '(' | ')' | 'b' => ('(', ')'),
        '[' | ']' => ('[', ']'),
        '{' | '}' | 'B' => ('{', '}'),
        '<' | '>' => ('<', '>'),
        _ => (c, c),
    }
}

/// Puts `new` around the char range [s, e), or with `old` first removes the chars at s and e - 1.
fn surround(lines: &mut [String], s: (usize, usize), e: (usize, usize), old: bool, new: Option<(char, char)>) {
    let mut at = |(r, c): (usize, usize), ch: Option<char>| {
        let mut l: Vec<char> = lines[r].chars().collect();
        if old {
            l.remove(c);
        }
        if let Some(ch) = ch {
            l.insert(c, ch);
        }
        lines[r] = l.into_iter().collect();
    };
    // The end first, so s stays put.
    at(if old { (e.0, e.1 - 1) } else { e }, new.map(|p| p.1));
    at(s, new.map(|p| p.0));
}

fn toggle_comment(lines: &mut [String]) {
    let filled = |l: &&mut String| !l.trim().is_empty();
    let commented = lines.iter_mut().filter(filled).all(|l| l.trim_start().starts_with("--"));
    for l in lines.iter_mut().filter(filled) {
        let indent = l.len() - l.trim_start().len();
        let (head, rest) = l.split_at(indent);
        *l = if commented { format!("{head}{}", rest.strip_prefix("-- ").or(rest.strip_prefix("--")).unwrap()) } else { format!("{head}-- {rest}") };
    }
}

fn indent(lines: &mut [String], right: bool) {
    for l in lines {
        if right {
            l.insert_str(0, "  ");
        } else {
            let n = l.len() - l.trim_start_matches(' ').len();
            l.drain(..n.min(2));
        }
    }
}

fn toggle_case(c: char) -> char {
    if c.is_uppercase() { c.to_lowercase().next().unwrap() } else { c.to_uppercase().next().unwrap() }
}

fn flip_find(kind: char) -> char {
    match kind {
        'f' => 'F',
        'F' => 'f',
        't' => 'T',
        _ => 't',
    }
}

/// Column of the f/F/t/T target on `line` from `col`.
fn find_char(line: &[char], col: usize, c: char, kind: char) -> Option<usize> {
    match kind {
        'f' => (col + 1..line.len()).find(|&i| line[i] == c),
        't' => (col + 1..line.len()).find(|&i| line[i] == c).map(|i| i - 1),
        'F' => (0..col).rev().find(|&i| line[i] == c),
        _ => (0..col).rev().find(|&i| line[i] == c).map(|i| i + 1),
    }
}

/// Char range [start, end) of a vim text object (w W " ' ` ( [ { and their closers) around `col` in `line`,
/// which is one line, or the whole buffer joined with newlines for brackets.
fn text_object(line: &[char], col: usize, obj: char, around: bool) -> Option<(usize, usize)> {
    if line.is_empty() {
        return None;
    }
    let col = col.min(line.len() - 1);
    let pair = |open: char, close: char| {
        let mut depth = 0;
        let s = (0..=col).rev().find(|&i| {
            if line[i] == close && i != col {
                depth += 1;
            } else if line[i] == open {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            false
        })?;
        let mut depth = 0;
        let e = (s + 1..line.len()).find(|&i| {
            if line[i] == open {
                depth += 1;
            } else if line[i] == close {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            false
        })?;
        Some(if around { (s, e + 1) } else { (s + 1, e) })
    };
    match obj {
        'w' | 'W' => {
            let class = |c: char| match c {
                _ if c.is_whitespace() => 0,
                _ if obj == 'W' || c.is_alphanumeric() || c == '_' => 1,
                _ => 2,
            };
            let k = class(line[col]);
            let mut s = col;
            while s > 0 && class(line[s - 1]) == k {
                s -= 1;
            }
            let mut e = col + 1;
            while e < line.len() && class(line[e]) == k {
                e += 1;
            }
            if around {
                while e < line.len() && line[e].is_whitespace() {
                    e += 1;
                }
            }
            Some((s, e))
        }
        '"' | '\'' | '`' => {
            // Like vim: quotes pair up from the line start, and a cursor before any pair takes the next one.
            let q: Vec<usize> = (0..line.len()).filter(|&i| line[i] == obj).collect();
            let n = q.iter().take_while(|&&i| i < col).count();
            let k = if q.get(n) == Some(&col) || n % 2 == 0 { n - n % 2 } else { n - 1 };
            let (s, e) = (*q.get(k)?, *q.get(k + 1)?);
            Some(if around { (s, e + 1) } else { (s + 1, e) })
        }
        '(' | ')' | 'b' => pair('(', ')'),
        '[' | ']' => pair('[', ']'),
        '{' | '}' | 'B' => pair('{', '}'),
        _ => None,
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn select_line(e: &mut TextArea) {
    e.move_cursor(CursorMove::Head);
    e.start_selection();
    let row = e.cursor().0;
    e.move_cursor(CursorMove::Down);
    if e.cursor().0 == row {
        e.move_cursor(CursorMove::End);
    } else {
        e.move_cursor(CursorMove::Head);
    }
}

fn first_non_blank(e: &mut TextArea) {
    e.move_cursor(CursorMove::Head);
    let (row, _) = e.cursor();
    let n = e.lines()[row].chars().take_while(|c| c.is_whitespace()).count();
    (0..n).for_each(|_| e.move_cursor(CursorMove::Forward));
}

/// Result cell colour by value kind; negative numbers read as red like a ledger.
fn kind_style(kind: ValueKind, value: &str) -> Style {
    use ValueKind::*;
    let t = theme::get();
    let fg = match kind {
        Integer | Float | Decimal if value.starts_with('-') => t.negative,
        Integer => t.int,
        Float => t.float,
        Decimal => t.decimal,
        Bool if matches!(value, "false" | "f") => t.negative,
        Bool => t.decimal,
        Date | Time | Timestamp => t.time,
        Interval => t.interval,
        Uuid => t.uuid,
        Json | Nested => t.json,
        Binary => t.muted,
        Text | Other => return Style::new(),
    };
    Style::new().fg(fg)
}

/// The theme's background and text color.
fn base_style() -> Style {
    let t = theme::get();
    Style::new().bg(t.bg).fg(t.fg)
}

/// Blanks a popup's area in the theme's colors.
fn clear(f: &mut Frame, r: Rect) {
    f.render_widget(Clear, r);
    f.render_widget(Block::new().style(base_style()), r);
}

/// ratatui counts \r, \t etc. as one column and writes them raw, so the terminal moves its cursor
/// and leaves stray text over other panes. Whatever text they came from, show them as spaces.
fn scrub_controls(buf: &mut ratatui::buffer::Buffer) {
    for cell in &mut buf.content {
        if cell.symbol().contains(char::is_control) {
            cell.set_symbol(" ");
        }
    }
}

fn border(focused: bool) -> Style {
    if focused { Style::new().fg(theme::get().accent).add_modifier(Modifier::BOLD) } else { Style::new().fg(theme::get().muted) }
}

/// ` 2 select * from t… `: a result tab's number and its statement on one line.
fn tab_label(i: usize, sql: &str) -> String {
    let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let sql = if sql.chars().count() > 24 { sql.chars().take(23).collect::<String>() + "…" } else { sql };
    format!(" {} {sql} ", i + 1)
}

/// Rows as CSV (c), a JSON array (j) or a Markdown table (m), with `headers` first.
pub fn table_text<'a>(headers: &'a [String], rows: impl Iterator<Item = &'a Vec<String>>, fmt: char) -> Option<String> {
    Some(match fmt {
        'c' => {
            let field = |v: &String| {
                let v = db::shown(v);
                if v.contains([',', '"', '\n', '\r']) { format!("\"{}\"", v.replace('"', "\"\"")) } else { v.to_string() }
            };
            std::iter::once(headers).chain(rows.map(Vec::as_slice)).map(|r| r.iter().map(field).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join("\n")
                + "\n"
        }
        'j' => {
            let objs: Vec<serde_json::Value> = rows
                .map(|r| {
                    let m = headers.iter().zip(r).map(|(h, v)| {
                        let v = match v.as_str() {
                            db::NULL => serde_json::Value::Null,
                            v => (v.parse::<i64>().ok().map(serde_json::Number::from))
                                .or_else(|| v.parse::<f64>().ok().and_then(serde_json::Number::from_f64))
                                .map_or(serde_json::Value::String(v.into()), serde_json::Value::Number),
                        };
                        (h.clone(), v)
                    });
                    serde_json::Value::Object(m.collect())
                })
                .collect();
            serde_json::to_string_pretty(&objs).ok()?
        }
        'm' => {
            let line = |r: &[String]| format!("| {} |", r.iter().map(|v| db::shown(v).replace('|', "\\|").replace('\n', " ")).collect::<Vec<_>>().join(" | "));
            let sep = format!("|{}|", vec!["---"; headers.len()].join("|"));
            std::iter::once(line(headers)).chain([sep]).chain(rows.map(|r| line(r))).collect::<Vec<_>>().join("\n") + "\n"
        }
        _ => return None,
    })
}

/// The (schema, table) a single-table SELECT reads, parsed in `dialect` (a polyglot-sql name).
/// None if it can't be parsed; Some(None) for joins, subqueries, CTEs and set operations, whose rows no one table holds.
fn select_source(sql: &str, dialect: &str) -> Option<Option<(Option<String>, String)>> {
    use polyglot_sql::Expression;
    let stmts = polyglot_sql::parse_by_name(sql, dialect).ok()?;
    let [Expression::Select(s)] = stmts.as_slice() else { return Some(None) };
    if !s.joins.is_empty() || s.with.is_some() || !s.lateral_views.is_empty() {
        return Some(None);
    }
    let Some([Expression::Table(t)]) = s.from.as_ref().map(|f| f.expressions.as_slice()) else { return Some(None) };
    Some(Some((t.schema.as_ref().map(|i| i.name.clone()), t.name.name.clone())))
}

/// How the results grid is drawn (`t` cycles, saved in settings.json).
#[derive(Clone, Copy, PartialEq, Debug)]
enum TableLayout {
    /// The default: no lines between columns, the type as a glyph after the name, a rule under the header.
    Clean,
    /// Lines between columns, column types under the names, zebra stripes.
    Boxed,
    /// Standard plus a line between rows.
    Grid,
    /// No vertical lines; a rule under the names, like psql.
    Minimal,
    /// Names only, no padding or stripes: the most data per screen.
    Compact,
    /// One row at a time, a field per line (psql's \x).
    Record,
}

impl TableLayout {
    const ALL: [TableLayout; 6] = [TableLayout::Clean, TableLayout::Boxed, TableLayout::Grid, TableLayout::Minimal, TableLayout::Compact, TableLayout::Record];

    fn name(self) -> &'static str {
        ["clean", "boxed", "grid", "minimal", "compact", "record"][self as usize]
    }

    /// `standard` was boxed's name before clean became the default.
    fn parse(name: &str) -> TableLayout {
        match name {
            "standard" => TableLayout::Boxed,
            _ => TableLayout::ALL.into_iter().find(|l| l.name() == name).unwrap_or(TableLayout::Clean),
        }
    }

    fn next(self) -> TableLayout {
        TableLayout::ALL[(self as usize + 1) % TableLayout::ALL.len()]
    }
}

/// A number for the grid: thousands separators, and the fraction padded to `frac` places so points line up.
/// None for anything that isn't a plain decimal number (1e9, NaN, inf), which is shown as is.
fn show_number(v: &str, frac: usize) -> Option<String> {
    let (sign, rest) = v.strip_prefix('-').map_or(("", v), |r| ("-", r));
    let (int, dec) = rest.split_once('.').map_or((rest, None), |(i, d)| (i, Some(d)));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.is_empty() || !digits(int) || dec.is_some_and(|d| !digits(d)) {
        return None;
    }
    let mut out = sign.to_string();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    match dec {
        Some(d) => Some(format!("{out}.{d}{}", " ".repeat(frac.saturating_sub(d.len())))),
        None if frac > 0 => Some(out + &" ".repeat(frac + 1)),
        None => Some(out),
    }
}

/// A value as the grid shows it: ∅ for NULL, ✓ / ✗ before booleans, numbers grouped with their fraction padded
/// to `frac` places when `frac` is given.
fn show_value(v: &str, kind: ValueKind, frac: Option<usize>) -> String {
    if v == db::NULL {
        return "∅".into();
    }
    match (kind, frac) {
        (ValueKind::Bool, _) if matches!(v, "true" | "t") => format!("✓ {v}"),
        (ValueKind::Bool, _) if matches!(v, "false" | "f") => format!("✗ {v}"),
        (_, Some(frac)) => show_number(v, frac).unwrap_or_else(|| v.to_string()),
        _ => v.to_string(),
    }
}

/// A short mark for a column's type in the clean header, like harlequin's: # int, ## bigint, #.# decimal, s text...
fn type_glyph(kind: ValueKind, label: &str) -> &'static str {
    use ValueKind::*;
    let label = label.to_ascii_lowercase();
    match kind {
        Integer if ["big", "int8", "long", "huge"].iter().any(|b| label.contains(b)) => "##",
        Integer => "#",
        Float | Decimal => "#.#",
        Text => "s",
        Bool => "t/f",
        Date => "d",
        Time => "t",
        Timestamp if label.contains("tz") || label.contains("zone") || label.contains("offset") => "tz",
        Timestamp => "ts",
        Interval => "|-|",
        Uuid => "uid",
        Json => "{j}",
        Nested if label.contains('[') || label.contains("list") || label.contains("array") => "[]",
        Nested => "{}",
        Binary => "0b",
        Other => "",
    }
}

/// A header cell: the name in `name_style`, then the muted `suffix` (type glyph, sort mark), cut and padded to
/// `w` like a value, right-aligned over numbers.
fn header_line(name: &str, suffix: &str, w: usize, pad: usize, right: bool, name_style: Style, suffix_style: Style) -> Line<'static> {
    let suffix_w = if suffix.is_empty() { 0 } else { suffix.width() + 1 };
    let name = fit_cell(name, w.saturating_sub(suffix_w).max(1), false).trim().to_string();
    let fill = " ".repeat(w.saturating_sub(name.width() + suffix_w));
    let pad = " ".repeat(pad);
    let mut spans = vec![Span::styled(pad.clone(), suffix_style)];
    if right {
        spans.push(Span::styled(fill.clone(), suffix_style));
    }
    spans.push(Span::styled(name, name_style));
    if !suffix.is_empty() {
        spans.push(Span::styled(format!(" {suffix}"), suffix_style));
    }
    if !right {
        spans.push(Span::styled(fill, suffix_style));
    }
    spans.push(Span::styled(pad, suffix_style));
    Line::from(spans)
}

/// The tint down the cursor column: halfway between the background and the cursor row's.
fn column_tint(th: &theme::Theme) -> ratatui::style::Color {
    use ratatui::style::Color::Rgb;
    match (th.bg, th.row_bg) {
        (Rgb(r1, g1, b1), Rgb(r2, g2, b2)) => {
            Rgb(((r1 as u16 + r2 as u16) / 2) as u8, ((g1 as u16 + g2 as u16) / 2) as u8, ((b1 as u16 + b2 as u16) / 2) as u8)
        }
        _ => th.stripe_bg,
    }
}

/// 1204 -> 1,204.
fn group_digits(n: usize) -> String {
    show_number(&n.to_string(), 0).unwrap_or_default()
}

/// A cell's text in exactly `w` terminal columns plus a space each side: cut with … or padded, by display width,
/// so wide characters (CJK, emoji) keep the columns aligned.
fn fit_cell(s: &str, w: usize, right: bool) -> String {
    use unicode_width::UnicodeWidthChar;
    // A multi-line value shows its first line, then …⏎.
    let (first, more) = s.split_once('\n').map_or((s, false), |(a, _)| (a, true));
    let mut s = first.replace(['\r', '\t'], " ");
    let mark = if more { "…⏎" } else { "…" };
    if more || s.width() > w {
        let room = w.saturating_sub(mark.width());
        let mut used = 0;
        let kept: String = s
            .chars()
            .take_while(|c| {
                used += c.width().unwrap_or(0);
                used <= room
            })
            .collect();
        s = kept + mark;
    }
    let pad = " ".repeat(w.saturating_sub(s.width()));
    if right { format!(" {pad}{s} ") } else { format!(" {s}{pad} ") }
}

/// tui-textarea's scrolling: the first visible row or column after moving the cursor to `cursor`, seeing `len` of them.
fn next_scroll_top(prev_top: u16, cursor: u16, len: u16) -> u16 {
    if cursor < prev_top {
        cursor
    } else if prev_top + len <= cursor {
        cursor + 1 - len
    } else {
        prev_top
    }
}

/// `a/b/c` -> `a/b`; a top-level folder's parent is "".
fn parent_folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(p, _)| p)
}

/// A typed folder path without stray slashes and spaces: ` a//b/ ` -> `a/b`.
fn normalize_folder(text: &str) -> String {
    text.split('/').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/")
}

/// (schema, table, column) of one key column: the side the rows are on, then the other side.
type KeyEnd<'a> = (&'a str, &'a str, &'a str);

fn key_ends(k: &db::ForeignKey, incoming: bool) -> (KeyEnd<'_>, KeyEnd<'_>) {
    let from = (k.schema.as_str(), k.table.as_str(), k.column.as_str());
    let to = (k.ref_schema.as_str(), k.ref_table.as_str(), k.ref_column.as_str());
    if incoming { (to, from) } else { (from, to) }
}

/// A JSON value as one line per node, foldable like a file tree.
struct JsonTree {
    nodes: Vec<JsonNode>,
    folded: BTreeSet<usize>,
    /// Index into `visible()`.
    sel: usize,
    /// Showing the raw text instead (`t`).
    text: bool,
}

struct JsonNode {
    depth: usize,
    label: String,
    /// One past the node's last descendant; more than its own index + 1 for an object or array with members.
    end: usize,
}

impl JsonTree {
    /// A tree for JSON objects and arrays; None for anything else.
    fn parse(value: &str) -> Option<JsonTree> {
        let v: serde_json::Value = serde_json::from_str(value.trim()).ok().filter(|v: &serde_json::Value| v.is_object() || v.is_array())?;
        let mut nodes = vec![];
        json_nodes(None, &v, 0, &mut nodes);
        Some(JsonTree { nodes, folded: BTreeSet::new(), sel: 0, text: false })
    }

    fn visible(&self) -> Vec<usize> {
        let mut out = vec![];
        let mut i = 0;
        while i < self.nodes.len() {
            out.push(i);
            i = if self.folded.contains(&i) { self.nodes[i].end } else { i + 1 };
        }
        out
    }

    fn has_children(&self, i: usize) -> bool {
        self.nodes[i].end > i + 1
    }

    fn on_key(&mut self, code: KeyCode) {
        let vis = self.visible();
        let at = vis[self.sel.min(vis.len() - 1)];
        match code {
            KeyCode::Char('j') | KeyCode::Down => self.sel = (self.sel + 1).min(vis.len() - 1),
            KeyCode::Char('k') | KeyCode::Up => self.sel = self.sel.saturating_sub(1),
            KeyCode::Char('g') | KeyCode::Home => self.sel = 0,
            KeyCode::Char('G') | KeyCode::End => self.sel = vis.len() - 1,
            KeyCode::Char('l' | ' ') | KeyCode::Right | KeyCode::Enter => _ = self.folded.remove(&at),
            KeyCode::Char('h') | KeyCode::Left if self.has_children(at) && !self.folded.contains(&at) => _ = self.folded.insert(at),
            // On a leaf or a folded node, h goes to the parent.
            KeyCode::Char('h') | KeyCode::Left => {
                let depth = self.nodes[at].depth;
                if let Some(p) = vis[..self.sel].iter().rposition(|&i| self.nodes[i].depth < depth) {
                    self.sel = p;
                }
            }
            KeyCode::Char('z') => {
                self.folded = (1..self.nodes.len()).filter(|&i| self.has_children(i)).collect();
                self.sel = 0;
            }
            KeyCode::Char('Z') => self.folded.clear(),
            _ => {}
        }
    }

    fn lines(&self) -> Vec<Line<'static>> {
        let t = theme::get();
        self.visible()
            .into_iter()
            .map(|i| {
                let n = &self.nodes[i];
                let mark = match (self.has_children(i), self.folded.contains(&i)) {
                    (false, _) => "  ",
                    (true, true) => "▸ ",
                    (true, false) => "▾ ",
                };
                Line::from(vec![Span::raw("  ".repeat(n.depth)), Span::styled(mark, Style::new().fg(t.muted)), Span::raw(n.label.clone())])
            })
            .collect()
    }
}

fn json_nodes(key: Option<String>, v: &serde_json::Value, depth: usize, out: &mut Vec<JsonNode>) {
    use serde_json::Value;
    let at = out.len();
    let name = key.map_or(String::new(), |k| format!("{k}: "));
    let label = match v {
        Value::Object(m) if !m.is_empty() => format!("{name}{{{} keys}}", m.len()),
        Value::Array(a) if !a.is_empty() => format!("{name}[{} items]", a.len()),
        v => format!("{name}{v}"),
    };
    out.push(JsonNode { depth, label, end: at + 1 });
    match v {
        Value::Object(m) => m.iter().for_each(|(k, c)| json_nodes(Some(k.clone()), c, depth + 1, out)),
        Value::Array(a) => a.iter().enumerate().for_each(|(i, c)| json_nodes(Some(i.to_string()), c, depth + 1, out)),
        _ => {}
    }
    out[at].end = out.len();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_values_and_types_for_the_clean_grid() {
        assert_eq!(show_value(db::NULL, ValueKind::Text, None), "∅");
        assert_eq!(show_value("NULL", ValueKind::Text, None), "NULL", "the text NULL stays text");
        assert_eq!(show_value("true", ValueKind::Bool, None), "✓ true");
        assert_eq!(show_value("f", ValueKind::Bool, None), "✗ f");
        assert_eq!(show_value("1234.5", ValueKind::Decimal, Some(2)), "1,234.5 ");
        assert_eq!(show_value("1234", ValueKind::Integer, None), "1234", "ids aren't grouped");
        assert_eq!(type_glyph(ValueKind::Integer, "bigint"), "##");
        assert_eq!(type_glyph(ValueKind::Timestamp, "timestamp with time zone"), "tz");
        assert_eq!(type_glyph(ValueKind::Nested, "integer[]"), "[]");
        assert_eq!(group_digits(1204), "1,204");
    }

    #[test]
    fn formats_numbers_for_the_grid() {
        assert_eq!(show_number("1234567", 0).as_deref(), Some("1,234,567"));
        assert_eq!(show_number("-1234.5", 3).as_deref(), Some("-1,234.5  "));
        assert_eq!(show_number("12", 2).as_deref(), Some("12   "), "an integer in a decimal column lines up too");
        assert_eq!(show_number("999", 0).as_deref(), Some("999"));
        for raw in ["1e9", "NaN", "-inf", "", "1.2.3", "abc"] {
            assert_eq!(show_number(raw, 0), None, "{raw}");
        }
        assert_eq!(TableLayout::parse("grid").next().name(), "minimal");
        assert_eq!(TableLayout::parse("nonsense"), TableLayout::Clean);
        assert_eq!(TableLayout::parse("standard"), TableLayout::Boxed);
    }

    #[test]
    fn cells_fit_by_display_width() {
        assert_eq!(fit_cell("ab", 4, false), " ab   ");
        assert_eq!(fit_cell("42", 4, true), "   42 ");
        for (text, w) in [("東京都", 4), ("東京都", 6), ("東京都庁", 5), ("a😀b", 3), ("plain text here", 6)] {
            assert_eq!(fit_cell(text, w, false).width(), w + 2, "{text} in {w}");
        }
        assert_eq!(fit_cell("東京都庁", 5, false), " 東京… ");
        assert_eq!(fit_cell("one\ntwo", 8, false), " one…⏎    ");
        assert_eq!(fit_cell("a long first line\nmore", 8, false), " a long…⏎ ");
    }

    #[test]
    fn finds_the_table_a_select_reads() {
        let src = |sql: &str| select_source(sql, "postgres");
        let table = |schema: Option<&str>, name: &str| Some(Some((schema.map(String::from), name.to_string())));
        assert_eq!(src("SELECT * FROM users"), table(None, "users"));
        assert_eq!(src("select u.id from public.\"Users\" as u where u.id in (select id from bans) limit 5"), table(Some("public"), "Users"));
        for not_one in [
            "SELECT * FROM a JOIN b ON a.id = b.id",
            "SELECT * FROM (SELECT 1) x",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "SELECT 1 UNION SELECT 2",
            "SELECT 1",
            "UPDATE t SET x = 1",
        ] {
            assert_eq!(src(not_one), Some(None), "{not_one}");
        }
        assert_eq!(src("SELECT FROM WHERE ("), None, "unparseable: fall back to the word after FROM");
        assert_eq!(select_source("SELECT TOP 5 * FROM [dbo].[t]", "tsql"), table(Some("dbo"), "t"));
    }

    #[test]
    fn translates_between_dialects() {
        let out = translate_sql("SELECT TOP 3 ISNULL(a, 0) FROM t; SELECT GETDATE()", "tsql", "postgres").unwrap();
        assert!(out.contains("COALESCE(a, 0)") && out.contains("LIMIT 3") && out.ends_with("CURRENT_TIMESTAMP;"), "{out}");
        assert_eq!(out.matches(';').count(), 2, "{out}");
        assert!(translate_sql("SELECT FROM WHERE (", "mysql", "postgres").is_err());
        // Every dialect sqlterm offers is one polyglot-sql was built with.
        for (_, name) in SOURCE_DIALECTS {
            translate_sql("SELECT 1", name, "duckdb").unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn folder_paths() {
        assert_eq!(normalize_folder(" work// prod / "), "work/prod");
        assert_eq!(normalize_folder("  "), "");
        assert_eq!((parent_folder("a/b/c"), parent_folder("a")), ("a/b", ""));
    }

    #[test]
    fn json_tree_folds() {
        assert!(JsonTree::parse("42").is_none() && JsonTree::parse("not json").is_none());
        let mut t = JsonTree::parse(r#"{"b": 1, "a": {"x": [1, 2], "y": {}}}"#).unwrap();
        let labels = |t: &JsonTree| t.visible().iter().map(|&i| t.nodes[i].label.clone()).collect::<Vec<_>>();
        // Keys keep their order; empty containers are leaves.
        assert_eq!(labels(&t), ["{2 keys}", "b: 1", "a: {2 keys}", "x: [2 items]", "0: 1", "1: 2", "y: {}"]);
        t.on_key(KeyCode::Char('z'));
        assert_eq!(labels(&t), ["{2 keys}", "b: 1", "a: {2 keys}"]);
        t.sel = 2;
        t.on_key(KeyCode::Char('l'));
        assert_eq!(labels(&t).len(), 5, "a opens; x stays folded");
        t.sel = 4;
        t.on_key(KeyCode::Char('h'));
        assert_eq!(t.sel, 2, "h on a leaf goes to its parent");
        t.on_key(KeyCode::Char('h'));
        assert_eq!(labels(&t).len(), 3, "h on an open node folds it");
        t.on_key(KeyCode::Char('Z'));
        assert_eq!(labels(&t).len(), 7);
    }

    #[test]
    fn names_connections_without_secrets() {
        assert_eq!(conn_name("postgres://me:pw@h:5432/db"), "me@h:5432/db");
        assert_eq!(conn_name("localhost:5432/postgres"), "localhost:5432/postgres");
        assert_eq!(conn_name("sqlserver://h:1433;user=sa;password=x;databaseName=m"), "h:1433;user=sa;databaseName=m");
        assert_eq!(conn_name("libsql://db.turso.io?authToken=abc&tls=1"), "db.turso.io?tls=1");
        assert_eq!(conn_name("data.duckdb"), "data.duckdb");
    }

    #[test]
    fn labels_result_tabs() {
        assert_eq!(tab_label(0, "select 1"), " 1 select 1 ");
        assert_eq!(tab_label(2, "select *\n  from a_long_table_name"), " 3 select * from a_long_ta… ");
    }

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn formats_sql() {
        let out = format_sql("select a, b from 'hf://x/y.parquet' where a=1");
        assert!(out.starts_with("SELECT"), "{out}");
        assert!(out.contains("'hf://x/y.parquet'"), "{out}");
        assert!(out.lines().count() > 1, "{out}");
    }

    #[test]
    fn detects_ddl() {
        assert!(is_ddl("CREATE OR REPLACE TABLE t AS SELECT 1"));
        assert!(!is_ddl("select created_at from t"));
    }

    #[test]
    fn text_objects() {
        let l = chars("select count(a, (b)) from \"my tbl\"");
        let s = |r: Option<(usize, usize)>| r.map(|(a, b)| l[a..b].iter().collect::<String>());
        assert_eq!(s(text_object(&l, 2, 'w', false)), Some("select".into()));
        assert_eq!(s(text_object(&l, 2, 'w', true)), Some("select ".into()));
        assert_eq!(s(text_object(&l, 13, '(', false)), Some("a, (b)".into()));
        assert_eq!(s(text_object(&l, 17, '(', true)), Some("(b)".into()));
        assert_eq!(s(text_object(&l, 30, '"', false)), Some("my tbl".into()));
        assert_eq!(text_object(&l, 2, '(', false), None);
    }

    #[test]
    fn finds_chars() {
        let l = chars("a,b,c");
        assert_eq!(find_char(&l, 0, ',', 'f'), Some(1));
        assert_eq!(find_char(&l, 0, ',', 't'), Some(0));
        assert_eq!(find_char(&l, 4, ',', 'F'), Some(3));
        assert_eq!(find_char(&l, 4, ',', 'T'), Some(4));
        assert_eq!(find_char(&l, 0, 'z', 'f'), None);
    }

    #[test]
    fn comments_and_indents() {
        let mut l = vec!["select 1".to_string(), "".into(), "  from t".into()];
        toggle_comment(&mut l);
        assert_eq!(l, ["-- select 1", "", "  -- from t"]);
        toggle_comment(&mut l);
        assert_eq!(l, ["select 1", "", "  from t"]);
        indent(&mut l, true);
        assert_eq!(l[0], "  select 1");
        indent(&mut l, false);
        indent(&mut l, false);
        assert_eq!(l, ["select 1", "", "from t"]);
    }

    #[test]
    fn dropped_path_forms() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(dropped_path("  /tmp/a b.csv\n"), "/tmp/a b.csv");
        assert_eq!(dropped_path("'/tmp/a b.csv'"), "/tmp/a b.csv");
        assert_eq!(dropped_path("\"/tmp/a b.csv\""), "/tmp/a b.csv");
        assert_eq!(dropped_path("/tmp/my\\ data\\ file.csv"), "/tmp/my data file.csv");
        assert_eq!(dropped_path("~/Downloads/x.csv"), format!("{home}/Downloads/x.csv"));
        assert_eq!(dropped_path("'"), "'");
    }

    #[test]
    fn dropped_path_lists() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(dropped_paths("/d/a_2_01.csv /d/a_1_01.csv "), ["/d/a_2_01.csv", "/d/a_1_01.csv"]);
        assert_eq!(dropped_paths("/d/my\\ data.csv /d/b.csv"), ["/d/my data.csv", "/d/b.csv"]);
        assert_eq!(dropped_paths("'/d/a b.csv' \"/d/c d.csv\""), ["/d/a b.csv", "/d/c d.csv"]);
        assert_eq!(dropped_paths("~/x.csv"), [format!("{home}/x.csv")]);
        assert!(dropped_paths("  \n").is_empty());
    }

    #[test]
    fn key_bursts() {
        let key = |code, modifiers| Event::Key(KeyEvent::new(code, modifiers));
        let typed = |s: &str| s.chars().map(|c| key(KeyCode::Char(c), KeyModifiers::NONE)).collect::<Vec<_>>();
        assert_eq!(burst_text(&typed("/d/a.csv")).as_deref(), Some("/d/a.csv"));
        assert_eq!(burst_text(&typed("/d/a.cs")), None);
        let mut ctrl = typed("/d/a.csv");
        ctrl.push(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(burst_text(&ctrl), None);
        let mut released = typed("/d/a.cs");
        released.push(Event::Key(KeyEvent::new_with_kind(KeyCode::Char('x'), KeyModifiers::NONE, KeyEventKind::Release)));
        assert_eq!(burst_text(&released), None);
        let mut shifted = typed("/d/a.cs");
        shifted.push(key(KeyCode::Char('V'), KeyModifiers::SHIFT));
        shifted.push(key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(burst_text(&shifted).as_deref(), Some("/d/a.csV\n"));
    }

    #[test]
    fn table_names() {
        assert_eq!(table_name("/tmp/Sales Report-2024.csv"), "sales_report_2024");
        assert_eq!(table_name("2024 sales.xlsx"), "t_2024_sales");
        assert_eq!(table_name("logs.ndjson.gz"), "logs");
        assert_eq!(table_name("Café.parquet"), "caf_");
    }

    /// Dumps the results pane, text and colors, for wide and huge-cell results at several positions and layouts,
    /// to diff renders between builds: SNAP_DB=file.duckdb SNAP_OUT=out.txt cargo test render_snapshot -- --ignored.
    #[test]
    #[ignore]
    fn render_snapshot() {
        use ratatui::{Terminal, backend::TestBackend};
        let (Ok(db), Ok(out)) = (std::env::var("SNAP_DB"), std::env::var("SNAP_OUT")) else { return };
        let mut app = App::new(vec![("w".into(), db)]);
        app.connect(0);
        let mut term = Terminal::new(TestBackend::new(200, 50)).unwrap();
        let mut dump = String::new();
        for sql in [
            "select * from wide",
            "select * from fat",
            "select i, js || chr(10) || 'more' as js2 from fat",
            "select 1.5::decimal(10,3) a, 1234567 b, true c, null d",
        ] {
            app.execute(Some(sql.into()));
            while app.running.is_some() {
                app.poll_query();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            app.focus(Pane::Results);
            for _layout in 0..5 {
                for keys in ["", "jjjj", "<C-f>", "G", "gg", "wwwww", "bb", "<"] {
                    if !keys.is_empty() {
                        press(&mut app, keys);
                    }
                    term.draw(|f| app.draw(f)).unwrap();
                    let buf = term.backend().buffer();
                    dump += &format!("== {sql} {:?} {keys}\n", app.layout as u8);
                    for y in 0..buf.area.height {
                        for x in 0..buf.area.width {
                            let c = &buf[(x, y)];
                            dump += c.symbol();
                        }
                        dump += "\n";
                    }
                    dump += &format!("{:?}\n", buf.content().iter().map(|c| (c.fg, c.bg, c.modifier)).collect::<Vec<_>>().len());
                    let styles: Vec<String> = buf.content().iter().map(|c| format!("{:?}{:?}{:?}", c.fg, c.bg, c.modifier)).collect();
                    dump += &styles.join("|");
                    dump += "\n";
                }
                app.layout = app.layout.next();
            }
        }
        std::fs::write(out, dump).unwrap();
    }

    /// Writes the results pane in a few themes as HTML, for before/after screenshots: SHOT_OUT=file.html.
    #[test]
    #[ignore]
    fn theme_shots() {
        use ratatui::{Terminal, backend::TestBackend, style::Color};
        let Ok(out) = std::env::var("SHOT_OUT") else { return };
        let css = |c: Color, dflt: &str| match c {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            _ => dflt.to_string(),
        };
        let mut html = String::from("<html><body style='margin:0;background:#888;font:13px Menlo,monospace'>");
        for name in ["nord", "solarized-light", "ayu-light"] {
            theme::set(theme::find(name).unwrap());
            let mut app = App::new(vec![("m".into(), ":memory:".into())]);
            app.connect(0);
            app.focus(Pane::Query);
            app.set_query("select 1 as id, null as note, -42.5 as delta, true as ok, timestamp '2026-01-02 03:04' as at, 'abc' as name union all select 2, 'x', 7.25, false, null, null union all select 3, null, 1200.0, null, timestamp '2026-02-03 04:05', 'z'");
            app.execute(None);
            while app.running.is_some() {
                app.poll_query();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            app.focus(Pane::Results);
            press(&mut app, "jl");
            let mut term = Terminal::new(TestBackend::new(110, 22)).unwrap();
            term.draw(|f| app.draw(f)).unwrap();
            let buf = term.backend().buffer();
            let t = theme::get();
            html += &format!("<div style='padding:6px;color:#fff'>{name}</div><pre style='margin:0 0 12px 0;line-height:1.25'>");
            for y in 0..buf.area.height {
                for x in 0..buf.area.width {
                    let c = &buf[(x, y)];
                    let (mut fg, mut bg) = (css(c.fg, &css(t.fg, "#ddd")), css(c.bg, &css(t.bg, "#111")));
                    if c.modifier.contains(Modifier::REVERSED) {
                        std::mem::swap(&mut fg, &mut bg);
                    }
                    let sym = c.symbol().replace('&', "&amp;").replace('<', "&lt;");
                    let bold = if c.modifier.contains(Modifier::BOLD) { "font-weight:bold;" } else { "" };
                    html += &format!("<span style='color:{fg};background:{bg};{bold}'>{sym}</span>");
                }
                html += "\n";
            }
            html += "</pre>";
        }
        theme::set(0);
        std::fs::write(out, html + "</body></html>").unwrap();
    }

    #[test]
    fn themes_paint_screen_and_popups() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = App::new(vec![]);
        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let dawn = theme::find("rose-pine-dawn").unwrap();
        app.popup = Some(Popup::Themes { sel: theme::index(), before: theme::index() });
        // j moves down and previews; esc goes back.
        for _ in 0..dawn {
            app.on_key(KeyEvent::from(KeyCode::Char('j')));
        }
        assert_eq!(theme::get().name, "rose-pine-dawn");
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer().clone();
        // Every cell is on the theme: its background, or a role that paints one (badges, key chips, the results header).
        let t = theme::get();
        let painted = [t.bg, t.key_bg, t.accent, t.header_bg];
        assert!(buf.content().iter().all(|c| painted.contains(&c.bg) || c.modifier.contains(Modifier::REVERSED)));
        let text: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("rose-pine-dawn") && text.contains("Colorscheme"));
        app.on_key(KeyEvent::from(KeyCode::Esc));
        assert_eq!(theme::get().name, "terminal");
    }

    fn press(app: &mut App, keys: &str) {
        for k in crate::keymap::parse(keys).unwrap() {
            app.on_key(k);
        }
    }

    #[test]
    fn leader_keys_group_runs_editor_keys() {
        let mut app = App::new(vec![]);
        app.focus(Pane::Results);
        app.editor_area = Rect::new(0, 0, 80, 20);
        app.set_query("select test");
        app.mode = Mode::Normal;
        app.editor.move_cursor(CursorMove::Jump(0, 8));
        press(&mut app, " kw'");
        assert_eq!(app.editor.lines(), ["select 'test'"]);
        press(&mut app, " kd'");
        assert_eq!(app.editor.lines(), ["select test"]);
        press(&mut app, " kjsel");
        assert!(app.flash.is_some());
        // Your own mapping shows next to the built-in keys.
        let file = [("normal".to_string(), [("s".to_string(), "ysiw".to_string())].into())].into();
        app.keymap = crate::keymap::Keymap::from_file(file).0;
        app.pending = Some(Pending::Group('k'));
        assert_eq!(app.menu_label("w", "Surround word…  ysiw"), "Surround word…  s · ysiw");
        assert_eq!(app.menu_label("j", "Jump to a match…  ,f"), "Jump to a match…  ,f");
        app.pending = None;
        // Every entry's keys parse.
        assert!(KEYS_GROUP.iter().all(|g| g.2.is_empty() || crate::keymap::parse(g.2).is_ok()));
    }

    #[test]
    fn flash_jump_with_labels() {
        let mut app = App::new(vec![]);
        app.focus(Pane::Query);
        app.editor_area = Rect::new(0, 0, 80, 20);
        app.set_query("x foo y Foo z foo\nfood");
        app.mode = Mode::Normal;
        press(&mut app, "gg0,ffoo");
        // Nearest first; d is no label because "food" goes on with it.
        assert_eq!(app.flash_targets(), [((0, 2), 'a'), ((0, 8), 's'), ((0, 14), 'f'), ((1, 0), 'g')]);
        press(&mut app, "s");
        assert_eq!((app.editor.cursor(), app.flash.is_none()), ((0, 8), true));
        press(&mut app, ",ffood");
        assert_eq!(app.flash_targets(), [((1, 0), 'a')]);
        press(&mut app, "<Esc>");
        assert_eq!((app.editor.cursor(), app.flash.is_none()), ((0, 8), true));
        // , alone still repeats f/t backwards, then the next key acts.
        app.set_query("a,b,c");
        press(&mut app, "0f,;,l");
        assert_eq!(app.editor.cursor(), (0, 2));
    }

    #[test]
    fn surround_like_vim_surround() {
        let mut app = App::new(vec![]);
        app.focus(Pane::Query);
        let run = |app: &mut App, text: &str, keys: &str| {
            app.set_query(text);
            app.mode = Mode::Normal;
            press(app, "gg0");
            press(app, keys);
            app.editor.lines().join("\n")
        };
        assert_eq!(run(&mut app, "select id", "wysiw)"), "select (id)");
        assert_eq!(run(&mut app, "select id", "yss\""), "\"select id\"");
        assert_eq!(run(&mut app, "count(x)", "fxds("), "countx");
        assert_eq!(run(&mut app, "a 'b c'", "fbds'"), "a b c");
        assert_eq!(run(&mut app, "a (b c)", "fbcs(\""), "a \"b c\"");
        assert_eq!(run(&mut app, "a 'b c'", "fbcs'\""), "a \"b c\"");
        // From before the quotes, or on either quote, as in vim.
        assert_eq!(run(&mut app, "x = 'b' and 'c'", "ds'"), "x = b and 'c'");
        assert_eq!(run(&mut app, "x = 'b' and 'c'", "f'ds'"), "x = b and 'c'");
        assert_eq!(run(&mut app, "x = 'b' and 'c'", "f';ds'"), "x = b and 'c'");
        assert_eq!(run(&mut app, "x = 'b' and 'c'", "fads'"), "x = 'b' and c");
        assert_eq!(run(&mut app, "x = 'b'", "ci'z"), "x = 'z'");
        assert_eq!(run(&mut app, "f(\n  x\n)", "jcs(["), "f[\n  x\n]");
        assert_eq!(run(&mut app, "abc def", "veS]"), "[abc] def");
        assert_eq!(app.mode, Mode::Normal);
        press(&mut app, "u");
        assert_eq!(app.editor.lines().join(""), "abc def");
        // A one-key mapping to ysiw still waits for the pair char.
        let file = [("normal".to_string(), [("s".to_string(), "ysiw".to_string())].into())].into();
        app.keymap = crate::keymap::Keymap::from_file(file).0;
        assert_eq!(run(&mut app, "test", "s'"), "'test'");
        assert_eq!(run(&mut app, "ab cd ef gh", "veeeS'"), "'ab cd ef' gh");
    }

    #[test]
    fn connection_form_builds_tests_and_saves() {
        let dir = std::env::temp_dir().join(format!("sqlterm-form-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.sqlite");
        rusqlite::Connection::open(&path).unwrap().execute_batch("create table t(a int)").unwrap();
        let mut app = App::new(vec![]);
        app.new_connection();
        // Postgres with no host: enter names the Host field instead of trying.
        press(&mut app, "mine<Tab><Right><Right><Tab>");
        let Some(Popup::ConnForm(form)) = &app.popup else { panic!("form closed") };
        assert_eq!(form.kind().name, "PostgreSQL");
        assert_eq!(form.v.port, "5432");
        let _ = form;
        press(&mut app, "<CR>");
        let Some(Popup::ConnForm(form)) = &app.popup else { panic!("form closed") };
        assert_eq!(form.bad, Some(crate::connform::Field::Host), "{:?}", form.error);
        // Back to SQLite file, point it at the file: enter connects and saves the URL.
        press(&mut app, "<S-Tab><Left><Tab>");
        let Some(Popup::ConnForm(form)) = &mut app.popup else { panic!("form closed") };
        assert_eq!(form.kind().name, "SQLite file");
        form.v.path = path.to_string_lossy().into();
        press(&mut app, "<CR>");
        assert!(app.popup.is_none(), "{:?}", app.status);
        let c = app.conns.last().unwrap();
        assert_eq!((c.name.as_str(), c.url.clone()), ("mine", format!("sqlite://{}", path.display())));
        assert!(app.objects.iter().any(|o| o.name == "t"));
        // e reopens it with the same fields.
        let form = crate::connform::ConnForm::new(&c.name, &c.url, Some(0));
        assert_eq!((form.kind().name, form.url()), ("SQLite file", c.url.clone()));
    }

    #[test]
    fn completion_menu_driven_from_normal_mode() {
        let mut app = App::new(vec![("m".into(), ":memory:".into())]);
        app.connect(0);
        app.db.as_mut().unwrap().query("CREATE TABLE t (fk_a INT, fk_b INT)").unwrap();
        app.reload_objects();
        app.focus(Pane::Query);
        app.set_query("select fk from t");
        press(&mut app, "A");
        app.editor.move_cursor(tui_textarea::CursorMove::Jump(0, 9));
        press(&mut app, "_");
        press(&mut app, "<BS>");
        let first = app.completion.as_ref().map(|c| c.items[0].clone()).expect("menu");
        // Only columns of tables in the query: u's columns don't show.
        app.db.as_mut().unwrap().query("CREATE TABLE u (fk_zzz INT)").unwrap();
        app.reload_objects();
        app.all_columns = None;
        press(&mut app, "_<BS>");
        assert!(!app.completion.as_ref().unwrap().items.contains(&"fk_zzz".to_string()));
        press(&mut app, "<Esc>");
        assert_eq!(app.mode, Mode::Normal);
        press(&mut app, "jk<CR>");
        assert!(app.completion.is_none());
        assert!(app.editor.lines()[0].starts_with(&format!("select {first}")), "{:?}", app.editor.lines());
        // An alias completes its table's columns, with or without AS.
        for q in ["select x. from t x", "select x. from t as x"] {
            app.set_query(q);
            app.editor.move_cursor(tui_textarea::CursorMove::Jump(0, 9));
            press(&mut app, "i_<BS>");
            let items = app.completion.as_ref().map(|c| c.items.clone()).unwrap_or_default();
            assert!(items.ends_with(&["fk_a".to_string(), "fk_b".to_string()]), "{q}: {items:?}");
            press(&mut app, "<Esc><Esc>");
        }
    }

    /// Every DuckDB template, typed and filled by keys on in-memory DuckDB, runs and gives the rows DuckDB's own
    /// sqllogictest for that syntax expects (data from the same test files).
    #[test]
    fn duckdb_templates_run_like_duckdbs_tests() {
        let mut app = App::new(vec![("m".into(), ":memory:".into())]);
        app.connect(0);
        let dir = std::env::temp_dir().join(format!("sqlterm-tpl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_string_lossy().to_string();
        let db = app.db.as_mut().unwrap();
        for s in [
            // test/sql/pivot/top_level_pivot_syntax.test
            "CREATE TABLE sales(empid INT, amount INT, mon TEXT)",
            "INSERT INTO sales VALUES (1,10000,'1-JAN'),(1,400,'1-JAN'),(2,4500,'1-JAN'),(2,35000,'1-JAN'),(1,5000,'2-FEB'),(1,3000,'2-FEB'),(2,200,'2-FEB'),(2,90500,'2-FEB'),(1,6000,'3-MAR'),(1,5000,'3-MAR'),(2,2500,'3-MAR'),(2,9500,'3-MAR'),(1,8000,'4-APR'),(1,10000,'4-APR'),(2,800,'4-APR'),(2,4500,'4-APR')",
            // test/sql/pivot/test_unpivot.test
            "CREATE TABLE wide(empid INT, dept TEXT, Jan INT, Feb INT, Mar INT, April INT)",
            "INSERT INTO wide VALUES (1,'electronics',100,200,300,100),(2,'clothes',100,300,150,200),(3,'cars',200,400,100,50)",
            // test/sql/join/asof/test_asof_join.test
            "CREATE TABLE prices(\"when\" TIMESTAMP, symbol INT, price INT)",
            "INSERT INTO prices VALUES ('2020-01-01 00:00:00', 1, 42)",
            "CREATE TABLE trades(\"when\" TIMESTAMP, symbol INT)",
            "INSERT INTO trades VALUES ('2020-01-01 00:00:03', 1)",
            "CREATE TABLE lists(id INT, xs INT[])",
            "INSERT INTO lists VALUES (1, [1, 2]), (2, [3])",
            "CREATE TABLE nest(obj STRUCT(a INT, b STRUCT(c INT)))",
            "INSERT INTO nest VALUES ({'a': 1, 'b': {'c': 2}})",
            "CREATE TABLE fruit_tbl AS SELECT ['apple', 'banana', 'cherry', 'kiwi', 'mango'] fruits",
        ] {
            db.query(s).unwrap();
        }
        db.query(&format!("COPY (SELECT 1 AS a) TO '{d}/p1.csv'")).unwrap();
        db.query(&format!("COPY (SELECT 2 AS a, 'x' AS b) TO '{d}/p2.csv'")).unwrap();
        db.query(&format!("COPY (SELECT 1 AS a) TO '{d}/p1.parquet'")).unwrap();
        db.query(&format!("COPY (SELECT 2 AS a, 'x' AS b) TO '{d}/p2.parquet'")).unwrap();
        app.reload_objects();
        app.focus(Pane::Query);
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let cases: Vec<(&str, String, Vec<Vec<String>>)> = vec![
            (
                "piv",
                "sales<Tab>mon<Tab><Tab>amount<Tab>".into(),
                vec![n(&["1", "10400", "8000", "11000", "18000"]), n(&["2", "39500", "90700", "12000", "5300"])],
            ),
            (
                "pivg",
                "sales<Tab>mon<Tab><Tab>amount<Tab>empid<Tab>".into(),
                vec![n(&["1", "10400", "8000", "11000", "18000"]), n(&["2", "39500", "90700", "12000", "5300"])],
            ),
            ("unpiv", "wide<Tab>jan, feb, mar, april<Tab>month<Tab>sales<Tab>".into(), {
                let mut r = vec![];
                for (e, dept, v) in [
                    ("1", "electronics", ["100", "200", "300", "100"]),
                    ("2", "clothes", ["100", "300", "150", "200"]),
                    ("3", "cars", ["200", "400", "100", "50"]),
                ] {
                    for (m, x) in ["Jan", "Feb", "Mar", "April"].iter().zip(v) {
                        r.push(n(&[e, dept, m, x]));
                    }
                }
                r
            }),
            ("unn", "lists<Tab>xs<Tab>".into(), vec![n(&["1"]), n(&["2"]), n(&["3"])]),
            ("unnr", "nest<Tab>obj<Tab>".into(), vec![n(&["1", "2"])]),
            ("asof", "trades<Tab>prices<Tab>symbol<Tab>\"when\"<Tab>".into(), vec![n(&["2020-01-01 00:00:03", "1", "2020-01-01 00:00:00", "1", "42"])]),
            ("cols", "trades<Tab>sym.*<Tab>".into(), vec![n(&["1"])]),
            ("excl", "prices<Tab>\"when\", symbol<Tab>".into(), vec![n(&["42"])]),
            ("repl", "prices<Tab>price * 2<Tab>price<Tab>".into(), vec![n(&["2020-01-01 00:00:00", "1", "84"])]),
            ("lc", "fruit<Tab>(select fruits from fruit_tbl)<Tab>contains(fruit, 'a')<Tab>".into(), vec![n(&["[apple, banana, mango]"])]),
            ("qual", "sales<Tab>empid<Tab>amount desc<Tab>".into(), vec![n(&["1", "10000", "1-JAN"]), n(&["2", "90500", "2-FEB"])]),
            ("rcsv", format!("{d}/p*.csv<Tab>"), vec![n(&["1", "\0"]), n(&["2", "x"])]),
            ("rpq", format!("{d}/p*.parquet<Tab>"), vec![n(&["1", "\0"]), n(&["2", "x"])]),
        ];
        for (abbr, keys, mut want) in cases {
            app.set_query("");
            press(&mut app, &format!("i{abbr}<Tab>"));
            assert!(app.snippet.is_some(), "{abbr} did not expand");
            // Put each stop's value in and move on (typed keys through the completion menu are covered by the pty check).
            for part in keys.split_inclusive("<Tab>") {
                let text = part.trim_end_matches("<Tab>");
                if !text.is_empty() {
                    app.editor.insert_str(text);
                    app.completion = None;
                }
                if part.ends_with("<Tab>") {
                    press(&mut app, "<Tab>");
                }
            }
            assert!(app.snippet.is_none(), "{abbr}: Tab stops left over in {:?}", app.editor.lines());
            let sql = app.editor.lines().join("\n");
            let mut got = app.db.as_mut().unwrap().query(&sql).unwrap_or_else(|e| panic!("{abbr}: {sql}\n{e}")).rows;
            got.sort();
            want.sort();
            assert_eq!(got, want, "{abbr}: {sql}");
        }
        // SUMMARIZE: one row per column of the table.
        app.set_query("");
        press(&mut app, "isumm<Tab>");
        app.editor.insert_str("wide");
        app.completion = None;
        press(&mut app, "<Tab>");
        let sql = app.editor.lines().join("\n");
        assert_eq!(app.db.as_mut().unwrap().query(&sql).unwrap().rows.len(), 6, "{sql}");
        // Offered on DuckDB only, and no abbreviation is taken twice.
        let duck: Vec<&str> =
            snippet::TEMPLATES.iter().filter(|t| t.offered(db::Dialect::Standard, true) && !t.offered(db::Dialect::Standard, false)).map(|t| t.abbr).collect();
        assert_eq!(duck.len(), 14);
        for d in [db::Dialect::Postgres, db::Dialect::Sqlite, db::Dialect::MySql, db::Dialect::SqlServer, db::Dialect::Standard] {
            assert!(!snippet::TEMPLATES.iter().any(|t| duck.contains(&t.abbr) && t.offered(d, false)));
        }
        let mut abbrs: Vec<&str> = snippet::TEMPLATES.iter().map(|t| t.abbr).collect();
        abbrs.sort();
        abbrs.dedup();
        assert_eq!(abbrs.len(), snippet::TEMPLATES.len(), "duplicate abbreviation");
        _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_templates_and_postfix_like_datagrip() {
        let mut app = App::new(vec![("m".into(), ":memory:".into())]);
        app.connect(0);
        app.db.as_mut().unwrap().query("CREATE TABLE orders (id INTEGER PRIMARY KEY, first_name VARCHAR, total DECIMAL(10,2))").unwrap();
        app.reload_objects();
        app.focus(Pane::Query);
        let typed = |app: &mut App, keys: &str| {
            app.set_query("");
            press(app, "i");
            press(app, keys);
            (app.editor.lines().join("\n"), app.editor.cursor())
        };
        // sel + Tab: the cursor sits at the table, with the tables listed; Tab picks one and goes to $END$.
        app.set_query("");
        press(&mut app, "isel<Tab>");
        assert_eq!(app.editor.lines(), ["select * from ;"]);
        assert_eq!(app.completion.as_ref().map(|c| c.items.clone()), Some(vec!["orders".to_string()]));
        press(&mut app, "<Tab>");
        assert_eq!((app.editor.lines().join(""), app.editor.cursor()), ("select * from orders;".to_string(), (0, 20)));
        assert!(app.snippet.is_none());
        // selw: the alias default is selected; what's typed over it goes to both places.
        assert_eq!(typed(&mut app, "selw<Tab><Tab>o<Tab>"), ("select * from orders o where o.;".to_string(), (0, 31)));
        // Shift+Tab goes back; Tab at the end without changes keeps the defaults.
        assert_eq!(typed(&mut app, "lim<Tab><Tab><S-Tab><Tab><Tab>").0, "select * from orders limit 100;");
        assert_eq!(typed(&mut app, "lim<Tab><Tab>5<Tab>").0, "select * from orders limit 5;");
        // ins fills the column list of the chosen table.
        assert_eq!(typed(&mut app, "ins<Tab><Tab><Tab>1<Tab>").0, "insert into orders (id, first_name, total) values (1);");
        // Multi-line template.
        assert_eq!(typed(&mut app, "tab<Tab>t<Tab><Tab><Tab><Tab>").0, "create table t (\n  col int not null\n);");
        // Postfix: table.from / cfrom / afrom.
        assert_eq!(typed(&mut app, "orders.from<Tab>"), ("select  from orders".to_string(), (0, 7)));
        assert_eq!(typed(&mut app, "select orders.cfrom<Tab>").0, "select id, first_name, total from orders");
        assert_eq!(typed(&mut app, "orders.afrom<Tab>").0, "select id as i, first_name as fn, total as t from orders");
        // Templates show in the completion menu, an exact abbreviation first.
        app.set_query("");
        press(&mut app, "ise");
        let menu = app.completion.as_ref().unwrap();
        assert!(menu.items[0].starts_with("sel  ") && menu.kinds[0] == CItem::Template(0), "{:?}", menu.items);
    }

    #[test]
    fn table_form_completes_types_and_writes_sql() {
        let db = db::open(":memory:").unwrap();
        let keys = |form: &mut TableForm, s: &str| {
            for c in s.chars() {
                let code = if c == '\t' { KeyCode::Tab } else { KeyCode::Char(c) };
                form.on_key(KeyEvent::new(code, KeyModifiers::NONE));
            }
        };
        let mut form = TableForm::new(None, db.column_types(), vec!["customers".into()]);
        // Fields per row: name, type, PK, not null, default, references.
        keys(&mut form, "items\tid\tbig");
        assert_eq!(form.suggestions(), ["BIGINT"]);
        keys(&mut form, "\t \t\t\t\tcust_id\tint\t\t \t0\tcus");
        assert_eq!(form.suggestions(), ["customers"]);
        keys(&mut form, "\t");
        assert_eq!(form.cols.len(), 3, "tab past the last field adds a row");
        assert_eq!(
            form.sql(&*db).unwrap(),
            "CREATE TABLE \"items\" (\n  \"id\" BIGINT NOT NULL,\n  \"cust_id\" INTEGER NOT NULL DEFAULT 0,\n  PRIMARY KEY (\"id\"),\n  FOREIGN KEY (\"cust_id\") REFERENCES customers\n)"
        );
        form.cols[2].name = "x".into();
        assert_eq!(form.sql(&*db).unwrap_err(), "column x needs a type");
        let mut pk = TableForm::new(None, &["int", "int identity(1,1) primary key"], vec![]);
        keys(&mut pk, "\tid\tint");
        assert_eq!(pk.suggestions()[0], "int", "an exact match stays first");
        let mut add = TableForm::new(Some(("main".into(), "items".into())), db.column_types(), vec![]);
        keys(&mut add, "price\tDEC\t");
        assert_eq!(add.sql(&*db).unwrap(), "ALTER TABLE \"main\".\"items\" ADD COLUMN \"price\" DECIMAL(18,3)");
    }

    /// The table form, p and F against real servers: `SQLTERM_KEYS_URLS="url url..." cargo test keys_on_every -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn keys_on_every_database() {
        let keys = |form: &mut TableForm, s: &str| {
            for c in s.chars() {
                form.on_key(KeyEvent::from(if c == '\t' { KeyCode::Tab } else { KeyCode::Char(c) }));
            }
        };
        let failed = std::cell::Cell::new(false);
        for url in std::env::var("SQLTERM_KEYS_URLS").unwrap().split_whitespace() {
            println!("\n== {url}");
            let mut db = match db::open(url) {
                Ok(db) => db,
                Err(e) => {
                    println!("   open failed: {e:#}");
                    failed.set(true);
                    continue;
                }
            };
            let q = db.quote();
            let run = |db: &mut Box<dyn Db>, label: &str, sql: &str, want_ok: bool| {
                let (_, e) = db::run_script(&mut **db, sql);
                let ok = e.is_none() == want_ok;
                if !ok {
                    failed.set(true);
                }
                let why = e.map(|e| format!(": {}", db::error_text(&e).lines().next().unwrap_or(""))).unwrap_or_default();
                println!("   {} {label}{why}", if ok { "ok  " } else { "FAIL" });
            };
            for t in ["rk_plain", "rk_child", "rk_parent"] {
                _ = db::run_script(&mut *db, &format!("DROP TABLE {}", db::quote_ident(q, t)));
            }
            let mut parent = TableForm::new(None, db.column_types(), vec![]);
            keys(&mut parent, "rk_parent\tid\tint\t \t\t\t\tname\tvarchar(50)\t\t \t'anon'");
            match parent.sql(&*db) {
                Ok(sql) => run(&mut db, "form: parent with PK, not null, default", &sql, true),
                Err(e) => println!("   n/a  form parent: {e}"),
            }
            let mut child = TableForm::new(None, db.column_types(), vec!["rk_parent".into()]);
            keys(&mut child, "rk_child\tid\tint\t \t\t\t\tparent_id\tint\t\t \t\trk_parent(id)");
            match child.sql(&*db) {
                Ok(sql) => run(&mut db, "form: child with FK", &sql, true),
                Err(e) => println!("   n/a  form child: {e}"),
            }
            run(&mut db, "plain table", "CREATE TABLE rk_plain (a int, b int)", true);
            let schema = db.objects().unwrap_or_default().into_iter().find(|o| o.name == "rk_plain").map(|o| o.schema).unwrap_or_default();
            let ty = db.columns(&schema, "rk_plain").ok().and_then(|c| c.into_iter().next()).map(|c| c.1).unwrap_or("int".into());
            match db.primary_key_sql(&schema, "rk_plain", &[("a".into(), ty)]) {
                Ok(sql) => run(&mut db, "p: primary key on existing column", &sql, true),
                Err(e) => println!("   n/a  p: {e}"),
            }
            let fk = match db.foreign_key_sql(&schema, "rk_plain", "b", "rk_parent(id)") {
                Ok(sql) => {
                    run(&mut db, "F: foreign key on existing column", &sql, true);
                    true
                }
                Err(e) => {
                    println!("   n/a  F: {e}");
                    false
                }
            };
            for t in ["rk_parent", "rk_child", "rk_plain"] {
                println!("   pk   {t}: {:?}", db.primary_key(&schema, t).map_err(|e| e.to_string()));
            }
            run(&mut db, "insert parent 1", "INSERT INTO rk_parent (id) VALUES (1)", true);
            let name = db.query("SELECT name FROM rk_parent WHERE id = 1").ok().and_then(|t| t.rows.first().map(|r| r[0].clone()));
            let ok = name.as_deref() == Some("anon");
            if !ok {
                failed.set(true);
            }
            println!("   {} default fills name: {name:?}", if ok { "ok  " } else { "FAIL" });
            run(&mut db, "duplicate PK rejected", "INSERT INTO rk_parent (id) VALUES (1)", false);
            run(&mut db, "NULL in not-null rejected", "INSERT INTO rk_parent (id, name) VALUES (2, NULL)", false);
            run(&mut db, "child to missing parent rejected", "INSERT INTO rk_child (id, parent_id) VALUES (1, 999)", false);
            run(&mut db, "child to parent 1 accepted", "INSERT INTO rk_child (id, parent_id) VALUES (1, 1)", true);
            if fk {
                run(&mut db, "plain.b to missing parent rejected", "INSERT INTO rk_plain (a, b) VALUES (1, 999)", false);
            }
            for t in ["rk_plain", "rk_child", "rk_parent"] {
                _ = db::run_script(&mut *db, &format!("DROP TABLE {}", db::quote_ident(q, t)));
            }
        }
        assert!(!failed.get(), "see FAIL lines above");
    }

    #[test]
    fn table_form_takes_pasted_text() {
        let mut app = App::new(vec![]);
        app.popup = Some(Popup::TableForm(Box::new(TableForm::new(None, &["int"], vec![]))));
        app.on_paste("items\tid\tnvarchar(100)".into());
        let Some(Popup::TableForm(form)) = &app.popup else { panic!("form closed") };
        assert_eq!((form.table.as_str(), form.cols[0].name.as_str(), form.cols[0].ty.as_str()), ("items", "id", "nvarchar(100)"));
    }

    #[test]
    fn pasted_carriage_returns_split_lines() {
        let mut app = App::new(vec![]);
        (app.pane, app.mode) = (Pane::Query, Mode::Insert);
        app.on_paste("with r as (\r  select 1\r\n)\rselect * from r".into());
        assert_eq!(app.editor.lines(), ["with r as (", "  select 1", ")", "select * from r"]);
    }

    #[test]
    fn control_chars_never_reach_the_terminal() {
        let mut app = App::new(vec![]);
        app.editor = TextArea::new(vec!["select 1\rfrom\tx".into()]);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 20)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        assert!(!term.backend().buffer().content.iter().any(|c| c.symbol().contains(char::is_control)));
    }

    #[test]
    fn database_keys_create_and_drop() {
        let mut app = App::new(vec![("s".into(), "sqlserver://h".into())]);
        (app.active, app.expanded, app.databases_open) = (Some(0), true, true);
        app.databases = (vec!["master".into(), "test".into()], "test".into());
        app.focus(Pane::Explorer);
        app.select_item(Item::Database(1));
        press(&mut app, "d");
        let Some(Popup::Confirm { action: ConfirmAction::RunSql(sql), .. }) = &app.popup else { panic!("no confirm") };
        assert_eq!(sql, "USE master;\nDROP DATABASE \"test\"");
        app.popup = None;
        app.select_item(Item::Databases);
        press(&mut app, "a");
        assert!(matches!(app.popup, Some(Popup::ObjectPrompt { op: PendingOp::CreateDatabase, .. })));
    }

    #[test]
    fn vim_off_always_types() {
        let mut app = App::new(vec![]);
        app.settings.vim = false;
        app.focus(Pane::Query);
        press(&mut app, "ijj<Esc>dd");
        assert_eq!(app.editor.lines(), ["ijjdd"]);
        assert_eq!(app.mode, Mode::Insert);
    }

    #[test]
    fn mappings_stand_for_builtin_keys() {
        let file =
            serde_json::from_str(r#"{"normal": {"H": "0", "Q": "ihi<Esc>"}, "global": {"<C-p>": "<leader>dc"}, "explorer": {"<C-p>": "<leader>?"}}"#).unwrap();
        let mut app = App::new(vec![]);
        app.keymap = crate::keymap::Keymap::from_file(file).0;
        app.focus(Pane::Query);
        // Q expands to keys that are themselves not remapped (noremap): ihi<Esc> types "hi".
        press(&mut app, "Q");
        assert_eq!((app.editor.lines()[0].as_str(), app.mode), ("hi", Mode::Normal));
        press(&mut app, "<C-p>");
        assert!(matches!(app.popup, Some(Popup::Picker { .. })), "global mapping opens the connection picker");
        press(&mut app, "<Esc>");
        app.focus(Pane::Explorer);
        press(&mut app, "<C-p>");
        assert!(matches!(app.popup, Some(Popup::Help { .. })), "the explorer's own mapping wins over the global one");
    }

    #[test]
    fn keymaps_screen_lists_mappable_keys() {
        let app = App::new(vec![]);
        let rows = app.keymap_rows("");
        assert!(rows.iter().any(|r| r.ctx == "global" && r.rhs.as_deref() == Some("<leader>dc")));
        assert!(rows.iter().any(|r| r.ctx == "normal" && r.rhs.as_deref() == Some("gg")));
        assert!(rows.iter().all(|r| r.rhs.as_deref().is_none_or(|k| crate::keymap::parse(k).is_ok())));
        assert!(app.keymap_rows("results").iter().all(|r| fuzzy("results", &format!("{} {} {}", r.ctx, r.keys, r.desc))));
    }

    #[test]
    fn help_covers_leader_menu() {
        let page = HELP_SECTIONS.iter().find(|s| s.title == "Leader menu").unwrap();
        let documented: Vec<&str> = page.lines.iter().filter_map(|l| if let HelpLine::Key(k, _) = l { Some(*k) } else { None }).collect();
        let (_, leader) = Pending::Leader.menu().unwrap();
        for &(k, label) in leader {
            let keys: Vec<String> = match label.strip_prefix('+') {
                Some(_) => Pending::Group(k.chars().next().unwrap()).menu().unwrap().1.iter().map(|(sub, _)| format!("space {k} {sub}")).collect(),
                None => vec![format!("space {k}")],
            };
            for key in keys {
                assert!(documented.contains(&key.as_str()), "{key} is in the leader menu but not on the help page");
            }
        }
        // `?` opens the page for the focused pane by index.
        assert_eq!([2, 3, 4, 6].map(|i| HELP_SECTIONS[i].title), ["Explorer", "Query editor", "Results", "Leader menu"]);
    }

    #[test]
    fn wraps_help_text() {
        assert_eq!(wrap("run the whole editor", 10), ["run the", "whole", "editor"]);
        assert_eq!(wrap("abcdefghij k", 4), ["abcd", "efgh", "ij k"]);
        assert_eq!(wrap("", 10), [""]);
    }

    #[test]
    fn fuzzy_matches() {
        assert!(fuzzy("trn", "train"));
        assert!(!fuzzy("tx", "train"));
    }
}
