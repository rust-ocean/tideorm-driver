use std::collections::BTreeMap;
use std::fmt::{self, Debug, Formatter};
use std::future::Future;
use std::sync::Arc;

use crate::HashMap;

use crate::common::StatementCache;
use crate::error::Error;
use crate::ext::ustr::UStr;
use crate::io::StatementId;
use crate::message::{BackendMessageFormat, CopyFail, Query, ReadyForQuery, Terminate};
use crate::statement::PgStatementMetadata;
use crate::types::Oid;
use crate::{PgConnectOptions, PgTypeInfo, Postgres};
use driver_core::transaction::TransactionState;

pub(crate) use driver_core::connection::*;

pub use self::server::PgServer;
pub use self::stream::PgStream;

mod establish;
mod executor;
mod prepare;
mod resolve;
mod sasl;
mod server;
mod stream;
mod tls;

/// A connection to a PostgreSQL database.
///
/// See [`PgConnectOptions`] for connection URL reference.
pub struct PgConnection {
    pub(crate) inner: Box<PgConnectionInner>,
}

pub struct PgConnectionInner {
    // underlying TCP or UDS stream,
    // wrapped in a potentially TLS stream,
    // wrapped in a buffered stream
    pub(crate) stream: PgStream,

    // sequence of statement IDs for use in preparing statements
    // in PostgreSQL, the statement is prepared to a user-supplied identifier
    next_statement_id: StatementId,

    // cache statement by query string to the id and columns
    cache_statement: StatementCache<(StatementId, Arc<PgStatementMetadata>)>,

    // statements evicted from the cache and not closed on the server yet
    closing: Vec<StatementId>,

    // a named statement whose Parse is in flight; if its prepare fails or is
    // dropped before reading the server's answer, the next prepare closes it
    parsing: Option<StatementId>,

    // named statements whose prepare was dropped while it resolved their types;
    // the next execution or prepare closes them
    dropped: Arc<prepare::DroppedStatements>,

    // cache user-defined types by id <-> info
    cache_type_info: HashMap<Oid, PgTypeInfo>,
    cache_type_oid: HashMap<UStr, Oid>,
    cache_elem_type_to_array: HashMap<Oid, Oid>,
    cache_table_data: HashMap<Oid, TableData>,

    // number of ReadyForQuery messages that we are currently expecting
    pub(crate) pending_ready_for_query_count: usize,

    // depth of the transactions and savepoints this connection has begun
    pub(crate) transaction_depth: usize,

    // advisory unlocks not sent yet: a failed transaction refuses them, and the session would
    // keep the lock
    pub(crate) unlocks: Vec<String>,
}

pub(crate) struct TableData {
    table_name: Arc<str>,
    /// Attribute number -> name.
    columns: BTreeMap<i16, Arc<str>>,
}

impl PgConnection {
    /// the version number of the server in `libpq` format
    pub fn server_version_num(&self) -> Option<u32> {
        self.inner.stream.server_version_num
    }

    /// The server this connection reached, as the parameters it reported
    /// when the connection opened named it.
    pub fn server(&self) -> PgServer {
        self.inner.stream.server
    }

    // will return when the connection is ready for another query
    pub(crate) async fn wait_until_ready(&mut self) -> Result<(), Error> {
        if !self.inner.stream.write_buffer_mut().is_empty() {
            self.inner.stream.flush().await?;
        }

        while self.inner.pending_ready_for_query_count > 0 {
            let message = self.inner.stream.recv().await?;

            match message.format {
                BackendMessageFormat::ReadyForQuery => self.handle_ready_for_query()?,
                // a `COPY .. FROM STDIN` whose caller went away before sending any data:
                // the server waits for the data until the copy ends
                BackendMessageFormat::CopyInResponse => {
                    self.inner
                        .stream
                        .send(CopyFail::new("COPY abandoned before its data was sent"))
                        .await?;
                }
                _ => {}
            }
        }

        Ok(())
    }

    /// [`wait_until_ready`][Self::wait_until_ready] before a new statement. The replies still
    /// pending are those of statements no one awaits (a stream dropped part-way, a cancelled
    /// call, a queued rollback), so an error the server sent in one is that statement's, not
    /// the new one's; the `ReadyForQuery` after it still records the transaction's state.
    pub(crate) async fn drain_abandoned(&mut self) -> Result<(), Error> {
        self.drain_replies().await?;

        while self.inner.stream.transaction_state != TransactionState::Failed {
            let Some(unlock) = self.inner.unlocks.pop() else {
                break;
            };
            self.queue_simple_query(&unlock)?;
            self.drain_replies().await?;
        }

        Ok(())
    }

