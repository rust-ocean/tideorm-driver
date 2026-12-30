use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use driver_core::sql_str::SqlStr;
use futures_channel::oneshot;
use futures_intrusive::sync::{Mutex, MutexGuard};
use tracing::span::Span;

use driver_core::error::Error;
use driver_core::transaction::{
    begin_statement, commit_ansi_transaction_sql, rollback_ansi_transaction_sql,
};
use driver_core::Either;

use crate::connection::establish::EstablishParams;
use crate::connection::execute;
use crate::connection::rendezvous_oneshot;
use crate::connection::ConnectionState;
use crate::{SqliteArguments, SqliteQueryResult, SqliteRow, SqliteStatement};

use crate::connection::deserialize::{deserialize, serialize, SchemaName, SqliteOwnedBuf};

// Each SQLite connection has a dedicated thread.

pub(crate) struct ConnectionWorker {
    /// Each command goes with its number, counted before it is sent: a send
    /// cancelled after the worker took the command still leaves `is_idle`
    /// exact, since the worker publishes the number of the last one it handled.
    command_tx: flume::Sender<(Command, Span, usize)>,
    sent_commands: usize,
    /// Mutex for locking access to the database.
    pub(crate) shared: Arc<WorkerSharedState>,
}

pub(crate) struct WorkerSharedState {
    transaction_depth: AtomicUsize,
    in_transaction: AtomicBool,
    cached_statements_size: AtomicUsize,
    /// The number of the last command the worker handled, stored after the
    /// transaction state.
    handled_commands: AtomicUsize,
    pub(crate) main_file: Option<PathBuf>,
    pub(crate) conn: Mutex<ConnectionState>,
}

impl WorkerSharedState {
    pub(crate) fn get_transaction_depth(&self) -> usize {
        self.transaction_depth.load(Ordering::Acquire)
    }

    pub(crate) fn transaction_state(&self) -> driver_core::transaction::TransactionState {
        if self.in_transaction.load(Ordering::Acquire) {
            driver_core::transaction::TransactionState::Active
        } else if self.get_transaction_depth() > 0 {
            driver_core::transaction::TransactionState::Aborted
        } else {
            driver_core::transaction::TransactionState::Idle
        }
    }

    pub(super) fn update_transaction_state(&self, handle: &super::ConnectionHandle) {
        self.in_transaction
            .store(handle.in_transaction(), Ordering::Release);
    }

    pub(super) fn ensure_transaction_active(&self) -> Result<(), Error> {
        if self.get_transaction_depth() > 0 && !self.in_transaction.load(Ordering::Acquire) {
            Err(err_protocol!(
                "SQLite ended the transaction automatically; roll back before running statements or committing"
            ))
        } else {
            Ok(())
        }
    }

    pub(crate) fn get_cached_statements_size(&self) -> usize {
        self.cached_statements_size.load(Ordering::Acquire)
    }
}

/// One result or row of a statement, or the error that ended it.
pub(crate) type ExecuteItem = Result<Either<SqliteQueryResult, SqliteRow>, Error>;

enum Command {
    Prepare {
        query: SqlStr,
        tx: oneshot::Sender<Result<SqliteStatement, Error>>,
    },
    Execute {
        query: SqlStr,
        arguments: Option<SqliteArguments>,
        persistent: bool,
        tx: flume::Sender<Vec<ExecuteItem>>,
        limit: Option<usize>,
        /// The most rows one message carries.
        batch: usize,
    },
    Serialize {
        schema: Option<SchemaName>,
        tx: oneshot::Sender<Result<SqliteOwnedBuf, Error>>,
    },
    Deserialize {
        schema: Option<SchemaName>,
        data: SqliteOwnedBuf,
        read_only: bool,
        tx: oneshot::Sender<Result<(), Error>>,
    },
    Begin {
        tx: rendezvous_oneshot::Sender<Result<(), Error>>,
        statement: Option<SqlStr>,
    },
    Commit {
        tx: rendezvous_oneshot::Sender<Result<(), Error>>,
    },
    Rollback {
        tx: Option<rendezvous_oneshot::Sender<Result<(), Error>>>,
    },
    UnlockDb,
    ClearCache {
        tx: oneshot::Sender<()>,
    },
    Ping {
        tx: oneshot::Sender<()>,
    },
    Shutdown {
        tx: oneshot::Sender<()>,
    },
}

