# Rust rewrite

Branch: `rust/rewrite`. The Swift app in `Sources/` keeps shipping and stays the source of truth until a
subsystem's Rust port passes its own tests _and_ has been diffed against the Swift behavior. Nothing in
`Sources/` is deleted as part of a port.

## Layout

```
Cargo.toml                       workspace
crates/openusage-core/           the app-owned vocabulary: metric lines, snapshots, formatting, ids
crates/openusage-local-api/      the loopback API: origin policy, head parsing, routing, transport
```

`cargo test` runs everything; `cargo fmt` and `cargo clippy --all-targets` are expected to be clean.

## What is ported

| Rust                          | From                                                             | Notes                                                                    |
| ----------------------------- | ---------------------------------------------------------------- | ------------------------------------------------------------------------ |
| `openusage-core::metric`      | `Models/MetricKind,MetricValue,MetricLine.swift`                 | serde shape matches the Swift `Codable` field for field                  |
| `openusage-core::snapshot`    | `Models/ProviderSnapshot.swift`, `Providers/ErrorCategory.swift` | `usageHistory` rides along untyped until the history port                |
| `openusage-core::format`      | `Support/MetricFormatter.swift`, `Support/Formatters.currency`   | one definition of "compact" (12.9K / 3.4M / 1.2B)                        |
| `openusage-core::iso8601`     | `Support/OpenUsageISO8601.swift`                                 | plus the Swift reference-date encoding used by the cache                 |
| `openusage-core::account_id`  | `ProviderAccountID`                                              | `family@<hash8>` card ids, SHA-256 truncated to 4 bytes                  |
| `openusage-core::descriptor`  | `Models/LimitResourceDescriptor,WidgetDescriptor.swift`          | only the machine-facing half; `sample: WidgetData` waits for the UI port |
| `openusage-local-api::policy` | `Services/LocalAPIAccessPolicy.swift`                            | closed by default; `Origin` allowlist from `~/.openusage/config.json`    |
| `openusage-local-api::http`   | `LocalUsageServer.header` / `parseRequestLine`                   | first header wins, control characters refused, malformed head → 404      |
| `openusage-local-api::api`    | `Services/LocalUsageAPI.swift`                                   | routing, legacy `usage` wire shape, email masking                        |
| `openusage-local-api::limits` | `Services/LocalLimitsAPI.swift`                                  | `openusage.limits.v1`, sorted keys                                       |
| `openusage-local-api::server` | `Services/LocalUsageServer.swift`                                | `std::net` + threads, 16-slot cap, 10s head timeout                      |

Two intentional differences from the Swift transport:

- The concurrency slot is an RAII guard rather than an idempotent `finish`, so the "timeout races a
  completed request" double-release that the Swift version had to guard against cannot be expressed.
- The head timeout is the socket's read deadline instead of a parallel task.

## Not ported yet, in the order it makes sense to do it

1. **Pricing** (`Pricing/`, ~900 LOC) — pure computation over a JSON supplement, no macOS surface.
2. **Provider clients** (`Providers/`, ~13k LOC) — the bulk of the app. Needs an HTTP client
   (`reqwest`), the JSONL log scanners, and the credential stores. The credential stores are where
   macOS re-enters: Keychain items must go through the Security framework, which means `objc2` /
   `security-framework`, not a subprocess (see `SECURITY-REVIEW-2026-07-31.md`, VULN-001).
3. **Stores** (`Stores/`, ~4.4k LOC) — cache, layout, settings. `UserDefaults` and iCloud KVS are
   macOS APIs; the file-backed parts port cleanly.
4. **CLI** (`Sources/OpenUsageCLI`) — small, and the natural first shipping Rust binary, but it reads
   the app's `UserDefaults` suite today, so it lands after the stores.
5. **UI** (`Views/` + `App/`, ~8.5k LOC SwiftUI, NSStatusItem, Sparkle, KeyboardShortcuts) — **open
   question, see below.**

## Open question: the menu-bar UI

There is no Rust equivalent of this app's UI layer. A faithful port means driving AppKit/SwiftUI through
`objc2` by hand — including the Liquid Glass work, the status-item strip, the popover, and Sparkle
updates — which would be substantially more code than the SwiftUI it replaces and would lose the
platform-native behavior the app is built around.

Three viable shapes, in the order I'd recommend them:

1. **Rust core + Swift UI (recommended).** Everything above the UI becomes Rust, exposed as a C ABI
   staticlib that the existing SwiftUI app links. The UI code barely changes, and the ports can land
   one subsystem at a time behind a stable boundary.
2. **Full Rust, new UI.** A Rust GUI toolkit or a `tao`/`muda` tray app. This is a different product:
   no Liquid Glass, no native popover behavior, different look and feel on macOS.
3. **Full Rust via `objc2`.** Faithful, and the largest and riskiest of the three.

The subsystems in the "not ported yet" list are needed under all three, so work continues there while
this is decided.
