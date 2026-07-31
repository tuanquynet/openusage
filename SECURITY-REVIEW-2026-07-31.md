# Security Review — OpenUsage

**Date:** 2026-07-31
**Reviewed at:** `9d2bf09` (main)
**Fixes:** `bc2a853` on branch `security/argv-credentials-and-local-api-cors`
**Scope:** whole project — 237 Swift files (~35k LOC), build/release scripts, GitHub workflows, entitlements

## Summary

|                                       | Count |
| ------------------------------------- | ----- |
| Critical                              | 0     |
| High                                  | 0     |
| Medium                                | 2     |
| Low (noted, not itemized as findings) | 1     |

**Risk level:** Medium. **Confidence:** High on both findings.

Both Medium findings are fixed in `bc2a853`, along with the Low availability bug found alongside them.
No backdoor or covert data channel was found (see [Backdoor assessment](#backdoor-assessment)).

The codebase is defensively written overall: argument-vector subprocess invocation with no shell,
`O_EXCL | O_NOFOLLOW` + `fchmod` 0600 atomic credential writes, correct SQLite literal escaping, a
loopback-only TLS exception scoped to `127.0.0.1`, hardened-runtime release signing with no
`get-task-allow` and no library-validation opt-out, Sparkle EdDSA update verification, and a thorough
`LogRedaction` layer that every log line passes through. Both findings are in the seams between
otherwise careful components.

---

## Findings

### VULN-001 — Credentials passed as process arguments

- **Severity:** Medium
- **Confidence:** High
- **Status:** Fixed in `bc2a853`
- **Class:** Local credential disclosure / data protection
- **Locations:**
  - `Sources/OpenUsage/Services/SystemClients.swift` — `writeGenericPassword`, `writeGenericPasswordForCurrentUser`, `SQLiteCLIAccessor.run`
  - `Sources/OpenUsage/Providers/Cursor/CursorAuthStore.swift:122-127` — `writeStateValue`

#### Issue

Every keychain write shelled out to `/usr/bin/security` with the secret in `argv`:

```swift
func writeGenericPassword(service: String, value: String) throws {
    try writePassword(["add-generic-password", "-U", "-s", service, "-w", value])
}
```

The value was not a single field but the full serialized credential blob — Claude's `access_token` +
`refresh_token` + scopes, Codex's auth JSON, Cursor's access token. The same pattern reached
`/usr/bin/sqlite3`, where the Cursor token was embedded in SQL passed as an argument:

```swift
let sql = """
INSERT OR REPLACE INTO ItemTable (key, value) VALUES ('\(Self.sqlEscaped(key))', '\(Self.sqlEscaped(value))');
"""
try sqlite.execute(path: Self.stateDBPath, sql: sql)
```

#### Impact

On macOS `KERN_PROCARGS2` is readable by any process with the same uid, so any other program running
as the user could read these tokens out of `ps` output during the spawn window — **without** triggering
the keychain ACL prompt that otherwise gates access to those items. That prompt is the specific
protection at stake here, and argv routing bypassed it.

Writes fire on every token rotation (roughly hourly per signed-in provider — see
`ClaudeProvider.swift:462`), so the window recurred continuously rather than once at setup.

The uid boundary was verified on the review machine: root-owned processes expose only their executable
path to a normal user, while same-uid processes expose full arguments.

#### Corroboration

`Sources/OpenUsage/Services/LanguageServerDiscovery.swift:33-46` performs exactly this read benignly —
it scrapes another process's `--csrf_token` out of `/bin/ps -ax -o command=`. The technique is
demonstrably viable inside this codebase's own threat model.

#### Note

Keychain _reads_ were never affected: `find-generic-password -w` returns the secret on stdout, and only
the service and account names ride in `argv`.

#### Fix applied

- Keychain writes moved in-process to `SecItemUpdate` / `SecItemAdd` (upsert, mirroring the old `-U`),
  eliminating the subprocess entirely. `kSecAttrAccessibleWhenUnlocked` matches the CLI default so
  items behave like the ones the provider CLIs create.
- `ProcessRunner` gained `standardInput` support, drained on a background queue for the same deadlock
  reason the output pipes are, plus a one-time `SIGPIPE` ignore so a child that exits early cannot kill
  the menu-bar process.
- SQL statements now travel on the child's stdin. This required terminating the statement centrally
  (`SQLiteCLIAccessor.terminated`): as an argument `sqlite3` tolerates a missing `;`, but read from
  stdin it reports "incomplete SQL" at EOF, and one existing query (Devin's) has no terminator.

#### Behavior change to be aware of

In-process writes make **OpenUsage** the accessing app rather than `/usr/bin/security`. For keychain
items another tool created (Claude Code, the `codex` CLI), macOS may show a one-time ACL prompt on the
first token rotation after updating. A refused write already degrades gracefully — the app logs and
keeps the rotated token in memory — but this is a real first-run difference for existing users.

---

### VULN-002 — Loopback API unauthenticated with wildcard CORS, serving account email

- **Severity:** Medium
- **Confidence:** High
- **Status:** Fixed in `bc2a853`
- **Class:** Cross-origin information disclosure / PII exposure
- **Locations:**
  - `Sources/OpenUsage/Services/LocalUsageServer.swift:118-121` — CORS headers
  - `Sources/OpenUsage/Services/LocalUsageAPI.swift:36-47` — `resolvingDisplayNames`
  - `Sources/OpenUsage/Stores/ProviderAccountsStore.swift:86-96` — `derivedDisplayName`

#### Issue

Every response carried permissive CORS with no `Origin` check and no authentication:

```swift
head += "Access-Control-Allow-Origin: *\r\n"
head += "Access-Control-Allow-Methods: GET, OPTIONS\r\n"
```

Any web page the user visited while OpenUsage was running could `fetch('http://127.0.0.1:6736/v1/limits')`
and read the response cross-origin.

This was a deliberate, documented compatibility decision — but the documented risk assessment
understated what was served. `docs/local-http-api.md` said _"the same usage numbers shown in the menu
bar — no credentials or tokens are ever served."_ The `displayName` field is resolved at respond time
from the account registry, and for multi-account cards the derived title is built from the account
label, which is `"email (Organization)"`:

```swift
guard let label = label?.nilIfEmpty else { return id }
// Labels are our own "email (Org Name)" format — prefer the org for a short card title.
if label.hasSuffix(")"), let open = label.lastIndex(of: "(") { … return "\(family.capitalized) — \(org)" }
return "\(family.capitalized) — \(label)"   // ← falls through to the email
```

With an organization present the page learned the employer; with no organization it learned the
**account email address** (`DefaultAccountObserver.swift:66-70`).

#### Impact

Silent cross-origin fingerprinting by any visited site: which AI coding tools are installed, plan
tiers, per-window utilization, daily and 30-day dollar spend, and — for extra account cards — the
user's work email and organization name. No credentials leaked, so the documentation was correct on
that point; the PII exposure is what exceeded the stated model.

#### Fix applied

Access is now decided by the request's `Origin`, before routing:

| Request                                                | Result                                                         |
| ------------------------------------------------------ | -------------------------------------------------------------- |
| No `Origin` — the `openusage` CLI, `curl`, native apps | Served, no CORS headers                                        |
| An allowlisted `Origin`                                | Served, that exact origin echoed, plus `Vary: Origin`          |
| Any other `Origin`                                     | `403 {"error":"origin_not_allowed"}`, no CORS headers, no data |

Browsers always send `Origin` on a cross-origin fetch, so "no `Origin`" cannot be a web page and
native integrations are unaffected. Browser integrations opt in via `localAPI.allowedOrigins` in
`~/.openusage/config.json`. Origins compare whole after case-folding and trailing-slash removal, so
scheme, host, **and port** must all match; `Origin: null` is never allowed.

Independently, the machine-facing `displayName` no longer carries an email address — it is replaced
with the card's own short account hash, which the caller already has from the card id. The dashboard
and menu bar still show the full label, and a user's own rename passes through untouched.

#### Found while fixing

The new header parser splits on CRLF, which leaves a bare `LF` inside a value — that would inject a
header line when the origin is echoed back. The allowlist already blocked it (an injected value cannot
match a normal allowlist entry), but the parser now rejects control characters on its own rather than
depending on that.

---

### Low — Connection-slot exhaustion on the local API

- **Severity:** Low (availability, local only)
- **Status:** Fixed in `bc2a853`
- **Location:** `Sources/OpenUsage/Services/LocalUsageServer.swift:52-82`

A connection that opened TCP and never sent `\r\n\r\n` held one of the 16 slots indefinitely — the
receive callback simply never fires — so 16 such connections made the API return `503` for the rest of
the session.

Fixed with a 10-second head timeout and an idempotent `finish`, so the timeout and the normal
completion path cannot both release the same slot (which would have drifted `activeConnections`
negative and eventually let the concurrency cap be exceeded).

---

## Backdoor assessment

No backdoor or covert data channel was found. The four channels one would require:

1. **Outbound destinations.** Every host in the source is accounted for: each provider's own API,
   status pages linked from the UI, two public pricing feeds, the author's gh-pages (pricing supplement
   and Sparkle appcast), and PostHog. Credentials are only ever sent to the provider that issued them;
   no host receives a token it did not mint, and there is no catch-all reporting endpoint.
2. **Telemetry payload.** `TelemetryRecorder.swift:110-148` sends two event types: a random install
   UUID, app/OS version, which providers and metric IDs are enabled, menu-bar style, and per-provider
   success/failure counts bucketed by error category. No usage numbers, dollar amounts, emails, tokens,
   or error strings. `personProfiles = .never`, no `identify()`. Telemetry defaults to on (opt-out),
   disclosed in `docs/privacy.md` — a privacy design choice, not a covert channel.
3. **Inbound control.** The loopback server routes only `GET`/`OPTIONS` to four read-only endpoints;
   everything else is 404/405. No write route, no command endpoint, no eval.
4. **Dynamic code loading.** No `dlopen`, plugin loading, `WKWebView`, `JSContext`, or
   `NSKeyedUnarchiver`. The only `dlsym` resolves two SkyLight symbols for screen-share detection; the
   only `NSAppleScript` is the `/usr/local/bin` symlink installer with correctly quoted constant paths.
   Three dependencies, all pinned to revisions, all mainstream (Sparkle, KeyboardShortcuts, posthog-ios).

The one place remote data influences behavior is the pricing supplement, whose fields are numbers,
model-name strings, and regexes used for model-name matching. A compromised feed could produce wrong
dollar estimates or hang a scan with a pathological regex; it cannot execute anything.

**Caveat:** this assessment covers source at the reviewed commit, not the shipped binary. The DMG is
built by `.github/workflows/release.yml` and notarized; nothing in the source proves the shipped bits
match it. Build from source if you need that guarantee.

---

## Investigated and deliberately not reported

| Pattern                                                                       | Why it is not a finding                                                                                                                                                                                                                                                                               |
| ----------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Hardcoded Google client secret (`AntigravityUsageClient.swift:38`)            | An _installed-application_ (public client) secret extracted from Antigravity, which OAuth 2.0 and Google explicitly do not treat as confidential. The code documents the trade-off. Calling it a leaked secret would be wrong; it does mean Antigravity refresh breaks if Google rotates that client. |
| Root shell via AppleScript (`CommandLineToolInstaller.swift:104-138`)         | Both interpolated values are bundle-derived constants, and the shell + AppleScript quoting helpers are correct.                                                                                                                                                                                       |
| Chromium cookie decryption (`ClaudeDesktopAuthStore.swift:388-455`)           | PBKDF2-SHA1/1003 + AES-128-CBC with a fixed IV is weak in the abstract, but this is a decrypt-only interop implementation of Electron's format. OpenUsage cannot choose different parameters.                                                                                                         |
| SQL string interpolation (Cursor / Devin / Claude Desktop / OpenCode stores)  | Interpolated values are compile-time constants or run through correct `''` doubling.                                                                                                                                                                                                                  |
| Devin `api_server_url` redirection (`DevinAuthStore.swift:67-75`)             | The API key goes to a URL read from the user's own local config, `https://` enforced. Same trust boundary, not attacker-controlled.                                                                                                                                                                   |
| `USE_LOCAL_OAUTH` → `http://localhost:8000` (`ClaudeAuthStore.swift:389-395`) | Plaintext, but gated on the user exporting `USER_TYPE=ant` plus the flag, and loopback-only.                                                                                                                                                                                                          |
| PostHog project token                                                         | Client-side write-only key; correct to commit.                                                                                                                                                                                                                                                        |
| `pull_request_target` in `labeler.yml`                                        | Does not check out PR code — the standard safe usage.                                                                                                                                                                                                                                                 |

---

## Verification status of the fixes

**The fixes have not been built or tested.** The package requires Swift tools 6.2; the review machine
has Swift 6.1.2 with the macOS 15.5 SDK and no Xcode, and the UI layer needs the macOS 26 SDK.

What was done instead:

- **No new compile errors.** The full module was built twice in a scratch tree — once at `HEAD`, once
  with the fixes, identical otherwise. Both fail with the _same_ 21 errors, all in three untouched files
  (`LiquidGlassFallbacks`, `AppNotifications`, `TooMuchTransparencyEffect`) that use macOS-26-only
  SwiftUI APIs. The error-set diff is empty, so the six edited files produced no diagnostics in either
  run. Note this is narrower than a green build: the library never fully compiled and nothing linked.
- **29 behavioral checks pass** against the real implementations, extracted verbatim into a standalone
  binary: policy decisions, origin normalization, suffix/port/`null`-origin refusals, header parsing
  (case, duplicates, control characters, request-line spoofing), email masking, SQL termination.
- All eight changed and added files pass `swiftc -parse`.

**Still unverified — run before merging:**

1. `swift test` on a 6.2 toolchain, including the two added test files
   (`LocalAPIAccessPolicyTests`, `CredentialArgvExposureTests`).
2. That `SecItemAdd` / `SecItemUpdate` writes an item the existing CLI read path finds — a real
   round-trip against the login keychain.
3. That `sqlite3` accepts the statement on stdin against a live Cursor database.

Items 2 and 3 replace a working mechanism with a different one, so they are the two least suited to
shipping on type-checking alone.

To get a working toolchain: `sudo softwareupdate --install "Command Line Tools for Xcode 26.6-26.6"`
(~900 MB, ships Swift 6.2 _and_ the macOS 26 SDK). A swift.org standalone toolchain or `swiftly` is
**not** sufficient — it provides the compiler but uses the active developer directory's SDK, leaving
the three UI files still broken.

---

## Methodology note

Findings were confirmed by tracing data flow rather than by pattern matching, per the review process:
input sources traced to their origin, framework mitigations checked, and configuration read before
flagging. Server-controlled values (settings, environment, hardcoded constants) were treated as
non-attacker-controlled. Test files were out of scope.
