//! Loopback-only HTTP/1.1 listener for the read-only usage API on `127.0.0.1:6736`
//! (`Services/LocalUsageServer.swift`).
//!
//! Starts with the app; when the port is already taken the feature is silently disabled for the
//! session (matching the original app). At most 16 requests are served concurrently — beyond that a
//! connection gets `503 {"error":"server_busy"}` immediately.
//!
//! This is transport and nothing else: every decision lives in [`crate::policy`], [`crate::http`], and
//! [`crate::api`], which is what keeps them testable without opening a socket.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::api::{self, ApiState, Response};
use crate::policy::LocalApiAccessPolicy;
use crate::PORT;

const MAX_CONCURRENT_CONNECTIONS: usize = 16;
const HEAD_LIMIT: usize = 8192;
/// How long a connection may hold its slot without completing a request head. Without this, a client
/// that opens TCP and never sends `\r\n\r\n` keeps its slot forever, so 16 such connections make the
/// API answer `503` for the rest of the session. Generous enough that a real client on loopback can
/// never hit it.
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);

/// Produces the state for one request. Called per request, on the connection's thread, so the caller
/// decides how to snapshot the app's stores.
pub type StateProvider = Arc<dyn Fn() -> ApiState + Send + Sync>;

pub struct LocalUsageServer {
    state: StateProvider,
    policy: LocalApiAccessPolicy,
}

impl LocalUsageServer {
    pub fn new(state: StateProvider) -> Self {
        Self {
            state,
            policy: LocalApiAccessPolicy::current().clone(),
        }
    }

    /// The same server with an explicit policy — used by tests and by callers that read configuration
    /// themselves rather than from `~/.openusage/config.json`.
    pub fn with_policy(state: StateProvider, policy: LocalApiAccessPolicy) -> Self {
        Self { state, policy }
    }

    /// Binds the loopback listener, or returns the bind error so the caller can log and carry on: the
    /// API is a convenience, and a taken port must never keep the app from starting.
    pub fn bind(&self) -> std::io::Result<TcpListener> {
        TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORT))
    }

    /// Serves connections from `listener` until it errors unrecoverably. Blocking; run it on its own
    /// thread ([`LocalUsageServer::spawn`]).
    pub fn serve(&self, listener: TcpListener) {
        let active = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };

            // Claim a slot before spawning, and hand back the *only* release for it, so the slot count
            // can never drift: a connection that is refused never claimed one, and a served connection
            // releases exactly once when its handler's guard drops.
            let Some(guard) = SlotGuard::claim(&active) else {
                let _ = write_response(&stream, &Response::busy());
                continue;
            };

            let state = Arc::clone(&self.state);
            let policy = self.policy.clone();
            std::thread::spawn(move || {
                let _guard = guard;
                handle(stream, state.as_ref(), &policy);
            });
        }
    }

    /// Binds and serves on a background thread. `Ok(None)` means the port was taken and the feature is
    /// disabled for this session, exactly as in the Swift build.
    pub fn spawn(self) -> std::io::Result<Option<std::thread::JoinHandle<()>>> {
        match self.bind() {
            Ok(listener) => Ok(Some(std::thread::spawn(move || self.serve(listener)))),
            Err(error) if error.kind() == ErrorKind::AddrInUse => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// A held concurrency slot. Releasing is tied to the guard's lifetime, which is the Rust answer to the
/// idempotent `finish` the Swift version needed: there is exactly one release per claim, so the head
/// timeout racing a completed request cannot double-release and drift the counter negative.
struct SlotGuard(Arc<AtomicUsize>);

impl SlotGuard {
    fn claim(active: &Arc<AtomicUsize>) -> Option<Self> {
        active
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                (count < MAX_CONCURRENT_CONNECTIONS).then_some(count + 1)
            })
            .ok()
            .map(|_| Self(Arc::clone(active)))
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn handle(stream: TcpStream, state: &dyn Fn() -> ApiState, policy: &LocalApiAccessPolicy) {
    // The read deadline is what reclaims a slot from a client that opens TCP and says nothing.
    let _ = stream.set_read_timeout(Some(HEAD_TIMEOUT));
    let Some(head) = read_head(&stream) else {
        return;
    };

    let (method, path) = crate::http::parse_request_line(&head);
    let origin = crate::http::header("Origin", &head);
    let response = api::respond(&method, &path, origin.as_deref(), policy, &state());
    let _ = write_response(&stream, &response);
}

/// Reads until the end of the request head (`\r\n\r\n`). GET/OPTIONS bodies are irrelevant, so the head
/// is all the router needs. `None` means the connection died, timed out, or overran the head limit —
/// all of which close it without an answer.
fn read_head(mut stream: &TcpStream) -> Option<String> {
    let mut buffered: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(count) => buffered.extend_from_slice(&chunk[..count]),
            Err(_) => return None,
        }
        if let Some(end) = find_head_end(&buffered) {
            // Invalid UTF-8 decodes lossily rather than failing: the router treats a nonsense head as a
            // normal 404, which is one less way a hostile loopback payload can affect the app.
            return Some(String::from_utf8_lossy(&buffered[..end]).into_owned());
        }
        if buffered.len() >= HEAD_LIMIT {
            return None;
        }
    }
}

