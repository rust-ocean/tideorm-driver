#![allow(clippy::rc_buffer)]

use std::cmp;
use std::os::raw::{c_char, c_int};
use std::ptr::{null, null_mut, NonNull};
use std::sync::Arc;

use libsqlite3_sys::{
    sqlite3, sqlite3_prepare_v3, sqlite3_stmt, SQLITE_OK, SQLITE_PREPARE_PERSISTENT,
};

use driver_core::bytes::{Buf, Bytes};
use driver_core::error::Error;
use driver_core::ext::ustr::UStr;
use driver_core::{HashMap, SmallVec};

use crate::connection::ConnectionHandle;
use crate::statement::StatementHandle;
use crate::type_info::DataType;
use crate::{SqliteColumn, SqliteError, SqliteTypeInfo};

// A virtual statement consists of *zero* or more raw SQLite3 statements. We chop up a SQL statement
// on `;` to support multiple statements in one query.

#[derive(Debug)]
pub struct VirtualStatement {
    persistent: bool,

    /// the current index of the actual statement that is executing
    /// if `None`, no statement is executing and `prepare()` must be called;
    /// if `Some(self.handles.len())` and `self.tail.is_empty()`,
    /// there are no more statements to execute and `reset()` must be called
    index: Option<usize>,

    /// tail of the most recently prepared SQL statement within this container
    tail: Bytes,

    /// underlying sqlite handles for each inner statement
    /// a SQL query string in SQLite is broken up into N statements
    /// we use a [`SmallVec`] to optimize for the most likely case of a single statement
    pub(crate) handles: SmallVec<[StatementHandle; 1]>,

    // each set of columns
    pub(crate) columns: SmallVec<[Arc<Vec<SqliteColumn>>; 1]>,

    // each set of column names
    pub(crate) column_names: SmallVec<[Arc<HashMap<UStr, usize>>; 1]>,

    // each statement's re-prepare count when its columns were described
    described_at: SmallVec<[c_int; 1]>,
}

pub struct PreparedStatement<'a> {
    pub(crate) handle: &'a mut StatementHandle,
    pub(crate) columns: &'a Arc<Vec<SqliteColumn>>,
    pub(crate) column_names: &'a Arc<HashMap<UStr, usize>>,
}

impl VirtualStatement {
    pub(crate) fn new(mut query: &str, persistent: bool) -> Result<Self, Error> {
        query = query.trim();

        // SQLite reads no further than a NUL.
        if let Some((sql, rest)) = query.split_once('\0') {
            if !rest.chars().all(|c| c == '\0' || c.is_whitespace()) {
                return Err(Error::InvalidArgument(
                    "the SQL text continues after a NUL, which SQLite does not read".into(),
                ));
            }
            query = sql.trim_end();
        }

        if query.len() > i32::MAX as usize {
            return Err(err_protocol!(
                "query string must be smaller than {} bytes",
                i32::MAX
            ));
        }

        Ok(Self {
            persistent,
            tail: Bytes::from(String::from(query)),
            handles: SmallVec::with_capacity(1),
            index: None,
            columns: SmallVec::with_capacity(1),
            column_names: SmallVec::with_capacity(1),
            described_at: SmallVec::with_capacity(1),
        })
    }

    pub(crate) fn prepare_next(
        &mut self,
        conn: &mut ConnectionHandle,
    ) -> Result<Option<PreparedStatement<'_>>, Error> {
        // increment `self.index` up to `self.handles.len()`
        self.index = self
            .index
            .map(|idx| cmp::min(idx + 1, self.handles.len()))
            .or(Some(0));

        while self.handles.len() <= self.index.unwrap_or(0) {
            if self.tail.is_empty() {
                return Ok(None);
            }

            if let Some(statement) = prepare(conn.as_ptr(), &mut self.tail, self.persistent)? {
                let (columns, column_names) = describe(&statement);
                self.described_at.push(statement.reprepare_count());
                self.handles.push(statement);
                self.columns.push(columns);
                self.column_names.push(column_names);
            }
        }

