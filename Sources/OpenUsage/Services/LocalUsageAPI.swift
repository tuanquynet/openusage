import Foundation

/// Routing + JSON for the read-only local usage API, kept pure so it's unit-testable —
/// `LocalUsageServer` is just the transport. The wire format follows docs/local-http-api.md
/// (camelCase `providerId`, `color`, `fetchedAt`, type-tagged `lines`, `{"error": code}` bodies).
/// One deliberate break from the original app, made before multi-account ships: `/v1/usage/:token`
/// returns an array, and both single-token routes answer by plain string matching (exact card id or
/// family id) — never by resolving state.
enum LocalUsageAPI {
    /// Everything one request needs, captured from the MainActor stores into a Sendable value.
    struct State: Sendable {
        /// Provider IDs the collection endpoint serves: enablement-filtered, in the user's order.
        var enabledOrderedIDs: [String]
        /// Every provider the registry knows — single-provider lookups work for disabled ones too.
        var knownIDs: Set<String>
        /// The rendered snapshot set shared by both routes. `/v1/usage` and `/v1/limits` only differ
        /// in how they project this data onto their legacy and normalized wire formats.
        var snapshots: [String: ProviderSnapshot]
        /// Only descriptors explicitly opted into the stable limits contract.
        var limitDescriptors: [String: [WidgetDescriptor]] = [:]
        var errors: [String: String] = [:]
        var generatedAt = Date()

        /// Every known card the request token names — an exact card id, or a family id naming all of
        /// that family's cards. Pure string matching, deliberately: the answer never depends on which
        /// account is logged in, what's enabled, or any other runtime state. Sorted for stable output.
        /// Empty means the token names nothing (404).
        func matchingCardIDs(for token: String) -> [String] {
            knownIDs.filter { $0 == token || ProviderAccountID.family(of: $0) == token }.sorted()
        }

        /// A copy whose snapshots carry live card titles: `titles` maps card id → resolved title
        /// (from the account registry, so renames show). Applied where the state is captured — the
        /// snapshots themselves always store the derived name, so a rename never persists into the
        /// cache or iCloud. Cards without an entry keep their baked name.
        ///
        /// Email addresses are stripped on the way out (see `withoutEmailAddress`): an extra account
        /// card's derived title is built from the login's `email (Organization)` label, so the raw
        /// title would publish the user's address to every reader of this machine-facing surface. The
        /// dashboard and menu bar render the account store directly and still show the full address.
        func resolvingDisplayNames(_ titles: [String: String]) -> State {
            guard !titles.isEmpty else { return self }
            var state = self
            state.snapshots = snapshots.mapValues { snapshot in
                guard let title = titles[snapshot.providerID] else { return snapshot }
                var snapshot = snapshot
                snapshot.displayName = Self.withoutEmailAddress(title, cardID: snapshot.providerID)
                return snapshot
            }
            return state
        }

        /// `title` with any email address replaced by the card's own short account hash — which the
        /// reader already has, since it is part of the card id this snapshot is keyed by. A title with
        /// no address (the stock family name, an organization, or a user's rename) is returned
        /// unchanged, so the common case still reads exactly as it does in the app.
        static func withoutEmailAddress(_ title: String, cardID: String) -> String {
            let replacement = ProviderAccountID.accountHash(of: cardID) ?? "account"
            let masked = title
                .split(separator: " ", omittingEmptySubsequences: false)
                .map { token -> String in
                    // An address is recognized the same minimal way the labels are built: a bare
                    // `local@domain` token. Trailing punctuation from the "email (Org)" format is kept.
                    let trimmed = token.trimmingCharacters(in: CharacterSet(charactersIn: "(),;<>"))
                    guard trimmed.contains("@"),
                          !trimmed.hasPrefix("@"),
                          !trimmed.hasSuffix("@"),
                          trimmed.split(separator: "@").count == 2,
                          trimmed.split(separator: "@").last?.contains(".") == true
                    else {
                        return String(token)
                    }
                    return String(token).replacingOccurrences(of: trimmed, with: replacement)
                }
                .joined(separator: " ")
            return masked
        }
    }