impl ConnectionWorker {
    pub(crate) async fn establish(params: EstablishParams) -> Result<Self, Error> {
        let (establish_tx, establish_rx) = oneshot::channel();

        thread::Builder::new()
            .name(params.thread_name.clone())
            .spawn(move || {
                let (command_tx, command_rx) = flume::bounded(params.command_channel_size);

                let conn = match params.establish() {
                    Ok(conn) => conn,
                    Err(e) => {
                        establish_tx.send(Err(e)).ok();
                        return;
                    }
                };

                let shared = Arc::new(WorkerSharedState {
                    transaction_depth: AtomicUsize::new(0),
                    in_transaction: AtomicBool::new(conn.handle.in_transaction()),
                    cached_statements_size: AtomicUsize::new(0),
                    handled_commands: AtomicUsize::new(0),
                    main_file: conn.handle.main_file(),
                    // note: must be fair because in `Command::UnlockDb` we unlock the mutex
                    // and then immediately try to relock it; an unfair mutex would immediately
                    // grant us the lock even if another task is waiting.
                    conn: Mutex::new(conn, true),
                });
                let mut conn = shared.conn.try_lock().unwrap();

                if establish_tx
                    .send(Ok(Self {
                        command_tx,
                        sent_commands: 0,
                        shared: Arc::clone(&shared),
                    }))
                    .is_err()
                {
                    return;
                }

                // If COMMIT or ROLLBACK is processed but not acknowledged, there would be another
                // ROLLBACK sent when the `Transaction` drops. We need to ignore it otherwise we
                // would rollback an already completed transaction.
                let mut ignore_next_start_rollback = false;

                let mut handled = 0usize;
                loop {
                    shared.update_transaction_state(&conn.handle);
                    shared.handled_commands.store(handled, Ordering::Release);
                    let Ok((cmd, span, number)) = command_rx.recv() else {
                        break;
                    };
                    handled = number;
                    let _guard = span.enter();
                    match cmd {
                        Command::Prepare { query, tx } => {
                            tx.send(shared.ensure_transaction_active().and_then(|_| prepare(&mut conn, query))).ok();

                            // This may issue an unnecessary write on failure,
                            // but it doesn't matter in the grand scheme of things.
                            update_cached_statements_size(
                                &conn,
                                &shared.cached_statements_size,
                            );
                        }
                        Command::Execute {
                            query,
                            arguments,
                            persistent,
                            tx,
                            limit,
                            batch,
                        } => {
                            let iter = match execute::iter(&mut conn, &shared, query, arguments, persistent)
                            {
                                Ok(iter) => iter,
                                Err(e) => {
                                    tx.send(vec![Err(e)]).ok();
                                    continue;
                                }
                            };

                            // Rows go out in messages of 1, 2, 4, .. up to `batch` rows: the
                            // first row is not held back, and a long result pays for one
                            // channel handoff per batch instead of one per row.
                            let mut iter = iter;
                            let mut rows = Vec::with_capacity(1);
                            let mut size = 1;
                            let mut rows_returned = 0;
                            let mut limited = false;
                            for res in iter.by_ref() {
                                let last = match &res {
                                    Err(_) => true,
                                    Ok(Either::Right(_)) => {
                                        rows_returned += 1;
                                        limited = limit.is_some_and(|limit| rows_returned >= limit);
                                        limited
                                    }
                                    Ok(Either::Left(_)) => false,
                                };
                                rows.push(res);
                                if last {
                                    break;
                                }
                                if rows.len() >= size {
                                    size = (size * 2).min(batch);
                                    let full = std::mem::replace(&mut rows, Vec::with_capacity(size));
                                    if tx.send(full).is_err() {
                                        break;
                                    }
                                }
                            }
                            // A statement stopped at the limit can still fail to commit: that
                            // error replaces the last row.
                            if let Some(Err(error)) = limited.then(|| iter.finish()) {
                                rows.pop();
                                rows.push(Err(error));
                            }
                            drop(iter);
                            update_cached_statements_size(&conn, &shared.cached_statements_size);
                            // Handled before the end of the result reaches the caller, so a
                            // pool takes the connection back at once (the iterator's drop
                            // published the transaction state).
                            shared.handled_commands.store(handled, Ordering::Release);
                            if !rows.is_empty() {
                                let _ = tx.send(rows);
                            }
                        }
                        Command::Begin { tx, statement } => {
                            if let Err(error) = shared.ensure_transaction_active() {
                                tx.blocking_send(Err(error)).ok();
                                continue;
                            }
                            let depth = shared.transaction_depth.load(Ordering::Acquire);

                            let is_custom_statement = statement.is_some();
                            let statement = match begin_statement(depth, statement) {
                                Ok(statement) => statement,
                                Err(error) => {
                                    if tx.blocking_send(Err(error)).is_err() {
                                        break;
                                    }
                                    continue;
                                },
                            };
                            let res =
                                conn.handle
                                    .exec(statement.as_str())
                                    .and_then(|res| {
                                        if is_custom_statement && !conn.handle.in_transaction() {
                                            return Err(Error::BeginFailed)
                                        }

                                        shared.transaction_depth.fetch_add(1, Ordering::Release);

                                        Ok(res)
                                    });
                            shared.update_transaction_state(&conn.handle);
                            let res_ok = res.is_ok();

                            if tx.blocking_send(res).is_err() && res_ok {
                                // The BEGIN was processed but not acknowledged. This means no
                                // `Transaction` was created and so there is no way to commit /
                                // rollback this transaction. We need to roll it back
                                // immediately otherwise it would remain started forever.
                                if let Err(error) = conn
                                    .handle
                                    .exec(rollback_ansi_transaction_sql(depth + 1).as_str())
                                    .map(|_| {
                                        shared.transaction_depth.fetch_sub(1, Ordering::Release);
                                    })
                                {
                                    // The rollback failed. To prevent leaving the connection
                                    // in an inconsistent state we shutdown this worker which
                                    // causes any subsequent operation on the connection to fail.
                                    tracing::error!(%error, "failed to rollback cancelled transaction");
                                    break;
                                }
                                shared.update_transaction_state(&conn.handle);
                            }
                        }
                        Command::Commit { tx } => {
                            let depth = shared.transaction_depth.load(Ordering::Acquire);

                            let res = if depth > 0 {
                                shared.ensure_transaction_active().and_then(|_| conn.handle
                                    .exec(commit_ansi_transaction_sql(depth).as_str()))
                                    .map(|_| {
                                        shared.transaction_depth.fetch_sub(1, Ordering::Release);
                                    })
                            } else {
                                Ok(())
                            };
                            shared.update_transaction_state(&conn.handle);
                            // handled before the caller hears of it, as an execute is
                            shared.handled_commands.store(handled, Ordering::Release);
                            let res_ok = res.is_ok();

                            if tx.blocking_send(res).is_err() && res_ok {
                                // The COMMIT was processed but not acknowledged. This means that
                                // the `Transaction` doesn't know it was committed and will try to
                                // rollback on drop. We need to ignore that rollback.
                                ignore_next_start_rollback = true;
                            }
                        }
                        Command::Rollback { tx } => {
                            if ignore_next_start_rollback && tx.is_none() {
                                ignore_next_start_rollback = false;
                                continue;
                            }

                            let depth = shared.transaction_depth.load(Ordering::Acquire);

                            let res = if depth > 0 {
                                (if conn.handle.in_transaction() {
                                    conn.handle.exec(rollback_ansi_transaction_sql(depth).as_str())
                                } else {
                                    Ok(())
                                })
                                    .map(|_| {
                                        shared.transaction_depth.fetch_sub(1, Ordering::Release);
                                    })
                            } else if conn.handle.in_transaction() {
                                conn.handle.exec("ROLLBACK")
                            } else {
                                Ok(())
                            };

                            shared.update_transaction_state(&conn.handle);
                            shared.handled_commands.store(handled, Ordering::Release);
                            let res_ok = res.is_ok();

                            if let Some(tx) = tx {
                                if tx.blocking_send(res).is_err() && res_ok {
                                    // The ROLLBACK was processed but not acknowledged. This means
                                    // that the `Transaction` doesn't know it was rolled back and
                                    // will try to rollback again on drop. We need to ignore that
                                    // rollback.
                                    ignore_next_start_rollback = true;
                                }
                            }
                        }
                        Command::Serialize { schema, tx } => {
                            tx.send(serialize(&mut conn, schema.as_ref())).ok();
                        }
                        Command::Deserialize { schema, data, read_only, tx } => {
                            tx.send(deserialize(&mut conn, schema.as_ref(), data, read_only)).ok();
                        }
                        Command::ClearCache { tx } => {
                            conn.statements.clear();
                            update_cached_statements_size(&conn, &shared.cached_statements_size);
                            tx.send(()).ok();
                        }
                        Command::UnlockDb => {
                            drop(conn);
                            conn = futures_executor::block_on(shared.conn.lock());
                        }
                        Command::Ping { tx } => {
                            tx.send(()).ok();
                        }
                        Command::Shutdown { tx } => {
                            // drop the connection references before sending confirmation
                            // and ending the command loop
                            drop(conn);
                            drop(shared);
                            let _ = tx.send(());
                            return;
                        }
                    }
                }
            })?;

        establish_rx.await.map_err(|_| Error::WorkerCrashed)?
    }

