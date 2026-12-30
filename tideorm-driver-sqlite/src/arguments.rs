use crate::encode::{Encode, IsNull};
use crate::error::Error;
use crate::statement::StatementHandle;
use crate::Sqlite;
use libsqlite3_sys::SQLITE_OK;
use std::sync::Arc;

pub(crate) use driver_core::arguments::*;
use driver_core::error::BoxDynError;

#[derive(Debug, Clone)]
pub enum SqliteArgumentValue {
    Null,
    Text(Arc<String>),
    TextSlice(Arc<str>),
    Blob(Arc<Vec<u8>>),
    Double(f64),
    Int(i32),
    Int64(i64),
}

#[derive(Default, Debug, Clone)]
pub struct SqliteArguments {
    pub(crate) values: SqliteArgumentsBuffer,
}

#[derive(Default, Debug, Clone)]
pub struct SqliteArgumentsBuffer(Vec<SqliteArgumentValue>);

impl SqliteArguments {
    pub(crate) fn add<'t, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<'t, Sqlite>,
    {
        let value_length_before_encoding = self.values.0.len();

        match value.encode(&mut self.values) {
            Ok(IsNull::Yes) => self.values.0.push(SqliteArgumentValue::Null),
            Ok(IsNull::No) => {}
            Err(error) => {
                // reset the value buffer to its previous value if encoding failed so we don't leave a half-encoded value behind
                self.values.0.truncate(value_length_before_encoding);
                return Err(error);
            }
        };

        Ok(())
    }
}

impl Arguments for SqliteArguments {
    type Database = Sqlite;

    fn reserve(&mut self, len: usize, _size_hint: usize) {
        self.values.0.reserve(len);
    }

    fn add<'t, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<'t, Self::Database>,
    {
        self.add(value)
    }

    fn len(&self) -> usize {
        self.values.0.len()
    }
}

impl SqliteArguments {
    /// Binds the statement's parameters: an anonymous `?` takes the value at
    /// the number SQLite gives it in its statement (`offset` by the anonymous
    /// ones of the statements before), a `?NNN` or `$NNN` the NNN-th. Returns
    /// the highest anonymous number and the highest value it bound. A parameter
    /// with no value is an error, not a NULL.
    pub(super) fn bind(
        &self,
        handle: &mut StatementHandle,
        offset: usize,
    ) -> Result<(usize, usize), Error> {
        let mut arg_i = offset;
        let mut highest = 0;
        let cnt = handle.bind_parameter_count();

        for param_i in 1..=cnt {
            // figure out the index of this bind parameter into our argument tuple
            let n: usize = if let Some(name) = handle.bind_parameter_name(param_i) {
                name.strip_prefix(['?', '$'])
                    .and_then(|number| number.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or_else(|| {
                        Error::InvalidArgument(format!(
                            "unsupported SQL parameter {name}: parameters are `?`, \
                             `?NNN` or `$NNN`, numbered from 1"
                        ))
                    })?
            } else {
                // not the last anonymous one plus one: `?2, ?` numbers the `?` 3
                arg_i = offset + param_i;
                arg_i
            };

            let value = self.values.0.get(n - 1).ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "the statement's parameter {n} has no value: {} were given",
                    self.values.0.len()
                ))
            })?;
            value.bind(handle, param_i)?;
            highest = highest.max(n);
        }

        Ok((arg_i - offset, highest))
    }
}

impl SqliteArgumentsBuffer {
    pub(crate) fn push(&mut self, value: SqliteArgumentValue) {
        self.0.push(value);
    }
}

impl SqliteArgumentValue {
    fn bind(&self, handle: &mut StatementHandle, i: usize) -> Result<(), Error> {
        use SqliteArgumentValue::*;

        let status = match self {
            Text(v) => handle.bind_text(i, v),
            TextSlice(v) => handle.bind_text(i, v),
            Blob(v) => handle.bind_blob(i, v),
            Int(v) => handle.bind_int(i, *v),
            Int64(v) => handle.bind_int64(i, *v),
            Double(v) => handle.bind_double(i, *v),
            Null => handle.bind_null(i),
        };

        if status != SQLITE_OK {
            return Err(handle.last_error().into());
        }

        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/arguments_tests.rs"]
mod tests;
