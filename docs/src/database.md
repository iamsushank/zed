---
title: Database - One IDE
description: Browse PostgreSQL, MySQL, MariaDB and SQLite databases, run SQL, and edit table data.
---

# Database

The Database tool window shows the schemas, tables and other objects of your databases. From there you open SQL consoles and tables. PostgreSQL, MySQL, MariaDB and SQLite are supported.

The tool is tested with PostgreSQL 17, MySQL 8.4 and SQLite. MariaDB support is experimental: it has not been tested with a real server yet. Do not use it to change important data.

One IDE connects only when you open a data source, test it, or run something. Opening a project or an empty console connects to nothing.

## Add a data source {#add}

1. Open the Database tool window and click **New Data Source**.
2. Choose the kind of database. For SQLite, choose the file. For the others, enter the host, the user and the database, or paste a URL such as `postgres://ada@localhost:5432/app`.
3. Click **Test Connection** to try the settings without saving them.
4. Click **Save**.

A data source is stored for all your projects, or in `.zed/data-sources.json` of the project, where everyone who gets the project sees it.

**Read-only** refuses everything that changes data. PostgreSQL, MySQL and SQLite enforce it in the session too. For full protection, use a database user that may only read.

### Passwords {#passwords}

Passwords are saved in the system keychain, never in settings or project files. A password in a pasted URL is moved there. Clear **Save the password in the keychain** to keep it in memory only, until the window closes.

### Encryption {#tls}

New data sources encrypt the connection and check the certificate and the host name of the server. If your server has no certificate that your computer trusts, enter its CA file, or choose a weaker mode under **TLS**. The dialog says what each weaker mode gives up. One IDE never falls back to one by itself.

## Browse {#browse}

Expand a data source to see its schemas, and a schema to see its tables, views and routines. A table shows its columns, keys, indexes and triggers. Each level is read when you open it. Use **Refresh** after a change that was made elsewhere.

The context menu of an object can show its DDL, rename it, or drop it. Tables can also be truncated.

## Run SQL {#console}

Choose **Open Console** on a data source. The text of the console is kept until the next time, unless it contains a password.

- Press `cmd-enter` (`ctrl-enter` on Linux and Windows) to run the statement at the caret.
- Select several statements to run them in order. The first error ends the run.
- **Stop** cancels the running statement.
- **History** shows the last 500 statements. Statements with a password are not kept.

Each statement with rows gets its own result, up to 20 of them. A result shows up to 10,000 rows or 32 MB, and all results of a console together up to 128 MB. A message says when a result was cut. When a procedure gives several results, only the first is shown. Completion offers the tables and columns that the tool window has read.

With **Transaction: Auto**, each statement is committed at once. With **Transaction: Manual**, your changes wait for **Commit** or **Roll Back**.

One IDE asks before it runs a `DELETE` or `UPDATE` without a condition, a `DROP` or a `TRUNCATE`.

## View and edit tables {#tables}

Double-click a table or view to see its rows, 500 at a time. Click a column heading to sort. Enter a condition such as `id > 10` above the rows to filter them.

Double-click a cell to change it. Changed, new and deleted rows are marked, and nothing is sent yet:

- **Preview SQL** shows the statements.
- **Submit** sends all changes in one transaction. If one of them fails, none is made.
- **Revert** forgets them.

Rows of a table without a primary key cannot be changed or deleted, only added. Views cannot be edited.

## Copy and export {#export}

Copy the selected cells with `cmd-c` (`ctrl-c` on Linux and Windows), or choose CSV, JSON or SQL inserts in the context menu.

The export button writes a file. For a table it contains all rows that match the condition, up to 1,000,000 rows or 256 MB. For a result of a console it contains the rows that are shown.

## Connections {#connections}

Each console, each open table and the tree use their own connection. It is closed after five minutes without use, with its tab, and with the window. A connection with an open transaction stays open until you end the transaction or close the console.

**Disconnect** closes all connections of a data source at once. It asks first when a console has an open transaction, which would be rolled back.

One IDE does not connect from projects that you do not trust, from remote projects, or from projects that others share with you.

## Not supported {#limits}

- Other databases, and SSH tunnels.
- Diagrams, dump and restore, and comparing schemas.
- Editing the result of a console.
- Highlighting of SQL, unless an extension brings the language.
