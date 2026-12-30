use std::error::Error as StdError;
use std::fmt::{self, Debug, Display, Formatter};

use crate::protocol::response::ErrPacket;

use std::borrow::Cow;

pub(crate) use driver_core::error::*;

/// An error returned from the MySQL database.
pub struct MySqlDatabaseError(pub(super) ErrPacket);

impl MySqlDatabaseError {
    /// The [SQLSTATE](https://dev.mysql.com/doc/mysql-errors/8.0/en/server-error-reference.html) code for this error.
    pub fn code(&self) -> Option<&str> {
        self.0.sql_state.as_deref()
    }

    /// The [number](https://dev.mysql.com/doc/mysql-errors/8.0/en/server-error-reference.html)
    /// for this error.
    ///
    /// MySQL tends to use SQLSTATE as a general error category, and the error number as a more
    /// granular indication of the error.
    pub fn number(&self) -> u16 {
        self.0.error_code
    }

    /// The human-readable error message.
    pub fn message(&self) -> &str {
        &self.0.error_message
    }
}

impl Debug for MySqlDatabaseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("MySqlDatabaseError")
            .field("code", &self.code())
            .field("number", &self.number())
            .field("message", &self.message())
            .finish()
    }
}

impl Display for MySqlDatabaseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if let Some(code) = &self.code() {
            write!(f, "{} ({}): {}", self.number(), code, self.message())
        } else {
            write!(f, "{}: {}", self.number(), self.message())
        }
    }
}

impl StdError for MySqlDatabaseError {}

impl DatabaseError for MySqlDatabaseError {
    #[inline]
    fn message(&self) -> &str {
        self.message()
    }

    #[inline]
    fn code(&self) -> Option<Cow<'_, str>> {
        self.code().map(Cow::Borrowed)
    }

    #[doc(hidden)]
    fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
        self
    }

    #[doc(hidden)]
    fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
        self
    }

    fn kind(&self) -> ErrorKind {
        // Vitess reports its own parser's error as a generic 1105 (`HY000`)
        if self.number() == error_codes::ER_UNKNOWN_ERROR
            && self.message().starts_with("syntax error at position ")
        {
            return ErrorKind::SyntaxError;
        }
        kind_of(self.number(), self.code())
    }
}

/// The kind of error a MySQL or MariaDB error number names, or failing that
/// its SQLSTATE, which the server uses as a general category: a lock wait
/// timeout is `HY000`, a missing privilege `42000` like a syntax error.
fn kind_of(number: u16, sqlstate: Option<&str>) -> ErrorKind {
    use error_codes::*;

    match number {
            ER_DUP_KEY
            | ER_DUP_ENTRY
            | ER_DUP_UNIQUE
            | ER_DUP_ENTRY_WITH_KEY_NAME
            | ER_DUP_UNKNOWN_IN_INDEX => ErrorKind::UniqueViolation,

            ER_NO_REFERENCED_ROW
            | ER_NO_REFERENCED_ROW_2
            | ER_ROW_IS_REFERENCED
            | ER_ROW_IS_REFERENCED_2
            | ER_FK_COLUMN_NOT_NULL
            | ER_FK_CANNOT_DELETE_PARENT => ErrorKind::ForeignKeyViolation,

            ER_BAD_NULL_ERROR | ER_NO_DEFAULT_FOR_FIELD => {
                ErrorKind::NotNullViolation
            }

            ER_CHECK_CONSTRAINT_VIOLATED => ErrorKind::CheckViolation,

            // https://mariadb.com/kb/en/e4025/
            mariadb::ER_CONSTRAINT_FAILED
                // MySQL uses this code for a completely different error,
                // but we can differentiate by SQLSTATE:
                // <https://dev.mysql.com/doc/mysql-errors/8.4/en/server-error-reference.html#error_er_innodb_autoextend_size_out_of_range
                if sqlstate == Some("23000") =>
            {
                ErrorKind::CheckViolation
            }

            ER_LOCK_WAIT_TIMEOUT | ER_LOCK_NOWAIT => ErrorKind::LockNotAvailable,
            ER_TRUNCATED_WRONG_VALUE_FOR_FIELD => ErrorKind::InvalidValue,
            ER_LOCK_DEADLOCK => ErrorKind::Deadlock,
            ER_CHECKREAD | tidb::ER_WRITE_CONFLICT => ErrorKind::SerializationFailure,
            ER_QUERY_INTERRUPTED | ER_QUERY_TIMEOUT | mariadb::ER_STATEMENT_TIMEOUT => {
                ErrorKind::StatementTimeout
            }
            ER_SERVER_SHUTDOWN | ER_CLIENT_INTERACTION_TIMEOUT | mariadb::ER_CONNECTION_KILLED => {
                ErrorKind::ConnectionClosed
            }
            ER_DBACCESS_DENIED_ERROR
            | ER_TABLEACCESS_DENIED_ERROR
            | ER_COLUMNACCESS_DENIED_ERROR
            | ER_SPECIFIC_ACCESS_DENIED_ERROR => ErrorKind::InsufficientPrivilege,
            ER_ACCESS_DENIED_ERROR | ER_ACCESS_DENIED_NO_PASSWORD_ERROR => {
                ErrorKind::AuthenticationFailed
            }
            ER_BAD_DB_ERROR => ErrorKind::UnknownDatabase,

            _ => match sqlstate {
                Some(data_exception) if data_exception.starts_with("22") => {
                    ErrorKind::InvalidValue
                }
                Some("42000") => ErrorKind::SyntaxError,
                Some("42S22") => ErrorKind::UndefinedColumn,
                Some("42S02") => ErrorKind::UndefinedTable,
                Some("28000") => ErrorKind::AuthenticationFailed,
                Some("40001") => ErrorKind::SerializationFailure,
                Some(connection) if connection.starts_with("08") => ErrorKind::ConnectionClosed,
                _ => ErrorKind::Other,
            },
    }
}

