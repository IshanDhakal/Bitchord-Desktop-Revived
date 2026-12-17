//! The Wi-Fi side of the link: this computer put up under a service type, and
//! every Mochy device found under one.

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

// Tailscale's CGNAT range, which is a VPN and not a network devices pair over.
pub(crate) fn is_cgnat_ipv4(a: Ipv4Addr) -> bool {
    let octets = a.octets();
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 64
}

// Ranks a usable IPv4: the LAN first, other private nets next, then anything that
// isn't a VPN, so real wi-fi beats Tailscale and friends.
pub(crate) fn rank_ipv4(a: Ipv4Addr) -> Option<(u8, Ipv4Addr)> {
    if a.is_loopback() || a.is_link_local() || a.is_unspecified() || a.is_multicast() {
        return None;
    }
    let octets = a.octets();
    let rank = if octets[0] == 192 && octets[1] == 168 {
        0
    } else if a.is_private() {
        1
    } else if !is_cgnat_ipv4(a) {
        2
    } else {
        3
    };
    Some((rank, a))
}

// The best of the resolved addresses, LAN over VPN.
pub fn pick_best_ipv4(addrs: impl IntoIterator<Item = Ipv4Addr>) -> Option<Ipv4Addr> {
    addrs.into_iter().filter_map(rank_ipv4).min().map(|(_, a)| a)
}

// The names Mochy's phone registers with NSD, fully qualified the way mDNS writes them.
pub const PHONE_SERVICE: &str = "_mochylink._tcp.local.";
pub const PAIR_SERVICE: &str = "_mochytv._tcp.local.";

pub const ATTR_ID: &str = "id";
pub const ATTR_NAME: &str = "n";
pub const ATTR_KIND: &str = "k";

/// A device found on the Wi-Fi with where to reach it, and `kind` is a TV when
/// the device didn't say, like the phone reads it.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub kind: String,
}

pub struct Mdns {
    daemon: Option<ServiceDaemon>,
    /// fullname -> peer, per service type.
    found: Arc<Mutex<HashMap<String, HashMap<String, Peer>>>>,
    adverts: Mutex<HashMap<String, String>>,
}

impl Mdns {
    pub fn new() -> Self {
        let daemon = ServiceDaemon::new().map_err(|e| log::warn!("[link] mdns unavailable: {e}")).ok();
        Self { daemon, found: Arc::new(Mutex::new(HashMap::new())), adverts: Mutex::new(HashMap::new()) }
    }

    /// Keeps a live list of one service type, calling back whenever it changes.
    pub fn watch(&self, service: &'static str, on_change: impl Fn() + Send + 'static) {
        let Some(daemon) = &self.daemon else { return };
        let Ok(receiver) = daemon.browse(service) else { return };
        let found = self.found.clone();
        std::thread::Builder::new()
            .name(format!("mdns-{service}"))
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    let changed = match event {
                        ServiceEvent::ServiceResolved(info) => {
                            let host = pick_best_ipv4(info.get_addresses_v4()).map(|a| a.to_string());
                            let id = info.get_property_val_str(ATTR_ID).map(str::to_string);
                            match (host, id) {
                                (Some(host), Some(id)) => {
                                    let instance = info.fullname.split('.').next().unwrap_or_default().to_string();
                                    let peer = Peer {
                                        id,
                                        name: info.get_property_val_str(ATTR_NAME).map(str::to_string).unwrap_or(instance),
                                        host,
                                        port: info.port,
                                        kind: info.get_property_val_str(ATTR_KIND).unwrap_or("tv").to_string(),
                                    };
                                    let mut all = found.lock().unwrap();
                                    all.entry(service.to_string()).or_default().insert(info.fullname.clone(), peer);
                                    true
                                }
                                _ => false,
                            }
                        }
                        ServiceEvent::ServiceRemoved(_, fullname) => {
                            let mut all = found.lock().unwrap();
                            all.get_mut(service).map(|m| m.remove(&fullname).is_some()).unwrap_or(false)
                        }
                        _ => false,
                    };
                    if changed {
                        on_change();
                    }
                }
            })
            .ok();
    }

    pub fn peers(&self, service: &str) -> Vec<Peer> {
        let all = self.found.lock().unwrap();
        let mut list: Vec<Peer> = all.get(service).map(|m| m.values().cloned().collect()).unwrap_or_default();
        // Sorted by id so the dedup sees the same device's two names beside
        // each other, whatever their names say — a device that renamed without
        // a goodbye can sit twice in the cache until its record expires. The
        // name order the page shows goes back afterwards.
        list.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.name.cmp(&b.name)));
        list.dedup_by(|a, b| a.id == b.id);
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// Every place a device's id was heard answering, one row per advert: the
    /// same device that moved and renamed can sit in the cache under both its
    /// names until its old record expires, and where [`Self::peers`] keeps
    /// one row per id for the page, a call that has to reach the device tries
    /// each of these until one answers.
    pub fn endpoints(&self, service: &str, id: &str) -> Vec<Peer> {
        let all = self.found.lock().unwrap();
        let mut list: Vec<Peer> = all.get(service).map(|m| m.values().filter(|p| p.id == id).cloned().collect()).unwrap_or_default();
        // The page's order, name first, so the first row tried is the one the
        // list shows wherever the two agree.
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// Puts this computer on the Wi-Fi under a service type until `withdraw` is called.
    /// Passing this computer's own LAN addresses keeps VPN and Tailscale interfaces
    /// out of the advert.
    pub fn advertise(&self, service: &str, instance: &str, host_label: &str, port: u16, addrs: &[Ipv4Addr], attrs: &[(&str, &str)]) {
        let Some(daemon) = &self.daemon else { return };
        self.withdraw(service);
        let props: HashMap<String, String> = attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let host = format!("{}.local.", host_label);
        // A DNS label holds at most 63 bytes, so the name is capped by UTF-8
        // length, not characters: 19 or more CJK characters would otherwise
        // make a label the encoder can't write, and this computer would be
        // silently undiscoverable.
        let instance: String = instance
            .chars()
            .scan(0, |len, ch| {
                *len += ch.len_utf8();
                (*len <= 63).then_some(ch)
            })
            .collect();
        let ip_list: String = addrs.iter().map(Ipv4Addr::to_string).collect::<Vec<_>>().join(",");
        match ServiceInfo::new(service, &instance, &host, ip_list.as_str(), port, props) {
            Ok(info) => {
                let info = if addrs.is_empty() { info.enable_addr_auto() } else { info };
                let fullname = info.get_fullname().to_string();
                if daemon.register(info).is_ok() {
                    self.adverts.lock().unwrap().insert(service.to_string(), fullname);
                }
            }
            Err(e) => log::warn!("[link] couldn't advertise {service}: {e}"),
        }
    }

    pub fn withdraw(&self, service: &str) {
        let Some(daemon) = &self.daemon else { return };
        if let Some(fullname) = self.adverts.lock().unwrap().remove(service) {
            let _ = daemon.unregister(&fullname);
        }
    }
}

impl Drop for Mdns {
    fn drop(&mut self) {
        if let Some(daemon) = &self.daemon {
            let _ = daemon.shutdown();
        }
    }
}