    struct Response: Equatable, Sendable {
        var status: Int
        var body: Data?
        /// The single origin to echo in `Access-Control-Allow-Origin`, or `nil` to emit no CORS headers
        /// at all (a native client, or a refused browser origin). Never `*` — see `LocalAPIAccessPolicy`.
        var allowedOrigin: String?
    }

    static func respond(
        method: String,
        path: String,
        origin: String? = nil,
        policy: LocalAPIAccessPolicy = .current,
        state: State
    ) -> Response {
        // Access is decided before routing, so a refused browser origin can't reach a handler at all.
        let allowedOrigin: String?
        switch policy.decide(origin: origin) {
        case .allowedWithoutCORS:
            allowedOrigin = nil
        case .allowed(let origin):
            allowedOrigin = origin
        case .denied:
            AppLog.debug(.localAPI, "refused cross-origin request")
            return error(403, "origin_not_allowed", nil)
        }

        // Preflight support: OPTIONS anywhere is 204 + the CORS headers for an allowed origin.
        if method == "OPTIONS" {
            return Response(status: 204, body: nil, allowedOrigin: allowedOrigin)
        }

        let segments = path.split(separator: "?", maxSplits: 1)[0]
            .split(separator: "/")
            .map(String.init)

        switch (segments.count, segments.first, segments.dropFirst().first) {
        case (2, "v1", "limits"):
            guard method == "GET" else { return error(405, "method_not_allowed", allowedOrigin) }
            return Response(
                status: 200,
                body: LocalLimitsAPI.encode(providerIDs: state.enabledOrderedIDs, state: state),
                allowedOrigin: allowedOrigin
            )

        case (3, "v1", "limits"):
            guard method == "GET" else { return error(405, "method_not_allowed", allowedOrigin) }
            // The token names cards by plain string matching (see `matchingCardIDs`). The envelope is
            // already keyed by card id, so one card and a whole family serialize identically; a
            // matched card with no data yet simply has no entry. Only a token naming nothing is 404.
            let providerIDs = state.matchingCardIDs(for: segments[2])
            guard !providerIDs.isEmpty else { return error(404, "provider_not_found", allowedOrigin) }
            return Response(
                status: 200,
                body: LocalLimitsAPI.encode(providerIDs: providerIDs, state: state),
                allowedOrigin: allowedOrigin
            )

        case (2, "v1", "usage"):
            guard method == "GET" else { return error(405, "method_not_allowed", allowedOrigin) }
            let snapshots = state.enabledOrderedIDs.compactMap { state.snapshots[$0] }
            return Response(
                status: 200,
                body: encode(snapshots.map(WireSnapshot.init)),
                allowedOrigin: allowedOrigin
            )

        case (3, "v1", "usage"):
            guard method == "GET" else { return error(405, "method_not_allowed", allowedOrigin) }
            // Same matching as `/v1/limits/:token`, same always-an-array shape as the collection
            // route: every matched card with a snapshot, `[]` when the matches have no data yet.
            // (Breaking change from the original single-object shape, made before multi-account
            // ships so the shape never has to fork on how many cards a token names.)
            let providerIDs = state.matchingCardIDs(for: segments[2])
            guard !providerIDs.isEmpty else { return error(404, "provider_not_found", allowedOrigin) }
            let snapshots = providerIDs.compactMap { state.snapshots[$0] }
            return Response(
                status: 200,
                body: encode(snapshots.map(WireSnapshot.init)),
                allowedOrigin: allowedOrigin
            )

        default:
            return error(404, "not_found", allowedOrigin)
        }
    }

    /// Sent before any request line is parsed, so there is no `Origin` to echo — and nothing to leak
    /// either, since the body is a fixed error code.
    static let busy = error(503, "server_busy", nil)

