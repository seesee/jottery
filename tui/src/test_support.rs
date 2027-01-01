//! What the stub servers in the unit tests share.

use std::io::Read;
use std::net::TcpStream;

/// A password, key or name for one test run. Nothing that looks like a secret is written into a test,
/// and none that is made up means anything anywhere else.
pub fn made_up() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// The database password of the vaults that tests copy from one another, so it's the same for a run
pub fn database_password() -> &'static str {
    static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PASSWORD.get_or_init(made_up)
}

/// A device's API key, the same for a run
pub fn api_key() -> &'static str {
    static KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    KEY.get_or_init(made_up)
}

/// An address of this machine at which no server answers
pub fn no_server() -> &'static str {
    "http://127.0.0.1:1"
}

/// A port of this machine for a test's own server, and its address
pub fn local_server() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    (listener, endpoint)
}

/// What was drawn, a line for each row
pub fn text_of(buffer: &ratatui::buffer::Buffer) -> String {
    let row = |y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>();
    (0..buffer.area.height).map(row).collect::<Vec<_>>().join("\n")
}

/// An HTTP request as a stub server received it.
#[derive(Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
    headers: Vec<(String, String)>,
}

impl Request {
    /// A header's value, whatever case it was sent in.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The start of the request line, as far as a test needs it.
    pub fn line(&self) -> String {
        format!("{} {} HTTP/1.1", self.method, self.path)
    }
}

/// Read one whole request, or return None if the client went away first.
///
/// The body has to be read too. A client can send it after the headers, and a stub that
/// answers and closes with the body unread resets the connection, which the client can
/// then see instead of the answer. How often that happens depends on how busy the
/// machine is.
pub fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut received = Vec::new();
    let mut buffer = [0u8; 8192];

    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        received.extend_from_slice(&buffer[..read]);

        let Some(header_end) = received.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };

        let head = String::from_utf8_lossy(&received[..header_end]).to_string();
        let mut lines = head.lines();
        let mut request_line = lines.next().unwrap_or("").split_whitespace();
        let method = request_line.next().unwrap_or("").to_uppercase();
        let path = request_line.next().unwrap_or("").to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
            .collect();

        let mut request = Request { method, path, body: Vec::new(), headers };
        let length: usize = request.header("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);

        if received.len() >= header_end + 4 + length {
            request.body = received[header_end + 4..header_end + 4 + length].to_vec();
            return Some(request);
        }
    }
}

/// The locale files are compiled in and looked up by locale, whatever the global one is
#[test]
fn every_locale_is_compiled_in_and_translates() {
    let locales = rust_i18n::available_locales!();
    assert_eq!(locales.len(), 14, "locales compiled in: {locales:?}");
    assert_eq!(rust_i18n::t!("common.yes", locale = "de"), "Ja");
    assert_eq!(rust_i18n::t!("common.yes", locale = "en-GB"), "Yes");
    assert_eq!(rust_i18n::t!("note.colour_set", locale = "en-GB", colour = "red"), "Colour: red");
}
