# How the best terminal data grids draw tables

Researched 2026-11-18, to improve the sqlterm results grid (`draw_results` and `draw_record` in `src/app.rs`). Primary sources only: each project's source code and README at its default branch, read through `gh api` and raw.githubusercontent.com. Activity is `pushed_at` and stars from `gh api repos/OWNER/REPO` on 2026-11-18. Line numbers are for that day's default branch, so they can drift.

Tags used below:

- **[src]**: read in the source file linked next to it.
- **[README]**: stated in the project's README or bundled docs, not checked in code.
- **unconfirmed**: my inference; I did not find it stated or coded.

## What sqlterm draws today

For comparison. Current default (`TableLayout::Standard`), read from `src/app.rs` `draw_results`:

```
┌ Results 3/1204 · 12 cols · ◂ 2–6 shown ▸ 6 more (l/$) ─────────────────────┐
│    │ id   │ name           │     amount │ created_at          │ active │ … │
│    │ int4 │ text           │ numeric    │ timestamp           │ bool   │   │
│  1 │ 1001 │ Alice Martin   │   1,234.50 │ 2024-01-03 10:22:01 │ true   │   │
│  2 │ 1002 │ Bob Stone      │      12.00 │ 2024-01-04 08:00:00 │ false  │   │
│  3 │ 1003 │ Chloé Durand-… │     -87.25 │ NULL                │ true   │   │
└────────────────────────────────────────────────────────────────────────────┘
```

A `│` sits between every column, the header takes two lines (name over type) on a header band, rows are zebra-striped, the cursor row is tinted and the cursor cell is reversed. Widths are capped at 40. Hidden columns are reported only in the title. `fit_cell` replaces `\n` with a space, with no marker. NULL is detected by the string `"NULL"`.

## Summary

1. **The best-looking grids have no vertical lines between data columns.** Harlequin and sqlit (both on textual-fastdatatable), Textual's DataTable, tabiew, csvlens, bubbles and Rich's `SIMPLE_HEAD` separate columns with whitespace alone. They keep one horizontal rule under the header, plus one vertical rule after the row-number gutter (csvlens) or the frozen columns. Full grids (lazysql's tview `SetBorders(true)`, DuckDB's box) are the busy end of the range. DuckDB gets away with it because it greys out every line.
2. **A crosshair cursor is standard in the serious tools.** VisiData tints the whole cursor column (`color_current_col 'bold on 232'`) and reverses its header (`color_current_hdr 'bold reverse'`). pspg has `--vertical-cursor` with its own `cross_cursor` colors. Textual has `header-cursor`. ratatui 0.29, the version in our Cargo.lock, already has `Table::column_highlight_style`.
3. **The cursor stays visible, dimmed, when the grid loses focus.** Textual and harlequin give `datatable--cursor` a "blurred" background and a stronger one under `:focus`. sqlterm drops the highlight completely when the pane loses focus.
4. **Column types are shown as short glyphs, not full SQL names.** Harlequin maps DuckDB types to `#`, `##`, `#.#`, `s`, `d`, `ts`, `t/f`, `{j}`, `{}`, `uid`, and puts the glyph after the name in a muted color *on the same line*. VisiData draws a one-character type icon (`#` int, `%` float, `$` currency, `@` date, `~` str, `∅` none) in the rightmost cell of the header. Both save the second header line that sqlterm spends on the type.
5. **NULL gets a glyph that cannot be confused with data.** Harlequin uses dim `∅ null`, centered. VisiData uses `⌀` as a "note" in the cell's last column. nushell uses `❎`. DuckDB uses grey `NULL`. All of them know the value is null, not the string "NULL".
6. **Width is shared out, not just capped.** DuckDB shrinks the widest columns first, down to the next-widest, until the row fits. Then it hides columns from the *middle* outward and puts one `…` column there. lipgloss shrinks the column with the largest median width first. csvlens caps any column at 30% of the screen and gives leftover space back to clipped columns. VisiData lets the last visible column take what is left. Harlequin caps a column at half the screen.
7. **Hidden columns are marked at the grid's edge, not only in a title.** VisiData draws `<` and `>` in the header row. bubble-table adds narrow `<` and `>` overflow columns. csvlens draws the table's right border only when no more columns follow. DuckDB adds a middle `…` column and says "N columns (M shown)" in the footer.
8. **Values keep their full meaning when cut.** Harlequin marks a multi-line value with `…⏎`, which says "more lines below" as opposed to `…`, "more to the right". DuckDB pretty-prints and highlights JSON and nested values, and gives a row extra lines when there is room. Harlequin opens the full value in a modal (`action_view_cell`). fastdatatable caches tooltips for it.
9. **Numbers: right-aligned everywhere, and some tools add more on top.** fastdatatable puts thousands separators on numbers but *not* on columns whose name matches `_id`, `id`, or camelCase `Id`. DuckDB can add a readable form such as "1.23 million". tidy-viewer and xan cut numbers to N significant digits. Every tool checked right-aligns numbers.
10. **Footers report position and the size of the truncation honestly.** csvlens shows `[Row 3/1204, Col 2/12]`. Harlequin shows `(Showing 500 of >500 Records)` when a fetch limit cut the result. DuckDB shows `? rows` and `>N rows, M shown`. pspg shows the visible column range and the percent of rows displayed.
11. **Frozen columns look like part of the header.** pspg's theme key `label` styles both the header and the frozen columns. Textual gives fixed columns their own `datatable--fixed` background. csvlens and VisiData use a double rule (`║`, with `╥`/`╨` at the ends in csvlens) for the freeze or key-column edge.
12. **Scrollbars are cheap and common.** rainfrog draws a vertical and a horizontal scrollbar (thumb `▀`). pspg shows one by default. ratatui's own table example uses `Scrollbar` beside the table.

## Per-project findings

### SQL clients and data TUIs

#### Harlequin (tconbeer/harlequin), pushed 2026-11-18, 6,524 stars, active

Harlequin's grid is `textual-fastdatatable` (tconbeer/textual-fastdatatable, pushed 2026-11-17, 45 stars), a faster Textual DataTable with an Arrow backend.

