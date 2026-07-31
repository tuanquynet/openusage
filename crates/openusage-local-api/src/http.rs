//! Request-head parsing, kept pure and away from the socket so it can be unit-tested
//! (`LocalUsageServer.header` / `parseRequestLine` in the Swift build).

/// Parse the HTTP request line into `(method, path)`. Tolerates an empty or malformed head: a request
/// that begins with `\r\n\r\n`, or one that carried invalid UTF-8 (decoded to `""` by the caller),
/// yields no request line — which must route to a normal `404` rather than panic. The Swift original's
/// force-index here once crashed the whole menu-bar process on any such loopback payload.
pub fn parse_request_line(head: &str) -> (String, String) {
    let request_line = head.split("\r\n").next().unwrap_or("");
    let mut parts = request_line.split(' ').filter(|part| !part.is_empty());
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    (method, path)
}

/// The value of one request header, or `None` when absent. Case-insensitive on the name (HTTP field
/// names are), first occurrence wins — a second `Origin` in the same request is a smuggling attempt,
/// not something to merge, and taking the first keeps the value the access check sees identical to the
/// one a conforming client sent. The request line is never scanned, so a path can't forge a header.
pub fn header(name: &str, head: &str) -> Option<String> {
    let target = name.to_lowercase();
    for line in head.split("\r\n").skip(1) {
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        if field.trim().to_lowercase() != target {
            continue;
        }
        let value = value.trim();
        // An allowed `Origin` is echoed into a response header, so a value carrying a control
        // character must never get that far. Splitting on CRLF above already excludes `\r\n`, but a
        // bare `\n` (or NUL) inside a line survives that split and would inject a header line. The
        // allowlist would refuse such a value anyway; rejecting it here makes the parser safe on its
        // own rather than by luck.
        if value.is_empty() || value.chars().any(char::is_control) {
            return None;
        }
        return Some(value.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_origin_header() {
        let head = "GET /v1/limits HTTP/1.1\r\nHost: 127.0.0.1:6736\r\nOrigin: https://evil.example\r\nAccept: */*";
        assert_eq!(
            header("Origin", head).as_deref(),
            Some("https://evil.example")
        );
        // Field names are case-insensitive, values are trimmed.
        assert_eq!(
            header("Origin", "GET / HTTP/1.1\r\norigin: https://a.test ").as_deref(),
            Some("https://a.test")
        );
        assert_eq!(header("Origin", "GET / HTTP/1.1\r\nHost: x"), None);
        assert_eq!(header("Origin", "GET / HTTP/1.1\r\nOrigin:"), None);
    }

    #[test]
    fn the_request_line_cannot_forge_a_header() {
        assert_eq!(header("Origin", "GET /Origin: x HTTP/1.1\r\nHost: y"), None);
    }

    #[test]
    fn a_duplicated_header_takes_the_first_value() {
        assert_eq!(
            header(
                "Origin",
                "GET / HTTP/1.1\r\nOrigin: https://a.test\r\nOrigin: https://b.test"
            )
            .as_deref(),
            Some("https://a.test")
        );
    }

    #[test]
    fn control_characters_in_a_value_are_refused() {
        assert_eq!(
            header(
                "Origin",
                "GET / HTTP/1.1\r\nOrigin: https://a.test\ninjected: x"
            ),
            None
        );
        assert_eq!(
            header("Origin", "GET / HTTP/1.1\r\nOrigin: https://a\u{0}.test"),
            None
        );
    }

    #[test]
    fn a_malformed_request_line_routes_to_a_normal_404() {
        assert_eq!(
            parse_request_line("GET /v1/limits HTTP/1.1\r\nHost: x"),
            ("GET".into(), "/v1/limits".into())
        );
        assert_eq!(parse_request_line(""), ("".into(), "/".into()));
        assert_eq!(parse_request_line("\r\n"), ("".into(), "/".into()));
        assert_eq!(parse_request_line("GET"), ("GET".into(), "/".into()));
    }
}
