import XCTest
@testable import OpenUsage

/// Credentials must never reach a subprocess through `argv`: on macOS `KERN_PROCARGS2` lets any
/// same-uid process read another's full argument vector (`ps -o command=`), which would publish the
/// secret past the keychain/database ACL meant to gate it. This repo's own `LanguageServerDiscovery`
/// harvests another process's `--csrf_token` that exact way, so the read is not hypothetical.
final class CredentialArgvExposureTests: XCTestCase {
    /// Records how each subprocess was invoked so a test can assert where the secret went.
    private final class RecordingRunner: ProcessRunning, @unchecked Sendable {
        var arguments: [String] = []
        var standardInput: Data?
        var result = ProcessResult(exitCode: 0, stdout: "", stderr: "")

        func run(
            executable: String,
            arguments: [String],
            environment: [String: String],
            timeout: TimeInterval
        ) throws -> ProcessResult {
            self.arguments = arguments
            return result
        }

        func run(
            executable: String,
            arguments: [String],
            environment: [String: String],
            standardInput: Data?,
            timeout: TimeInterval
        ) throws -> ProcessResult {
            self.arguments = arguments
            self.standardInput = standardInput
            return result
        }
    }

    func testSQLiteStatementTravelsOnStdinNotArgv() throws {
        let database = FileManager.default.temporaryDirectory
            .appendingPathComponent("OpenUsageTests.argv.\(UUID().uuidString).sqlite")
        try Data().write(to: database)
        defer { try? FileManager.default.removeItem(at: database) }

        let runner = RecordingRunner()
        let secret = "eyJhbGciOiJIUzI1NiJ9.super-secret-access-token.signature"
        try SQLiteCLIAccessor(processRunner: runner).execute(
            path: database.path,
            sql: "INSERT OR REPLACE INTO ItemTable (key, value) VALUES ('token', '\(secret)');"
        )

        // The whole point: no argument may contain the token.
        for argument in runner.arguments {
            XCTAssertFalse(argument.contains(secret), "secret leaked into argv: \(argument)")
            XCTAssertFalse(argument.contains("INSERT"), "SQL leaked into argv: \(argument)")
        }
        let stdin = String(decoding: try XCTUnwrap(runner.standardInput), as: UTF8.self)
        XCTAssertTrue(stdin.contains(secret))
        // sqlite3 reading from stdin needs a terminator or it reports "incomplete SQL" at EOF.
        XCTAssertTrue(stdin.hasSuffix(";\n"))
    }

    func testStatementWithoutTrailingSemicolonIsTerminated() {
        // One existing query (Devin's) has no terminator; as an argument sqlite3 tolerated that.
        XCTAssertEqual(SQLiteCLIAccessor.terminated("SELECT value FROM ItemTable LIMIT 1"), "SELECT value FROM ItemTable LIMIT 1;\n")
        XCTAssertEqual(SQLiteCLIAccessor.terminated("SELECT 1;"), "SELECT 1;\n")
        XCTAssertEqual(SQLiteCLIAccessor.terminated("\n  SELECT 1  \n"), "SELECT 1;\n")
    }

    func testKeychainWritesLaunchNoSubprocessAtAll() {
        // Writes now go through the Security framework in-process, so the runner is never touched.
        // (A real write is not attempted here — that would mutate the developer's login keychain.)
        let runner = RecordingRunner()
        let accessor = SecurityKeychainAccessor(processRunner: runner)
        _ = try? accessor.readGenericPassword(service: "com.openusage.tests.absent")
        XCTAssertTrue(
            runner.arguments.allSatisfy { !$0.contains("add-generic-password") },
            "keychain writes must not shell out to `security add-generic-password -w <secret>`"
        )
    }
}