    async fn drain_replies(&mut self) -> Result<(), Error> {
        loop {
            match self.wait_until_ready().await {
                Err(Error::Database(_)) => {}
                done => return done,
            }
        }
    }

    pub(crate) async fn recv_ready_for_query(&mut self) -> Result<(), Error> {
        let message = self.inner.stream.recv().await?;
        // a later `COPY .. FROM STDIN` in the same query string
        if message.format == BackendMessageFormat::CopyInResponse {
            return Err(self.refuse_copy_in().await);
        }
        let _: ReadyForQuery = message.decode()?;

        self.inner.pending_ready_for_query_count -= 1;

        Ok(())
    }

    /// Ends a `COPY .. FROM STDIN` that has no data to send and reads the rest of its reply, so
    /// the connection stays usable. Returns the error for the caller.
    pub(crate) async fn refuse_copy_in(&mut self) -> Error {
        let fail = CopyFail::new("COPY FROM STDIN was run as a plain statement");
        let ended = match self.inner.stream.send(fail).await {
            Ok(()) => self.drain_abandoned().await,
            Err(error) => Err(error),
        };
        ended.err().unwrap_or_else(|| {
            Error::InvalidArgument(
                "`COPY .. FROM STDIN` takes its data through `copy_in_raw`; it cannot run as a \
                 statement"
                    .into(),
            )
        })
    }

    /// Counts a `ReadyForQuery` the stream has received; the stream already
    /// read the transaction status from it.
    #[inline(always)]
    fn handle_ready_for_query(&mut self) -> Result<(), Error> {
        self.inner.pending_ready_for_query_count = self
            .inner
            .pending_ready_for_query_count
            .checked_sub(1)
            .ok_or_else(|| err_protocol!("received more ReadyForQuery messages than expected"))?;

        Ok(())
    }

    /// Queue a simple query (not prepared) to execute the next time this connection is used.
    ///
    /// Used for rolling back transactions and releasing advisory locks.
    #[inline(always)]
    pub(crate) fn queue_simple_query(&mut self, query: &str) -> Result<(), Error> {
        self.inner.stream.write_msg(Query(query))?;
        self.inner.pending_ready_for_query_count += 1;

        Ok(())
    }

    pub(crate) fn in_transaction(&self) -> bool {
        self.inner.stream.transaction_state == TransactionState::Active
    }
}

impl Debug for PgConnection {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgConnection").finish()
    }
}

impl Connection for PgConnection {
    type Database = Postgres;

    type Options = PgConnectOptions;

    async fn close(mut self) -> Result<(), Error> {
        // The normal, graceful termination procedure is that the frontend sends a Terminate
        // message and immediately closes the connection.

        // On receipt of this message, the backend closes the
        // connection and terminates.
        self.inner.stream.send(Terminate).await?;
        self.inner.stream.shutdown().await?;

        Ok(())
    }

    async fn close_hard(mut self) -> Result<(), Error> {
        self.inner.stream.shutdown().await?;

        Ok(())
    }

    async fn ping(&mut self) -> Result<(), Error> {
        // The simplest call-and-response that's possible.
        self.write_sync();
        self.drain_abandoned().await
    }

    fn cached_statements_size(&self) -> usize {
        self.inner.cache_statement.len()
    }

    async fn clear_cached_statements(&mut self) -> Result<(), Error> {
        self.inner.cache_type_oid.clear();

        self.drain_abandoned().await?;

        while let Some((id, _)) = self.inner.cache_statement.remove_lru() {
            self.inner.closing.push(id);
        }
        self.close_evicted().await
    }

    fn shrink_buffers(&mut self) {
        self.inner.stream.shrink_buffers();
    }

    #[doc(hidden)]
    fn flush(&mut self) -> impl Future<Output = Result<(), Error>> + Send + '_ {
        self.drain_abandoned()
    }

    #[doc(hidden)]
    fn is_flushed(&self) -> bool {
        self.inner.pending_ready_for_query_count == 0
            && self.inner.stream.write_buffer().is_empty()
            && self.inner.unlocks.is_empty()
    }
}

// Implement `AsMut<Self>` so that `PgConnection` can be wrapped in
// a `PgAdvisoryLockGuard`.
impl AsMut<PgConnection> for PgConnection {
    fn as_mut(&mut self) -> &mut PgConnection {
        self
    }
}