        Ok(self.current())
    }

    /// Describe the current statement's columns again if SQLite re-prepared it since they
    /// were described: a schema change can add, drop or rename the columns of a `SELECT *`.
    /// SQLite re-prepares a statement only in the first step after it is reset.
    pub(crate) fn describe_current_if_reprepared(&mut self) {
        if let Some(idx) = self.index.filter(|&idx| idx < self.handles.len()) {
            let count = self.handles[idx].reprepare_count();
            if count != self.described_at[idx] {
                (self.columns[idx], self.column_names[idx]) = describe(&self.handles[idx]);
                self.described_at[idx] = count;
            }
        }
    }

    pub fn current(&mut self) -> Option<PreparedStatement<'_>> {
        self.index
            .filter(|&idx| idx < self.handles.len())
            .map(move |idx| PreparedStatement {
                handle: &mut self.handles[idx],
                columns: &self.columns[idx],
                column_names: &self.column_names[idx],
            })
    }

    /// Whether the current statement is the last: none is prepared after it,
    /// and no SQL is left to prepare (a trailing comment is SQL left).
    pub(crate) fn at_last(&self) -> bool {
        self.tail.is_empty() && self.index.is_some_and(|idx| idx + 1 >= self.handles.len())
    }

    pub fn reset(&mut self) -> Result<(), Error> {
        self.index = None;

        for handle in self.handles.iter_mut() {
            handle.reset()?;
            handle.clear_bindings();
        }

        Ok(())
    }
}

fn describe(statement: &StatementHandle) -> (Arc<Vec<SqliteColumn>>, Arc<HashMap<UStr, usize>>) {
    let num = statement.column_count();

    let mut columns = Vec::with_capacity(num);
    let mut column_names = HashMap::with_capacity(num);

    for i in 0..num {
        let name: UStr = statement.column_name(i).to_owned().into();
        let declared_type = statement.column_decltype(i).map(UStr::new);
        // An expression declares no type. Its value's type is no description:
        // there is no row when the statement is prepared, and one when it is
        // described again after a re-prepare.
        let type_info = declared_type
            .as_deref()
            .and_then(|decl| decl.parse::<DataType>().ok())
            .map_or(SqliteTypeInfo(DataType::Null), SqliteTypeInfo);

        columns.push(SqliteColumn {
            ordinal: i,
            name: name.clone(),
            type_info,
            declared_type,
            origin: statement.column_origin(i),
        });

        driver_core::column::insert_column_name(&mut column_names, name, i);
    }

    (Arc::new(columns), Arc::new(column_names))
}

fn prepare(
    conn: *mut sqlite3,
    query: &mut Bytes,
    persistent: bool,
) -> Result<Option<StatementHandle>, Error> {
    let mut flags = 0;

    if persistent {
        // SQLITE_PREPARE_PERSISTENT
        //  The SQLITE_PREPARE_PERSISTENT flag is a hint to the query
        //  planner that the prepared statement will be retained for a long time
        //  and probably reused many times.
        flags |= SQLITE_PREPARE_PERSISTENT;
    }

    while !query.is_empty() {
        let mut statement_handle: *mut sqlite3_stmt = null_mut();
        let mut tail: *const c_char = null();

        let query_ptr = query.as_ptr() as *const c_char;
        let query_len = i32::try_from(query.len()).map_err(|_| {
            err_protocol!(
                "query string too large for SQLite3 API ({} bytes); \
                 try breaking it into smaller chunks (< 2 GiB), executed separately",
                query.len()
            )
        })?;

        // <https://www.sqlite.org/c3ref/prepare.html>
        let status = unsafe {
            sqlite3_prepare_v3(
                conn,
                query_ptr,
                query_len,
                flags,
                &mut statement_handle,
                &mut tail,
            )
        };

        if status != SQLITE_OK {
            return Err(unsafe { SqliteError::new(conn).into() });
        }

        // tail should point to the first byte past the end of the first SQL
        // statement in zSql. these routines only compile the first statement,
        // so tail is left pointing to what remains un-compiled.

        let n = (tail as usize) - (query_ptr as usize);
        query.advance(n);

        if let Some(handle) = NonNull::new(statement_handle) {
            return Ok(Some(StatementHandle::new(handle)));
        }
    }

    Ok(None)
}
