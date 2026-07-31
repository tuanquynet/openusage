import Foundation
import Network

/// Loopback-only HTTP/1.1 listener for the read-only usage API on `127.0.0.1:6736`. Starts with
/// the app; when the port is already taken the feature is silently disabled for the session
/// (matching the original app). At most 16 requests are served concurrently — beyond that a
/// connection gets `503 {"error":"server_busy"}` immediately.
@MainActor
final class LocalUsageServer {
    static let port: UInt16 = 6736
    private static let maxConcurrentConnections = 16
    private static let headLimit = 8192
    /// How long a connection may hold its slot without completing a request head. Without this, a client
    /// that opens TCP and never sends `\r\n\r\n` keeps its slot forever (the receive callback simply never
    /// fires), so 16 such connections make the API answer `503` for the rest of the session. Generous
    /// enough that a real client on loopback can never hit it.
    private static let headTimeout: TimeInterval = 10

    private let state: @MainActor () -> LocalUsageAPI.State
    private let queue = DispatchQueue(label: "openusage.local-api")
    private var listener: NWListener?
    private var activeConnections = 0
    /// Connections holding a slot, so `finish` can be made idempotent across the normal path and the
    /// head timeout without either double-releasing.
    private var pending: Set<ObjectIdentifier> = []

    init(state: @escaping @MainActor () -> LocalUsageAPI.State) {
        self.state = state
    }

    func start() {
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = NWEndpoint.hostPort(
            host: "127.0.0.1",
            port: NWEndpoint.Port(rawValue: Self.port)!
        )

        let listener: NWListener
        do {
            listener = try NWListener(using: parameters)
        } catch {
            AppLog.info(.localAPI, "disabled: \(error.localizedDescription)")
            return
        }

        listener.stateUpdateHandler = { state in
            if case .failed(let error) = state {
                // Most commonly the port is already in use — silently disable for this session.
                AppLog.info(.localAPI, "disabled: \(error.localizedDescription)")
            }
        }
        listener.newConnectionHandler = { connection in
            Task { @MainActor [weak self] in
                self?.accept(connection)
            }
        }
        listener.start(queue: queue)
        self.listener = listener
    }

