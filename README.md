# sqlterm

A fast, keyboard-driven SQL client for the terminal, written in Rust. It works with DuckDB, SQLite, PostgreSQL, MySQL, SQL Server and a dozen more databases. The editor has vim keys, and the menus work like LazyVim's.

It comes as one binary with every driver built in. You don't need Python, a JVM or any database client libraries.

```
┌ Explorer ──────────┐┌ Query ─────────────────────────────────────┐
│ ▾ prod (postgres)  ││ select region, sum(amount) as total        │
│   ▾ Tables         ││ from sales                                 │
│     customers      ││ group by 1 order by 2 desc;                │
│     sales          │└────────────────────────────────────────────┘
│   ▸ Views          │┌ Results ───────────────────────────────────┐
│ ▸ local.duckdb     ││ region   │ total                           │
│ ▸ sales.parquet    ││ EMEA     │ 1204331.50                      │
└────────────────────┘└────────────────────────────────────────────┘
 NORMAL  prod                         space: menu   ?: help
```

sqlterm started as a Rust port of [sqlit](https://github.com/Maxteabag/sqlit) ("the lazygit of SQL databases"). It keeps sqlit's features and uses LazyVim's key bindings.

## Contents

- [Install](#install)
- [Quick start](#quick-start)
- [Databases](#databases)
- [Connections](#connections)
- [The query editor](#the-query-editor)
- [Results](#results)
- [The explorer](#the-explorer)
- [Import and export](#import-and-export)
- [Command line](#command-line)
- [Keys](#keys)
- [Customizing](#customizing)
- [Files](#files)
- [Building from source](#building-from-source)

## Install

Download the archive for your system from the [latest release](../../releases/latest):

| System | File |
|---|---|
| Linux x86_64 | `sqlterm-x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `sqlterm-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `sqlterm-x86_64-apple-darwin.tar.gz` |
| Windows x86_64 | `sqlterm-x86_64-pc-windows-msvc.zip` |

Unpack it and put `sqlterm` (`sqlterm.exe` on Windows) somewhere on your `PATH`:

```sh
tar xzf sqlterm-*.tar.gz
mv sqlterm ~/.local/bin/        # or /usr/local/bin
```

macOS blocks downloaded binaries that aren't signed. Clear the flag once with `xattr -d com.apple.quarantine sqlterm`.

Or build it yourself with Rust 1.85 or newer:

```sh
cargo install --git https://github.com/Arengard/sqlterm
```

## Quick start

```sh
sqlterm                                 # your saved connections
sqlterm data.duckdb                     # open (or create) a DuckDB file
sqlterm postgres://me:pw@localhost/app  # connect straight to a server
sqlterm sales.parquet                   # query a data file with DuckDB
```

In the app:

1. Press `space` to open the leader menu. It lists every key you can press next.
2. Press `i` to type a query and `esc` to leave insert mode. Press `enter` to run it.
3. Press `ctrl+h/j/k/l` to move between the explorer, the editor and the results.
4. Press `?` for help on the pane you're in. `ctrl+q` quits.

## Databases

| Database | URL |
|---|---|
| DuckDB | `data.duckdb`, `duckdb:///abs/path.duckdb`, `duckdb://` (in memory) |
| SQLite | `app.sqlite`, `sqlite:///path/app.db`, `sqlite://` (in memory) |
| PostgreSQL | `postgres://user:pass@host:5432/db?sslmode=require`, or plain `host:5432/db` |
| CockroachDB, Redshift, Supabase | `cockroachdb://…`, `redshift://…`, `supabase://…`, shaped like a Postgres URL |
| MySQL, MariaDB | `mysql://user:pass@host:3306/db`, `mariadb://…` |
| SQL Server | `sqlserver://host:1433;user=sa;password=…;databaseName=master;trustServerCertificate=true` |
| MotherDuck | `md:db` or `motherduck://db`. The token comes from `MOTHERDUCK_TOKEN` |
| ClickHouse | `clickhouse://user:pass@host:8123/db`, or `clickhouses://` for HTTPS |
| Trino, Presto | `trino://user@host:8080/catalog/schema`, `presto://…` |
| Turso / libSQL | `libsql://db.turso.io?authToken=…`, or `libsql+http://host:8080` for a local sqld |
| Cloudflare D1 | `d1://ACCOUNT_ID/DATABASE_ID?token=…` |
| SurrealDB | `surrealdb://user:pass@host:8000/ns/db` |
| Databricks | `databricks://token:TOKEN@host/WAREHOUSE_ID?catalog=…&schema=…` |
| BigQuery | `bigquery://PROJECT/DATASET?location=US`, signed in with `gcloud auth login` |
| Snowflake | `snowflake://ACCOUNT/DB/SCHEMA?warehouse=WH&token=…` |
| SQLite on Fly.io | `fly+sqlite://APP/data/app.db`, over `fly ssh`. Read-only unless you add `?mode=rw` |
| Data files | `.parquet .csv .tsv .json .ndjson .jsonl` (also `.gz`), local or `https://`, `s3://`, `gs://`, `hf://` |

A `.db` file is opened as DuckDB or SQLite, depending on its header. A data file opens as an in-memory DuckDB database, with one view named after the file.

DuckDB connections run `~/.duckdbrc` first, the same way the `duckdb` CLI does, so your `LOAD`s, macros and `SET`s apply.

## Connections

- **Saving:** in the explorer, press `a` (or `space d n` from anywhere). Type a name, then a URL or path. sqlterm saves the connection only if it opens.
- **Picking:** `space d c` opens a fuzzy picker that lists your connections and the databases it finds. You can also type a new URL there and connect to it.
- **Docker:** the picker lists running Postgres, MySQL, MariaDB, SQL Server, CockroachDB, ClickHouse, Trino, libSQL and SurrealDB containers. It reads the user and password from each container's environment, so you only press enter.
- **Cloud:** databases that your signed-in `az`, `aws` and `gcloud` CLIs can see also show up: Azure SQL and flexible servers, AWS RDS and Redshift, and GCP Cloud SQL.
- **SSH tunnels:** add `?ssh=user@jumphost:22` to any network URL, with `ssh_password=…` or `ssh_key=~/.ssh/key`. Without either, sqlterm tries your SSH agent and then your `~/.ssh` keys. The jump host's key is checked against `~/.ssh/known_hosts`.
- **Password managers:** add `password_command=` to the URL and sqlterm runs that command each time it connects, using its output as the password. For example, `postgres://me@db/app?password_command=op read op://Work/db/password`. The URL needs a user. Write `&` inside the command as `%26`. In `sqlserver://` strings, use `;password_command=…;` and leave `;` out of the command.
- **Passwords:** passwords and tokens go to the OS keyring (Keychain, Credential Manager or Secret Service). `connections.json` stores `<keyring>` in their place.
- **In the explorer:** `e` edits a connection, `D` duplicates it, `d` deletes it and `x` disconnects. While you type a URL, `ctrl+t` tests it without saving.
- **Folders:** `m` moves a connection to a folder. Type a path such as `work/prod` (a `/` nests folders), or leave it empty for the top level. On a folder, `M` renames it and `d` deletes it, which moves its connections up a level. Folders are saved in `settings.json`.
- **Several at once:** `v` starts a selection of connections and `j`/`k` extend it. `d` then deletes them all and `m` moves them all to a folder.

## The query editor

- **Vim mode:** normal, insert and visual modes, with motions (`w b e 0 ^ $ gg G { } f t ; ,`), operators (`d c y > < gc`) and text objects (`iw aw iW aW i( a( i[ i{`). Also undo and redo, `/` search with `n N *`, and `jj` to leave insert mode. Turn vim mode off with `space u v`.
- **Running queries:**
  - `enter` or `ctrl+enter` runs the whole editor.
  - `gs` runs the statement under the cursor.
  - `gt` (or `space c t`) runs everything as one transaction: if a statement fails, the earlier ones are rolled back. This works on DuckDB, SQLite, PostgreSQL, MySQL, MariaDB and SQL Server.
  - In visual mode, `enter` runs the selection.
  - `esc` cancels a running query.
- **Completion:** suggests tables, columns, keywords and functions as you type. `tab` accepts and `ctrl+j/k` moves through the list.
- **Snippets:** the same snippets as DataGrip: `sel`, `selw`, `selc`, `lim`/`top`, `ins` (fills in the columns), `upd`, `del`, `tab`, `view`, `col`, `joinab`. Type one and press `tab`, then use `tab` to move between the fields.
- **Postfix snippets:** `orders.from` then `tab` becomes `select | from orders`. `.cfrom` lists every column.
- **Formatting:** `space c f`.
- **Translating between dialects:** `space c d` rewrites the query from the dialect you pick (PostgreSQL, MySQL, SQL Server, SQLite, DuckDB, Oracle, ClickHouse, Trino, Snowflake, BigQuery and others) into the connected database's dialect, for example `TOP 10` into `LIMIT 10` and `ISNULL` into `COALESCE`. It uses [polyglot-sql](https://github.com/tobilg/polyglot). The result is usually right but not always, so read it before running it. `u` undoes it.
- **History:** `space f r` shows every query that ran, per connection, with starred ones first.
- **Saved queries:** `ctrl+s` saves the query and `space f s` lists your saved queries.
- **External editor:** `space o` opens the query in `$VISUAL`, `$EDITOR` or nvim.

## Results

- **Moving around:** move with `h j k l`, `w b`, `gg G` and `ctrl+d/u`. `f` jumps to a column by fuzzy name.
- **Layouts:** `t` (or `space u t`) switches between six, and the choice is remembered:
  - **clean**, the default: no lines between columns, a short type mark after each name (`#` int, `##` bigint, `#.#` decimal, `s` text, `ts` timestamp, `t/f` boolean, `{j}` JSON…), a rule under the header and a scrollbar.
  - **boxed:** lines between columns, the full type under each name.
  - **grid:** also lines between rows.
  - **minimal:** like psql.
  - **compact:** names only and no padding, for the most data on screen.
  - **record:** one row at a time, a field per line. `h`/`l` change the row and `j`/`k` the field.
- **Reading the grid:**
  - `∅` is NULL, so the text `'NULL'` is never mistaken for one.
  - `✓` and `✗` mark booleans, and `…⏎` marks a value with more lines.
  - `◂` and `▸` show that columns are scrolled out of view, and `▴`/`▾` mark the sorted column.
  - The cursor's whole column is tinted, and a dimmer cursor stays when the pane loses focus.
  - The bottom border shows the row, the column with its full type, and the sort.
  - Columns are sized to their content up to 30% of the screen, and leftover space goes back to columns that were cut. Id columns keep their digits together.
- **Shaping the table:**
  - `#` turns number formatting on or off: thousands separators, and decimals lined up on the point. Copies and exports keep the plain values.
  - `<` and `>` resize the current column, and `=` fits every column to its content.
  - `|` freezes the columns up to the cursor, so they stay on the left while you scroll right.
  - The current cell, its row number and its column name are highlighted.
- **Filter and sort:** `/` filters the rows. `s` sorts by the current column, and `S` removes the sort.
- **Viewing cells:** `v` or `enter` shows a whole cell. JSON objects and arrays open as a tree: `l`/`h` unfold and fold a node, `z`/`Z` fold or unfold everything, and `t` switches to the plain text.
- **Following foreign keys:** `o` selects the row the foreign key under the cursor points to. `O` does the reverse and selects the rows that point at this cell, with a list to pick from when several tables do. This works when the results come from one table, and with keys over several columns.
- **Copying:** `yc` copies the cell, `yy` the row and `ya` every visible row. `yf c`, `yf j` and `yf m` copy as CSV, JSON or Markdown.
- **Editing data:** `u` updates the cell, `d` deletes the row and `i` inserts a row. Each one generates the SQL and asks before running it.
- **Big results:** the TUI keeps the first 100,000 rows of a result (`max_rows` in `settings.json`), so a `SELECT *` on a huge table can't run out of memory. The row count in the title then ends in `+`. `sqlterm -e` and `-f` always return every row.
- **Several results:** with more than one statement, each result gets a tab. `H`/`L` switches between them.
- **Colors:** values are colored by type: numbers, negatives, booleans, dates, UUIDs, JSON and NULL.

## The explorer

- **Browsing:** tables, views, functions, procedures, indexes, triggers and sequences, grouped in folders. On a server, the other databases are listed too, and `enter` switches to one. `l` opens an item and `h` closes it. `/` filters objects by name, and `space space` finds any object by fuzzy name.
- **On a table:**
  - `s` or `enter` selects the first 100 rows.
  - `S` summarizes each column (DuckDB).
  - `K` shows the `CREATE` statement.
  - `i` writes an `INSERT` with every column.
  - `y`/`Y` copies the name.
- **Changing tables:**
  - `r` renames a table and `d` drops it.
  - `c` copies a table with its data.
  - `m` sends it to another database or connection.
  - `a` adds columns.

  Every change shows its SQL and asks y/n first.
- **On a column:** `r` renames it, `t` changes its type and `p` makes it the primary key. `F` adds a foreign key and `d` drops the column.
- **New tables:** a form for the table name and the columns, with types, primary key, not null, defaults and references. On a database or the Databases folder, `a` creates a new one.

## Import and export

- **Import** (into DuckDB): `space d i`, then one or more paths. Supported formats are CSV, TSV, Parquet, JSON, NDJSON and Excel, also with `.gz`. Each file becomes a table.
- **Export** the results: `space x` and then a format key. `c` is CSV, `t` TSV, `p` Parquet, `j` JSON, `n` NDJSON, `x` Excel and `m` Markdown.

## Command line

```
sqlterm                          open the TUI with your saved connections
sqlterm <name|url|file>          open the TUI connected to a saved connection, URL or file
sqlterm <name|url|file> -e SQL   run SQL, print the result and exit
sqlterm <name|url|file> -f FILE  run a SQL file, print the last result and exit
    --format table|csv|json|markdown   how -e and -f print (default table)
sqlterm add <name> <url|file>    save a connection
sqlterm rm <name>                delete a saved connection
sqlterm list                     list saved connections
sqlterm --version                print the version
```

```sh
sqlterm prod -e "select count(*) from orders"
sqlterm sales.parquet -e "select region, sum(amount) from sales group by 1"
sqlterm prod -f report.sql --format csv > report.csv
sqlterm prod -e "select * from users limit 10" --format json | jq '.[].email'
```

When a script fails, sqlterm prints which statement failed and exits with status 1.

## Keys

Press `space` in any pane outside insert mode to see the menu.

| Key | Action |
|---|---|
| `space space` / `space f f` | Find an object |
| `space f r` / `space f s` | Query history / saved queries |
| `space d c` / `space d n` / `space d x` | Connect / new connection / disconnect |
| `space d r` / `space d i` | Refresh the explorer / import a file |
| `space c r` / `space c s` / `space c f` | Run / run the statement / format |
| `space c t` | Run as one transaction |
| `space c d` | Translate the query from another dialect |
| `space c w` / `space c x` | Save the query / cancel the query |
| `space x …` | Export the results |
| `space e` / `space w m` | Toggle the explorer / maximize the pane |
| `space u C` / `space u t` | Colorscheme / next results table layout |
| `space u k` / `space u v` | Key mappings / vim mode on or off |
| `ctrl+h/j/k/l`, `alt+e/q/r` | Move between panes |
| `?` | Help for the current pane |
| `:q` `:w` `:wq` `:colorscheme name` | Commands |

## Customizing

- **Colorschemes:** 40 of them, picked with `space u C` (you get a live preview) or set with `:colorscheme name`. `terminal` uses your terminal's own colors. The others come from the most-starred Neovim themes on GitHub, with each project's own palette:
  - **Dark:** `tokyo-night`, `tokyo-night-storm`, `tokyo-night-moon`, `catppuccin-mocha`, `catppuccin-macchiato`, `catppuccin-frappe`, `rose-pine`, `rose-pine-moon`, `kanagawa`, `kanagawa-dragon`, `nightfox`, `one-dark`, `github-dark`, `gruvbox`, `gruvbox-material`, `everforest`, `nord`, `dracula`, `monokai`, `sonokai`, `ayu-dark`, `ayu-mirage`, `flexoki-dark`, `moonfly`, `cyberdream`, `solarized-dark`.
  - **Light:** `catppuccin-latte`, `tokyo-night-day`, `rose-pine-dawn`, `kanagawa-lotus`, `dayfox`, `one-light`, `github-light`, `gruvbox-light`, `everforest-light`, `ayu-light`, `flexoki-light`, `cyberdream-light`, `solarized-light`.
- **Key mappings:** `space u k`, or edit `keymaps.json` by hand. Mappings work like vim's `noremap`, in vim notation:

  ```json
  { "normal": { "H": "^", "L": "$" }, "global": { "<C-p>": "<leader>dc" } }
  ```

  The contexts are `global`, `explorer`, `results`, `normal`, `insert` and `visual`.

## Files

sqlterm keeps its files in `~/Library/Application Support/sqlterm/` on macOS, `~/.config/sqlterm/` on Linux and `%APPDATA%\sqlterm\` on Windows.

| File | What it holds |
|---|---|
| `connections.json` | Your connections: name to URL, with secrets moved to the keyring |
| `query_history.json` | The last 500 queries per connection, with stars |
| `saved_queries.json` | Saved queries per connection |
| `settings.json` | Colorscheme, vim mode, connection folders and `max_rows` |
| `keymaps.json` | Your key mappings |

If you used sqlterm when it was called rlduck, your old folder is moved here the first time you start it, and saved passwords are still read from the keyring.

## Building from source

```sh
cargo build --release      # target/release/sqlterm
cargo test                 # unit tests
cargo test -- --ignored    # tests that need the OS keyring or live servers (see each test's comment)
```

DuckDB and SQLite are compiled in, so the first build takes a few minutes and needs a C++ compiler.

Every push to `main` runs formatting, clippy and the tests on Linux, and clippy on Windows (`.github/workflows/ci.yml`). Releases are built by GitHub Actions when you push a `v*` tag (`.github/workflows/release.yml`).

## Credits

The features and the original design come from [sqlit](https://github.com/Maxteabag/sqlit). The key bindings follow [LazyVim](https://www.lazyvim.org/). The SQL snippets follow JetBrains DataGrip.