    pub(crate) async fn prepare(&mut self, query: SqlStr) -> Result<SqliteStatement, Error> {
        self.oneshot_cmd(|tx| Command::Prepare { query, tx })
            .await?
    }

    pub(crate) async fn execute(
        &mut self,
        query: SqlStr,
        args: Option<SqliteArguments>,
        chan_size: usize,
        persistent: bool,
        limit: Option<usize>,
    ) -> Result<flume::Receiver<Vec<ExecuteItem>>, Error> {
        // `chan_size` rows at most wait in the channel, in messages of up to 64
        let batch = chan_size.clamp(1, 64);
        let (tx, rx) = flume::bounded(chan_size / batch);

        self.send(Command::Execute {
            query,
            arguments: args,
            persistent,
            tx,
            limit,
            batch,
        })
        .await?;

        Ok(rx)
    }

    pub(crate) async fn begin(&mut self, statement: Option<SqlStr>) -> Result<(), Error> {
        self.oneshot_cmd_with_ack(|tx| Command::Begin { tx, statement })
            .await?
    }

    pub(crate) async fn commit(&mut self) -> Result<(), Error> {
        self.oneshot_cmd_with_ack(|tx| Command::Commit { tx })
            .await?
    }

    pub(crate) async fn rollback(&mut self) -> Result<(), Error> {
        self.oneshot_cmd_with_ack(|tx| Command::Rollback { tx: Some(tx) })
            .await?
    }