    private func accept(_ connection: NWConnection) {
        connection.start(queue: queue)
        guard activeConnections < Self.maxConcurrentConnections else {
            Self.send(LocalUsageAPI.busy, over: connection)
            return
        }
        activeConnections += 1
        pending.insert(ObjectIdentifier(connection))
        receiveHead(connection, buffered: Data())

        // Slot reclaim: a connection that never completes a head is closed rather than left holding its
        // slot. Fires unconditionally and relies on `finish` being idempotent, so a request that
        // completed normally just no-ops here.
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(Self.headTimeout))
            self?.finish(connection, with: nil)
        }
    }

    /// Reads until the end of the request head (`\r\n\r\n`). GET/OPTIONS bodies are irrelevant,
    /// so the head is all the router needs.
    private func receiveHead(_ connection: NWConnection, buffered: Data) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: Self.headLimit) { data, _, isComplete, error in
            Task { @MainActor [weak self] in
                guard let self else {
                    connection.cancel()
                    return
                }
                var buffered = buffered
                if let data {
                    buffered.append(data)
                }
                if let headEnd = buffered.range(of: Data("\r\n\r\n".utf8)) {
                    let head = String(data: buffered[..<headEnd.lowerBound], encoding: .utf8) ?? ""
                    self.finish(connection, with: self.route(head: head))
                } else if error != nil || isComplete || buffered.count >= Self.headLimit {
                    self.finish(connection, with: nil)
                } else {
                    self.receiveHead(connection, buffered: buffered)
                }
            }
        }
    }

    private func route(head: String) -> LocalUsageAPI.Response {
        let (method, path) = Self.parseRequestLine(head)
        // Path is secret-free (the loopback API serves only normalized usage); Debug-only.
        AppLog.debug(.localAPI, "\(method) \(path)")
        return LocalUsageAPI.respond(
            method: method,
            path: path,
            origin: Self.header("Origin", in: head),
            state: state()
        )
    }

    /// The value of one request header, or `nil` when absent. Case-insensitive on the name (HTTP field
    /// names are), first occurrence wins — a second `Origin` in the same request is a smuggling attempt,
    /// not something to merge, and taking the first keeps the value the access check sees identical to
    /// the one a conforming client sent.
    nonisolated static func header(_ name: String, in head: String) -> String? {
        let target = name.lowercased()
        for line in head.split(separator: "\r\n").dropFirst() {
            guard let colon = line.firstIndex(of: ":") else { continue }
            guard line[..<colon].trimmingCharacters(in: .whitespaces).lowercased() == target else {
                continue
            }
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            // An allowed `Origin` is echoed into a response header, so a value carrying a control
            // character must never get that far. Splitting on CRLF above already excludes `\r\n`, but a
            // bare `\n` (or NUL) inside a line survives that split and would inject a header line. The
            // allowlist would refuse such a value anyway; rejecting it here makes the parser safe on its
            // own rather than by luck.
            guard !value.isEmpty, !value.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
                return nil
            }
            return value
        }
        return nil
    }

    /// Parse the HTTP request line into `(method, path)`. Tolerates an empty/malformed head: a
    /// request that begins with `\r\n\r\n`, or carries invalid UTF-8 (decoded to `""` at the call
    /// site), yields no request line — which must route to a normal `404` rather than trap. The
    /// previous `head.split(...)[0]` force-index crashed the whole `@MainActor` menu-bar process on
    /// any such loopback payload. `nonisolated` + pure so it's unit-testable without the listener.
    nonisolated static func parseRequestLine(_ head: String) -> (method: String, path: String) {
        guard let requestLine = head.split(separator: "\r\n", maxSplits: 1).first else {
            return ("", "/")
        }
        let parts = requestLine.split(separator: " ")
        let method = parts.indices.contains(0) ? String(parts[0]) : ""
        let path = parts.indices.contains(1) ? String(parts[1]) : "/"
        return (method, path)
    }

    /// Idempotent: the first call for a connection releases its slot and answers, later ones (the head
    /// timeout racing a completed request, or vice versa) do nothing. Before this was guarded, both
    /// paths could decrement `activeConnections`, drifting it negative and eventually letting the
    /// concurrency cap be exceeded.
    private func finish(_ connection: NWConnection, with response: LocalUsageAPI.Response?) {
        guard pending.remove(ObjectIdentifier(connection)) != nil else { return }
        activeConnections -= 1
        if let response {
            Self.send(response, over: connection)
        } else {
            connection.cancel()
        }
    }

    private nonisolated static func send(_ response: LocalUsageAPI.Response, over connection: NWConnection) {
        let reason: String = switch response.status {
        case 200: "OK"
        case 204: "No Content"
        case 403: "Forbidden"
        case 404: "Not Found"
        case 405: "Method Not Allowed"
        case 503: "Service Unavailable"
        default: "OK"
        }
        var head = "HTTP/1.1 \(response.status) \(reason)\r\n"
        // CORS headers appear ONLY for an origin the policy allowed, echoing that exact origin — never
        // `*`, which told every web page the user had open that it could read this body. A native client
        // sends no `Origin` and needs no CORS header at all. `Vary: Origin` keeps any cache from serving
        // one origin's allowed response to another origin.
        if let allowedOrigin = response.allowedOrigin {
            head += "Access-Control-Allow-Origin: \(allowedOrigin)\r\n"
            head += "Access-Control-Allow-Methods: GET, OPTIONS\r\n"
            head += "Access-Control-Allow-Headers: Content-Type\r\n"
        }
        head += "Vary: Origin\r\n"
        head += "Connection: close\r\n"
        if let body = response.body {
            head += "Content-Type: application/json\r\n"
            head += "Content-Length: \(body.count)\r\n\r\n"
            connection.send(content: Data(head.utf8) + body, completion: .contentProcessed { _ in
                connection.cancel()
            })
        } else {
            head += "Content-Length: 0\r\n\r\n"
            connection.send(content: Data(head.utf8), completion: .contentProcessed { _ in
                connection.cancel()
            })
        }
    }
}
