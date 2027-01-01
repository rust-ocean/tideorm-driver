# Changelog

All notable changes to the TideORM database drivers are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/), and the crates
adhere to [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Each crate
(`tideorm-driver`, `tideorm-driver-core`, `-postgres`, `-mysql` and `-sqlite`) carries its own
version, so a heading names the crates that release published.

## 2027-01-01: tideorm-driver 0.5.0, core 0.5.0, postgres 0.5.0, mysql 0.5.0, sqlite 0.5.0

### Changed

- All crates: dates and times are `jiff` types instead of `chrono` ones, and `types::jiff` replaces
  `types::chrono`. `DateTime<Utc>` becomes `Timestamp`, `NaiveDateTime` `civil::DateTime`,
  `NaiveDate` `civil::Date`, `NaiveTime` `civil::Time`, and `TimeDelta` `SignedDuration`.
  `DateTime<Local>` and `DateTime<FixedOffset>` have no replacement: no database here keeps the
  offset. What is written to the database is unchanged, SQLite's text included.
- All crates: a moment after 9999-12-30 22:00 UTC does not fit a `Timestamp`, and a date after the
  year 9999 fits no type. Reading one is an error that says so.
- tideorm-driver-sqlite: text holding a leap second (`23:59:60`) reads as `23:59:59`, and a fraction
  of more than nine digits is refused instead of cut.

### Fixed

- tideorm-driver-sqlite: timestamp text ending in a lowercase `z` or a space is read in every form.
- tideorm-driver-mysql: a negative `TIME` with a fraction read as a duration counted the fraction
  the wrong way: `-00:00:01.5` was half a second before zero.

## 2026-12-30: tideorm-driver 0.4.0, core 0.4.0, postgres 0.4.0, mysql 0.4.0, sqlite 0.4.0

### Added

- tideorm-driver-core: PostgreSQL and MySQL connections turn on TCP keepalive and `TCP_NODELAY`,
  so a server that vanished behind a silent network is noticed.

### Changed

- tideorm-driver-sqlite: a `DateTime<Tz>` is written and compared as its UTC time. SQLite compares
  timestamps as text, so one written with another offset sorted and matched wrongly. Rows already
  stored with another offset keep their text and still read back as the same moment.
- tideorm-driver-postgres, tideorm-driver-mysql: a `PGSSLMODE` or `PGPORT` that cannot be read, and
  an unknown `ssl*`/`tls*` parameter in a MySQL URL, fail the connection instead of being ignored.
  MySQL URL parameters are accepted with `_` or `-`, and any other unknown one is logged.

### Fixed

- tideorm-driver-core, tideorm-driver-postgres: a nested `begin` that fails or is cancelled no
  longer rolls back the transaction around it.
- tideorm-driver-core: closing a pool no longer races a connection being returned or opened, and
  the ping at checkout is held to the acquire timeout.
- tideorm-driver-postgres: `COPY .. FROM STDIN` run as a plain statement is an error instead of a
  hang, and `PgCopyIn::read_from` can be called more than once.
- tideorm-driver-postgres: a connection recovers after `DEALLOCATE ALL`, and after a type it had
  cached was dropped and created again.
- tideorm-driver-postgres: an advisory lock dropped inside a failed transaction is released once
  that transaction is rolled back.
- tideorm-driver-postgres: a `PgListener` whose `recv` is cancelled while it reconnects keeps its
  subscriptions.
- tideorm-driver-postgres: an `lquery` with alternatives is sent with `|`, longer and hyphenated
  `ltree` labels are accepted, ranges written as quoted text decode, and an empty range is an error
  instead of an unbounded one.
- tideorm-driver-postgres: `sslmode` is ignored on a Unix socket, closing a TLS connection no longer
  waits for the server, a malformed `.pgpass` line is no longer written to the log, an extra
  argument after a `Json` one no longer panics, and a two-dimensional text array is refused.
- tideorm-driver-postgres, tideorm-driver-sqlite: a `RESTRICT` violation (PostgreSQL 18, SQLite) is
  a foreign-key violation.
- tideorm-driver-mysql: the password is not sent in clear text because the server's greeting asks
  for it; that takes the cleartext plugin being enabled, as it already did later in the handshake.
- tideorm-driver-mysql: MariaDB's error 1020 (record changed since last read) is a serialization
  failure, so it can be retried, and ends the transaction the server rolled back with it: the
  statements after it committed one by one.
- tideorm-driver-mysql: dropping a stream after its last result no longer hangs the connection.
- tideorm-driver-sqlite: a single-row `INSERT .. RETURNING` whose commit fails returns that error;
  it reported the row as written.
- tideorm-driver-sqlite: SQL containing a NUL is an error, where it hung or dropped the text after
  it; `rows_affected` is 0 for a statement that writes nothing; a `?` after `?NNN` is numbered as
  SQLite numbers it; and a very long busy timeout no longer overflows.
- tideorm-driver-sqlite: a row can be decoded from two threads at once.

## 2026-12-25: tideorm-driver 0.3.0, core 0.3.0, postgres 0.3.0, mysql 0.3.0, sqlite 0.3.0

Every driver crate moves to 0.3.0: the core drops its async-std runtime, and the backends and
tideorm-driver require the new core.

### Removed

- The async-std runtime: `tideorm-driver`'s `runtime-async-std` feature and the core's
  `_rt-async-std` and `_rt-async-io` are gone, with their `async-std`, `async-io`,
  `futures-intrusive` (in the core) and `cfg-if` dependencies. Tokio (`runtime-tokio`) is the one
  runtime.

### Changed

- tideorm-driver-postgres: `PgSeverity` parses with `str::parse` (`FromStr`) instead of
  `TryFrom<&str>`, as clippy 1.101 asks.

### Fixed

- With `accept_invalid_hostnames`, the certificate verifier takes the driver's own *ring* provider,
  as the rest of its TLS setup does, instead of the process-wide default one, and the build has no
  rustls 0.23.48+ deprecation warnings.
- A PostgreSQL or MySQL URL with an IPv6 host (`postgres://user@[::1]:5432/db`) connects: the
  host keeps no brackets, which the system resolver on Linux and a TLS server name refused.

## 2026-11-26: tideorm-driver 0.2.1, core 0.2.2, postgres 0.2.2, mysql 0.2.1, sqlite 0.2.2

tideorm-driver, tideorm-driver-core, tideorm-driver-postgres, tideorm-driver-mysql and
tideorm-driver-sqlite; the MySQL and PostgreSQL drivers require the new core (`url_login`), and
tideorm-driver requires all four, so updating it brings in their fixes.

### Added

- tideorm-driver-core: `connection::url_login`, the percent-decoded user name, password and
  database of a server URL, which the MySQL and PostgreSQL drivers read through.

### Fixed

- tideorm-driver-postgres: a prepare dropped while it resolves types the connection has not
  cached yet no longer leaves its named statement open on the server; the next execution closes
  it, as it closes one dropped before the server answered its `Parse`.
- tideorm-driver-postgres: the `citext`, `cube`, `lquery` and `ltree` arrays are declared with
  `PgTypeInfo::array_of`, as `hstore`'s is.
- tideorm-driver-sqlite: a cached statement SQLite re-prepares after a schema change is described
  again whenever SQLite reports the re-prepare, so a renamed column of a `SELECT *` is read by its
  new name; only a change in the number of columns was noticed before. A column with no declared
  type (an expression) is described as `NULL` whenever it is described, where a description made
  after a row was read took that row's value type.

### Changed

- tideorm-driver-postgres: the connection keeps no `BackendKeyData` (the key a cancel request
  names), since the driver sends none.
- tideorm-driver-sqlite: an executing statement checks for a re-prepare only after its first step,
  the only one in which SQLite re-prepares it.
- tideorm-driver-postgres: an execution takes the lock on the queue of dropped prepares only when
  something is queued.

## [0.2.1] - 2026-11-19

tideorm-driver-core, tideorm-driver-postgres and tideorm-driver-sqlite.

### Changed

- tideorm-driver-core: `hashbrown` 0.17 and `hashlink` 0.12. The re-exported `HashMap` is
  `hashbrown` 0.17's.
- tideorm-driver-postgres: `atoi` 3 and `base64` 0.23.
- tideorm-driver-sqlite: accepts `libsqlite3-sys` up to 0.40, so a fresh build bundles
  SQLite 3.54.1 (0.37 bundled 3.51.3).

## [0.2.0] - 2026-11-18

All five crates.

### Breaking

- A column read by a name two result columns share is an error ("more than one result column is
  named `id`; give each an alias or read them by position") instead of the last of them. Reads by
  position are unchanged (core: `column_by_name`, `insert_column_name`).
- TLS trusts only a configured CA (`sslrootcert`, `ssl_ca`), not one more beside the public
  roots. `verify-ca` without one refuses to connect, as libpq does, and PostgreSQL's `require`
  with `sslrootcert` checks the chain. A refused handshake is `Error::Tls`, not an I/O error.
- Decimal text and PostgreSQL `NUMERIC` values a `Decimal` cannot hold exactly are errors, not
  rounded (core: `types::decimal_from_text`). An `f32` read past its range is an error, not
  infinity. A date past 9999 sent to MySQL or MariaDB is an error (MariaDB stored the zero date).
- SQLite connections turn off double-quoted string literals.
- PostgreSQL `08P01` is no longer `ConnectionClosed`; `57P05`, `25P03`, `25P04` and MySQL `4031`
  are.

### Fixed

- SCRAM leaves the user name to the startup message, so a role whose name has a `,` logs in, and
  it sends a password SASLprep refuses unprepared, as libpq does.
- MySQL and MariaDB accounts with an empty password log in.
- A PostgreSQL statement whose cached plan went stale (`0A000`) is dropped from the cache, so the
  next run prepares it again.
- An error in the reply of a dropped statement no longer fails the next statement (PostgreSQL,
  MySQL).
- Malformed fixed-width PostgreSQL values and short `DataRow`s are decode errors, not panics.
- PostgreSQL text timestamps with BC or five-digit years or with offsets in seconds, `TIMETZ`
  offsets in seconds, and SQLite Julian-day reals decode.
- SQLite `:memory:` and `file::memory:` with a shared cache are one database for the whole pool.
- Reading a MySQL packet allocates nothing, and `rust_decimal`'s `maths` feature is no longer
  enabled.

## 2026-11-16: core 0.1.4, postgres 0.1.5, mysql 0.1.7, sqlite 0.1.3

### Changed

- A connection with nothing pending and no transaction open goes back to the pool as it drops, so
  a checkout right after finds it idle. The backends implement core's `Connection::is_flushed`
  and require core 0.1.4.
- Reads land in the buffer's spare capacity: only the unread part of a message moves, once.
- MySQL reuses a prepared statement's column definitions while a result's match them, and no
  longer reserves memory for a column count before the definitions arrive.
- `futures-intrusive` is needed only with async-std.

### Fixed

- TiDB's write conflict (9007) is a serialization failure, so it is retryable.
- PostgreSQL drops a notification no listener takes instead of handing it to a statement.
- The SQLite worker numbers each command, so whether a connection is idle stays exact when a send
  is cancelled.

## 2026-11-15: tideorm-driver 0.1.1, postgres 0.1.4, mysql 0.1.5 and 0.1.6

### Added

- `PgConnection::server()` and `MySqlConnection::server()` (`PgServer`, `MySqlServer`) say which
  server answered, read as the connection opens: PostgreSQL, CockroachDB or YugabyteDB; MySQL,
  MariaDB, TiDB or Vitess.
- CockroachDB connections set `serial_normalization = sql_sequence`,
  `autocommit_before_ddl = off` and `create_table_with_schema_locked = off`.

### Fixed

- mysql 0.1.5: a `NaiveDateTime` reads a `TIMESTAMP` column, as `DateTime<Utc>` does.
- Vitess: unsigned integers past their signed range are bound as signed values (Vitess read a
  `u8` 255 as -1), its syntax errors are classified as such, and sessions leave out
  `PIPES_AS_CONCAT` (a Vitess reporting a plain MySQL version is recognized when it refuses it).
- tideorm-driver 0.1.1 requires these backend versions, so a lock cannot keep older ones.

## 2026-11-13: postgres 0.1.3, mysql 0.1.4

### Fixed

- MySQL: every connection's session setup raises `group_concat_max_len` to its maximum, so
  MariaDB's `JSON_ARRAYAGG` no longer fails or truncates past 1 MiB.
- PostgreSQL: one SQL text run with an `INT4` and then an `INT8` argument reused the statement
  parsed for the first type and failed with `22P03`. Such a run now parses an unnamed statement of
  its own and leaves the cache as it is.

## 2026-11-12: core 0.1.3, postgres 0.1.2, mysql 0.1.3, sqlite 0.1.2

### Changed

- PostgreSQL runs a statement's first execution in one round trip (parse, describe, bind and
  execute go out together), closes a statement evicted from the full cache in that same flight,
  and closes a cancelled prepare's statement with the next one.
- SQLite sends a large result's rows to the caller in batches of up to 64, and returns a finished
  connection to the pool without a round trip to its worker.
- The pool hands out the connection released last, keeps idle times across maintenance, and
  drops the `crossbeam-queue` dependency.
- MySQL and MariaDB take `NO_BACKSLASH_ESCAPES` out of the session's SQL mode, and refuse a
  character set, collation or time zone that is not a plain name.

### Fixed

- A dropped or refused PostgreSQL `COPY` no longer leaves the connection a reply behind.
- Empty binary `jsonb`, `ltree` and `lquery` values and odd `lquery` levels fail to decode instead
  of panicking.
- Options no longer show a password or client key in `Debug`.
- SQLite reads the new columns of a cached statement whose column count changed instead of
  crashing the worker.
- MySQL and MariaDB read the rest of a one-row reply before returning, so a later error fails
  that query.

## 2026-11-11: core 0.1.2, postgres 0.1.1, mysql 0.1.2

### Fixed

- An empty MySQL OK or auth-switch packet, or a binary `TIME` of the wrong length, is a protocol
  or decode error instead of a panic.
- A message length the server sends no longer reserves more than 1 MiB ahead of the bytes that
  arrived.
- PostgreSQL's server version is parsed from any reported form.

## 2026-11-10: core 0.1.1, mysql 0.1.1, sqlite 0.1.1

### Removed

- The unused `futures-io` (core takes `AsyncRead` from `futures_util::io`), `digest` (mysql takes
  `Digest` from `sha2`) and `form_urlencoded` (sqlite takes it from `url`) dependencies.

## [0.1.0] - 2026-11-10

First release of all five crates.
