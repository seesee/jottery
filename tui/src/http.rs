//! The one place an HTTP client is built, so that every request to a server has the same
//! limits: how long it may take, where a redirect may lead, and how much it may send back.

use anyhow::{Context, Result};
use reqwest::blocking::{Client, Response};
use std::io::Read;
use std::time::Duration;

/// How long a server gets to accept a connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an account, device, key or inbox request may take from start to finish. These
/// are made from a key press with the screen waiting, so this is how long the interface
/// can stand still when a server has gone quiet.
pub const ACCOUNT_TIMEOUT: Duration = Duration::from_secs(15);

/// The most an account, device, key or inbox answer may hold. They are a few hundred bytes.
pub const ACCOUNT_BODY_LIMIT: u64 = 1024 * 1024;

/// The most a sync answer may hold. A pull page carries attachments, and the server sends
/// the first note of a page with every one of its attachments however large they are: a
/// note holding several attachments of the server's 100 MiB limit is one page of more
/// than half a gibibyte, and refusing it would stop a new device at that note for good.
/// So this is far above the usual 16 MiB budget: a bound on what a server can make this
/// program hold in memory, not a statement of what a page should be.
pub const SYNC_BODY_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

const MAX_REDIRECTS: usize = 5;

/// A client for requests to `endpoint`.
///
/// A redirect is followed only to the same host, and never from HTTPS to plain HTTP: the host
/// the user chose is the only one a request is for. A POST is sent again, with a password or
/// notes in it, only after a 307 or 308. After a 301 or 302 it becomes a GET without its body.
///
/// A reverse proxy that moves `http://` to `https://` on the same host still works for the
/// routes that take a password. Those that take an API key don't: HTTPS is on another port, so
/// reqwest leaves the `Authorization` header out, and the server refuses the request.
pub fn client(endpoint: &str, connect: Duration, timeout: Duration) -> Result<Client> {
    let same_host_only = reqwest::redirect::Policy::custom(|attempt| {
        let same_host = attempt.previous().first().is_some_and(|first| {
            first.host_str().is_some() && first.host_str() == attempt.url().host_str()
        });
        if !same_host || attempt.previous().len() > MAX_REDIRECTS {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });

    build(endpoint, connect, timeout, same_host_only)
}

/// A client for sealed sync. `timeout` is for the start of an answer, and for each part of it.
///
/// It follows no redirect: the refusal of a request that lost its API key on the way, as above,
/// would look as if the key had been revoked, and one that turns a POST into a GET loses what
/// was sent.
pub fn sealed_client(endpoint: &str, timeout: Duration) -> Result<Client> {
    build(endpoint, CONNECT_TIMEOUT, timeout, reqwest::redirect::Policy::none())
}

fn build(endpoint: &str, connect: Duration, timeout: Duration, redirect: reqwest::redirect::Policy) -> Result<Client> {
    let https = reqwest::Url::parse(endpoint).is_ok_and(|url| url.scheme() == "https");

    let builder = Client::builder();
    // The tests sync hundreds of times, with servers that need no certificates
    #[cfg(test)]
    let builder = builder.tls_built_in_root_certs(https);
    builder
        .connect_timeout(connect)
        .timeout(timeout)
        .redirect(redirect)
        .https_only(https)
        .user_agent(concat!("jottery-tui/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("Failed to set up the HTTP client")
}

/// A client for the account, device, key and inbox routes.
pub fn account_client(endpoint: &str) -> Result<Client> {
    client(endpoint, CONNECT_TIMEOUT, ACCOUNT_TIMEOUT)
}

/// Reading an answer without trusting the server about its size.
pub trait CappedBody: Sized {
    /// The body, or an error if it is longer than `limit` bytes.
    fn bytes_capped(self, limit: u64) -> Result<Vec<u8>>;

    fn text_capped(self, limit: u64) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes_capped(limit)?).into_owned())
    }

    fn json_capped<T: serde::de::DeserializeOwned>(self, limit: u64) -> Result<T> {
        Ok(serde_json::from_slice(&self.bytes_capped(limit)?)?)
    }
}

