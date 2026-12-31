//! Terminal event handling
//!
//! This module defines terminal events and event polling for the TUI application.

use crossterm::event::{self, Event as CrosstermEvent, KeyEvent, MouseEvent};
use std::time::Duration;

/// Terminal events
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub enum Event {
    /// Terminal tick (for animations/timers)
    Tick,
    /// Key press
    Key(KeyEvent),
    /// Mouse event
    Mouse(MouseEvent),
    /// Terminal resize
    Resize(u16, u16),
}

/// Wait for something to read, for as long as `patience` or until a signal comes. Fails if the
/// terminal has gone away: crossterm would read its end over and over and never return, so that
/// nothing could be saved any more.
#[cfg(unix)]
fn has_input(terminal: std::os::fd::BorrowedFd<'_>, patience: Duration) -> anyhow::Result<bool> {
    use std::os::fd::AsRawFd;

    let mut asked = libc::pollfd { fd: terminal.as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let ready = unsafe { libc::poll(&mut asked, 1, patience.as_millis() as libc::c_int) };
    if ready > 0 && asked.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        anyhow::bail!("The terminal has gone away");
    }
    Ok(ready > 0)
}

/// Event handler for terminal events
pub struct EventHandler {
    /// Event polling timeout
    tick_rate: Duration,
}

impl EventHandler {
    /// Create a new event handler
    pub fn new(tick_rate: Duration) -> Self {
        Self { tick_rate }
    }

    /// Poll for next event
    pub fn next(&self) -> anyhow::Result<Event> {
        #[cfg(unix)]
        let patience = {
            use std::io::IsTerminal;
            use std::os::fd::AsFd;

            let terminal = std::io::stdin();
            if terminal.is_terminal() {
                has_input(terminal.as_fd(), Duration::ZERO)?;
                // What came with the last event waits in crossterm, and so does a resize
                if !event::poll(Duration::ZERO)? && !has_input(terminal.as_fd(), self.tick_rate)? {
                    return Ok(Event::Tick);
                }
                Duration::ZERO
            } else {
                self.tick_rate
            }
        };
        #[cfg(not(unix))]
        let patience = self.tick_rate;

        if event::poll(patience)? {
            match event::read()? {
                CrosstermEvent::Key(key) => Ok(Event::Key(key)),
                CrosstermEvent::Mouse(mouse) => Ok(Event::Mouse(mouse)),
                CrosstermEvent::Resize(w, h) => Ok(Event::Resize(w, h)),
                _ => Ok(Event::Tick),
            }
        } else {
            Ok(Event::Tick)
        }
    }
}

impl Default for EventHandler {
    fn default() -> Self {
        Self::new(Duration::from_millis(250))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn a_terminal_that_has_gone_away_is_an_error() {
        let (mut terminal, app) = UnixStream::pair().unwrap();
        assert!(!has_input(app.as_fd(), Duration::ZERO).unwrap());
        terminal.write_all(b"q").unwrap();
        assert!(has_input(app.as_fd(), Duration::from_secs(60)).unwrap());
        // Closing isn't enough: a program that another test starts can have a copy
        terminal.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(has_input(app.as_fd(), Duration::from_secs(60)).is_err());
    }
}
