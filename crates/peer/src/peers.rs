//! The computers paired with this one (`peers.json` in the settings folder): by public key, with the name
//! their owner gave them and what this computer takes from each. Nothing in it is secret.
//!
//! Forgetting a computer keeps its key, marked forgotten: a conversation from it is refused, and it isn't
//! offered for pairing again unless its owner pairs it on purpose.

use serde::{Deserialize, Serialize};

/// What this computer takes from a paired one, besides the catalog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Content {
    /// Only the catalog: the photos' files are already here (a shared drive).
    CatalogOnly,
    /// The catalog and the small previews: every photo can be seen and edited here; the files stay there.
    #[default]
    SmartPreviews,
    /// The catalog and the photos' files.
    Originals,
}

impl Content {
    pub fn parse(s: &str) -> Option<Content> {
        match s {
            "catalogOnly" => Some(Content::CatalogOnly),
            "smartPreviews" => Some(Content::SmartPreviews),
            "originals" => Some(Content::Originals),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Content::CatalogOnly => "catalogOnly",
            Content::SmartPreviews => "smartPreviews",
            Content::Originals => "originals",
        }
    }
}

/// One paired computer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerRecord {
    /// Its public key (hex): its identity.
    pub key: String,
    /// The name its owner gave it (shown; not its identity).
    pub name: String,
    /// When it was paired (local ISO 8601 time).
    pub paired: String,
    /// Forgotten here: refused until paired again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forgotten: bool,
    #[serde(default)]
    pub content: Content,
    /// Sync with it whenever both are on the same network.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Where its photos' files go here (none: a folder in the library named after it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<String>,
    /// Where it was last reached (`host:port`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// When the last sync with it ended (local ISO 8601 time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<String>,
}

/// This computer's name and the computers paired with it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerList {
    /// The name this computer shows others (empty: [`PeerList::DEFAULT_NAME`]).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub peers: Vec<PeerRecord>,
    /// The port this computer listened on last: taken again when it is free, so the others find it where
    /// they last reached it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl PeerList {
    /// A name that tells nothing about its owner (not the computer's host name, which often names them).
    pub const DEFAULT_NAME: &'static str = "LightCraft computer";

    pub fn from_json(text: &str) -> Result<PeerList, String> {
        serde_json::from_str(text).map_err(|e| format!("peers.json: {e}"))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        if self.name.trim().is_empty() { Self::DEFAULT_NAME } else { &self.name }
    }

    /// The record of key `key` (hex), forgotten or not.
    pub fn get(&self, key: &str) -> Option<&PeerRecord> {
        self.peers.iter().find(|p| p.key.eq_ignore_ascii_case(key))
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut PeerRecord> {
        self.peers.iter_mut().find(|p| p.key.eq_ignore_ascii_case(key))
    }

    /// The paired (not forgotten) computer with key `key`.
    pub fn pinned(&self, key: &str) -> Option<&PeerRecord> {
        self.get(key).filter(|p| !p.forgotten)
    }

    /// Pair `record` (again: a forgotten computer paired on purpose comes back, keeping its settings).
    pub fn add(&mut self, record: PeerRecord) {
        match self.get_mut(&record.key) {
            Some(p) => {
                p.forgotten = false;
                p.name = record.name;
                p.paired = record.paired;
                if record.address.is_some() {
                    p.address = record.address;
                }
            }
            None => self.peers.push(record),
        }
    }

    /// Forget the computer with key `key`; whether it was paired.
    pub fn forget(&mut self, key: &str) -> bool {
        match self.get_mut(key) {
            Some(p) if !p.forgotten => {
                p.forgotten = true;
                p.auto = false;
                true
            }
            _ => false,
        }
    }

    /// The paired computers, forgotten ones left out.
    pub fn paired(&self) -> impl Iterator<Item = &PeerRecord> {
        self.peers.iter().filter(|p| !p.forgotten)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(key: &str) -> PeerRecord {
        PeerRecord {
            key: key.into(),
            name: "Desk".into(),
            paired: "2026-11-29T10:00:00".into(),
            forgotten: false,
            content: Content::default(),
            auto: true,
            destination: None,
            address: None,
            last_sync: None,
        }
    }

    #[test]
    fn a_forgotten_computer_is_refused_until_paired_again() {
        let mut l = PeerList::default();
        l.add(rec("ab12"));
        assert!(l.pinned("AB12").is_some());
        assert!(l.forget("ab12"));
        assert!(l.pinned("ab12").is_none() && l.get("ab12").is_some(), "kept, forgotten");
        assert!(!l.get("ab12").is_some_and(|p| p.auto), "no automatic sync with a forgotten computer");
        l.add(rec("ab12"));
        assert!(l.pinned("ab12").is_some());
        assert_eq!(l.peers.len(), 1);
        assert_eq!(PeerList::from_json(&l.to_json()).unwrap(), l);
    }
}
