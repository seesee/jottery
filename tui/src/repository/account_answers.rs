//! What the user has answered about an account that this device is connected to, for as long as the
//! question stands. By account, so that another one is asked about afresh.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The upgrade is for later, and is offered in Settings only
    OfferPutOff,
    /// Nothing is uploaded to the emptied account until they say so
    KeepPaused,
    /// They have stopped a move, so it doesn't go on by itself
    MoveStopped,
}

impl Answer {
    fn column(self) -> &'static str {
        match self {
            Answer::OfferPutOff => "offer_put_off",
            Answer::KeepPaused => "is_paused",
            Answer::MoveStopped => "move_stopped",
        }
    }
}

pub struct AccountAnswers<'a> {
    conn: &'a Connection,
}

impl<'a> AccountAnswers<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self { conn }
    }

    pub fn has(&self, user_id: &str, answer: Answer) -> Result<bool> {
        let found: Option<bool> = self.conn
            .query_row(&format!("SELECT {} FROM account_answers WHERE user_id = ?1", answer.column()), [user_id], |row| row.get(0))
            .optional()?;
        Ok(found.unwrap_or(false))
    }

    /// Nothing is written if it is so already.
    pub fn set(&self, user_id: &str, answer: Answer, is_so: bool) -> Result<()> {
        if self.has(user_id, answer)? != is_so {
            let column = answer.column();
            self.conn.execute(
                &format!("INSERT INTO account_answers (user_id, {column}) VALUES (?1, ?2) ON CONFLICT (user_id) DO UPDATE SET {column} = ?2"),
                params![user_id, is_so],
            )?;
        }
        Ok(())
    }
}