    pub(crate) fn start_rollback(&mut self) -> Result<(), Error> {
        self.sent_commands = self.sent_commands.wrapping_add(1);
        let command = (
            Command::Rollback { tx: None },
            Span::current(),
            self.sent_commands,
        );
        self.command_tx
            .send(command)
            .map_err(|_| Error::WorkerCrashed)
    }

    /// Whether the worker has handled every command sent to it, so the transaction
    /// state it published is current.
    pub(crate) fn is_idle(&self) -> bool {
        self.shared.handled_commands.load(Ordering::Acquire) == self.sent_commands
    }

    async fn send(&mut self, command: Command) -> Result<(), Error> {
        self.sent_commands = self.sent_commands.wrapping_add(1);
        self.command_tx
            .send_async((command, Span::current(), self.sent_commands))
            .await
            .map_err(|_| Error::WorkerCrashed)
    }

    pub(crate) async fn ping(&mut self) -> Result<(), Error> {
        self.oneshot_cmd(|tx| Command::Ping { tx }).await
    }

    pub(crate) async fn deserialize(
        &mut self,
        schema: Option<SchemaName>,
        data: SqliteOwnedBuf,
        read_only: bool,
    ) -> Result<(), Error> {
        self.oneshot_cmd(|tx| Command::Deserialize {
            schema,
            data,
            read_only,
            tx,
        })
        .await?
    }

