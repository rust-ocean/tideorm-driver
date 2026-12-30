use super::MySqlStream;
use crate::connection::stream::{is_terminator, Waiting};
use crate::error::Error;
use crate::executor::{Execute, Executor};
use crate::ext::ustr::UStr;
use crate::io::MySqlBufExt;
use crate::protocol::response::Status;
use crate::protocol::statement::{BinaryRow, PrepareOk};
use crate::protocol::text::{ColumnDefinition, TextRow};
use crate::protocol::Command;
use crate::statement::{MySqlStatement, MySqlStatementMetadata};
use crate::HashMap;
use crate::{
    MySql, MySqlArguments, MySqlColumn, MySqlConnection, MySqlQueryResult, MySqlRow, MySqlServer,
    MySqlTypeInfo, MySqlValueFormat,
};
use driver_core::column::{insert_column_name, ColumnOrigin, TableColumn};
use driver_core::sql_str::SqlStr;
use either::Either;
use futures_core::Stream;
use futures_util::TryStreamExt;
use std::{pin::pin, sync::Arc};

impl MySqlConnection {
    async fn prepare_statement(
        &mut self,
        sql: &str,
    ) -> Result<(u32, MySqlStatementMetadata), Error> {
        // https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_com_stmt_prepare.html
        // https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_com_stmt_prepare.html#sect_protocol_com_stmt_prepare_response_ok

        self.inner.stream.write_command(Command::Prepare(sql))?;
        // Taken off once the whole response is read, or by its ERR packet.
        self.inner.stream.waiting.push_back(Waiting::Prepare);
        self.inner.stream.flush().await?;

        let ok: PrepareOk = self.inner.stream.recv().await?;

        // the parameter definitions are very unreliable so we skip over them
        // as we have little use

        if ok.params > 0 {
            for _ in 0..ok.params {
                let _def: ColumnDefinition = self.inner.stream.recv().await?;
            }

            self.inner.stream.maybe_recv_eof().await?;
        }

        // the column definitions are berefit the type information from the
        // to-be-bound parameters; we will receive the output column definitions
        // once more on execute so we wait for that

        let mut columns = Arc::default();

        let column_names = if ok.columns > 0 {
            recv_result_metadata(
                &mut self.inner.stream,
                ok.columns as usize,
                &mut columns,
                None,
            )
            .await?
        } else {
            Arc::default()
        };
        self.inner.stream.waiting.pop_front();

        let id = ok.statement_id;
        let metadata = MySqlStatementMetadata {
            parameters: ok.params as usize,
            columns,
            column_names,
        };

        Ok((id, metadata))
    }

    async fn get_or_prepare_statement(
        &mut self,
        sql: &str,
    ) -> Result<(u32, MySqlStatementMetadata), Error> {
        if let Some(statement) = self.inner.cache_statement.get_mut(sql) {
            // <MySqlStatementMetadata> is internally reference-counted
            return Ok((*statement).clone());
        }

        let (id, metadata) = self.prepare_statement(sql).await?;

        // in case of the cache being full, close the least recently used
        // statement, with the next flush: no reply follows, and nothing may
        // wait between the prepare and the execute
        if let Some((id, _)) = self
            .inner
            .cache_statement
            .insert(sql, (id, metadata.clone()))
        {
            self.inner
                .stream
                .write_command(Command::CloseStatement(id))?;
        }

        Ok((id, metadata))
    }