fn find_head_end(buffered: &[u8]) -> Option<usize> {
    buffered.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_response(mut stream: &TcpStream, response: &Response) -> std::io::Result<()> {
    stream.write_all(&render(response))?;
    stream.flush()
}

/// The raw bytes of a response. Split out from the socket so the header rules are directly testable.
pub fn render(response: &Response) -> Vec<u8> {
    let reason = match response.status {
        200 => "OK",
        204 => "No Content",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "OK",
    };

    let mut head = format!("HTTP/1.1 {} {reason}\r\n", response.status);
    // CORS headers appear ONLY for an origin the policy allowed, echoing that exact origin — never `*`,
    // which told every web page the user had open that it could read this body. A native client sends no
    // `Origin` and needs no CORS header at all. `Vary: Origin` keeps any cache from serving one origin's
    // allowed response to another origin.
    if let Some(allowed_origin) = &response.allowed_origin {
        head.push_str(&format!(
            "Access-Control-Allow-Origin: {allowed_origin}\r\n"
        ));
        head.push_str("Access-Control-Allow-Methods: GET, OPTIONS\r\n");
        head.push_str("Access-Control-Allow-Headers: Content-Type\r\n");
    }
    head.push_str("Vary: Origin\r\n");
    head.push_str("Connection: close\r\n");

    match &response.body {
        Some(body) => {
            head.push_str("Content-Type: application/json\r\n");
            head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
            let mut bytes = head.into_bytes();
            bytes.extend_from_slice(body);
            bytes
        }
        None => {
            head.push_str("Content-Length: 0\r\n\r\n");
            head.into_bytes()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::net::TcpStream;

    use chrono::Utc;

    use super::*;

    fn rendered(response: &Response) -> String {
        String::from_utf8(render(response)).unwrap()
    }

    #[test]
    fn a_native_response_carries_no_cors_headers() {
        let response = Response {
            status: 200,
            body: Some(b"[]".to_vec()),
            allowed_origin: None,
        };
        let head = rendered(&response);
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(!head.contains("Access-Control-Allow-Origin"));
        // `Vary: Origin` is unconditional: the answer depends on the origin either way.
        assert!(head.contains("Vary: Origin\r\n"));
        assert!(head.contains("Content-Length: 2\r\n"));
        assert!(head.ends_with("\r\n\r\n[]"));
    }

    #[test]
    fn an_allowed_origin_is_echoed_and_never_wildcarded() {
        let response = Response {
            status: 200,
            body: Some(b"[]".to_vec()),
            allowed_origin: Some("http://localhost:3000".into()),
        };
        let head = rendered(&response);
        assert!(head.contains("Access-Control-Allow-Origin: http://localhost:3000\r\n"));
        assert!(!head.contains("Access-Control-Allow-Origin: *"));
        assert!(head.contains("Access-Control-Allow-Methods: GET, OPTIONS\r\n"));
    }

    #[test]
    fn an_empty_body_still_declares_its_length() {
        let response = Response {
            status: 204,
            body: None,
            allowed_origin: None,
        };
        let head = rendered(&response);
        assert!(head.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(head.ends_with("Content-Length: 0\r\n\r\n"));
    }

    #[test]
    fn the_head_terminator_is_found_at_any_offset() {
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n\r\n"), Some(14));
        assert_eq!(find_head_end(b"\r\n\r\n"), Some(0));
        assert_eq!(find_head_end(b"GET / HTTP/1.1\r\n"), None);
    }

    #[test]
    fn slots_are_capped_and_released_exactly_once() {
        let active = Arc::new(AtomicUsize::new(0));
        let guards: Vec<SlotGuard> = (0..MAX_CONCURRENT_CONNECTIONS)
            .filter_map(|_| SlotGuard::claim(&active))
            .collect();
        assert_eq!(guards.len(), MAX_CONCURRENT_CONNECTIONS);
        // The 17th connection is refused rather than queued.
        assert!(SlotGuard::claim(&active).is_none());
        drop(guards);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(SlotGuard::claim(&active).is_some());
    }

    /// End-to-end over a real socket, on an ephemeral port so it can't collide with a running app.
    #[test]
    fn serves_a_request_over_loopback() {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();

        let server = LocalUsageServer::with_policy(
            Arc::new(|| {
                let mut state = ApiState::new(Utc::now());
                state.known_ids = ["claude".into()].into();
                state
            }),
            LocalApiAccessPolicy::closed(),
        );
        std::thread::spawn(move || server.serve(listener));

        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .write_all(b"GET /v1/usage HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\n\r\n")
            .unwrap();
        let mut reader = std::io::BufReader::new(stream);
        let mut status = String::new();
        reader.read_line(&mut status).unwrap();
        // A browser origin that isn't allowlisted is refused at the door, socket and all.
        assert_eq!(status, "HTTP/1.1 403 Forbidden\r\n");
    }
}
