# DataGrip SQL live templates, postfix completion, surround

Researched 2026-11-18. Primary sources only:

- **[XML]**: the template file DataGrip ships, `liveTemplates/sqlLiveTemplates.xml`, inside `DataGrip.app/Contents/plugins/DatabaseTools/lib/modules/intellij.database.sql.impl.jar` (DataGrip 2026.3, build 263.7307.216, installed locally). The SQL plugin is closed source. A search of the JetBrains GitHub org found no public copy of this file, so the shipped jar is the source of record.
- **[Bundle]**: `messages/SqlBundle.properties` in `intellij.database.sql.jar`, same install. It holds the template descriptions.
- **[Postfix jar]**: `postfixTemplates/*/{before,after}.sql.template` and `description.html` in the same `sql.impl.jar`, plus the string constants in the `com.intellij.sql.postfixTemplates.*` and `com.intellij.sql.editor.surroundWith.*` classes. I read those constants as raw strings; I did not decompile the classes.
- JetBrains help pages, cited inline.

## Summary

- DataGrip 2026.3 ships **15 SQL live templates**: `sel selw selc lim top first toprow ins upd del tab view col joinab`. Four of them (`lim`, `top`, `first`, `toprow`) do the same "first N rows" job in different dialects.
- Variables get their values from `dbObjectName()` (a table or view name), `dbColumns()` (a column list), `dbComplete()`, `showParameterInfo()`, or a constant default. Every variable has `alwaysStopAt="true"`.
- Tab expands a template by default; Enter or Space can be chosen instead. Tab and Shift+Tab move between variables. `$END$` marks where the caret ends up. Ctrl+J lists the templates that apply at the caret.
- There are **5 built-in SQL postfix templates**: `.from`, `.cfrom`, `.afrom`, `.cast`, `.join`. Users can add their own with `$EXPR$` and pick the dialects they apply to.
- The XML has **no surround live templates** (no `$SELECTION$`). Surround With instead uses code surrounders: function `fun(expr)`, quote (the dialect's identifier quotes), and `select * from (...) alias`. A parenthesis surrounder class also exists.

## Live templates table

All rows come from [XML]. Descriptions come from [Bundle] (`live.templates.<name>.description`). Every template has `toReformat="true"` except `joinab`, which has `toReformat="false"`. All variables have `alwaysStopAt="true"`. `""` means no expression or no default value. The help page's own short list (`tab col ins sel selc selw upd`) agrees with the XML: https://www.jetbrains.com/help/datagrip/live-templates.html

| Abbr | Expansion (`value`, exact) | Variables: name = expression / default | Context (dialects) | Description |
|---|---|---|---|---|
| `sel` | `select * from $table$$END$;` | table = `dbObjectName()` / "" | SQL_QUERY (all dialects) | select all rows from a table |
| `selw` | `select * from $table$ $alias$ where $alias$.$END$;` | table = `dbComplete()` / ""; alias = `dbComplete()` / `"alias"` | SQL_QUERY | select specific rows from a table |
| `selc` | `select count(*) from $table$ $alias$ where $alias$.$END$;` | table = `dbComplete()` / ""; alias = `dbComplete()` / `"alias"` | SQL_QUERY | select the number of specific rows in a table |
| `lim` | `select * from $table$ limit $size$$END$;` | table = `dbObjectName()` / ""; size = "" / `100` | SQL_QUERY, **except** DB2, Derby, MSSQL, Azure, Synapse, Oracle | select first N rows from a table |
| `top` | `select top $size$ * from $table$$END$;` | table = `dbObjectName()` / ""; size = "" / `100` | **only** MSSQL, Azure, Synapse | select first N rows from a table |
| `first` | `select * from $table$ fetch first $size$ rows only$END$;` | table = `dbObjectName()` / ""; size = "" / `100` | **only** DB2, Derby | select first N rows from a table |
| `toprow` | `select * from $table$ where rownum <= $size$$END$;` | table = `dbObjectName()` / ""; size = "" / `100` | **only** Oracle | select first N rows from a table |
| `ins` | `insert into $table$ ($columns$) values ($info$$END$);` | table = `dbObjectName()` / ""; columns = `dbColumns()` / ""; info = `showParameterInfo()` / "" | SQL_STATEMENT, except Mongo | insert rows into a table |
| `upd` | `update $table_name$ set $col$ = $value$ where $END$;` | table_name = `dbObjectName` (written without parentheses in the XML) / ""; col = `dbComplete()` / ""; value = "" / "" | SQL_STATEMENT, except ClickHouse | update values in a table |
| `del` | `delete from $table$ where $END$;` | table = `dbObjectName()` / "" | SQL_STATEMENT, except ClickHouse, Mongo | delete rows from a table |
| `tab` | `create table $table$ (\n  $col$ $type$ $null$$END$\n);` | table = "" / `"new_table"`; col = "" / `"col"`; type = "" / `"int"`; null = "" / `"not null"` | SQL_STATEMENT | new table definition |
| `view` | `create view $view$ as select * from $table$ $END$;` | view = "" / `"new_view"`; table = `dbObjectName()` / "" | SQL_STATEMENT, except Cassandra, Couchbase, Mongo | new view definition |
| `col` | `$col$ $type$ $null$$END$` | col = "" / `"col"`; type = "" / `"int"`; null = "" / `"not null"` | SQL_CODE (any SQL code position) | new column definition |
| `joinab` (id `sql_join`) | `select * from $src1$ a join $src2$ b on $condition$$END$;` | src1 = "" / ""; src2 = "" / ""; condition = `dbComplete()` / "" | SQL_QUERY | join two tables |

`\n` in `tab` is `&#10;` in the XML, a real newline. The body is indented two spaces.

### What the variable expressions do

- `dbObjectName()`: "Returns the name of a table or a view." Documented as used by context live templates. https://www.jetbrains.com/help/datagrip/template-variables.html
- `dbColumns()`: "Returns a list of columns for a table or a view." https://www.jetbrains.com/help/datagrip/template-variables.html
- `dbComplete()`: the template-variables page does not document it, so its behavior is **unconfirmed**. The jar has a class `com.intellij.database.liveTemplates.macros.DbInjectionAwareCompleteMacro` [XML jar listing]. My inference, not verified: it runs normal code completion (table, alias, or column names) at the variable.
- `showParameterInfo()`: in `ins` it fills `$info$` inside `values (...)`. The DataGrip pages I fetched do not describe it, so this is **unconfirmed**. Going by the name, it probably opens the parameter-info popup, which shows the column for each value position.
- Default value: used when the expression fails to evaluate, and written in double quotes. https://www.jetbrains.com/help/datagrip/template-variables.html
- Skip option: "skip the variable when prompting the user for input if the expression evaluated successfully". None of the bundled templates use it; every variable is `alwaysStopAt="true"` [XML]. https://www.jetbrains.com/help/datagrip/template-variables.html

## Triggering and navigation

| Fact | Source |
|---|---|
| Type the abbreviation and press **Tab** to expand it. | https://www.jetbrains.com/help/datagrip/live-templates.html |
| The expansion key can be set to Tab, Enter, Space, or Custom (a keymap binding). | https://www.jetbrains.com/help/datagrip/live-templates.html |
| **Tab** moves to the next variable and **Shift+Tab** to the previous one. | https://www.jetbrains.com/help/datagrip/live-templates.html |
| **Ctrl+J** lists the templates that apply in the current context. The postfix page says Ctrl+J also lists postfix templates. | https://www.jetbrains.com/help/datagrip/live-templates.html, https://www.jetbrains.com/help/datagrip/postfix-code-completion.html |
| `$END$` "indicates the position of the caret when the code snippet is complete". Once the caret reaches `$END$`, Tab no longer moves to another variable. | https://www.jetbrains.com/help/datagrip/template-variables.html |
| `$SELECTION$` "is used in surround templates and denotes the code fragment to be wrapped". | https://www.jetbrains.com/help/datagrip/template-variables.html |
| A variable used twice (`$alias$` in `selw` and `selc`) gets one input, and the value is mirrored to every occurrence. | Standard IntelliJ template behavior. **Unconfirmed** on DataGrip pages. |
| Enter accepts the current variable and moves on; Esc ends template editing. | **Unconfirmed**: not stated on the DataGrip pages I fetched. |
| Templates are limited by context. You can restrict one to a single dialect, for example limit `upd` to Amazon Redshift. | https://www.jetbrains.com/help/datagrip/live-templates.html |
| "Reformat according to style" reformats the expanded text. The shipped templates are lowercase, so keyword case after expansion depends on the code style settings. | https://www.jetbrains.com/help/datagrip/live-templates.html, [XML] `toReformat` |

## Postfix completion

General behavior: enable it under Settings → Editor → General → Postfix Completion. It expands with Tab (the default), Enter, or Space. For the built-in templates, you can only change the key. https://www.jetbrains.com/help/datagrip/settings-postfix-completion.html, https://www.jetbrains.com/help/datagrip/postfix-code-completion.html

| Key | Template string (from the class constants, [Postfix jar]) | Before → after (jar example) | Description ([Postfix jar] `description.html`) |
|---|---|---|---|
| `.from` | `select $complete0$$END$ from $expr$` | `select authors.from` → `select \| from authors` (caret at the select list) | "Completes the SELECT statement with the FROM part." Use it after the table that should go in FROM. |
| `.cfrom` | `select $complete0$$END$ from $expr$`, with the select list filled with all columns | `select authors.cfrom` → `select name, publications from authors` | All columns of the table, without aliases. |
| `.afrom` | same, with every column aliased | `select authors.afrom` → `select name as n, publications as p from authors` | All columns, each with an alias. The docs' example uses the actor table: `actor_id AS ai, first_name AS fn, ...` |
| `.cast` | `cast($expr$ as $complete0$)` | `'{"id": "0xffbace"}'.cast` → `cast('{"id": "0xffbace"}' as \|)` | Wraps the expression before the dot in `cast(... as ...)`. It applies to the topmost expression (`TOPMOST_EXPRESSION_SELECTOR` constant). |
| `.join` | `select * from $expr$ join$kword$ $complete0$$END$` | `select purchases.join` → `select * from purchases join purchase_details pd on purchases.id = pd.purchase_id` | Adds FROM, and also a JOIN clause "if only a single option for JOIN exists". The class references `isClickHouse` and `isCassandra`, so those dialects get special handling; the exact behavior is **unconfirmed**. |

Doc table with the same five keys: https://www.jetbrains.com/help/datagrip/postfix-code-completion.html

Custom postfix templates: Add → SQL, enter a Key, pick dialects, then write the target expression with `$EXPR$`, for example `* FROM $EXPR$;`. https://www.jetbrains.com/help/datagrip/postfix-code-completion.html. The provider saves the dialect list in a `sql-dialects` attribute [Postfix jar, `SqlPostfixTemplateProvider` constants].

There is **no** `.sel` postfix. Use `.from`, `.cfrom`, or `.afrom`.

## Surround

- **Live templates**: none of the bundled SQL live templates uses `$SELECTION$` [XML], so DataGrip ships no SQL surround live templates. A JetBrains support thread reports DataGrip saying "No surround templates defined in this context" for Ctrl+Alt+J. That thread is community content and secondary: https://intellij-support.jetbrains.com/hc/en-us/community/posts/8697009939986/comments/8725205267730
- **Surround With (Ctrl+Alt+T)** opens on a selection. https://www.jetbrains.com/help/datagrip/2025.3/work-with-sql-code.html. The SQL surrounders come from `com.intellij.sql.editor.surroundWith` [Postfix jar class constants]:
  - `SqlFunctionSurrounder`: description `fun(expr)`. It wraps the selection in a function call.
  - `SqlQuoteSurrounder`: "Quote". It wraps an identifier in the dialect's opening and closing quotes, taken from `NamingService.getOpeningQuote/getClosingQuote`.
  - `SqlSelectSurrounder`: "select * from ...". It produces `select * from (<expr>) <alias>`, with the alias from `SqlNamesGenerator.suggestAliasName`. It applies to result-set expressions.
  - `SqlParenthesisSurrounder`: the class exists (CodeInsight `surround.with.parenthesis.template`), but I did not see it in `SqlSurroundDescriptor.SURROUNDERS`. Whether it is registered is **unconfirmed**.
  - An MSSQL intention, "Surround with SET IDENTITY_INSERT", exists in [Bundle] (`intention.family.name.surround.with.set.identity.insert`). It is an intention, not a template.

## Per-dialect differences

From the context options in [XML]:
- "First N rows" has one template per dialect group:
  - `lim`: generic `LIMIT`; off in DB2, Derby, MSSQL, Azure, Synapse, Oracle.
  - `top`: MSSQL, Azure, Synapse.
  - `first`: DB2, Derby (`FETCH FIRST n ROWS ONLY`).
  - `toprow`: Oracle (`ROWNUM <=`).
- `ins` is off for Mongo. `upd` is off for ClickHouse. `del` is off for ClickHouse and Mongo. `view` is off for Cassandra, Couchbase, Mongo.
- Postfix `.join` has dialect checks for ClickHouse and Cassandra; the behavior is unconfirmed. `.cfrom` and `.afrom` read columns through the dialect, and `.afrom` and the quote surrounder use the dialect's naming service for quoting.
- Context names: `SQL_QUERY` covers query positions, `SQL_STATEMENT` covers statement positions, `SQL_CODE` covers any SQL code. Each has a dialect suffix such as `_MSSQL` (classes `SqlAllDialects{Query,Statement,Code}ContextType`, `SqlDialectContextType` in the jar). The exact boundary between query and statement positions is **unconfirmed**.

## Sources

- Bundled files, DataGrip 2026.3 (build 263.7307.216), at `~/Applications/DataGrip.app/Contents/plugins/DatabaseTools/lib/modules/`:
  - `intellij.database.sql.impl.jar!/liveTemplates/sqlLiveTemplates.xml`
  - `intellij.database.sql.impl.jar!/postfixTemplates/*`
  - `intellij.database.sql.impl.jar!/com/intellij/sql/{postfixTemplates,editor/surroundWith}/*.class` (string constants only)
  - `intellij.database.sql.jar!/messages/SqlBundle.properties`
- https://www.jetbrains.com/help/datagrip/live-templates.html
- https://www.jetbrains.com/help/datagrip/template-variables.html
- https://www.jetbrains.com/help/datagrip/postfix-code-completion.html
- https://www.jetbrains.com/help/datagrip/settings-postfix-completion.html
- https://www.jetbrains.com/help/datagrip/2025.3/work-with-sql-code.html (Ctrl+Alt+T Surround With)
