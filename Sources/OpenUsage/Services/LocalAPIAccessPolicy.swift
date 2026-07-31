import Foundation

/// Who may read the loopback usage API cross-origin.
///
/// The API listens on `127.0.0.1` only, but a listener is not a trust boundary for a browser: any web
/// page the user happens to have open can `fetch("http://127.0.0.1:6736/v1/limits")`, and the response
/// used to carry `Access-Control-Allow-Origin: *`, which told the browser to hand that page the body.
/// The data is not nothing — installed AI tools, plan tiers, per-window utilization, daily and 30-day
/// dollar spend, and (for extra account cards) an account label derived from the login's email and
/// organization. None of that should be readable by an arbitrary site the user visits.
///
/// So the wildcard is gone and access is decided by the request's `Origin`:
///
/// - **No `Origin` header** — a native client (the `openusage` CLI, curl, another Mac app). Served
///   exactly as before; browsers always send `Origin` on cross-origin fetches, so this cannot be a
///   web page reading the API.
/// - **An allowlisted `Origin`** — served, with `Access-Control-Allow-Origin` echoing that one origin
///   (never `*`) plus `Vary: Origin` so intermediaries can't cross-serve the answer.
/// - **Any other `Origin`** — `403 {"error":"origin_not_allowed"}`, with no CORS headers, so the
///   browser rejects the response even if a future bug returned a body.
///
/// Genuine browser integrations opt in through the same `~/.openusage/config.json` the proxy uses:
///
/// ```json
/// { "localAPI": { "allowedOrigins": ["http://localhost:3000"] } }
/// ```
///
/// Read once at first use, like `ProxyConfig` — restart the app after editing the file.
struct LocalAPIAccessPolicy: Equatable, Sendable {
    /// Exact origin strings (scheme + host + optional port, no trailing slash) allowed to read the API
    /// from a browser. Empty by default: no web page can read usage data unless the user says so.
    var allowedOrigins: Set<String>

    static let configPath = ProxyConfig.configPath

    /// The app-wide policy, read from disk exactly once (first use).
    static let current: LocalAPIAccessPolicy = load(
        text: try? String(
            contentsOfFile: NSString(string: configPath).expandingTildeInPath,
            encoding: .utf8
        )
    )

    /// Parses config-file text. Missing, malformed, or empty configuration yields the closed default.
    static func load(text: String?) -> LocalAPIAccessPolicy {
        guard let text,
              let data = text.data(using: .utf8),
              let root = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let localAPI = root["localAPI"] as? [String: Any],
              let origins = localAPI["allowedOrigins"] as? [Any]
        else {
            return LocalAPIAccessPolicy(allowedOrigins: [])
        }

        let normalized = origins
            .compactMap { $0 as? String }
            .map(normalize)
            .filter { !$0.isEmpty }
        return LocalAPIAccessPolicy(allowedOrigins: Set(normalized))
    }

    /// The decision for one request's `Origin` header.
    enum Decision: Equatable, Sendable {
        /// No `Origin`: a native client. Serve, emit no CORS headers.
        case allowedWithoutCORS
        /// An allowlisted browser origin. Serve, echo exactly this origin back.
        case allowed(origin: String)
        /// A browser origin that is not allowlisted. Refuse.
        case denied
    }

    func decide(origin: String?) -> Decision {
        guard let origin = origin?.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty else {
            return .allowedWithoutCORS
        }
        // `Origin: null` is what a browser sends from a sandboxed iframe or a `file://` page. It names no
        // origin that could ever be allowlisted meaningfully, so it is always refused.
        guard origin != "null", allowedOrigins.contains(Self.normalize(origin)) else {
            return .denied
        }
        return .allowed(origin: origin)
    }

    /// Case-fold the scheme/host and drop a trailing slash so `HTTPS://Example.com/` and
    /// `https://example.com` compare equal. Anything else is left alone — an origin is compared whole,
    /// never by suffix, so `evil-example.com` can never match an allowlisted `example.com`.
    private static func normalize(_ origin: String) -> String {
        var value = origin.trimmingCharacters(in: .whitespacesAndNewlines)
        while value.hasSuffix("/") { value.removeLast() }
        return value.lowercased()
    }
}