/// The MySQL server uses SQLSTATEs as a generic error category,
/// and returns a `error_code` instead within the error packet.
///
/// For reference: <https://dev.mysql.com/doc/mysql-errors/8.0/en/server-error-reference.html>.
pub(crate) mod error_codes {
    /// "Record has changed since last read": another transaction wrote the row
    /// first, as MariaDB reports under `innodb_snapshot_isolation`. Its SQLSTATE
    /// is the catch-all `HY000`.
    pub const ER_CHECKREAD: u16 = 1020;
    /// Caused when a DDL operation creates duplicated keys.
    pub const ER_DUP_KEY: u16 = 1022;
    /// Caused when a DML operation tries create a duplicated entry for a key,
    /// be it a unique or primary one.
    pub const ER_DUP_ENTRY: u16 = 1062;
    /// Similar to `ER_DUP_ENTRY`, but only present in NDB clusters.
    ///
    /// See: <https://github.com/mysql/mysql-server/blob/fbdaa4def30d269bc4de5b85de61de34b11c0afc/mysql-test/suite/stress/include/ddl7.inc#L68>.
    pub const ER_DUP_UNIQUE: u16 = 1169;
    /// Similar to `ER_DUP_ENTRY`, but with a formatted string message.
    ///
    /// See: <https://bugs.mysql.com/bug.php?id=46976>.
    pub const ER_DUP_ENTRY_WITH_KEY_NAME: u16 = 1586;
    /// Caused when a DDL operation to add a unique index fails,
    /// because duplicate items were created by concurrent DML operations.
    /// When this happens, the key is unknown, so the server can't use `ER_DUP_KEY`.
    ///
    /// For example: an `INSERT` operation creates duplicate `name` fields when `ALTER`ing a table and making `name` unique.
    pub const ER_DUP_UNKNOWN_IN_INDEX: u16 = 1859;

    /// Caused when inserting an entry with a column with a value that does not reference a foreign row.
    pub const ER_NO_REFERENCED_ROW: u16 = 1216;
    /// Caused when deleting a row that is referenced in other tables.
    pub const ER_ROW_IS_REFERENCED: u16 = 1217;
    /// Caused when deleting a row that is referenced in other tables.
    /// This differs from `ER_ROW_IS_REFERENCED` in that the error message contains the affected constraint.
    pub const ER_ROW_IS_REFERENCED_2: u16 = 1451;
    /// Caused when inserting an entry with a column with a value that does not reference a foreign row.
    /// This differs from `ER_NO_REFERENCED_ROW` in that the error message contains the affected constraint.
    pub const ER_NO_REFERENCED_ROW_2: u16 = 1452;
    /// Caused when creating a FK with `ON DELETE SET NULL` or `ON UPDATE SET NULL` to a column that is `NOT NULL`, or vice-versa.
    pub const ER_FK_COLUMN_NOT_NULL: u16 = 1830;
    /// Removed in 5.7.3.
    pub const ER_FK_CANNOT_DELETE_PARENT: u16 = 1834;

