# SQLQuay for Winc

English · [简体中文](README.zh-CN.md)

Checking the type of a join key? Hover over a table name in Winc to see columns, types and comments. Click **Preview data** at the end of the line to inspect sample rows without running the whole SQL statement.

- **Inspect a table.** Hover reads metadata only. You can also select a table name and open **SQLQuay · Structure** from the toolbar.
- **Preview rows.** Choose the table if a line references several. After a scan check, the result pane shows up to 100 rows and eight columns.
- **Switch connections.** Pick a saved database from the dropdown. Each connection keeps its own SQL draft in the current tab.

These features support Alibaba Cloud SelectDB, MySQL, MariaDB and PostgreSQL. SQLite keeps file browsing and read-only queries.

## Connect

Open **SQLQuay · Connect** from the command palette or the SQL toolbar. Choose SelectDB (9030), MySQL / MariaDB (3306) or PostgreSQL (5432), enter the host, port, database and username or use a connection URL, then use the separate password field. Choose **Save and remember password**, then **Connect**. A successful connection updates the recent list. Switch profiles from the dropdown. **Forget selected connection** removes that profile and its stored password.

The MySQL text protocol is used for Alibaba Cloud SelectDB FE endpoints. Other MySQL and MariaDB hosts retain the standard driver. Use a read-only account. In URL mode, set `sslmode=verify-full` to require TLS with certificate and hostname verification. The default `prefer` mode does not validate certificates and permits plaintext if the server does not support TLS.

Profiles distinguish engine, host, port, user, database and TLS. PostgreSQL session options are for one-off connections only. Existing SelectDB credentials work without migration. Reopening restores the last successful saved connection if its password is remembered. For PostgreSQL use `sales.orders` or `sales."Orders"`. Hover and inline preview resolve unqualified tables on the server search path. The Structure page also uses the active search path. PostgreSQL samples exclude tables with row-level security, parent tables and tables without statistics.

## SQL hover

Enable LSP in Winc and add the following SQL command to the user configuration, preserving any other language entries. Replace the path with the actual executable. On Windows use `sqlquay-winc.exe`.

```json
{
  "lsp": {
    "enabled": true,
    "commands": {
      "sql": {
        "command": "/absolute/path/to/poco1010.sqlquay/.winc-bin/sqlquay-winc",
        "args": ["--sql-hover"]
      }
    }
  }
}
```

Hover over a table name in a local SQL file to see its columns, types and comments. Metadata stays in memory for two minutes. Only the caret line shows **Preview data**. Hovering over a table moves the action to that line for about three seconds. It disappears when neither line references a table. Click the action to load a sample. Choose a table first if a line contains several. Alternatively, place the cursor on a table and choose **SQLQuay · Structure → Data**.

After a timeout or disconnect, previews pause without retrying. Manually connect to a saved profile to resume. Reopening a tab does not clear the pause. On Linux, an abstract Unix socket serializes previews across users in the same network namespace without leaving a lock file.

## Data and permissions

- The local executable processes SQL documents and selections, opens SQLite files and manages result tabs. It does not discover connections from workspace environment files. Command access arranges result panes. Remote SQLite files up to 256 MiB may be copied to this machine by Winc.
- Connections go directly to the selected database. Running a manual query sends the chosen SQL. Hover sends metadata requests for the identified table, not the document or a data query. Only an explicit preview action requests samples.
- Both SQL preview actions require a saved connection with a remembered password. They use explicit columns on a single physical table and check the projection without LIMIT using EXPLAIN. Previews reject missing estimates and multiple scans. The scan limit is 10 million rows for SelectDB internal OLAP tables and 100,000 for MySQL / MariaDB InnoDB and ordinary PostgreSQL tables. Samples use at most eight filtered columns and 100 rows, with a five-second server timeout, a shared lock and no automatic retry.
- Column-name filtering cannot detect all sensitive information. Ordinary browsing and manual queries are separate from the preview limits. Manual queries accept a single read-only statement; some SQL dialect extensions may be rejected. Stopping client reads does not guarantee server-side cancellation.
- Non-secret profiles are stored under `poco1010.sqlquay/connections.json` in the Winc user directory. Passwords use a separate OS credential service. The plugin and hover server cache authorized credentials separately in memory for the lifetime of each process, so each may prompt once per connection. Updating or forgetting a password invalidates the previous cache. After a denial, use Connect explicitly or save the password again rather than retrying on every hover. Results stay in memory. Temporary `.sqlquay-result` markers are empty. Window bindings and query locks contain no result data.

Independent community plugin based on [Winc Database](https://github.com/DEEIX-AI/winc-plugins/tree/native-v1.0.0/plugins/database). [MIT license](LICENSE).