    pub(crate) async fn serialize(
        &mut self,
        schema: Option<SchemaName>,
    ) -> Result<SqliteOwnedBuf, Error> {
        self.oneshot_cmd(|tx| Command::Serialize { schema, tx })
            .await?
    }

    async fn oneshot_cmd<F, T>(&mut self, command: F) -> Result<T, Error>
    where
        F: FnOnce(oneshot::Sender<T>) -> Command,
    {
        let (tx, rx) = oneshot::channel();

        self.send(command(tx)).await?;

        rx.await.map_err(|_| Error::WorkerCrashed)
    }

    async fn oneshot_cmd_with_ack<F, T>(&mut self, command: F) -> Result<T, Error>
    where
        F: FnOnce(rendezvous_oneshot::Sender<T>) -> Command,
    {
        let (tx, rx) = rendezvous_oneshot::channel();

        self.send(command(tx)).await?;

        rx.recv().await.map_err(|_| Error::WorkerCrashed)
    }

    pub(crate) async fn clear_cache(&mut self) -> Result<(), Error> {
        self.oneshot_cmd(|tx| Command::ClearCache { tx }).await
    }

    pub(crate) async fn unlock_db(&mut self) -> Result<MutexGuard<'_, ConnectionState>, Error> {
        self.sent_commands = self.sent_commands.wrapping_add(1);
        let (guard, res) = futures_util::future::join(
            // we need to join the wait queue for the lock before we send the message
            self.shared.conn.lock(),
            self.command_tx
                .send_async((Command::UnlockDb, Span::current(), self.sent_commands)),
        )
        .await;

        res.map_err(|_| Error::WorkerCrashed)?;
        Ok(guard)
    }

    /// Send a command to the worker to shut down the processing thread.
    ///
    /// A `WorkerCrashed` error may be returned if the thread has already stopped.
    pub(crate) fn shutdown(&mut self) -> impl Future<Output = Result<(), Error>> {
        let (tx, rx) = oneshot::channel();

        let send_res = self
            .command_tx
            .send((
                Command::Shutdown { tx },
                Span::current(),
                self.sent_commands,
            ))
            .map_err(|_| Error::WorkerCrashed);

        async move {
            send_res?;

            // wait for the response
            rx.await.map_err(|_| Error::WorkerCrashed)
        }
    }
}

fn prepare(conn: &mut ConnectionState, query: SqlStr) -> Result<SqliteStatement, Error> {
    // prepare statement object (or checkout from cache)
    let statement = conn.statements.get(query.as_str(), true)?;

    let mut parameters = 0;
    let mut columns = None;
    let mut column_names = None;

    while let Some(statement) = statement.prepare_next(&mut conn.handle)? {
        parameters += statement.handle.bind_parameter_count();

        // the first non-empty statement is chosen as the statement we pull columns from
        if !statement.columns.is_empty() && columns.is_none() {
            columns = Some(Arc::clone(statement.columns));
            column_names = Some(Arc::clone(statement.column_names));
        }
    }

    Ok(SqliteStatement {
        sql: query,
        columns: columns.unwrap_or_default(),
        column_names: column_names.unwrap_or_default(),
        parameters,
    })
}

fn update_cached_statements_size(conn: &ConnectionState, size: &AtomicUsize) {
    size.store(conn.statements.len(), Ordering::Release);
}