    private static func error(_ status: Int, _ code: String, _ allowedOrigin: String?) -> Response {
        Response(
            status: status,
            body: Data(#"{"error":"\#(code)"}"#.utf8),
            allowedOrigin: allowedOrigin
        )
    }

    private static func encode(_ value: some Encodable) -> Data {
        (try? JSONEncoder().encode(value)) ?? Data("[]".utf8)
    }

    // MARK: - Wire types (the documented public shape, distinct from the internal cache Codable)

    private struct WireSnapshot: Encodable {
        let snapshot: ProviderSnapshot

        init(_ snapshot: ProviderSnapshot) { self.snapshot = snapshot }

        enum CodingKeys: String, CodingKey {
            case providerId, displayName, plan, lines, fetchedAt
        }

        func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            try container.encode(snapshot.providerID, forKey: .providerId)
            try container.encode(snapshot.displayName, forKey: .displayName)
            try container.encode(snapshot.plan, forKey: .plan)
            try container.encode(snapshot.lines.map(WireLine.init), forKey: .lines)
            try container.encode(OpenUsageISO8601.string(from: snapshot.refreshedAt), forKey: .fetchedAt)
        }
    }

    private struct WireLine: Encodable {
        let line: MetricLine

        init(_ line: MetricLine) { self.line = line }

        enum CodingKeys: String, CodingKey {
            case type, label, value, used, limit, format, resetsAt, periodDurationMs, color, subtitle, text, points, note
        }

        func encode(to encoder: Encoder) throws {
            var container = encoder.container(keyedBy: CodingKeys.self)
            switch line {
            case .text(let label, let value, let color, let subtitle):
                try container.encode("text", forKey: .type)
                try container.encode(label, forKey: .label)
                try container.encode(value, forKey: .value)
                try container.encode(color, forKey: .color)        // explicit null, like the original
                try container.encode(subtitle, forKey: .subtitle)
            case .values(let label, let values, let color, let expiriesAt, _, _):
                // Serialize as the original `text` shape (one combined `value` string) so existing
                // local-API integrations keep working: dollars in full, counts compact — exactly the
                // string the mapper used to produce (e.g. "$5.17 · 9.2M tokens").
                // Per-model hover details are UI-only for now and are intentionally omitted from this
                // documented public wire shape.
                try container.encode("text", forKey: .type)
                try container.encode(label, forKey: .label)
                try container.encode(Self.legacyValueString(values), forKey: .value)
                try container.encode(color, forKey: .color)
                try container.encodeNil(forKey: .subtitle)
                // Expose the soonest expiry (Codex reset credits) as ISO-8601 so consumers get the next
                // one without us baking a display string — same `resetsAt` field a progress row uses.
                try container.encodeIfPresent(expiriesAt.min().map(OpenUsageISO8601.string(from:)), forKey: .resetsAt)
            case .progress(let label, let used, let limit, let format, let resetsAt, let periodDurationMs, let color):
                try container.encode("progress", forKey: .type)
                try container.encode(label, forKey: .label)
                try container.encode(used, forKey: .used)
                try container.encode(limit, forKey: .limit)
                try container.encode(format, forKey: .format)      // {"kind": ...} (+ "suffix" for counts)
                try container.encodeIfPresent(resetsAt.map(OpenUsageISO8601.string(from:)), forKey: .resetsAt)
                try container.encodeIfPresent(periodDurationMs, forKey: .periodDurationMs)
                try container.encode(color, forKey: .color)
            case .badge(let label, let text, let color, let subtitle):
                try container.encode("badge", forKey: .type)
                try container.encode(label, forKey: .label)
                try container.encode(text, forKey: .text)
                try container.encode(color, forKey: .color)
                try container.encode(subtitle, forKey: .subtitle)
            case .chart(let label, let points, let note):
                // The original app's `barChart` line shape: per-day {label, value, valueLabel} points
                // plus an optional source note, so existing local-API integrations read the trend too.
                try container.encode("barChart", forKey: .type)
                try container.encode(label, forKey: .label)
                try container.encode(points, forKey: .points)
                try container.encodeIfPresent(note, forKey: .note)
                try container.encodeNil(forKey: .color)
            }
        }

        /// The legacy combined string for a `.values` row: each value formatted (dollars full so cents
        /// survive, counts compact like the mapper's old `formatTokens`) and joined with " · ".
        private static func legacyValueString(_ values: [MetricValue]) -> String {
            values
                .map { MetricFormatter.string(for: $0, style: $0.kind == .count ? .tray : .full) }
                .joined(separator: " · ")
        }
    }
}
