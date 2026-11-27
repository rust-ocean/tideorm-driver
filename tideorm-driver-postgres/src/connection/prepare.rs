//! Preparing a statement in a round trip of its own, for `prepare_with`, and closing the
//! statements the cache evicted.

use crate::error::Error;
use crate::io::StatementId;
use crate::message::{
    BackendMessageFormat, Close, ParameterDescription, ParseComplete, RowDescription,
};
use crate::statement::PgStatementMetadata;
use crate::{PgConnection, PgTypeInfo};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

async fn prepare(
    conn: &mut PgConnection,
    sql: &str,
    arg_types: &[PgTypeInfo],
    metadata: Option<Arc<PgStatementMetadata>>,
    persistent: bool,
    resolve_column_origin: bool,
) -> Result<(StatementId, Arc<PgStatementMetadata>), Error> {
    let id = if persistent {
        let id = conn.inner.next_statement_id;
        conn.inner.next_statement_id = id.next();
        id
    } else {
        StatementId::UNNAMED
    };

    // build a list of type OIDs to send to the database in the PARSE command
    // we have not yet started the query sequence, so we are *safe* to cleanly make
    // additional queries here to get any missing OIDs
    let param_types = conn.resolve_types(arg_types).await?;

    // flush and wait until we are re-ready
    conn.wait_until_ready().await?;

    if persistent {
        conn.inner.parsing = Some(id);
    }

    // next we send the PARSE command to the server
    // with its columns and parameters, unless the caller knows them
    conn.write_parse(id, &param_types, sql, metadata.is_none())?;

    // we ask for the server to immediately send us the result of the PARSE command
    conn.write_sync();
    conn.inner.stream.flush().await?;

    // indicates that the SQL query string is now successfully parsed and has semantic validity
    conn.inner.stream.recv_expect::<ParseComplete>().await?;

    let metadata = if let Some(metadata) = metadata {
        // each SYNC produces one READY FOR QUERY
        conn.recv_ready_for_query().await?;
        conn.inner.parsing = None;

        // we already have metadata
        metadata
    } else {
        let parameters = recv_desc_params(conn).await?;

        let row_desc = recv_desc_rows(conn).await?;

        // each SYNC produces one READY FOR QUERY
        conn.recv_ready_for_query().await?;
        // Resolving the types may run statements of its own, whose prepare would
        // close a statement still marked as parsing, so a guard holds it instead:
        // failing or dropped from here, the prepare leaves it to be closed.
        let mut unclaimed = CloseIfUnclaimed {
            id: persistent.then_some(id),
            queue: Arc::clone(&conn.inner.dropped),
        };
        conn.inner.parsing = None;

        let metadata = conn
            .resolve_statement_metadata::<true>(Some(parameters), row_desc, resolve_column_origin)
            .await?;

        // ensure that if we did fetch custom data, we wait until we are fully ready before
        // continuing
        conn.wait_until_ready().await?;
        unclaimed.id = None;
        metadata
    };

    Ok((id, metadata))
}

/// A named statement whose prepare is resolving its types, queued for closing when the
/// prepare fails or is dropped before it claims it.
struct CloseIfUnclaimed {
    id: Option<StatementId>,
    queue: Arc<DroppedStatements>,
}

impl Drop for CloseIfUnclaimed {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            self.queue.push(id);
        }
    }
}

/// Named statements whose prepare was dropped while it resolved their types, for the
/// connection to close. The flag spares every execution the lock while there are none.
#[derive(Default)]
pub(crate) struct DroppedStatements {
    any: AtomicBool,
    ids: Mutex<Vec<StatementId>>,
}

