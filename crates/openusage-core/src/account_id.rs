//! Card-id helpers for the account-first model (`Stores/ProviderAccountsStore.swift`).
//!
//! The account occupying a family's default home when first observed keeps the bare family id
//! (`claude`, `codex`) as its permanent record id — that is what makes existing installs migrate by
//! doing nothing. Any later account of the same family mints `family@<hash8>` from its identity key.

use sha2::{Digest, Sha256};

/// The family ids that participate in the account-first model.
pub const FAMILIES: [&str; 2] = ["claude", "codex"];

/// `claude@ab12cd34` — a stable, non-reversible id derived from the account's identity key.
pub fn make(family: &str, identity_key: &str) -> String {
    format!("{family}@{}", hash8(identity_key))
}

/// The 8-hex-char identity digest card ids are built from, exposed for other identity-derived ids
/// (the iCloud remote-only pseudo providers).
pub fn hash8(identity_key: &str) -> String {
    let digest = Sha256::digest(identity_key.to_lowercase().as_bytes());
    digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The family a card id belongs to: `claude@ab12cd34` → `claude`; a bare id maps to itself.
pub fn family(card_id: &str) -> &str {
    card_id
        .split_once('@')
        .map(|(family, _)| family)
        .unwrap_or(card_id)
}

/// Whether a card id names an extra account card rather than a bare provider id.
pub fn is_account_card(card_id: &str) -> bool {
    card_id.contains('@')
}

/// The identity digest half of a card id: `claude@ab12cd34` → `ab12cd34`, `None` for a bare id. Used
/// where a non-reversible stand-in for the account is needed in place of its email address.
pub fn account_hash(card_id: &str) -> Option<&str> {
    card_id
        .split_once('@')
        .map(|(_, hash)| hash)
        .filter(|hash| !hash.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_case_folded_and_stable() {
        let id = make("claude", "User@Example.com");
        assert_eq!(id, make("claude", "user@example.com"));
        assert_eq!(id.len(), "claude@".len() + 8);
        assert!(id.starts_with("claude@"));
    }

    #[test]
    fn a_bare_id_is_its_own_family_and_has_no_hash() {
        assert_eq!(family("claude"), "claude");
        assert_eq!(family("claude@ab12cd34"), "claude");
        assert!(!is_account_card("claude"));
        assert!(is_account_card("claude@ab12cd34"));
        assert_eq!(account_hash("claude"), None);
        assert_eq!(account_hash("claude@"), None);
        assert_eq!(account_hash("claude@ab12cd34"), Some("ab12cd34"));
    }
}
