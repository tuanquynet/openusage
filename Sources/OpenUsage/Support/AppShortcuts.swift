import KeyboardShortcuts

extension KeyboardShortcuts.Name {
    /// Toggles the menu-bar popover from anywhere. No default combo — the user records one on the
    /// popover's Settings screen (the recorder field clears with its ⓧ, which disables the shortcut).
    ///
    /// `nonisolated(unsafe)` because `KeyboardShortcuts.Name` is not declared `Sendable` in the 1.x
    /// line (2.x adds the annotation). It is sound: the type is a struct wrapping the string key
    /// `"togglePopover"`, this constant is never mutated after creation, and the library reads it from
    /// its own main-thread APIs. Drop the annotation if the dependency ever moves to 2.x.
    nonisolated(unsafe) static let togglePopover = Self("togglePopover")
}