impl CappedBody for Response {
    fn bytes_capped(self, limit: u64) -> Result<Vec<u8>> {
        let too_large = || anyhow::anyhow!("The server's answer is too large (over {} bytes)", limit);

        if self.content_length().is_some_and(|length| length > limit) {
            return Err(too_large());
        }

        // A server need not say how long its answer is, or tell the truth about it
        let mut body = Vec::new();
        self.take(limit.saturating_add(1))
            .read_to_end(&mut body)
            .context("Failed to read the server's answer")?;
        if body.len() as u64 > limit {
            return Err(too_large());
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::mpsc::{channel, Receiver};

    /// A server that answers each connection with the next of `replies`, written out in
    /// full, and reports each request's line and body.
    fn serve(replies: Vec<String>) -> (u16, Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = channel();

        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let Some(request) = crate::test_support::read_request(&mut stream) else { continue };
                // First, or whoever has the answer could look before it's noted
                let _ = sender.send((request.line(), request.body));
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        (port, receiver)
    }

    fn ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    fn redirect(location: &str) -> String {
        format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    /// A 307 sends the body again. The password in it is for the host the user chose.
    #[test]
    fn a_redirect_to_another_host_is_not_followed() {
        let (elsewhere, elsewhere_saw) = serve(vec![ok("{}")]);
        // The same machine under another name is another host as far as a URL goes
        let (port, _) = serve(vec![redirect(&format!("http://localhost:{elsewhere}/api/v1/user/login"))]);
        let endpoint = format!("http://127.0.0.1:{port}");

        let response = account_client(&endpoint).unwrap()
            .post(format!("{endpoint}/api/v1/user/login"))
            .body("the account password")
            .send()
            .unwrap();

        assert_eq!(response.status().as_u16(), 307);
        assert!(elsewhere_saw.try_recv().is_err(), "the request was sent on to another host");
    }

    /// A proxy that moves a request within the host it was sent to still works.
    #[test]
    fn a_redirect_within_the_host_is_followed() {
        let (port, saw) = serve(vec![redirect("/moved"), ok("arrived")]);
        let endpoint = format!("http://127.0.0.1:{port}");

        let response = account_client(&endpoint).unwrap()
            .post(format!("{endpoint}/first"))
            .body("body")
            .send()
            .unwrap();

        assert_eq!(response.text_capped(ACCOUNT_BODY_LIMIT).unwrap(), "arrived");
        assert_eq!(saw.recv().unwrap().0, "POST /first HTTP/1.1");
        assert_eq!(saw.recv().unwrap(), ("POST /moved HTTP/1.1".to_string(), b"body".to_vec()));
    }

    #[test]
    fn an_https_endpoint_is_never_asked_over_plain_http() {
        let endpoint = "https://notes.example.com";
        for client in [account_client(endpoint), sealed_client(endpoint, ACCOUNT_TIMEOUT)] {
            let error = client.unwrap().get("http://notes.example.com/health").send().unwrap_err();
            assert!(error.is_builder(), "{error:?}");
        }
    }

    #[test]
    fn an_answer_longer_than_the_limit_is_refused() {
        let (port, _) = serve(vec![ok("0123456789"), ok("0123456789")]);
        let endpoint = format!("http://127.0.0.1:{port}");
        let client = account_client(&endpoint).unwrap();

        assert_eq!(client.get(&endpoint).send().unwrap().text_capped(10).unwrap(), "0123456789");
        assert!(client.get(&endpoint).send().unwrap().text_capped(9).is_err());
    }

    /// The length a server claims is not the length it sends.
    #[test]
    fn an_answer_that_does_not_give_its_length_is_still_limited() {
        let (port, _) = serve(vec!["HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n0123456789".to_string()]);
        let endpoint = format!("http://127.0.0.1:{port}");

        let response = account_client(&endpoint).unwrap().get(&endpoint).send().unwrap();

        assert!(response.json_capped::<serde_json::Value>(9).is_err());
    }

    /// A server that accepts and then says nothing. Without a timeout this never returns.
    #[test]
    fn a_server_that_goes_quiet_is_given_up_on() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (release, held) = channel::<()>();
        std::thread::spawn(move || {
            let connection = listener.accept();
            let _ = held.recv();
            drop(connection);
        });

        let error = client(&endpoint, CONNECT_TIMEOUT, Duration::from_millis(50)).unwrap()
            .get(&endpoint)
            .send()
            .unwrap_err();

        assert!(error.is_timeout(), "{error:?}");
        drop(release);
    }

    #[test]
    fn requests_made_from_a_key_press_do_not_wait_long() {
        assert!(ACCOUNT_TIMEOUT <= Duration::from_secs(15));
        assert!(CONNECT_TIMEOUT <= Duration::from_secs(10));
    }

    /// A client built anywhere else has none of the limits above.
    #[test]
    fn every_http_client_is_built_here() {
        fn check(dir: &std::path::Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    check(&path, found);
                    continue;
                }
                // The sealed client's own tests check that it's built here
                if path.extension().and_then(|e| e.to_str()) != Some("rs") || path.ends_with("http.rs") || path.iter().any(|part| part == "sealed_sync_tests") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                let code = source.split("#[cfg(test)]\nmod ").next().unwrap_or("");
                for (number, line) in code.lines().enumerate() {
                    let builds = line.contains("Client::new(") && !line.contains("AuthClient::new(") && !line.contains("SessionClient::new(")
                        && !line.contains("SealedClient::new(")
                        || line.contains("Client::builder(");
                    let reads_unbounded = [".json()", ".text()", ".bytes()", ".json::<"].iter().any(|read| line.contains(read))
                        && !line.contains("to_string().bytes()");
                    if (builds || reads_unbounded) && !line.trim_start().starts_with("//") {
                        found.push(format!("{}:{}: {}", path.display(), number + 1, line.trim()));
                    }
                }
            }
        }

        let mut found = Vec::new();
        check(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "use http::client and the capped readers instead:\n{}", found.join("\n"));
    }
}
