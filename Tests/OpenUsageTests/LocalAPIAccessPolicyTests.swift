import XCTest
@testable import OpenUsage

/// The loopback API's access rules. It used to answer every request with `Access-Control-Allow-Origin:
/// *`, which let any web page the user had open read their usage snapshots — installed tools, plan
/// tiers, spend, and an account title derived from the login's email. These cover the replacement:
/// native clients unaffected, browsers refused unless explicitly allowlisted, and no email in the
/// machine-facing display name.
final class LocalAPIAccessPolicyTests: XCTestCase {
    // MARK: - Policy

    func testClosedByDefault() {
        let policy = LocalAPIAccessPolicy.load(text: nil)
        XCTAssertTrue(policy.allowedOrigins.isEmpty)
        // A config that only configures the proxy must not accidentally open the API.
        XCTAssertTrue(
            LocalAPIAccessPolicy
                .load(text: #"{"proxy":{"enabled":true,"url":"socks5://127.0.0.1:1080"}}"#)
                .allowedOrigins
                .isEmpty
        )
        XCTAssertTrue(LocalAPIAccessPolicy.load(text: "not json at all").allowedOrigins.isEmpty)
    }

    func testNativeClientsAreServedWithoutCORSHeaders() {
        let policy = LocalAPIAccessPolicy.load(text: nil)
        // The CLI, curl, and other Mac apps send no `Origin` — browsers always do on a cross-origin
        // fetch, so "no Origin" cannot be a web page.
        XCTAssertEqual(policy.decide(origin: nil), .allowedWithoutCORS)
        XCTAssertEqual(policy.decide(origin: "   "), .allowedWithoutCORS)
    }

    func testUnknownBrowserOriginIsDenied() {
        let policy = LocalAPIAccessPolicy.load(text: nil)
        XCTAssertEqual(policy.decide(origin: "https://evil.example"), .denied)
        // A sandboxed iframe / `file://` page sends `null`, which names nothing allowlistable.
        XCTAssertEqual(policy.decide(origin: "null"), .denied)
    }

    func testAllowlistedOriginIsEchoedNotWildcarded() {
        let policy = LocalAPIAccessPolicy.load(
            text: #"{"localAPI":{"allowedOrigins":["http://localhost:3000","HTTPS://Dash.Example.com/"]}}"#
        )
        XCTAssertEqual(policy.decide(origin: "http://localhost:3000"), .allowed(origin: "http://localhost:3000"))
        // Scheme/host case and a trailing slash are normalized away on both sides.
        XCTAssertEqual(policy.decide(origin: "https://dash.example.com"), .allowed(origin: "https://dash.example.com"))
        // Origins compare whole: no suffix match, and the port is part of the origin.
        XCTAssertEqual(policy.decide(origin: "https://dash.example.com.evil.net"), .denied)
        XCTAssertEqual(policy.decide(origin: "http://localhost:3001"), .denied)
    }

    // MARK: - Header parsing

    func testOriginHeaderParsing() {
        let head = "GET /v1/limits HTTP/1.1\r\nHost: 127.0.0.1:6736\r\nOrigin: https://evil.example\r\nAccept: */*"
        XCTAssertEqual(LocalUsageServer.header("Origin", in: head), "https://evil.example")
        // HTTP field names are case-insensitive, values are trimmed.
        XCTAssertEqual(LocalUsageServer.header("Origin", in: "GET / HTTP/1.1\r\norigin:  https://a.test  "), "https://a.test")
        XCTAssertNil(LocalUsageServer.header("Origin", in: "GET / HTTP/1.1\r\nHost: x"))
        XCTAssertNil(LocalUsageServer.header("Origin", in: "GET / HTTP/1.1\r\nOrigin:"))
        // The request line is never scanned, so a path can't forge a header.
        XCTAssertNil(LocalUsageServer.header("Origin", in: "GET /Origin: x HTTP/1.1\r\nHost: y"))
        // A duplicated header is a smuggling attempt: take the first, don't merge.
        XCTAssertEqual(
            LocalUsageServer.header("Origin", in: "GET / HTTP/1.1\r\nOrigin: https://a.test\r\nOrigin: https://b.test"),
            "https://a.test"
        )
        // An allowed origin is echoed into a response header, so a control character in the value — a
        // bare LF survives the CRLF split — must never reach that point.
        XCTAssertNil(LocalUsageServer.header("Origin", in: "GET / HTTP/1.1\r\nOrigin: https://a.test\ninjected: x"))
        XCTAssertNil(LocalUsageServer.header("Origin", in: "GET / HTTP/1.1\r\nOrigin: https://a\u{0}.test"))
    }

    // MARK: - Routing

    private func state() -> LocalUsageAPI.State {
        LocalUsageAPI.State(
            enabledOrderedIDs: ["claude"],
            knownIDs: ["claude"],
            snapshots: [
                "claude": ProviderSnapshot(
                    providerID: "claude",
                    displayName: "Claude",
                    lines: [.progress(label: "Session", used: 1, limit: 100, format: .percent)],
                    refreshedAt: Date(timeIntervalSince1970: 1_800_000_000)
                )
            ]
        )
    }

    func testDisallowedOriginGetsForbiddenWithNoCORSHeaderAndNoData() throws {
        let response = LocalUsageAPI.respond(
            method: "GET",
            path: "/v1/usage",
            origin: "https://evil.example",
            policy: LocalAPIAccessPolicy(allowedOrigins: []),
            state: state()
        )

        XCTAssertEqual(response.status, 403)
        XCTAssertNil(response.allowedOrigin)
        let body = String(decoding: try XCTUnwrap(response.body), as: UTF8.self)
        XCTAssertEqual(body, #"{"error":"origin_not_allowed"}"#)
        // The refusal must not carry a snapshot.
        XCTAssertFalse(body.contains("claude"))
    }

    func testNativeRequestKeepsWorkingAndSendsNoCORSHeader() {
        let response = LocalUsageAPI.respond(
            method: "GET",
            path: "/v1/usage",
            policy: LocalAPIAccessPolicy(allowedOrigins: []),
            state: state()
        )

        XCTAssertEqual(response.status, 200)
        XCTAssertNil(response.allowedOrigin)
        XCTAssertNotNil(response.body)
    }

    func testAllowlistedOriginIsServedAndEchoed() {
        let policy = LocalAPIAccessPolicy(allowedOrigins: ["http://localhost:3000"])
        let response = LocalUsageAPI.respond(
            method: "GET",
            path: "/v1/limits",
            origin: "http://localhost:3000",
            policy: policy,
            state: state()
        )

        XCTAssertEqual(response.status, 200)
        XCTAssertEqual(response.allowedOrigin, "http://localhost:3000")

        // Preflight follows the same decision.
        let preflight = LocalUsageAPI.respond(
            method: "OPTIONS",
            path: "/v1/limits",
            origin: "http://localhost:3000",
            policy: policy,
            state: state()
        )
        XCTAssertEqual(preflight.status, 204)
        XCTAssertEqual(preflight.allowedOrigin, "http://localhost:3000")

        let refusedPreflight = LocalUsageAPI.respond(
            method: "OPTIONS",
            path: "/v1/limits",
            origin: "https://evil.example",
            policy: policy,
            state: state()
        )
        XCTAssertEqual(refusedPreflight.status, 403)
        XCTAssertNil(refusedPreflight.allowedOrigin)
    }

    // MARK: - Display-name PII

    func testDisplayNameNeverCarriesAnEmailAddress() {
        // An extra account card's derived title is built from the login's `email (Organization)` label.
        XCTAssertEqual(
            LocalUsageAPI.State.withoutEmailAddress("Claude — dev@corp.com", cardID: "claude@ab12cd34"),
            "Claude — ab12cd34"
        )
        XCTAssertEqual(
            LocalUsageAPI.State.withoutEmailAddress("Claude — dev@corp.com (Acme)", cardID: "claude@ab12cd34"),
            "Claude — ab12cd34 (Acme)"
        )
        // Everything without an address reads exactly as it does in the app.
        XCTAssertEqual(LocalUsageAPI.State.withoutEmailAddress("Claude", cardID: "claude"), "Claude")
        XCTAssertEqual(
            LocalUsageAPI.State.withoutEmailAddress("Claude — Acme Corp", cardID: "claude@ab12cd34"),
            "Claude — Acme Corp"
        )
        XCTAssertEqual(
            LocalUsageAPI.State.withoutEmailAddress("Work laptop", cardID: "claude@ab12cd34"),
            "Work laptop"
        )
        XCTAssertEqual(
            LocalUsageAPI.State.withoutEmailAddress("Codex @work", cardID: "codex@ff00ff00"),
            "Codex @work"
        )
    }

    func testResolvingDisplayNamesMasksTitlesItApplies() {
        let masked = state().resolvingDisplayNames(["claude": "Claude — dev@corp.com"])
        XCTAssertEqual(masked.snapshots["claude"]?.displayName, "Claude — account")
    }
}
