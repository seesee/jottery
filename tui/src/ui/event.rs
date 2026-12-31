//! Terminal event handling
//!
//! This module defines terminal events and event polling for the TUI application.

use crossterm::event::{self, Event as CrosstermEvent, KeyEvent, MouseEvent};
#[cfg(unix)]
use std::os::fd::{AsRawFd, BorrowedFd};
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
fn has_input(terminal: BorrowedFd<'_>, patience: Duration) -> anyhow::Result<bool> {
    let revents = poll(terminal, libc::POLLIN, patience);
    if revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        anyhow::bail!("The terminal has gone away");
    }
    Ok(revents != 0)
}

/// `poll(2)`, for one descriptor. Gives what it says of that, or 0.
#[cfg(unix)]
fn poll(terminal: BorrowedFd<'_>, events: libc::c_short, patience: Duration) -> libc::c_short {
    let mut asked = libc::pollfd { fd: terminal.as_raw_fd(), events, revents: 0 };
    let ready = unsafe { libc::poll(&mut asked, 1, patience.as_millis() as libc::c_int) };
    #[cfg(test)]
    if ready == 0 {
        tests::WAITED.set(tests::WAITED.get() + patience);
    }
    if ready > 0 { asked.revents } else { 0 }
}

/// Whether crossterm has an event, once there is one or `patience` has passed. `has_event` asks
/// it, and doesn't wait.
#[cfg(unix)]
fn wait_for_event(terminal: BorrowedFd<'_>, patience: Duration, mut has_event: impl FnMut() -> anyhow::Result<bool>) -> anyhow::Result<bool> {
    has_input(terminal, Duration::ZERO)?;
    // What came with the last event waits in crossterm, and so does a resize
    if has_event()? {
        return Ok(true);
    }
    if !has_input(terminal, patience)? {
        return Ok(false);
    }
    if has_event()? {
        return Ok(true);
    }

    // There's input that crossterm doesn't see: it takes 1,024 bytes of a paste at a time, and
    // on Linux it's told of what arrives, not of what is left
    tell_of_input_again(terminal);
    if has_event()? {
        return Ok(true);
    }
    // If that didn't help, waiting for input would be over at once, and this would never rest.
    // So it's a plain wait, which Linux ends early if the terminal goes away
    poll(terminal, 0, patience);
    has_input(terminal, Duration::ZERO)?;
    has_event()
}

/// Setting a terminal up wakes whoever waits for it, on Linux, also if it's as it was.
#[cfg(unix)]
fn tell_of_input_again(terminal: BorrowedFd<'_>) {
    unsafe {
        let mut settings = std::mem::zeroed();
        if libc::tcgetattr(terminal.as_raw_fd(), &mut settings) == 0 {
            libc::tcsetattr(terminal.as_raw_fd(), libc::TCSANOW, &settings);
        }
    }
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
                if !wait_for_event(terminal.as_fd(), self.tick_rate, || Ok(event::poll(Duration::ZERO)?))? {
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
    use std::cell::Cell;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    thread_local! {
        /// How long this thread has waited in vain, by what it asked for and not by the clock
        pub static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    const TICK: Duration = Duration::from_millis(5);

    #[test]
    fn a_terminal_that_has_gone_away_is_an_error() {
        let (mut terminal, app) = UnixStream::pair().unwrap();
        assert!(!has_input(app.as_fd(), Duration::ZERO).unwrap());
        terminal.write_all(b"q").unwrap();
        assert!(has_input(app.as_fd(), Duration::from_secs(60)).unwrap());
        // Closing isn't enough: a program that another test starts can have a copy
        terminal.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(has_input(app.as_fd(), Duration::from_secs(60)).is_err());
        assert!(wait_for_event(app.as_fd(), TICK, || panic!("crossterm would never return")).is_err());
    }

    /// Or the program would go round and round at full load.
    #[test]
    fn a_tick_waits_also_if_there_is_input_that_makes_no_event() {
        let (mut terminal, app) = UnixStream::pair().unwrap();
        for unseen in [b"".as_slice(), b"left over"] {
            terminal.write_all(unseen).unwrap();
            WAITED.set(Duration::ZERO);
            assert!(!wait_for_event(app.as_fd(), TICK, || Ok(false)).unwrap());
            assert_eq!(WAITED.get(), TICK, "with {} bytes", unseen.len());
        }

        // It's still an end there if the terminal goes away meanwhile
        let mut asked = 0;
        let ended = wait_for_event(app.as_fd(), TICK, || {
            asked += 1;
            if asked == 3 {
                terminal.shutdown(std::net::Shutdown::Both).unwrap();
            }
            Ok(false)
        });
        assert!(ended.is_err());
    }

    /// Both ends of a terminal in raw mode, as the program sees one. No program that another test
    /// starts has a copy of them.
    #[cfg(target_os = "linux")]
    fn open_terminal() -> (std::fs::File, std::fs::File) {
        use std::os::fd::FromRawFd;
        use std::os::unix::fs::OpenOptionsExt;

        unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
            assert!(master >= 0 && libc::grantpt(master) == 0 && libc::unlockpt(master) == 0);
            let mut name = [0; 64];
            assert_eq!(libc::ptsname_r(master, name.as_mut_ptr(), name.len()), 0);
            let name = std::ffi::CStr::from_ptr(name.as_ptr()).to_str().unwrap();
            let terminal = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY).open(name).unwrap();
            let mut settings = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(terminal.as_raw_fd(), &mut settings), 0);
            libc::cfmakeraw(&mut settings);
            assert_eq!(libc::tcsetattr(terminal.as_raw_fd(), libc::TCSANOW, &settings), 0);
            (std::fs::File::from_raw_fd(master), terminal)
        }
    }

    /// crossterm takes 1,024 bytes at a time, and on Linux isn't told of the rest until more comes.
    /// It reads the standard input, so this test runs itself again with a terminal there.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_paste_comes_through_to_its_end() {
        use std::io::{BufRead, BufReader};

        const PASTED: usize = 3000;
        const IS_INNER: &str = "JOTTERY_TEST_IN_A_TERMINAL";
        if std::env::var_os(IS_INNER).is_some() {
            let events = EventHandler::new(Duration::from_millis(10));
            for number in 0..PASTED {
                let event = events.next().unwrap();
                assert!(matches!(event, Event::Key(_)), "{event:?} after {number} keys");
            }
            assert!(matches!(events.next().unwrap(), Event::Tick), "that was all");
            println!("\nall of it");
            while events.next().is_ok() {}
            return;
        }

        let (mut master, terminal) = open_terminal();
        master.write_all(&[b'x'; PASTED]).unwrap();
        let mut inner = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", "ui::event::tests::a_long_paste_comes_through_to_its_end"])
            .env(IS_INNER, "1")
            .stdin(terminal)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(inner.stdout.take().unwrap()).lines().map(Result::unwrap);
        let came_through = said.any(|line| line == "all of it");
        // The end of the terminal, which is an error in there
        drop(master);
        said.for_each(drop);
        assert!(inner.wait().unwrap().success() && came_through);
    }
}
