//! Where machines in this server's own network reach it without its name
//! ([`crate::fleet::route`] is their side).

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use crate::config::{DirectAddress, FleetCfg};
use crate::fleet::proto::DirectPath;
use crate::fleet::route::{is_lan, own_address};

/// What the server says of itself in `GET /fleet/v1/whoami`.
#[derive(Clone, Debug)]
pub struct Direct {
    on: bool,
    named: Vec<DirectAddress>,
    bind: IpAddr,
    port: u16,
    /// The fingerprint of its certificate.
    cert: String,
    /// The address last found, for while there is none to find (the network is just coming up).
    last: Arc<Mutex<Option<IpAddr>>>,
}

impl Direct {
    pub fn new(cfg: &FleetCfg, cert: &str) -> Direct {
        Direct {
            on: cfg.direct,
            named: cfg.direct_addresses.clone(),
            bind: cfg.bind,
            port: cfg.port,
            cert: cert.to_owned(),
            last: Arc::default(),
        }
    }

    /// `None`: only this host reaches the server.
    pub fn said(&self) -> Option<DirectPath> {
        self.said_with(|| {
            // Documentation addresses: only the routing table is looked at, nothing is sent.
            let anywhere = [
                SocketAddr::from(([192, 0, 2, 1], 9)),
                SocketAddr::from(([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 9)),
            ];
            anywhere
                .into_iter()
                .filter_map(own_address)
                .find(|ip| is_lan(*ip))
        })
    }

    fn said_with(&self, own: impl FnOnce() -> Option<IpAddr>) -> Option<DirectPath> {
        let addrs: Vec<SocketAddr> = if !self.named.is_empty() {
            let port = |a: &DirectAddress| a.port.unwrap_or(self.port);
            self.named
                .iter()
                .map(|a| SocketAddr::new(a.ip, port(a)))
                .collect()
        } else if self.bind.is_loopback() {
            return None;
        } else if self.bind.is_unspecified() {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            *last = own().or(*last);
            last.iter()
                .map(|ip| SocketAddr::new(*ip, self.port))
                .collect()
        } else if is_lan(self.bind) {
            vec![SocketAddr::new(self.bind, self.port)]
        } else {
            // A VPN's or a public address: named if it is wanted.
            return None;
        };
        Some(DirectPath {
            addrs: addrs.iter().map(SocketAddr::to_string).collect(),
            cert: self.cert.clone(),
            on: self.on,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(bind: &str, named: &[&str]) -> Direct {
        let cfg = FleetCfg {
            direct: true,
            bind: bind.parse().unwrap(),
            direct_addresses: named.iter().map(|a| a.parse().unwrap()).collect(),
            ..FleetCfg::default()
        };
        Direct::new(&cfg, "ab")
    }

    #[test]
    fn the_server_names_the_address_machines_near_it_reach() {
        let lan: IpAddr = "fd00::7".parse().unwrap();
        let says = |d: &Direct, own| d.said_with(|| own).map(|p| p.addrs);
        // Only this host.
        assert_eq!(says(&direct("127.0.0.1", &[]), Some(lan)), None);
        // The address it is bound to; a public one is reached by the name.
        let at = |a: &str| Some(vec![a.to_owned()]);
        assert_eq!(says(&direct("fd00::8", &[]), None), at("[fd00::8]:3470"));
        assert_eq!(says(&direct("203.0.113.7", &[]), None), None);
        // Bound to all: its own, and the last one while there is none.
        let all = direct("0.0.0.0", &[]);
        assert_eq!(says(&all, None), Some(vec![]));
        assert_eq!(says(&all, Some(lan)), at("[fd00::7]:3470"));
        assert_eq!(says(&all, None), at("[fd00::7]:3470"));
        // What the owner names, with the server's port unless it has one.
        let named = direct("127.0.0.1", &["192.0.2.10", "[fd00::9]:443"]);
        assert_eq!(
            says(&named, None).unwrap(),
            ["192.0.2.10:3470", "[fd00::9]:443"]
        );
        assert!("fleet.example.com".parse::<DirectAddress>().is_err());
    }
}