    /// Caused when inserting a NULL value to a column marked as NOT NULL.
    pub const ER_BAD_NULL_ERROR: u16 = 1048;
    /// Caused when inserting a DEFAULT value to a column marked as NOT NULL, which also doesn't have a default value set.
    pub const ER_NO_DEFAULT_FOR_FIELD: u16 = 1364;

    /// Caused when a check constraint is violated.
    ///
    /// Only available after 8.0.16.
    pub const ER_CHECK_CONSTRAINT_VIOLATED: u16 = 3819;

    /// A lock wait ran past `innodb_lock_wait_timeout`.
    pub const ER_LOCK_WAIT_TIMEOUT: u16 = 1205;
    /// A `NOWAIT` read found its row locked.
    pub const ER_LOCK_NOWAIT: u16 = 3572;
    /// "Incorrect string value", whose SQLSTATE is the catch-all `HY000`.
    pub const ER_TRUNCATED_WRONG_VALUE_FOR_FIELD: u16 = 1366;
    /// The server found a deadlock and rolled the transaction back.
    pub const ER_LOCK_DEADLOCK: u16 = 1213;
    /// The statement was killed.
    pub const ER_QUERY_INTERRUPTED: u16 = 1317;
    /// The statement ran past `max_execution_time`.
    pub const ER_QUERY_TIMEOUT: u16 = 3024;
    /// The server is shutting down.
    pub const ER_SERVER_SHUTDOWN: u16 = 1053;
    /// Sent as `wait_timeout` or `interactive_timeout` ends an idle connection
    /// (MySQL 8.0.24+).
    pub const ER_CLIENT_INTERACTION_TIMEOUT: u16 = 4031;
    /// The user may not use the database.
    pub const ER_DBACCESS_DENIED_ERROR: u16 = 1044;
    /// The user may not run the command on the table.
    pub const ER_TABLEACCESS_DENIED_ERROR: u16 = 1142;
    /// The user may not run the command on the column.
    pub const ER_COLUMNACCESS_DENIED_ERROR: u16 = 1143;
    /// The command needs a privilege the user lacks.
    pub const ER_SPECIFIC_ACCESS_DENIED_ERROR: u16 = 1227;
    /// The server rejected the user or password.
    pub const ER_ACCESS_DENIED_ERROR: u16 = 1045;
    /// The server rejected a user who sent no password.
    pub const ER_ACCESS_DENIED_NO_PASSWORD_ERROR: u16 = 1698;
    /// The database does not exist; its SQLSTATE, `42000`, is a syntax error's.
    pub const ER_BAD_DB_ERROR: u16 = 1049;
    /// A generic error; Vitess also sends it for a statement its parser
    /// refuses.
    pub const ER_UNKNOWN_ERROR: u16 = 1105;

    pub(crate) mod tidb {
        /// An optimistic transaction met another one's write and was rolled
        /// back; its SQLSTATE is the catch-all `HY000`. No MySQL or MariaDB
        /// error has this number.
        pub const ER_WRITE_CONFLICT: u16 = 9007;
    }

    pub(crate) mod mariadb {
        /// Error code emitted by MariaDB for constraint errors: <https://mariadb.com/kb/en/e4025/>
        ///
        /// MySQL emits this code for a completely different error:
        /// <https://dev.mysql.com/doc/mysql-errors/8.4/en/server-error-reference.html#error_er_innodb_autoextend_size_out_of_range>
        ///
        /// You also check that SQLSTATE is `23000`.
        pub const ER_CONSTRAINT_FAILED: u16 = 4025;
        /// The connection was killed.
        pub const ER_CONNECTION_KILLED: u16 = 1927;
        /// The statement ran past `max_statement_time`.
        pub const ER_STATEMENT_TIMEOUT: u16 = 1969;
    }
}

#[cfg(test)]
#[path = "../tests/unit/error_tests.rs"]
mod tests;
