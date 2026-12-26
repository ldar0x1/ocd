//! The durable doorbell (`core/src/session/doorbell.ts`, 2.6.7 #67630): whether a session owes a drain.
//!
//! `session_inbox` holds unpromoted content; `(time_suspended, doorbell)` holds the session's operational state:
//!
//! ```text
//!   time_suspended  doorbell
//!   NULL            0         idle
//!   NULL            1         ringing: owes a drain nobody has claimed yet
//!   set             0         draining
//!   set             1         draining, with a coalesced wake for one more drain
//! ```
//!
//! Work moves between the two columns inside one SQLite transaction, so a crash at any point leaves either a claim
//! (resumed on restart) or a ringing doorbell (poked on restart). Nothing here lives in memory, and no write touches
//! `time_updated`: operational bookkeeping never reorders the session list.
//!
//! These are flat statements on the caller's connection: callers that read and write ([`take`],
//! [`claim_and_take`]) run them inside a transaction they own, begun IMMEDIATE: in WAL mode a deferred transaction
//! that reads first fails at once with "database is locked" when another connection commits before it writes.

use rusqlite::{params, Connection, OptionalExtension};

/// Records work that needs a drain. A reverted session may ring: the doorbell stays muted until the revert clears
/// (or is cleared itself when the revert commits).
pub fn ring(c: &Connection, session: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE session_v2 SET doorbell = 1 WHERE id = ?", [session])?;
    Ok(())
}

/// Whether the doorbell rings, without taking it. Muted while reverted.
pub fn peek(c: &Connection, session: &str) -> rusqlite::Result<bool> {
    Ok(c
        .query_row("SELECT 1 FROM session_v2 WHERE id = ? AND doorbell = 1 AND revert IS NULL", [session], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Clears the doorbell for a drain that already holds the claim; whether it rang.
pub fn take(c: &Connection, session: &str) -> rusqlite::Result<bool> {
    Ok(c.execute("UPDATE session_v2 SET doorbell = 0 WHERE id = ? AND doorbell = 1 AND revert IS NULL", [session])? > 0)
}

/// Moves the doorbell into a claim: sets `time_suspended` when unclaimed and takes the doorbell, atomically with
/// `session.execution.started`. An unforced start that takes nothing claims nothing: it was silenced and rolls back.
pub fn claim_and_take(c: &Connection, session: &str, time: i64) -> rusqlite::Result<bool> {
    Ok(c.execute(
        "UPDATE session_v2 SET time_suspended = coalesce(time_suspended, ?1), doorbell = 0 \
         WHERE id = ?2 AND doorbell = 1 AND revert IS NULL",
        params![time, session],
    )? > 0)
}

/// Silences the doorbell.
pub fn silence(c: &Connection, session: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE session_v2 SET doorbell = 0 WHERE id = ?", [session])?;
    Ok(())
}

/// Drops claim, resume accounting and doorbell for a session nobody will ever drain again.
pub fn abandon(c: &Connection, session: &str) -> rusqlite::Result<()> {
    c.execute("UPDATE session_v2 SET time_suspended = NULL, resume_attempts = 0, doorbell = 0 WHERE id = ?", [session])?;
    Ok(())
}

/// Unclaimed sessions whose doorbell is set, optionally including ones muted by a staged revert.
pub fn list_ringing(c: &Connection, include_muted: bool) -> rusqlite::Result<Vec<String>> {
    let sql = if include_muted {
        "SELECT id FROM session_v2 WHERE doorbell = 1 AND time_suspended IS NULL"
    } else {
        "SELECT id FROM session_v2 WHERE doorbell = 1 AND time_suspended IS NULL AND revert IS NULL"
    };
    let mut s = c.prepare(sql)?;
    let rows = s.query_map([], |r| r.get(0))?.collect();
    rows
}

/// Whether the session's doorbell column is set, muted or not (tests and diagnostics).
pub fn rung(c: &Connection, session: &str) -> rusqlite::Result<bool> {
    Ok(c.query_row("SELECT doorbell FROM session_v2 WHERE id = ?", [session], |r| r.get::<_, i64>(0)).optional()? == Some(1))
}

/// `transferWakeOnRestart` (restart.ts): older binaries (opencode before 2.6.7, ocd 0.6.x) still mark restarts
/// with `session_inbox.wake_on_restart` and ignore `session_v2.doorbell`, and they may share the database. Every boot
/// moves any marks they wrote into doorbells before recovering anything, as migration 79 did once.
pub fn transfer_wake_on_restart(db: &oc_storage::Database) -> anyhow::Result<()> {
    db.immediate(|c| {
        c.execute(
            "UPDATE session_v2 SET doorbell = 1 WHERE id IN (SELECT session_id FROM session_inbox WHERE wake_on_restart = 1)",
            [],
        )?;
        c.execute("UPDATE session_inbox SET wake_on_restart = 0 WHERE wake_on_restart = 1", [])?;
        Ok(())
    })
}

/// `silenceIdle` (execution.ts): clears a ringing doorbell when the inbox has nothing for it to drain, in one
/// transaction so an admission either lands before the check (and keeps it ringing) or rings again after it. Returns
/// whether it silenced the doorbell.
pub fn silence_idle(db: &oc_storage::Database, session: &str) -> anyhow::Result<bool> {
    db.immediate(|c| {
        if !peek(c, session)? {
            return Ok(false);
        }
        if crate::inbox::boundary(c, session, crate::inbox::Reach::Input)? != crate::inbox::Boundary::Empty {
            return Ok(false);
        }
        silence(c, session)?;
        Ok(true)
    })
}

/// The coordinator's doorbell kept in SQLite (`execution.ts`'s `doorbell`). `take` runs in a transaction with the
/// execution's `live` check, serialized with a stop's (see [`crate::app::App::stop_execution`]): a stop either
/// precedes the take (and the doorbell is the stop's) or follows it (and the taken work belongs to the stopped
/// intent).
pub struct Durable(pub oc_storage::Database);

impl crate::coordinator::Doorbell for Durable {
    fn ring(&self, key: &str) {
        if let Err(error) = self.0.with(|c| ring(c, key)) {
            tracing::error!(sessionID = key, %error, "failed to ring the session doorbell");
        }
    }

    fn peek(&self, key: &str) -> bool {
        self.0.with(|c| peek(c, key)).unwrap_or_else(|error| {
            tracing::error!(sessionID = key, %error, "failed to check the session doorbell");
            false
        })
    }

    fn take(&self, key: &str, live: &dyn Fn() -> bool) -> bool {
        self.0.immediate(|c| Ok(live() && take(c, key)?)).unwrap_or_else(|error| {
            tracing::error!(sessionID = key, %error, "failed to take the session doorbell");
            false
        })
    }
}
