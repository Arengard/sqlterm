//! DataGrip's SQL live templates (`sel` + Tab → `select * from |;`) and postfix templates (`orders.from` + Tab),
//! taken from the template file DataGrip 2026.3 ships; see docs/research/datagrip-sql-live-templates.md.

use crate::db::Dialect;

/// How a template variable gets its value.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fill {
    /// A table or view name: the completion menu lists them (DataGrip's dbObjectName()).
    Table,
    /// The column list of the template's table (dbColumns()).
    Columns,
    /// Ordinary completion at the variable (dbComplete()).
    Complete,
    /// A default the user types over.
    Text(&'static str),
}

pub struct Template {
    pub abbr: &'static str,
    pub desc: &'static str,
    /// `$name$` marks a variable, `$END$` where the cursor ends up.
    body: &'static str,
    vars: &'static [(&'static str, Fill)],
    /// Offered only on this kind of database, or everywhere but it.
    only: Option<Dialect>,
    not: Option<Dialect>,
}

const T: Fill = Fill::Table;

/// DataGrip's bundled SQL templates. Its `first` (DB2, Derby) and `toprow` (Oracle) are left out: sqlterm has no such databases.
pub const TEMPLATES: &[Template] = &[
    Template { abbr: "sel", desc: "select all rows from a table", body: "select * from $table$$END$;", vars: &[("table", T)], only: None, not: None },
    Template {
        abbr: "selw",
        desc: "select specific rows from a table",
        body: "select * from $table$ $alias$ where $alias$.$END$;",
        vars: &[("table", T), ("alias", Fill::Text("alias"))],
        only: None,
        not: None,
    },
    Template {
        abbr: "selc",
        desc: "count specific rows in a table",
        body: "select count(*) from $table$ $alias$ where $alias$.$END$;",
        vars: &[("table", T), ("alias", Fill::Text("alias"))],
        only: None,
        not: None,
    },
    Template {
        abbr: "lim",
        desc: "select first N rows from a table",
        body: "select * from $table$ limit $size$$END$;",
        vars: &[("table", T), ("size", Fill::Text("100"))],
        only: None,
        not: Some(Dialect::SqlServer),
    },
    Template {
        abbr: "top",
        desc: "select first N rows from a table",
        body: "select top $size$ * from $table$$END$;",
        vars: &[("size", Fill::Text("100")), ("table", T)],
        only: Some(Dialect::SqlServer),
        not: None,
    },
    Template {
        abbr: "ins",
        desc: "insert rows into a table",
        body: "insert into $table$ ($columns$) values ($info$$END$);",
        vars: &[("table", T), ("columns", Fill::Columns), ("info", Fill::Text(""))],
        only: None,
        not: None,
    },
    Template {
        abbr: "upd",
        desc: "update values in a table",
        body: "update $table_name$ set $col$ = $value$ where $END$;",
        vars: &[("table_name", T), ("col", Fill::Complete), ("value", Fill::Text(""))],
        only: None,
        not: None,
    },
    Template { abbr: "del", desc: "delete rows from a table", body: "delete from $table$ where $END$;", vars: &[("table", T)], only: None, not: None },
    Template {
        abbr: "tab",
        desc: "new table definition",
        body: "create table $table$ (\n  $col$ $type$ $null$$END$\n);",
        vars: &[("table", Fill::Text("new_table")), ("col", Fill::Text("col")), ("type", Fill::Text("int")), ("null", Fill::Text("not null"))],
        only: None,
        not: None,
    },
    Template {
        abbr: "view",
        desc: "new view definition",
        body: "create view $view$ as select * from $table$ $END$;",
        vars: &[("view", Fill::Text("new_view")), ("table", T)],
        only: None,
        not: None,
    },
    Template {
        abbr: "col",
        desc: "new column definition",
        body: "$col$ $type$ $null$$END$",
        vars: &[("col", Fill::Text("col")), ("type", Fill::Text("int")), ("null", Fill::Text("not null"))],
        only: None,
        not: None,
    },
    Template {
        abbr: "joinab",
        desc: "join two tables",
        body: "select * from $src1$ a join $src2$ b on $condition$$END$;",
        vars: &[("src1", T), ("src2", T), ("condition", Fill::Complete)],
        only: None,
        not: None,
    },
];

impl Template {
    pub fn offered(&self, d: Dialect) -> bool {
        self.only.is_none_or(|o| o == d) && self.not != Some(d)
    }
}

/// A template's variable with every place it appears, as (row, col) offsets from where the text is inserted.
#[derive(Debug, PartialEq)]
pub struct Stop {
    pub name: &'static str,
    pub fill: Fill,
    pub spots: Vec<(usize, usize)>,
    /// Length of the default text at each spot.
    pub len: usize,
}

