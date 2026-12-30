//! Slow scans must not serialize nonce admission and every write behind them.
//! Only reads use these bounded slots. The lease and all changes stay on the
//! original session. Never hold the lease while waiting for a slot.
use super::{bad, session, Authority, Result};
use crate::AppError;
use postgres::{
    types::{ToSql, Type},
    Client, IsolationLevel, Row, Transaction,
};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

struct Idle {
    client: Client,
    since: Instant,
    used_for_download: bool,
}

pub(super) struct Readers {
    idle: Mutex<Vec<Option<Idle>>>,
    available: Condvar,
}

impl Readers {
    pub(super) fn new() -> Self {
        Self {
            // Even when both transfer slots stream exports, an interactive
            // read can still use a separate snapshot.
            idle: Mutex::new(
                (0..=crate::server::transport::MAX_TRANSFERS)
                    .map(|_| None)
                    .collect(),
            ),
            available: Condvar::new(),
        }
    }

    fn take(self: &Arc<Self>, prefer_download: bool) -> Result<Reader> {
        let idle = self.idle.lock().map_err(|_| bad("reader lock failed"))?;
        let (mut idle, _) = self
            .available
            .wait_timeout_while(idle, Duration::from_secs(10), |slots| slots.is_empty())
            .map_err(|_| bad("reader lock failed"))?;
        // The driver can retain a large bytea receive buffer per connection.
        // Reuse it when idle, without reserving a reader or waiting for it.
        let preferred = if prefer_download {
            idle.iter()
                .rposition(|entry| entry.as_ref().is_some_and(|s| s.used_for_download))
        } else {
            None
        };
        let previous = match preferred {
            Some(index) => idle.remove(index),
            None => idle
                .pop()
                .ok_or_else(|| AppError::Busy("PostgreSQL readers are busy".into()))?,
        };
        drop(idle);
        let mut slot = Reader {
            readers: self.clone(),
            client: None,
            used_for_download: false,
        };
        if let Some(Idle {
            mut client,
            since,
            used_for_download,
        }) = previous
        {
            // The synchronous driver may not see an idle disconnect until
            // the next round trip. Probe before any request work, outside the
            // pool lock. Keep hot reads free of an extra network round trip.
            if !client.is_closed()
                && (since.elapsed() < Duration::from_secs(1) || client.check_connection().is_ok())
            {
                slot.used_for_download = used_for_download;
                slot.client = Some(client);
            }
        }
        Ok(slot)
    }
}

/// A failed connection attempt, query or unwinding worker always returns
/// capacity. A client is returned only after the operation has completed.
pub(in crate::server) struct Reader {
    readers: Arc<Readers>,
    client: Option<Client>,
    used_for_download: bool,
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Ok(mut idle) = self.readers.idle.lock() {
            idle.push(self.client.take().map(|client| Idle {
                client,
                since: Instant::now(),
                used_for_download: self.used_for_download,
            }));
            self.readers.available.notify_one();
        }
    }
}

impl Authority {
    pub(super) fn import_snapshot(&self, tx: &mut Transaction<'_>) -> Result<()> {
        // SET TRANSACTION requires a literal, and rejects a different database.
        let mut writer = self.lock_conn()?;
        let mut snapshot = writer.client.build_transaction().read_only(true).start()?;
        let token: String = snapshot
            .query_typed_one("SELECT pg_export_snapshot()", &[])?
            .try_get(0)?;
        if token.is_empty() || !token.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
            return Err(bad("invalid PostgreSQL export snapshot identifier"));
        }
        tx.batch_execute(&format!("SET TRANSACTION SNAPSHOT '{token}'"))?;
        snapshot.commit()?;
        Ok(())
    }

    fn new_reader(&self) -> Result<Client> {
        let mut db = session(&self.config)?;
        db.batch_execute("SET application_name='tasks-reader'; SET default_transaction_read_only=on;
            SET default_transaction_isolation='repeatable read'; SET idle_in_transaction_session_timeout='30s'")?;
        // Check a new connection against the leased authority once. PostgreSQL
        // sessions cannot change databases and session() pinned the schema.
        let mut tx = db
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()?;
        self.import_snapshot(&mut tx)?;
        let identity: String = tx
            .query_typed_one(
                "SELECT server_id FROM server_identity WHERE singleton=1",
                &[],
            )?
            .try_get(0)?;
        if identity != self.server_id.to_string() {
            return Err(bad("reader connected to a different authority"));
        }
        tx.commit()?;
        Ok(db)
    }

    pub(in crate::server) fn reader(&self) -> Result<Reader> {
        self.ready_reader(self.readers.take(false)?)
    }

    pub(super) fn prefer_download_reader(&self) -> Result<Reader> {
        self.ready_reader(self.readers.take(true)?)
    }

    pub(super) fn download_reader(&self) -> Result<Reader> {
        let mut reader = self.prefer_download_reader()?;
        reader.used_for_download = true;
        Ok(reader)
    }

    fn ready_reader(&self, mut slot: Reader) -> Result<Reader> {
        if slot.client.is_none() {
            slot.client = Some(self.new_reader()?);
        }
        Ok(slot)
    }

    /// One statement already has a consistent snapshot. Return the slot
    /// before assembling the response, without a separate BEGIN or COMMIT.
    pub(in crate::server) fn read_rows(
        &self,
        sql: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>> {
        self.reader()?.run(|db| Ok(db.query_typed(sql, params)?))
    }
}

impl Reader {
    pub(in crate::server) fn run<T>(
        mut self,
        work: impl FnOnce(&mut Client) -> Result<T>,
    ) -> Result<T> {
        let mut db = self
            .client
            .take()
            .ok_or_else(|| bad("reader unavailable"))?;
        let result = work(&mut db);
        // Keep ordinary validation failures cheap. Discard a failed session
        // rather than reissuing any part of the request on a new snapshot.
        if !db.is_closed() && !matches!(result, Err(AppError::Database(_))) {
            self.client = Some(db);
        }
        result
    }
}