    pub(crate) async fn run<'e, 'c: 'e>(
        &'c mut self,
        sql: SqlStr,
        arguments: Option<MySqlArguments>,
        persistent: bool,
    ) -> Result<impl Stream<Item = Result<Either<MySqlQueryResult, MySqlRow>, Error>> + 'e, Error>
    {
        self.inner.stream.drain_abandoned().await?;

        Ok(try_stream! {
        let sql = sql.as_str();

            // make a slot for the shared column data
            // as long as a reference to a row is not held past one iteration, this enables us
            // to re-use this memory freely between result sets
            let mut columns = Arc::new(Vec::new());
            // the columns a prepare reported, which the result's first set most often has
            let mut prepared = None;

            // The reply is awaited from when the packet that asks for it is
            // written, and not before: a statement that fails before then
            // leaves nothing for the next one to read.
            let format = if let Some(arguments) = arguments {
                let cached = persistent && self.inner.cache_statement.is_enabled();
                let (id, metadata) = if cached {
                    self.get_or_prepare_statement(sql).await?
                } else {
                    self.prepare_statement(sql).await?
                };
                // An uncached statement is closed with its execute, or at once
                // when it cannot run.
                let close = (!cached).then_some(id);

                if arguments.types.len() != metadata.parameters {
                    if let Some(statement) = close {
                        self.inner.stream.write_command(Command::CloseStatement(statement))?;
                    }
                    return Err(
                        err_protocol!(
                            "prepared statement expected {} parameters but {} parameters were provided",
                            metadata.parameters,
                            arguments.types.len()
                        )
                    );
                }

                prepared = Some(metadata);

                let signed = (self.inner.server == MySqlServer::Vitess)
                    .then(|| arguments.signed())
                    .flatten();

                // https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_com_stmt_execute.html
                self.inner.stream.write_command(Command::Execute {
                    statement: id,
                    arguments: signed.as_ref().unwrap_or(&arguments),
                })?;
                self.inner.stream.waiting.push_back(Waiting::Result);
                if let Some(statement) = close {
                    self.inner.stream.write_command(Command::CloseStatement(statement))?;
                }
                self.inner.stream.flush().await?;

                MySqlValueFormat::Binary
            } else {
                // https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_com_query.html
                self.inner.stream.write_command(Command::Query(sql))?;
                self.inner.stream.waiting.push_back(Waiting::Result);
                self.inner.stream.flush().await?;

                MySqlValueFormat::Text
            };

            loop {
                // query response is a meta-packet which may be one of:
                //  Ok, Err, ResultSet, or (unhandled) LocalInfileRequest
                let mut packet = self.inner.stream.recv_packet().await?;

                if packet[0] == 0x00 || packet[0] == 0xff {
                    // first packet in a query response is OK or ERR
                    // this indicates either a successful query with no rows at all or a failed query
                    let ok = packet.ok()?;

                    self.inner.stream.status_flags = ok.status;

                    let rows_affected = ok.affected_rows;
                    let done = MySqlQueryResult {
                        rows_affected,
                        last_insert_id: ok.last_insert_id,
                    };

                    // Settled before the yield: a stream dropped there must not leave
                    // a reply awaited that the server will not send.
                    let more = ok.status.contains(Status::SERVER_MORE_RESULTS_EXISTS);
                    if !more {
                        self.inner.stream.waiting.pop_front();
                    }

                    r#yield!(Either::Left(done));

                    if more {
                        // more result sets exist, continue to the next one
                        continue;
                    }

                    return Ok(());
                }

                // otherwise, this first packet is the start of the result-set metadata,
                *self.inner.stream.waiting.front_mut().unwrap() = Waiting::Row;

                let num_columns = packet.get_uint_lenenc()?; // column count
                let num_columns = usize::try_from(num_columns)
                    .map_err(|_| err_protocol!("column count overflows usize: {num_columns}"))?;

                // Always read the definitions, even for prepared statements (the schema
                // may change between PREPARE and EXECUTE).
                let prepared = prepared.take();
                let column_names = recv_result_metadata(&mut self.inner.stream, num_columns, &mut columns, prepared.as_ref()).await?;

                // finally, there will be none or many result-rows
                loop {
                    let packet = self.inner.stream.recv_packet().await?;

                    if is_terminator(&packet) {
                        let (rows_affected, last_insert_id, status) = if packet.len() < 9 {
                            // EOF packet
                            let eof = packet.eof(self.inner.stream.capabilities)?;
                            (0, 0, eof.status)
                        } else {
                            // OK packet
                            let ok = packet.ok()?;
                            (ok.affected_rows, ok.last_insert_id, ok.status)
                        };

                        self.inner.stream.status_flags = status;
                        let more = status.contains(Status::SERVER_MORE_RESULTS_EXISTS);
                        if more {
                            *self.inner.stream.waiting.front_mut().unwrap() = Waiting::Result;
                        } else {
                            self.inner.stream.waiting.pop_front();
                        }

                        r#yield!(Either::Left(MySqlQueryResult {
                            rows_affected,
                            last_insert_id,
                        }));

                        if more {
                            break;
                        }
                        return Ok(());
                    }

                    let row = match format {
                        MySqlValueFormat::Binary => packet.decode_with::<BinaryRow, _>(&columns)?.0,
                        MySqlValueFormat::Text => packet.decode_with::<TextRow, _>(&columns)?.0,
                    };

                    let v = Either::Right(MySqlRow {
                        row,
                        format,
                        columns: Arc::clone(&columns),
                        column_names: Arc::clone(&column_names),
                    });

                    r#yield!(v);
                }
            }
        })
    }
}