- **No column rules**: Textual DataTable draws none. Cells are padded with 1 space on each side (`CELL_X_PADDING = 2` in [column.py:8](https://github.com/tconbeer/textual-fastdatatable/blob/main/src/textual_fastdatatable/column.py)). [src]
- **Header**: a single line holding `name`, a space, then the type label in `$foreground-muted` ([results_viewer.py:317-321](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/components/results_viewer.py), [app.tcss:348-350](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/app.tcss)). The header is bold, `$primary` color, on `$background` ([app.tcss:360-364](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/app.tcss)). [src]
- **Type glyphs**: the DuckDB adapter's `COLUMN_TYPE_MAPPING` maps `INTEGER`→`#`, `BIGINT`→`##`, `HUGEINT`→`###`, `U*`→`u#…`, `DOUBLE/DECIMAL`→`#.#`, `VARCHAR`→`s`, `DATE`→`d`, `TIMESTAMP`→`ts`, `TIMESTAMPTZ`→`ttz`, `BOOLEAN`→`t/f`, `JSON`→`{j}`, `STRUCT`→`{}`, `MAP`→`{m}`, `UUID`→`uid`, `BLOB`→`0b`, `INTERVAL`→`|-|`, `SQLNULL`→`\n` ([adapter.py:189-237](https://github.com/tconbeer/harlequin/blob/main/src/harlequin_duckdb/adapter.py)). [src]
- **Cursor**: `cursor_type="range"` lets you select a rectangle ([results_viewer.py:196](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/components/results_viewer.py)). The cursor is `$secondary-muted` when unfocused and `$secondary` when focused ([app.tcss:366-373](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/app.tcss)). [src]
- **NULL**: `null_rep="[dim]∅ null[/]"` ([results_viewer.py:198](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/components/results_viewer.py)), drawn centered: `Align(null_rep, align="center")` ([format.py:232](https://github.com/tconbeer/textual-fastdatatable/blob/main/src/textual_fastdatatable/format.py)). [src]
- **Values** ([format.py](https://github.com/tconbeer/textual-fastdatatable/blob/main/src/textual_fastdatatable/format.py)) [src]:
  - Booleans: `[dim]✓[/] True` or `[dim]X[/] False` (line 173), right-aligned, bold when true (line 252).
  - Floats and decimals: `f"{obj:n}"`, locale-aware separators (line 176).
  - Integers: separators unless the column is an ID (line 180). `Column.is_id` matches `(\b|_)id\b` or `[a-z]I[dD]\b` ([column.py:10-11, 40-47](https://github.com/tconbeer/textual-fastdatatable/blob/main/src/textual_fastdatatable/column.py)).
  - Numbers, dates, times and timedeltas: right-aligned (lines 252-258). Datetimes are ISO with milliseconds and `+00:00`→`Z`. `date.max` and `date.min` show as `∞` and `-∞` (lines 182-193).
  - Multi-line strings: first line plus `MULTILINE_MARKER = "…⏎"` (line 24), dim. The comment explains why: rich already ends a width-clipped value with `…`, so the return symbol says the rest is *below*.
- **Widths**: content width capped at `max(20, parent_width // 2 - 2)` ([results_viewer.py:323-327](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/components/results_viewer.py)). Width is measured in display cells, so CJK and emoji count correctly (`measure_width`, format.py:112-143). [src]
- **Footer**: the border title reads `Query Results (1,234 Records)`, `(Showing X of Y Records)`, or `(Showing X of >Y Records)` when a fetch limit cut the result ([results_viewer.py:298-315](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/components/results_viewer.py)). [src]
- **Long values**: `action_view_cell` opens a modal with the full value ([results_viewer.py:132-144](https://github.com/tconbeer/harlequin/blob/main/src/harlequin/components/results_viewer.py)). fastdatatable keeps an LRU tooltip cache for hover ([data_table.py:607](https://github.com/tconbeer/textual-fastdatatable/blob/main/src/textual_fastdatatable/data_table.py)). [src]
- **Component classes** available to theme: cursor, selectrange, hover, fixed, fixed-cursor, header, header-cursor, header-selectrange, odd-row, even-row ([data_table.py:190-216](https://github.com/tconbeer/textual-fastdatatable/blob/main/src/textual_fastdatatable/data_table.py)). Harlequin leaves zebra off (`zebra_stripes=False` default). [src]

#### sqlit (Maxteabag/sqlit), pushed 2026-10-28, 4,996 stars, active

- Uses the same `textual_fastdatatable.DataTable`, subclassed as `SqlitDataTable` ([widgets_tables.py:20, 58](https://github.com/Maxteabag/sqlit/blob/main/sqlit/shared/ui/widgets_tables.py)). It overrides cell formatting so NULL, bool and dates come out as plain text, with `"NULL"` as the fallback null text (lines 108-167). Visually it is the harlequin grid without type labels. [src]

#### lazysql (jorgerojas26/lazysql), pushed 2026-10-20, 4,435 stars, active

- **Borders**: a tview `Table` with `SetBorders(true)` draws a full grid of `─│┼` around every cell. `SetFixed(1, 0)` makes the header row sticky. The selected cell uses `SecondaryTextColor` as its background ([results_table.go:248-252](https://github.com/jorgerojas26/lazysql/blob/main/components/results_table.go)). [src]
- **Special values**: `NULL`, `EMPTY` and `DEFAULT` are drawn italic ([results_table.go:577-581](https://github.com/jorgerojas26/lazysql/blob/main/components/results_table.go)). [src]
- **Foreign keys**: FK header cells and FK values are underlined (lines 586-591). [src]
- **Edits**: pending inserts, updates and deletes are shown by cell background (`TableInsertColor`, `TableChangeColor`, `TableDeleteColor`, lines 620-656). [src]
- **Sort**: ` ▲` or ` ▼` is appended to the sorted header (lines 2168-2181). [src]
- **Paging**: a separate 3-row pagination box below the table (line 278). [src]

#### rainfrog (achristmascarl/rainfrog), pushed 2026-11-11, 5,412 stars, active

- **Header**: two lines, `name\ntype`, unstyled ([data.rs:304-318](https://github.com/achristmascarl/rainfrog/blob/main/src/components/data.rs)). [src]
- **Widths**: grapheme-aware width capped at `MAX_COLUMN_WIDTH = 36`, measured over the header name, the type and every value ([data.rs:27, 199-235](https://github.com/achristmascarl/rainfrog/blob/main/src/components/data.rs)). Values are clipped with **no** ellipsis (`clamp_render_text`, lines 237-253). [src]
- **Spacing**: optional blank line between rows (`data_row_spacer`, lines 299-302). [src]
- **Scrolling**: the whole table is drawn into an off-screen buffer, then scrolled by character, not by column ([scroll_table.rs:315-385](https://github.com/achristmascarl/rainfrog/blob/main/src/components/scroll_table.rs), "based on scrolling approach from tui-textarea"). [src]
- **Scrollbars**: vertical and horizontal, horizontal thumb `▀`, inset by the border (lines 268-305). [src]
- **Cursor**: the row is `LightBlue` reversed bold. In cell mode the cell is `LightBlue` reversed bold italic (data.rs:337, scroll_table.rs:367-373). [src]

#### gobang (TaKO8Ki/gobang), pushed 2023-11-10, 3,325 stars, **inactive**

- Listed for completeness only. A ratatui table with a selected cell, a selection range, and column paging; the last column takes the remaining width (`calculate_cell_widths`, [table.rs:281-340](https://github.com/TaKO8Ki/gobang/blob/main/src/components/table.rs)). [src]

#### VisiData (saulpw/visidata), pushed 2026-11-11, 9,475 stars, active

Display options in [interface.py:3-44](https://github.com/saulpw/visidata/blob/develop/visidata/interface.py) [src]:

| Option | Default | Meaning |
|---|---|---|
| `disp_column_sep` | `│` | between columns |
| `disp_keycol_sep` | `║` | after the key (pinned) columns |
| `disp_rowend_sep` (and the other `disp_*_sep` variants) | `║` | after the last column; first/middle/last line of multi-line rows |
| `disp_note_none` | `⌀` | note drawn for a null cell |
| `disp_truncator` | `…` | |
| `disp_oddspace` | `·` | odd whitespace |
| `disp_more_left` / `disp_more_right` | `<` / `>` | more columns off screen |
| `disp_sort_asc` / `disp_sort_desc` | `↑↟⇞⇡⇧⇑` / `↓↡⇟⇣⇩⇓` | a different glyph for each sort key's priority |
| `color_default_hdr` | `bold white on black` | header |
| `color_bottom_hdr` | `underline` | the header's last line is underlined; there is no rule line |
| `color_current_row` | `reverse` | |
| `color_current_col` | `bold on 232` | crosshair column |
| `color_current_hdr` | `bold reverse` | |
| `color_key_col` | `81 cyan` | |
| `color_selected_row` | `215 yellow` | |

- **Colorizers** stack by priority: header, current column, key column, default, error row, current cell, hidden column ([sheets.py:167-173](https://github.com/saulpw/visidata/blob/develop/visidata/sheets.py)). [src]
- **Type icons**: `none ∅`, `str ~`, `int #`, `float %` ([_types.py:108-114](https://github.com/saulpw/visidata/blob/develop/visidata/_types.py)), `date @` ([type_date.py:33](https://github.com/saulpw/visidata/blob/develop/visidata/type_date.py)), `currency $` ([type_currency.py:11](https://github.com/saulpw/visidata/blob/develop/visidata/type_currency.py)), `floatsi ‱` ([type_floatsi.py:20](https://github.com/saulpw/visidata/blob/develop/visidata/type_floatsi.py)). The icon goes in the **rightmost cell of the header's last line**. The sort arrow goes in the leftmost cell, and `<` goes there when columns are hidden to the left (`drawColHeader`, [sheets.py:770-835](https://github.com/saulpw/visidata/blob/develop/visidata/sheets.py)). [src]
- **Widths**: auto-width is the max over the first 1000 rows, or over the visible rows when there are more than 1000. It is capped at `default_width` (20) for every column except the last visible one, which may use the rest of the screen (`calcSingleColLayout`, [sheets.py:739-757](https://github.com/saulpw/visidata/blob/develop/visidata/sheets.py)). [src]
- **Numbers** are right-aligned with `rjust(width-2)` ([column.py:293-315](https://github.com/saulpw/visidata/blob/develop/visidata/column.py)). [src]
- **Nulls**: the cell gets the `⌀` note in `color_note_type` ([sheets.py:950-954](https://github.com/saulpw/visidata/blob/develop/visidata/sheets.py)). [src]
- **Scrolled cells**: when a cell is scrolled sideways, a leading `…` replaces the fill space ([sheets.py:1064-1067](https://github.com/saulpw/visidata/blob/develop/visidata/sheets.py)). [src]
- **Multi-line rows**: optional, `disp_wrap_max_lines` 3, with a wrap placeholder `…`. `disp_multiline_focus` wraps only the cursor row ([sheets.py:18-23](https://github.com/saulpw/visidata/blob/develop/visidata/sheets.py)). [src]

#### csvlens (YS-L/csvlens), pushed 2026-07-04, 4,040 stars, active

All in [src/ui.rs](https://github.com/YS-L/csvlens/blob/main/src/ui.rs) [src]:

- **Borders**: the header sits between a top and a bottom rule (`Borders::TOP | Borders::BOTTOM`, lines 286-295). One vertical rule follows the line-number gutter, with `┬` and `┴` joints. A rule above the status line closes the table. There are **no rules between columns** (lines 297-345).
- **More columns**: the right-hand `│` is drawn after the last column *only when no more columns follow*, so a missing right edge means the table continues (lines 347-371).
- **Frozen columns**: separated by `║` (`line::DOUBLE_VERTICAL`), with `╥` at the header rule and `╨` at the bottom. The column under it is cleared first (lines 373-397).
- **Spacing**: `NUM_SPACES_BETWEEN_COLUMNS = 4` (line 34).
- **Widths**: `MAX_COLUMN_WIDTH_FRACTION = 0.3` caps any column at 30% of the screen (line 35, lines 134-146). `redistribute_widths_after_clipping` then gives unused width back to the clipped columns, narrowest first (lines 159-192). Widths come from byte length (`value.len()`, lines 115-129), which is wrong for CJK; that is a csvlens bug, not a technique worth copying.
- **Sort**: the header becomes `name [▴]`, `[▾]`, or `[▴N]` for a natural sort (lines 399-416).
- **Header**: bold. The selected column's header is underlined (lines 458-463).
- **Rainbow mode**: `color_columns` colors each column from a 5-color palette ([theme.rs](https://github.com/YS-L/csvlens/blob/main/src/theme.rs): `#FD971F #66D9EF #BE84FF #F92672 #E6DB74` on dark), lines 454-458.
- **Selection**: selected `fg #C0C0C0 bg #3E3D32` bold. Marked rows `bg #283250` (theme.rs).
- **Truncation**: `SUFFIX = "…"` (line 670).
- **Status line**: `file [Row 3/1204, Col 2/12]`. The total is shown as `N+` while the count is still approximate (lines 782-808).
- **Wrapping**: a line-wrap mode (`-w`, word or char) makes rows taller (`get_row_heights`, lines 194-248; [wrap.rs](https://github.com/YS-L/csvlens/blob/main/src/wrap.rs)).

#### tabiew (shshemi/tabiew), pushed 2026-11-18, 3,191 stars, active

- **Spacing**: no column rules, `column_spacing(col_space)` only. The header row is drawn on the theme `BACKGROUND` ([table.rs:647-692](https://github.com/shshemi/tabiew/blob/main/src/tui/table.rs)). [src]
- **Header colors**: each header name gets the next color of a 6-color palette (`header(idx)` → `COLORS[idx % 6]`). **Numeric column headers are right-aligned** to sit over their values (table.rs:681-687; [styler.rs:41-60](https://github.com/shshemi/tabiew/blob/main/src/tui/themes/styler.rs)). [src]
- **Zebra**: two very close backgrounds, e.g. Catppuccin Mocha `#242434` and `#2A2A3A`, a difference of about 2% ([catppuccin_mocha.rs:31](https://github.com/shshemi/tabiew/blob/main/src/tui/themes/catppuccin_mocha.rs)). [src]
- **Cursor row**: a strong color bar, Mocha yellow `#F9E2AF` behind dark text (`row_highlighted`). [src]
- **Numbers** are right-aligned by type (table.rs:632-644). **NULL** is the empty string ([any_value_formatter.rs:35](https://github.com/shshemi/tabiew/blob/main/src/tui/misc/any_value_formatter.rs)). [src]
- **Two column modes**: *Compact* squeezes every column to fit the screen. *Expanded* gives natural widths and scrolls sideways by character through a `ScrollView`. Compact switches to Expanded when the screen is too narrow (table.rs:199-209, 406-489). [src]
- **Themes**: about 400 terminal themes, generated as `SixColorsTwoRowsStyler` impls. [src]

#### xan (medialab/xan), pushed 2026-11-18, 4,557 stars, active (newer project, ranks above several listed)

`xan view` is a one-shot printer, not an interactive grid. Its rendering choices still carry over ([src/cmd/view.rs](https://github.com/medialab/xan/blob/master/src/cmd/view.rs)) [src]:

- **Themes**: `table` (`┌┐└┘┤├┬┴┼─│`), `rounded` (`╭╮╰╯`), `borderless`, `compact`, `slim` (no outer border) and `striped` (no lines, alternating rows) (lines 37-160).
- **Lines** are all `.dimmed()`. A dimmed `…` column stands in for hidden columns, and a dimmed `…` row means more rows follow (lines 848-880, 1016-1027).
- **Colors by inferred type**: strings green, ints and floats red, dates magenta, URLs blue, booleans cyan, nullish dimmed ([utils.rs:470-480](https://github.com/medialab/xan/blob/master/src/utils.rs)). Nullish covers `"" NULL null na NA None n/a nan NaN <empty> . -`, and empty cells print as `<empty>` (view.rs:590-596). `-R` switches to rainbow colors by column.
- **Other flags**: `--repeat-headers auto` repeats the header at the bottom when the table is taller than the screen. `-S` limits significant digits, `-k` sets the thousands separator, `-g` groups runs of equal values, and `--reveal-whitespace` shows leading and trailing spaces as `·` (usage text, lines 166-240).

#### pspg (okbob/pspg), pushed 2026-11-15, 2,745 stars, active

A pager for psql, mysql and sqlite output. It is the long-standing reference for comfortable SQL result viewing in a terminal ([README.md](https://github.com/okbob/pspg/blob/master/README.md)) [README]:

- **Options** (lines 112-141): `--border 0..2`, `--double-header` (header rule drawn with double lines), `--highlight-odd-rec`, `--bold-labels`, `--bold-cursor`, `--null=STRING`, `-c/--freezecols=N`, `--vertical-cursor`, `--no-scrollbar` (on by default), `--line-numbers`, `--hide-header-line`.
- **Theme keys** (lines 278-330): `label` = "header or frozen column", so frozen columns are styled like the header. Also `cursor_data`, `cursor_border`, `cursor_label`, `cross_cursor`, `cross_cursor_border` (where the vertical cursor crosses the row cursor), `scrollbar_slider`, `footer`. A `*` suffix (`data*`, `border*`) gives odd records their own colors.
- **Status line** (lines 497-503): `V:[col/cols from..to]` for the vertical cursor, `FC:` for frozen width, `C:from..to/total` for visible characters, `L:[first + offset current/lines]`, and the percent of rows displayed.
- 25 built-in themes (MC, FoxPro, Solarized, Dracula and others), plus custom theme files.

#### nushell (nushell/nushell), pushed 2026-11-18, 41,033 stars, active

Table output is drawn by `nu-table`, built on `tabled`. Options from [doc_config.nu:577-660](https://github.com/nushell/nushell/blob/main/crates/nu-config/default_files/doc_config.nu) [src]:

- `table.mode`: default `rounded`. Others: basic, compact, compact_double, light, thin, with_love, reinforced, heavy, none, psql, markdown, dots, restructured, ascii_rounded, basic_compact, single, double, frameless ([table_theme.rs](https://github.com/nushell/nushell/blob/main/crates/nu-table/src/table_theme.rs)).
- `footer_mode = 25`: repeat the column names at the bottom once a table has 25 or more rows. `auto` repeats them when the header would scroll off screen.
- `table.header_on_separator`: draw the column names inside the top border line.
- `table.trim`:
  - `wrapping`: the default; cells wrap, keeping words where possible.
  - `truncating`: cells are cut with a suffix such as `...`.
  - When columns do not fit, each keeps at least 10 characters, the widest shrink first, and the rest go behind a trailing `...` column.
- `table.abbreviated_row_count`: show the first N and last N rows with an ellipsis row between.
- `missing_value_symbol = "❎"`; `color_config.empty = blue`; `color_config.row_index = green_bold`. Padding is 1 space on each side.

#### DuckDB CLI "duckbox" (duckdb/duckdb), pushed 2026-11-18, 43,162 stars, active

Source: [src/common/box_renderer.cpp](https://github.com/duckdb/duckdb/blob/main/src/common/box_renderer.cpp), [box_renderer.hpp](https://github.com/duckdb/duckdb/blob/main/src/include/duckdb/common/box_renderer.hpp), [tools/shell/shell_highlight.cpp](https://github.com/duckdb/duckdb/blob/main/tools/shell/shell_highlight.cpp) [src]:

- **Box**: `┌┐└┘┼┬├┤┴│─`, ellipsis `…`, elision dot `·`. ASCII fallback `+ - | ... .` (hpp:105-140).
- **Header**: two rows, name then type, both centered (`ValueRenderAlignment::MIDDLE`, cpp:1727-1741). The type is printed in lowercase (`LowerTypeStringPreservingQuotes`, cpp:489-511).
- **Alignment**: integer, decimal, float and double types are right-aligned; everything else is left-aligned (`TypeAlignment`, cpp:545-563).
- **Width when too wide**: first shrink the widest columns down to the next-widest, evenly, never below `max_col_width = 20` (cpp:1786-1870). If that is not enough, **prune columns in zig-zag order from the middle** (#5, #4, #6, #3, …), add one `…` column where they were (cpp:1886-1940), then give leftover width back to the shortened columns.
- **Too many rows**: show the top and bottom rows with **three rows of `·`** between. Each dot sits under the middle of the shorter of the values above and below it, honoring the column's alignment (`RenderDivider`, cpp:1991-2040).
- **Footer**: `N rows`, `(M shown)`, `N columns (K shown)`. When `.maxrows` equals the LIMIT, it shows `? rows` and `>N rows, M shown` (cpp:258-305). `LargeNumberRendering` can add a "1.23 million" line (hpp:69-75, cpp:566-632).
- **JSON and nested values** are pretty-printed and highlighted. A row grows to several lines when there is vertical room and no column was pruned (cpp:1595-1700, 1960-1970).
- **Colors** (shell_highlight.cpp:20-27): `column_name` standard, `column_type` **gray**, `numeric_value`/`string_value`/`temporal_value` standard (no color), `null_value` **gray**, `footer` gray, `layout` (the box lines) **gray**, `primary_key_column` **underline**. Values stay plain; everything structural is grey.

#### pgcli and litecli (dbcli/cli_helpers), cli_helpers pushed 2026-10-28, 104 stars; pgcli 13,452 stars; active

- **Formats** ([tabulate_adapter.py:29-107](https://github.com/dbcli/cli_helpers/blob/main/cli_helpers/tabular_output/tabulate_adapter.py)): `psql_unicode` `┌─┬┐ ├─┼┤ └─┴┘`, `double` `╔═╦╗ ╠═╬╣`, `mysql_heavy` `┏━┳┓ ┣━╋┫`, `ascii`, `minimal` (plain with no header), plus all tabulate formats. [src]
- **Preprocessors** ([preprocessors.py](https://github.com/dbcli/cli_helpers/blob/main/cli_helpers/tabular_output/preprocessors.py)): `align_decimals` (line 180), `format_numbers` with thousands separators (line 340), `override_missing_value` with `<null>` styled as `Token.Output.Null` (lines 78-110; `MISSING_VALUE = "<null>"`, [output_formatter.py:25](https://github.com/dbcli/cli_helpers/blob/main/cli_helpers/tabular_output/output_formatter.py)), `truncate_string` to `max_field_width`, `style_output` with Pygments tokens `Output.Header`, `Output.OddRow`, `Output.EvenRow` (lines 270-297). [src]

#### usql (xo/usql), pushed 2026-11-15, 10,173 stars, active

- Formatting goes through `xo/tblfmt`. It follows psql's `\pset`: `border 0|1|2`, `linestyle ascii|old-ascii|unicode`, `unicode_{border,header,column}_linestyle single|double`, `null`, `title`, `footer` ([tblfmt/opts.go:200-235](https://github.com/xo/tblfmt/blob/master/opts.go)). It is a printer like psql. Nothing here goes beyond pgcli. [src]

### Widget and render libraries

#### Textual DataTable (Textualize/textual), pushed 2026-11-09, 37,688 stars, active

From [_data_table.py](https://github.com/Textualize/textual/blob/main/src/textual/widgets/_data_table.py) [src]:

- **Cursor types**: `CursorType = Literal["cell", "row", "column", "none"]` (line 53). `cell_padding = 1` (line 419).
- **Default CSS** (lines 325-410):
  - header: `text-style: bold; background: $panel`
  - `datatable--header-cursor`: `$accent-darken-1`, so the cursor column's header lights up
  - `datatable--fixed`: `$secondary-muted`, for frozen rows and columns
  - `datatable--even-row`: `$surface-lighten-1 50%`, a very faint zebra
  - `datatable--cursor`: `$block-cursor-blurred-background` when unfocused, `$block-cursor-background` under `:focus`
  - under `:focus` the whole table gets `background-tint: $foreground 5%`
- No column rules.

#### Rich tables (Textualize/rich), pushed 2026-11-13, 57,826 stars, active

- `Table` defaults to `box.HEAVY_HEAD`, a heavy frame around the header and a light body ([table.py:37](https://github.com/Textualize/rich/blob/master/rich/table.py)) [src]. Box styles in [box.py](https://github.com/Textualize/rich/blob/master/rich/box.py) [src]:

  | Box | Lines |
  |---|---|
  | `HEAVY_HEAD` | `┏━┳┓ ┃ ┃┃ ┡━╇┩ │ ││ └─┴┘` |
  | `MINIMAL_HEAVY_HEAD` | `╷ │ ╺━┿╸ │ ╵`: no frame; heavy header rule, light column rules |
  | `SIMPLE_HEAD` | only ` ── ` under the header |
  | `ROUNDED` | `╭─┬╮ … ╰─┴╯` |

  Others: ASCII, ASCII_DOUBLE_HEAD, SQUARE, SQUARE_DOUBLE_HEAD, MINIMAL, MINIMAL_DOUBLE_HEAD, SIMPLE, SIMPLE_HEAVY, HORIZONTALS, HEAVY, HEAVY_EDGE, DOUBLE, DOUBLE_EDGE, MARKDOWN.
- Options ([table.py](https://github.com/Textualize/rich/blob/master/rich/table.py)) [src]: `row_styles` (alternating), `leading` (blank lines between rows), `show_edge`, `pad_edge`.

#### bubbles table (charmbracelet/bubbles), pushed 2026-11-18, 9,062 stars, active

- Default styles: header bold with padding 1, cell padding 1, selected row bold with foreground `212` (pink), no background ([table.go:113-119](https://github.com/charmbracelet/bubbles/blob/main/table/table.go)). There are no lines unless you add them. [src]

#### bubble-table (evertras/bubble-table), pushed 2026-09-13, 579 stars, active

- **Borders**: default "thick square" `┏━┳┓┃┣╋┫┗┻┛`. A rounded variant uses `╭╮╰╯─│┼` ([border.go:65-104](https://github.com/evertras/bubble-table/blob/main/table/border.go)). [src]
- **Horizontal scrolling** with frozen left columns. Hidden columns appear as narrow overflow columns whose header is `>` or `<` ([overflow.go](https://github.com/evertras/bubble-table/blob/main/table/overflow.go)). [src]
- **Footer**: shows `current/total` pages. Columns can be flex-width. A missing-data indicator can be set. Styles apply in order base → column → row → cell. A style function handles zebra. The default base style is right-aligned ([README.md:27-74](https://github.com/evertras/bubble-table/blob/main/README.md)). [README]

#### lipgloss table (charmbracelet/lipgloss), pushed 2026-11-18, 12,019 stars, active

- **Fitting a width**: when narrower than the target, every column grows evenly. When wider, lipgloss does not shrink evenly: it shrinks the column with the largest **median** cell width first, so a long header over short values (`Age of Person` over `40`) gets cut, not the data ([resizing.go:11-60](https://github.com/charmbracelet/lipgloss/blob/main/table/resizing.go); golden output [TestTableWidthSmartCrop.golden](https://github.com/charmbracelet/lipgloss/blob/main/table/testdata/TestTableWidthSmartCrop.golden) shows `Ag…`). [src]
- **No column separators** is a supported mode ([TestTableNoColumnSeparatorsWithHeaders.golden](https://github.com/charmbracelet/lipgloss/blob/main/table/testdata/TestTableNoColumnSeparatorsWithHeaders.golden)). [src]

#### ratatui Table (ratatui/ratatui), pushed 2026-11-18, 23,350 stars, active

- `row_highlight_style`, `column_highlight_style`, `cell_highlight_style`, `highlight_symbol`, `HighlightSpacing`, `column_spacing`, `flex`, `footer` row ([ratatui-widgets/src/table.rs:392-746](https://github.com/ratatui/ratatui/blob/main/ratatui-widgets/src/table.rs)). All three highlight styles exist in 0.29.0, which sqlterm uses (`~/.cargo/registry/.../ratatui-0.29.0/src/widgets/table/table.rs:630, 655`). Column highlight covers the rows area (table.rs:916-937). [src]
- The official [table example](https://github.com/ratatui/ratatui/blob/main/examples/apps/table/src/main.rs) [src]:
  - row, column and cell highlight styles together, i.e. a crosshair (lines 200-263)
  - alternating `SLATE.c950` / `c900` rows (lines 62-63, 219-220)
  - a `" █ "` highlight bar (line 242)
  - a `Scrollbar` on the right (lines 267-275)

#### tabled (zhiburt/tabled), pushed 2026-11-12, 2,373 stars; comfy-table (Nukesor/comfy-table), pushed 2026-11-17, 1,419 stars; active

- **tabled** styles: `empty, blank, ascii, psql, markdown, modern, sharp, rounded, modern_rounded, extended, dots, re_structured_text, ascii_rounded` ([builder.rs:121-441](https://github.com/zhiburt/tabled/blob/master/tabled/src/settings/style/builder.rs)). nushell's themes are built on these. [src]
- **comfy-table** `UTF8_FULL` ([presets.rs:118-136](https://github.com/Nukesor/comfy-table/blob/main/src/style/presets.rs)) [src]:
  - a light **dotted `┆`** between columns, with `│` only on the outer frame
  - a **double `═╪═`** header rule (`╞═╪═╡`)
  - dashed `╌` row rules
  - variants: `UTF8_FULL_CONDENSED` (no row rules), `UTF8_NO_BORDERS` (`┆`, `═╪`, `╌┼` with no frame), `UTF8_HORIZONTAL_ONLY`, `NOTHING`
  - `ContentArrangement::Dynamic` wraps cells to fit the terminal ([src/utils/arrangement/dynamic.rs](https://github.com/Nukesor/comfy-table/blob/main/src/utils/arrangement/dynamic.rs))

#### Ink tables (maticzav/ink-table), pushed 2026-11-16, 227 stars, active

- A plain `┌┬┐│├┼┤└┴┘` grid for React/Ink. Nothing to borrow. [README]

#### tidy-viewer (alexhallam/tv), pushed 2025-08-21, 2,168 stars, **not active in the last 12 months**

- Worth one idea: numbers cut to N **significant figures** with the R `pillar` rules (`1234.5`→`1234.`, `1.2345`→`1.23`). NA is clearly colored, and the dimensions print first ([README](https://github.com/alexhallam/tv/blob/main/README.md), lines 31-35, 178-282). [README]

## Feature comparison

✓ = has it; – = no; "opt" = optional or off by default. "Rules between cols": vertical lines between data columns by default.

| | Rules between cols | Header rule | Type in header | Crosshair column | Unfocused cursor kept | NULL display | Numbers right-aligned | Thousands sep | Width strategy | Hidden-column marker | Frozen cols | Scrollbar | Zebra |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| **sqlterm (now)** | `│` | header band | 2nd line, full type | – (header cell only) | – | `NULL` grey italic | ✓ | ✓ all ints | sample 1000, cap 40, partial last col | title text `◂ ▸` | `┃` | – | ✓ |
| harlequin / sqlit | – | – (bold, color) | same line, glyph `#.#` (harlequin) | – | ✓ dimmer | `∅ null` dim, centered | ✓ (dates too) | ✓, not on `*_id` | measure, cap ½ screen | – (Textual scroll) | ✓ `fixed_columns` | Textual | opt |
| lazysql | full grid | grid | – | – | – | `NULL` italic | – | – | tview expand | – | header row only | – | – |
| rainfrog | – | – | 2nd line | – | – | as driver gives | – | – | max 36, no ellipsis | – (char scroll) | – | ✓ V+H | – |
| VisiData | `│` | underline last header line | icon `#%$@~` at right of header | ✓ `bold on 232` | n/a | `⌀` note | ✓ | via fmt | 1000 rows, cap 20, last col fills | `<` `>` in header | key cols `║` | – | – |
| csvlens | – | rule above and below header | – | header underline | n/a | as text | – | – | cap 30% screen, redistribute | open right edge | `║` `╥` `╨` | – | – |
| tabiew | – | header bg | – | – | – | empty | ✓ incl. header | – | fit-all or scroll | – | – | – | ✓ ~2% |
| xan view | `│` dim | `─` dim | – | n/a | n/a | `<empty>` dim | ✓ | `-k` | fit, `…` column | `…` column | – | n/a | `striped` theme |
| pspg | ✓ (`--border`) | opt double | – | ✓ `--vertical-cursor` | n/a | `--null` | psql's | psql's | psql's | status `V:` `C:` | ✓ `-c N`, label-styled | ✓ | `--highlight-odd-rec` |
| DuckDB box | `│` grey | `─` grey | 2nd line, lowercase, grey | n/a | n/a | `NULL` grey | ✓ | opt | shrink widest, prune middle | `…` column + footer | – | n/a | – |
| nushell | `│` (rounded) | `─` | – | n/a | n/a | `❎` | ✓ | – | min 10, widest shrink, wrap | trailing `...` column | – | n/a | – |
| Textual DataTable | – | header bg `$panel` | – | header cursor | ✓ blurred | `null_rep` | – | – | measured | – | ✓ fixed | ✓ | opt, faint |
| ratatui Table | via spacing | – | – | ✓ `column_highlight_style` | – | – | – | – | constraints | – | – | separate widget | manual |
| bubble-table | `┃` thick | `━` | – | – | – | missing indicator | ✓ default | – | flex | `<` `>` columns | ✓ | – | style fn |
| comfy-table | `┆` dotted | `═╪═` double | – | n/a | n/a | – | – | – | dynamic wrap | – | – | n/a | – |

## Recommendations for sqlterm

Ranked by how much each one changes how the grid feels, against its cost. Effort is in ratatui terms: **small** = a few lines in `draw_results`, **medium** = new state or a new pass over the data, **large** = new rendering path.

### Proposed default look ("clean")

```
╭ Results · 1,204 rows ─────────────────────────────────── 12 cols ╮
│     ║ id    name ~                amount #.#  created_at ts    ▸ │
│ ────╫─────────────────────────────────────────────────────────── │
│   1 ║ 1001  Alice Martin            1,234.50  2024-01-03 10:22  ▲│
│   2 ║ 1002  Bob Stone                  12.00  2024-01-04 08:00  █│
│   3 ║ 1003  Chloé Durand-Lefèv…       -87.25  ∅                 █│
│   4 ║ 1004  ∅                      12,000.00  2024-02-11 17:45  ││
│   5 ║ 1005  multi-line note…⏎           3.10  2024-02-12 09:00  ▼│
╰ row 3/1,204 · col amount DECIMAL(12,2) · sorted id ↑ ─── ◂ 1–4 ▸ ╯
```

This mock shows the shape only. The colors and styles:

- **Frame**: rounded `╭╮╰╯` panel border, as today. Accent color when focused, muted otherwise.
- **Header row**: names bold in `accent`, then a 1–3 character type glyph in `muted` on the **same line**, so the header is one line instead of two. Numeric column headers are **right-aligned** over their numbers. The cursor column's header is `on_badge` on `accent`, as now. Edge markers `◂` (left) and `▸` (right) in `muted`, in the first and last header cell, when columns are hidden that way.
- **Header rule**: one `─` line in `muted` under the header, with `╫` where it crosses the frozen-column rule (`┼` at the gutter when nothing is frozen). This replaces the `header_bg` band: either use the rule or the band, not both. My pick is the rule, because it reads better on transparent terminal backgrounds. That choice is a judgment call (**unconfirmed** which users prefer).
- **Column gap**: **no `│` between data columns**; two spaces (one pad each side). Keep `│` after the row-number gutter. Use `║` after frozen columns, and paint frozen cells with `header_bg`, so they read as row labels the way pspg does.
- **Rows**: zebra kept, but with `stripe_bg` within about 2–4% lightness of `bg` (tabiew uses `#242434` against `#2A2A3A`). The cursor row gets `row_bg`. The **cursor column gets a faint tint over the whole height**, about half of `row_bg`'s contrast. The cursor cell stays reversed and bold.
- **Unfocused grid**: keep the cursor row and cell, with the cell drawn as `row_bg` plus bold instead of reversed. Drop the column tint.
- **NULL**: `∅` in `muted`, placed where the column's values sit: right for numbers, left for text.
- **Multi-line text**: first line, then `…⏎` in `muted`.
- **Booleans**: a `muted` glyph (`✓` or `✗`), then `true` or `false`.
- **Scrollbar**: a vertical `Scrollbar` on the right inner edge (track `│`, thumb `█`, `▲▼` ends) once rows exceed the screen.
- **Bottom border title**: row position, the cursor column's full SQL type, the sort, and the visible column range.

Alternative styles, kept behind the existing `space u t` layout cycle:

**boxed**: today's look, refined: dim rules everywhere, the way DuckDB does it.

```
┌──────┬──────────────┬───────────┐
│  id  │     name     │  amount   │
│ int4 │     text     │ numeric   │
├──────┼──────────────┼───────────┤
│ 1001 │ Alice Martin │  1,234.50 │
│ 1002 │ ∅            │     12.00 │
└──────┴──────────────┴───────────┘
```

**dotted**: comfy-table's `UTF8_FULL` idea, with light `┆` column rules and a double header rule.

```
  id   ┆ name           ┆    amount
 ══════╪════════════════╪══════════
  1001 ┆ Alice Martin   ┆  1,234.50
  1002 ┆ ∅              ┆     12.00
```

**heavy-head**: Rich `MINIMAL_HEAVY_HEAD`, with no frame, a heavy header rule and light column rules.

```
  id   │ name           │    amount
 ━━━━━━┿━━━━━━━━━━━━━━━━┿━━━━━━━━━━
  1001 │ Alice Martin   │  1,234.50
  1002 │ ∅              │     12.00
```

Keep `minimal`, `compact`, `grid` and `record` as they are. `minimal` becomes nearly the same as "clean" without the gutter rule, so the two could merge.

### Ranked changes

| # | Change | What to draw | Who does it | Effort |
|---|---|---|---|---|
| 1 | **Drop vertical rules between data columns by default** | In `draw_results`, make `sep(i)` return `" "` for non-frozen columns in the new default layout, and keep `│` after the gutter. Saves 1 cell per column, roughly 10% more data on a wide result. | harlequin, Textual, tabiew, csvlens, bubbles, lipgloss, Rich `SIMPLE_HEAD` | small |
| 2 | **Crosshair: tint the cursor column** | Add `.column_highlight_style(Style::new().bg(col_tint))` next to the existing `cell_highlight_style`. `select_cell` already points at column `2 + 2*col`. Add a theme field `col_bg` (or derive it from `row_bg`). The header cell is already highlighted. | VisiData `color_current_col`, pspg `--vertical-cursor`/`cross_cursor`, ratatui table example, Textual `header-cursor` | small |
| 3 | **Keep a dim cursor when unfocused** | Today the highlight styles are set only `if focused`. Always set them; when unfocused, use `row_bg` for the row and `bold` without `reversed` for the cell. | Textual/harlequin `block-cursor-blurred-*` | small |
| 4 | **One-line header with type glyphs** | Header height 1 in the default. Draw `name` in bold accent, a space, then the glyph in muted: `#` int2/int4, `##` int8, `#.#` float/numeric, `s` text, `d` date, `ts` timestamp, `tz` timestamptz, `t` time, `t/f` bool, `{j}` json, `{}` struct/record, `[]` array, `uid` uuid, `0b` binary, `\|-\|` interval. Show the full type for the cursor column in the bottom title. Keep the 2-line header in "boxed". Right-align numeric header names. | harlequin `COLUMN_TYPE_MAPPING`, VisiData type icons, tabiew right-aligned numeric headers | small–medium (a glyph table keyed on `ValueKind` plus the type text) |
| 5 | **Real NULLs, drawn as `∅`** | Carry NULL as its own value (e.g. `Option<String>` or a sentinel kind), not the string `"NULL"`, so a text `'NULL'` is not greyed. Draw muted `∅`. Copy and export keep `NULL` or empty as today. | harlequin `∅ null`, VisiData `⌀`, nushell `❎`, DuckDB grey | medium (touches the db layer and the cell type); small if only the glyph changes |
| 6 | **Column-overflow markers in the header** | When `hidden.0 > 0`, draw `◂` muted in the first visible header cell. When `hidden.1 > 0`, draw `▸` in the last. Drop the partial "next column cut down" or keep it, but the marker is what readers look for. | VisiData `<` `>`, bubble-table overflow columns, csvlens open right edge, DuckDB `…` column | small |
| 7 | **Smarter widths than a flat 40 cap** | Cap a column at `max(20, area.width * 0.3)` instead of 40. If the visible set does not fill the screen, give leftover width to clipped columns, narrowest first (csvlens). If one column must shrink, shrink the widest first (DuckDB). Let the last visible column fill the rest (VisiData). | csvlens `MAX_COLUMN_WIDTH_FRACTION`, DuckDB `ComputeRenderWidths`, lipgloss median shrink, VisiData last column, harlequin ½ screen | medium |
| 8 | **No thousands separators on ID columns** | Skip `show_number` grouping when the header matches `(^\|_)id$` or camelCase `…Id`, case-insensitive. `1,001` for an id reads wrong. | fastdatatable `Column.is_id` | small |
| 9 | **Multi-line marker `…⏎`** | In `fit_cell`, if the value has `\n`, cut at the first line and append `…⏎`, with the marker in muted, instead of folding newlines to spaces. | harlequin/fastdatatable `MULTILINE_MARKER` | small |
| 10 | **Booleans with a glyph** | `✓ true` and `✗ false`, with the glyph in muted. The value color stays as today. | fastdatatable | small |
| 11 | **Vertical scrollbar** | `Scrollbar::new(ScrollbarOrientation::VerticalRight)` rendered on `area.inner(Margin{vertical:1, horizontal:0})`, with `ScrollbarState::new(res_rows.len()).position(res_sel)`. Only when rows exceed the screen. A horizontal one, `▀` thumb on the bottom border, when columns are hidden. | rainfrog, pspg, ratatui table example | small |
| 12 | **Honest footer** | Bottom border title: `row 3/1,204 · col 3/12 amount DECIMAL(12,2) · sorted id ↑`. When the fetch limit cut the result: `1,000 of >1,000 rows`. Move the sort out of the top title and into the sorted header cell as `▴` or `▾`. | csvlens status, harlequin `_human_row_count`, DuckDB `? rows`, csvlens/lazysql/VisiData sort glyphs | small |
| 13 | **Frozen columns styled as labels** | Paint frozen cells with `header_bg`. Change the freeze rule from `┃` to `║`, with `╫` on the header rule (and `╥`/`╨` in the boxed style). | pspg `label` key, Textual `datatable--fixed`, csvlens `║╥╨`, VisiData `disp_keycol_sep` | small |
| 14 | **Quieter zebra and colors (theme pass)** | Check each theme's `stripe_bg` is within a few percent of `bg`, so stripes guide the eye without making bands. Consider a "quiet values" setting where only NULL, negatives and structure are colored, the DuckDB approach. Today every int is blue and every decimal green. | tabiew row backgrounds, Textual `even-row 50%`, DuckDB colors | small |
| 15 | **Pretty JSON in the record view and value popup** | In `draw_record` (or a cell-view popup like harlequin's), pretty-print JSON and nested values across several lines with key and value coloring. | DuckDB `PrettyPrintValue`/`JSONHighlighter`, harlequin `CellViewModal` | medium |
| 16 | **Optional: rainbow column mode** | A toggle that colors each column's values from a 5–6 color palette instead of by type. It helps wide text tables. | csvlens `color_columns`, xan `-R`, tabiew per-column header colors | small |
| 17 | **Optional: FK and PK markers** | Underline header names of primary-key and foreign-key columns when the schema is known. | lazysql FK underline, DuckDB `primary_key_column UNDERLINE` | medium (needs schema lookup per result) |

Rows 1, 2, 3, 6, 8, 9, 10, 11 and 13 are each under about 20 lines in `draw_results` and `fit_cell`. Together they would give the "clean" look above. Rows 4, 5 and 7 are what make it feel clearly better than the current grid. Row 5 also fixes a correctness bug.

### Not recommended

- **DuckDB-style middle-row elision (`·` rows) and middle-column pruning**: they suit a one-shot printout. sqlterm scrolls, so a fixed view of the top and bottom would fight the cursor.
- **Character-wise horizontal scrolling** (rainfrog, tabiew Expanded): it splits columns at the edge. sqlterm's scroll by column, with frozen columns, is the VisiData and csvlens model and fits a cell cursor better.
- **Full tview-style grid as default** (lazysql): this is the busiest look in the survey. Keep it only as the opt-in "grid" layout.

## Sources

Repositories (default branch on 2026-11-18):

- https://github.com/tconbeer/harlequin: `src/harlequin/components/results_viewer.py`, `src/harlequin/app.tcss`, `src/harlequin_duckdb/adapter.py`
- https://github.com/tconbeer/textual-fastdatatable: `src/textual_fastdatatable/format.py`, `column.py`, `data_table.py`
- https://github.com/Maxteabag/sqlit: `sqlit/shared/ui/widgets_tables.py`
- https://github.com/jorgerojas26/lazysql: `components/results_table.go`
- https://github.com/achristmascarl/rainfrog: `src/components/data.rs`, `src/components/scroll_table.rs`
- https://github.com/TaKO8Ki/gobang: `src/components/table.rs`
- https://github.com/saulpw/visidata (branch `develop`): `visidata/interface.py`, `sheets.py`, `column.py`, `_types.py`, `type_date.py`, `type_currency.py`, `type_floatsi.py`
- https://github.com/YS-L/csvlens: `src/ui.rs`, `src/theme.rs`, `src/wrap.rs`
- https://github.com/shshemi/tabiew: `src/tui/table.rs`, `src/tui/themes/styler.rs`, `src/tui/themes/catppuccin_mocha.rs`, `src/tui/misc/any_value_formatter.rs`
- https://github.com/medialab/xan: `src/cmd/view.rs`, `src/utils.rs`
- https://github.com/okbob/pspg: `README.md`
- https://github.com/nushell/nushell: `crates/nu-config/default_files/doc_config.nu`, `crates/nu-table/src/table_theme.rs`
- https://github.com/duckdb/duckdb: `src/common/box_renderer.cpp`, `src/include/duckdb/common/box_renderer.hpp`, `tools/shell/shell_renderer.cpp`, `tools/shell/shell_highlight.cpp`
- https://github.com/dbcli/cli_helpers: `cli_helpers/tabular_output/tabulate_adapter.py`, `preprocessors.py`, `output_formatter.py`
- https://github.com/xo/tblfmt (usql's formatter): `opts.go`
- https://github.com/Textualize/textual: `src/textual/widgets/_data_table.py`
- https://github.com/Textualize/rich: `rich/box.py`, `rich/table.py`
- https://github.com/charmbracelet/bubbles: `table/table.go`
- https://github.com/evertras/bubble-table: `README.md`, `table/border.go`, `table/overflow.go`
- https://github.com/charmbracelet/lipgloss: `table/resizing.go`, `table/testdata/*.golden`
- https://github.com/ratatui/ratatui: `ratatui-widgets/src/table.rs`, `examples/apps/table/src/main.rs`; local `ratatui-0.29.0/src/widgets/table/table.rs`
- https://github.com/zhiburt/tabled: `tabled/src/settings/style/builder.rs`
- https://github.com/Nukesor/comfy-table: `src/style/presets.rs`
- https://github.com/maticzav/ink-table: `README.md`
- https://github.com/alexhallam/tv: `README.md`
