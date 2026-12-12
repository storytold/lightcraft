//! Finding LightCraft computers on the local network: DNS-SD over multicast DNS (RFC 6762, RFC 6763).
//!
//! A computer announces itself only while it is open for pairing or syncs automatically, under a random
//! instance and host name drawn anew each time; its TXT record holds the protocol version and the name its
//! owner gave it. Nothing in it lasts from one announcement to the next but that name, so the network can't
//! follow a computer by its announcements. Which computer it really is, the handshake tells.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::Serialize;

use crate::{PeerError, Result, hex};

/// The DNS-SD service LightCraft sync announces.
pub const SERVICE: &str = "_lightcraft-sync._tcp.local.";
/// The protocol version in the TXT record.
pub const VERSION: &str = "1";

/// A computer seen on the network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Nearby {
    /// Its announcement's name (changes every time it announces).
    pub instance: String,
    /// The name its owner gave it.
    pub name: String,
    /// Where to reach it.
    pub addresses: Vec<SocketAddr>,
}

pub struct Discovery {
    daemon: ServiceDaemon,
    own: String,
    events: mdns_sd::Receiver<ServiceEvent>,
    found: BTreeMap<String, Nearby>,
}

fn random_id() -> Result<String> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| PeerError::Key(e.to_string()))?;
    Ok(hex(&b))
}

fn mdns(e: mdns_sd::Error) -> PeerError {
    PeerError::Io(format!("network discovery: {e}"))
}

impl Discovery {
    /// Announce this computer as `name`, reachable on `port`, and look for the others.
    pub fn start(name: &str, port: u16) -> Result<Discovery> {
        let daemon = ServiceDaemon::new().map_err(mdns)?;
        let id = random_id()?;
        let instance = format!("LightCraft {id}");
        let host = format!("lightcraft-{id}.local.");
        let shown: String = name.chars().filter(|c| !c.is_control()).take(63).collect();
        let txt = [("v", VERSION), ("n", shown.as_str())];
        let info = ServiceInfo::new(SERVICE, &instance, &host, "", port, &txt[..]).map_err(mdns)?.enable_addr_auto();
        let own = info.get_fullname().to_string();
        daemon.register(info).map_err(mdns)?;
        let events = daemon.browse(SERVICE).map_err(mdns)?;
        Ok(Discovery { daemon, own, events, found: BTreeMap::new() })
    }

    /// The computers seen so far (this one left out), with what the network said since the last call.
    pub fn nearby(&mut self) -> Vec<Nearby> {
        while let Ok(event) = self.events.try_recv() {
            match event {
                ServiceEvent::ServiceResolved(s) if s.get_fullname() != self.own && s.get_property_val_str("v") == Some(VERSION) => {
                    let port = s.get_port();
                    let addresses = s.get_addresses().iter().map(|ip| SocketAddr::new(ip.to_ip_addr(), port)).collect();
                    let name = s.get_property_val_str("n").unwrap_or_default().to_string();
                    self.found.insert(s.get_fullname().to_string(), Nearby { instance: s.get_fullname().to_string(), name, addresses });
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    self.found.remove(&fullname);
                }
                _ => {}
            }
        }
        self.found.values().cloned().collect()
    }

    /// Stop announcing and looking.
    pub fn stop(self) {
        let _ = self.daemon.shutdown();
    }
}

/// Read `host:port` (IPv4, `[IPv6]:port` or a name resolved here).
pub fn parse_address(text: &str) -> Result<Vec<SocketAddr>> {
    use std::net::ToSocketAddrs;
    let text = text.trim();
    if text.is_empty() || text.len() > 300 || text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(PeerError::Protocol("not an address: give host:port".into()));
    }
    let found: Vec<SocketAddr> = text.to_socket_addrs().map_err(|e| PeerError::Io(format!("{text}: {e}")))?.collect();
    if found.is_empty() { Err(PeerError::Io(format!("{text}: no such computer"))) } else { Ok(found) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_and_garbage_does_not() {
        assert!(parse_address("127.0.0.1:7000").is_ok_and(|a| a[0].port() == 7000));
        assert!(parse_address("[::1]:7000").is_ok());
        for bad in ["", "127.0.0.1", "a b:1", "1.2.3.4:99999", "\u{0}:1"] {
            assert!(parse_address(bad).is_err(), "{bad:?}");
        }
    }
}