impl<'c> Executor<'c> for &'c mut MySqlConnection {
    type Database = MySql;

    fn fetch_many<'e, 'q, E>(
        self,
        mut query: E,
    ) -> impl Stream<Item = Result<Either<MySqlQueryResult, MySqlRow>, Error>> + Send + 'e
    where
        'c: 'e,
        E: Execute<'q, Self::Database>,
        'q: 'e,
        E: 'q,
    {
        let arguments = query.take_arguments().map_err(Error::Encode);
        let persistent = query.persistent();

        try_stream! {
            let sql = query.sql();
            let arguments = arguments?;
            let mut s = pin!(self.run(sql, arguments, persistent).await?);

            while let Some(v) = s.try_next().await? {
                r#yield!(v);
            }

            Ok(())
        }
    }

    async fn fetch_optional<'e, 'q, E>(self, query: E) -> Result<Option<MySqlRow>, Error>
    where
        'c: 'e,
        E: Execute<'q, Self::Database>,
        'q: 'e,
        E: 'q,
    {
        let mut row = None;
        {
            let mut s = pin!((&mut *self).fetch_many(query));
            while let Some(v) = s.try_next().await? {
                if let Either::Right(r) = v {
                    row = Some(r);
                    break;
                }
            }
        }
        // Read the rest of the reply now, without decoding it, so an error the
        // server sends after the first row fails this statement, not the next.
        self.inner.stream.wait_until_ready().await?;
        Ok(row)
    }

    async fn prepare_with<'e>(
        self,
        sql: SqlStr,
        _parameters: &'e [MySqlTypeInfo],
    ) -> Result<MySqlStatement, Error>
    where
        'c: 'e,
    {
        self.inner.stream.drain_abandoned().await?;

        let metadata = if self.inner.cache_statement.is_enabled() {
            self.get_or_prepare_statement(sql.as_str()).await?.1
        } else {
            let (id, metadata) = self.prepare_statement(sql.as_str()).await?;

            self.inner
                .stream
                .send_packet(Command::CloseStatement(id))
                .await?;

            metadata
        };

        Ok(MySqlStatement { sql, metadata })
    }
}

fn recv_next_result_column(def: &ColumnDefinition, ordinal: usize) -> Result<MySqlColumn, Error> {
    // if the alias is empty, use the alias
    // only then use the name
    let column_name = def.name()?;

    let name = match (def.name()?, def.alias()?) {
        (_, alias) if !alias.is_empty() => UStr::new(alias),
        (name, _) => UStr::new(name),
    };

    let table = def.table()?;

    let origin = if table.is_empty() {
        ColumnOrigin::Expression
    } else {
        let schema = def.schema()?;

        ColumnOrigin::Table(TableColumn {
            table: if !schema.is_empty() {
                format!("{schema}.{table}").into()
            } else {
                table.into()
            },
            name: column_name.into(),
        })
    };

    let type_info = MySqlTypeInfo::from_column(def);

    Ok(MySqlColumn {
        name,
        type_info,
        ordinal,
        origin,
    })
}

/// Reads a result set's column definitions into `columns`, returning each name's ordinal.
/// While they match the columns `prepared` reported, those serve as they are: they differ
/// only when the schema changed or a parameter's type sets a column's.
async fn recv_result_metadata(
    stream: &mut MySqlStream,
    num_columns: usize,
    columns: &mut Arc<Vec<MySqlColumn>>,
    prepared: Option<&MySqlStatementMetadata>,
) -> Result<Arc<HashMap<UStr, usize>>, Error> {
    // the result-set metadata is primarily a listing of each output
    // column in the result-set

    let mut prepared = prepared.filter(|prepared| prepared.columns.len() == num_columns);
    let built = Arc::make_mut(columns);
    built.clear();
    if prepared.is_none() {
        // The count is the server's: a forged one must not reserve memory before its
        // definitions arrive. A prepared statement's columns are counted in a `u16`.
        built.reserve(num_columns.min(u16::MAX.into()));
    }

    for ordinal in 0..num_columns {
        let def: ColumnDefinition = stream.recv().await?;

        if let Some(known) = prepared {
            if describes(&def, &known.columns[ordinal])? {
                continue;
            }
            // built from here on, after the columns that matched
            prepared = None;
            built.reserve(num_columns);
            built.extend_from_slice(&known.columns[..ordinal]);
        }

        built.push(recv_next_result_column(&def, ordinal)?);
    }

    stream.maybe_recv_eof().await?;

    if let Some(prepared) = prepared {
        *columns = Arc::clone(&prepared.columns);
        return Ok(Arc::clone(&prepared.column_names));
    }
    let mut column_names = HashMap::with_capacity(built.len());
    for column in built.iter() {
        insert_column_name(&mut column_names, column.name.clone(), column.ordinal);
    }
    Ok(Arc::new(column_names))
}

/// Whether `def` describes `column` exactly: the column it would build is that one.
fn describes(def: &ColumnDefinition, column: &MySqlColumn) -> Result<bool, Error> {
    let (name, alias, table) = (def.name()?, def.alias()?, def.table()?);
    let origin = match &column.origin {
        ColumnOrigin::Expression => table.is_empty(),
        ColumnOrigin::Table(origin) => {
            let schema = def.schema()?;
            let qualified = if schema.is_empty() {
                Some(&*origin.table)
            } else {
                origin
                    .table
                    .strip_prefix(schema)
                    .and_then(|rest| rest.strip_prefix('.'))
            };
            !table.is_empty() && qualified == Some(table) && *origin.name == *name
        }
        ColumnOrigin::Unknown => false,
    };
    let ty = &column.type_info;
    Ok(origin
        && *column.name == *(if alias.is_empty() { name } else { alias })
        && ty.r#type == def.r#type
        && ty.flags == def.flags
        && ty.collation == def.collation
        && ty.max_size == Some(def.max_size)
        && ty.extended == def.extended)
}

#[cfg(test)]
#[path = "../../tests/unit/connection_executor_tests.rs"]
mod tests;