/// The template's text with defaults filled in, its variables in Tab order, and where `$END$` is.
pub fn expand(t: &Template) -> (String, Vec<Stop>, (usize, usize)) {
    let mut text = String::new();
    let (mut row, mut col) = (0, 0);
    let mut stops: Vec<Stop> = t.vars.iter().map(|&(name, fill)| Stop { name, fill, spots: vec![], len: 0 }).collect();
    let mut end = None;
    let mut rest = t.body;
    while let Some(i) = rest.find('$') {
        let (lit, after) = rest.split_at(i);
        push(&mut text, lit, &mut row, &mut col);
        let after = &after[1..];
        let Some(j) = after.find('$') else { break };
        let name = &after[..j];
        rest = &after[j + 1..];
        if name == "END" {
            end = Some((row, col));
        } else if let Some(s) = stops.iter_mut().find(|s| s.name == name) {
            let default = if let Fill::Text(d) = s.fill { d } else { "" };
            s.spots.push((row, col));
            s.len = default.chars().count();
            push(&mut text, default, &mut row, &mut col);
        }
    }
    push(&mut text, rest, &mut row, &mut col);
    (text, stops, end.unwrap_or((row, col)))
}

fn push(text: &mut String, s: &str, row: &mut usize, col: &mut usize) {
    for c in s.chars() {
        if c == '\n' {
            *row += 1;
            *col = 0;
        } else {
            *col += 1;
        }
    }
    text.push_str(s);
}

/// DataGrip's postfix templates: `orders.from`, `.cfrom` (every column), `.afrom` (every column with an alias).
pub const POSTFIX: &[(&str, &str)] = &[("from", "select … from TABLE"), ("cfrom", "select every column from TABLE"), ("afrom", "every column, aliased")];

/// The text replacing `table.key`, and the cursor's offset in it.
pub fn postfix(key: &str, table: &str, columns: &[String]) -> Option<(String, usize)> {
    let list = match key {
        "from" => return Some((format!("select  from {table}"), "select ".len())),
        "cfrom" => columns.join(", "),
        "afrom" => {
            let mut used = std::collections::BTreeSet::new();
            columns
                .iter()
                .map(|c| {
                    let base = alias(c);
                    let a = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}{n}") }).find(|a| used.insert(a.clone())).unwrap_or(base);
                    format!("{c} as {a}")
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        _ => return None,
    };
    let list = if list.is_empty() { "*".to_string() } else { list };
    Some((format!("select {list} from {table}"), "select ".len() + list.chars().count()))
}

/// DataGrip-style alias: the initials of the name's words (`first_name` → `fn`, `actorId` → `ai`).
fn alias(name: &str) -> String {
    let mut out = String::new();
    let mut start = true;
    let mut prev_lower = false;
    for c in name.chars() {
        if c == '_' || c == ' ' || c == '-' {
            start = true;
        } else if start || (c.is_uppercase() && prev_lower) {
            out.extend(c.to_lowercase());
            start = false;
        }
        prev_lower = c.is_lowercase();
    }
    if out.is_empty() { "c".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(abbr: &str) -> &'static Template {
        TEMPLATES.iter().find(|t| t.abbr == abbr).unwrap()
    }

    #[test]
    fn expands_with_stops_and_end() {
        let (text, stops, end) = expand(find("sel"));
        assert_eq!(text, "select * from ;");
        assert_eq!((stops[0].name, &stops[0].spots, end), ("table", &vec![(0, 14)], (0, 14)));
        let (text, stops, end) = expand(find("selw"));
        assert_eq!(text, "select * from  alias where alias.;");
        assert_eq!(stops[1].spots, [(0, 15), (0, 27)], "a repeated variable lists every spot");
        assert_eq!(end, (0, 33));
        let (text, stops, end) = expand(find("tab"));
        assert_eq!(text, "create table new_table (\n  col int not null\n);");
        assert_eq!((stops[2].spots.clone(), stops[2].len, end), (vec![(1, 6)], 3, (1, 18)));
    }

    #[test]
    fn first_rows_template_follows_the_database() {
        let names = |d| TEMPLATES.iter().filter(|t| t.offered(d)).map(|t| t.abbr).collect::<Vec<_>>();
        assert!(names(Dialect::Postgres).contains(&"lim") && !names(Dialect::Postgres).contains(&"top"));
        assert!(names(Dialect::SqlServer).contains(&"top") && !names(Dialect::SqlServer).contains(&"lim"));
    }

    #[test]
    fn postfix_from_cfrom_afrom() {
        let cols = vec!["actor_id".to_string(), "first_name".into(), "firstName".into()];
        assert_eq!(postfix("from", "actor", &cols), Some(("select  from actor".into(), 7)));
        assert_eq!(postfix("cfrom", "actor", &cols).unwrap().0, "select actor_id, first_name, firstName from actor");
        assert_eq!(postfix("afrom", "actor", &cols).unwrap().0, "select actor_id as ai, first_name as fn, firstName as fn2 from actor");
        assert_eq!(postfix("nope", "actor", &cols), None);
    }
}