impl DroppedStatements {
    fn push(&self, id: StatementId) {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id);
        // Set after the id is in, so a reader that finds the flag finds the id.
        self.any.store(true, Ordering::Release);
    }

    /// Move the queued statements to the end of `closing`.
    fn take_into(&self, closing: &mut Vec<StatementId>) {
        if self.any.swap(false, Ordering::Acquire) {
            closing.append(&mut self.ids.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }
}

async fn recv_desc_params(conn: &mut PgConnection) -> Result<ParameterDescription, Error> {
    conn.inner.stream.recv_expect().await
}

async fn recv_desc_rows(conn: &mut PgConnection) -> Result<Option<RowDescription>, Error> {
    let rows: Option<RowDescription> = match conn.inner.stream.recv().await? {
        // describes the rows that will be returned when the statement is eventually executed
        message if message.format == BackendMessageFormat::RowDescription => {
            Some(message.decode()?)
        }

        // no data would be returned if this statement was executed
        message if message.format == BackendMessageFormat::NoData => None,

        message => {
            return Err(err_protocol!(
                "expecting RowDescription or NoData but received {:?}",
                message.format
            ));
        }
    };

    Ok(rows)
}

impl PgConnection {
    // wait for CloseComplete to indicate a statement was closed
    pub(super) async fn wait_for_close_complete(&mut self, mut count: usize) -> Result<(), Error> {
        // we need to wait for the [CloseComplete] to be returned from the server
        while count > 0 {
            match self.inner.stream.recv().await? {
                message if message.format == BackendMessageFormat::PortalSuspended => {
                    // there was an open portal
                    // this can happen if the last time a statement was used it was not fully executed
                }

                message if message.format == BackendMessageFormat::CloseComplete => {
                    // successfully closed the statement (and freed up the server resources)
                    count -= 1;
                }

                message => {
                    return Err(err_protocol!(
                        "expecting PortalSuspended or CloseComplete but received {:?}",
                        message.format
                    ));
                }
            }
        }

        Ok(())
    }

    pub(super) async fn get_or_prepare(
        &mut self,
        sql: &str,
        parameters: &[PgTypeInfo],
        persistent: bool,
        // optional metadata that was provided by the user, this means they are reusing
        // a statement object
        metadata: Option<Arc<PgStatementMetadata>>,
        resolve_column_origin: bool,
    ) -> Result<(StatementId, Arc<PgStatementMetadata>), Error> {
        self.reclaim_left_statements();
        if let Some(statement) = self.inner.cache_statement.get_mut(sql) {
            return Ok((*statement).clone());
        }
        // Without a cache a named statement would never be closed.
        let persistent = persistent && self.inner.cache_statement.is_enabled();

        let statement = prepare(
            self,
            sql,
            parameters,
            metadata,
            persistent,
            resolve_column_origin,
        )
        .await?;

        if persistent {
            self.remember_statement(sql, statement.0, &statement.1);
        }

        Ok(statement)
    }

    /// Queues for closing, with the next execution's messages, the named statements
    /// earlier prepares left behind: failed or dropped before the server answered their
    /// Parse, or while resolving their types.
    pub(super) fn reclaim_left_statements(&mut self) {
        if let Some(id) = self.inner.parsing.take() {
            self.inner.closing.push(id);
        }
        self.inner.dropped.take_into(&mut self.inner.closing);
    }

    /// Caches a statement the server has parsed; one the cache evicts is closed with the next
    /// execution's messages, not a round trip of its own.
    pub(super) fn remember_statement(
        &mut self,
        sql: &str,
        id: StatementId,
        metadata: &Arc<PgStatementMetadata>,
    ) {
        self.inner.parsing = None;
        if let Some((evicted, _)) = self
            .inner
            .cache_statement
            .insert(sql, (id, Arc::clone(metadata)))
        {
            self.inner.closing.push(evicted);
        }
    }

    /// Drops `sql`'s cached statement, so its next run parses it again; it is closed with the
    /// next execution's messages.
    pub(super) fn forget_statement(&mut self, sql: &str) {
        if let Some((id, _)) = self.inner.cache_statement.remove(sql) {
            self.inner.closing.push(id);
        }
    }

    /// Close the statements evicted from the cache that no execution has
    /// closed yet, in a round trip of their own.
    pub(super) async fn close_evicted(&mut self) -> Result<(), Error> {
        let closing = std::mem::take(&mut self.inner.closing);
        if closing.is_empty() {
            return Ok(());
        }
        for &id in &closing {
            self.inner.stream.write_msg(Close::Statement(id))?;
        }
        self.write_sync();
        self.inner.stream.flush().await?;

        self.wait_for_close_complete(closing.len()).await?;
        self.recv_ready_for_query().await
    }
}
