//! Finding BitChord Android phones on local networks.
//!
//! Mirrors `web/desktop/src/connect/discovery.ts`:
//! - **One-shot unicast mDNS** (RFC 6762 §6.7 QU bit): sends PTR queries for
//!   `_bitchord._tcp.local` from an ephemeral UDP port on every IPv4 interface so
//!   responses arrive unicast straight back without conflicting with Windows' port 5353
//!   mDNS responder or being dropped by Windows Public firewall rules.
//! - **Default gateways:** on a phone hotspot or USB tether, the phone *is* the default
//!   gateway and mDNS is often blocked, so gateways (plus each subnet's `.1`) are always
//!   dial candidates as well.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use tokio::net::UdpSocket;

use super::protocol::CONNECT_SERVICE;

const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
/// QU bit: ask responders to answer via unicast to our ephemeral source port.
const UNICAST_RESPONSE: u16 = 0x8000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoundVia {
    Mdns,
    Gateway,
    Remembered,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The phone's Connect id (from TXT `id`), if known before saying hello.
    pub id: Option<String>,
    pub name: Option<String>,
    pub host: String,
    pub port: u16,
    pub via: FoundVia,
}

fn service_fqdn() -> String {
    format!("{CONNECT_SERVICE}.local")
}

/// Non-loopback, non-link-local IPv4 addresses on this computer.
pub fn ipv4_interfaces() -> Vec<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for iface in ifaces {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(v4) = iface.ip() {
            if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() {
                continue;
            }
            if seen.insert(v4) {
                out.push(v4);
            }
        }
    }
    out
}

/// Short fingerprint of active IPv4 interfaces to detect network switches.
pub fn network_signature() -> String {
    let mut addrs: Vec<String> = ipv4_interfaces().into_iter().map(|ip| ip.to_string()).collect();
    addrs.sort();
    addrs.join(",")
}

/// Queries `_bitchord._tcp.local` across every IPv4 interface and collects replies within `wait`.
pub async fn browse(wait: Duration) -> Vec<Found> {
    let ifaces = ipv4_interfaces();
    if ifaces.is_empty() {
        return Vec::new();
    }
    let query = encode_query(&service_fqdn());
    let mut tasks = Vec::with_capacity(ifaces.len());
    for addr in ifaces {
        let q = query.clone();
        tasks.push(tokio::spawn(async move { browse_interface(addr, q, wait).await }));
    }

    let mut found: HashMap<String, Found> = HashMap::new();
    for task in tasks {
        if let Ok(entries) = task.await {
            for entry in entries {
                let key = entry
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("{}:{}", entry.host, entry.port));
                found.entry(key).or_insert(entry);
            }
        }
    }
    found.into_values().collect()
}

async fn browse_interface(addr: Ipv4Addr, query: Vec<u8>, wait: Duration) -> Vec<Found> {
    let Ok(socket) = UdpSocket::bind(SocketAddrV4::new(addr, 0)).await else {
        return Vec::new();
    };
    let _ = socket.set_multicast_ttl_v4(255);
    let dest = SocketAddr::V4(SocketAddrV4::new(MDNS_GROUP, MDNS_PORT));
    if socket.send_to(&query, dest).await.is_err() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + wait;
    let resend_at = tokio::time::Instant::now() + Duration::from_millis(300);
    let mut resent = false;

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let next_wake = if !resent && resend_at < deadline {
            resend_at
        } else {
            deadline
        };
        match tokio::time::timeout_at(next_wake, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                let from_ip = from.ip().to_string();
                out.extend(parse_response(&buf[..n], &from_ip));
            }
            Ok(Err(_)) => break,
            Err(_) => {
                if !resent && tokio::time::Instant::now() < deadline {
                    resent = true;
                    let _ = socket.send_to(&query, dest).await;
                } else {
                    break;
                }
            }
        }
    }
    out
}

/// Default gateways from the OS routing table plus each local IPv4 subnet's `.1`.
pub async fn gateways() -> Vec<String> {
    let table = tokio::task::spawn_blocking(read_route_table)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();

    let own: HashSet<String> = ipv4_interfaces().into_iter().map(|ip| ip.to_string()).collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for ip in parse_gateway_table(&table) {
        if !own.contains(&ip) && is_valid_gateway_ip(&ip) && seen.insert(ip.clone()) {
            out.push(ip);
        }
    }
    for addr in ipv4_interfaces() {
        let oct = addr.octets();
        let dot1 = format!("{}.{}.{}.1", oct[0], oct[1], oct[2]);
        if !own.contains(&dot1) && is_valid_gateway_ip(&dot1) && seen.insert(dot1.clone()) {
            out.push(dot1);
        }
    }
    out
}

fn is_valid_gateway_ip(ip: &str) -> bool {
    let Ok(v4) = ip.parse::<Ipv4Addr>() else {
        return false;
    };
    let first = v4.octets()[0];
    first != 0 && first != 127 && first != 255
}

fn read_route_table() -> Option<String> {
    #[cfg(windows)]
    let output = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("route")
            .args(["print", "-4", "0.0.0.0"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?
    };
    #[cfg(target_os = "macos")]
    let output = std::process::Command::new("netstat")
        .args(["-rn", "-f", "inet"])
        .output()
        .ok()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    let output = std::process::Command::new("ip")
        .args(["-4", "route", "show", "default"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_gateway_table(table: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in table.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        #[cfg(windows)]
        if cols.len() >= 3 && cols[0] == "0.0.0.0" && cols[1] == "0.0.0.0" {
            out.push(cols[2].to_owned());
        }
        #[cfg(target_os = "macos")]
        if cols.len() >= 2 && cols[0] == "default" {
            out.push(cols[1].to_owned());
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if cols.len() >= 3 && cols[0] == "default" && cols[1] == "via" {
            out.push(cols[2].to_owned());
        }
    }
    out
}

// ---- Minimal DNS wire codec for one-shot mDNS ----------------------------------------------

fn encode_name(name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + 2);
    for label in name.split('.').filter(|p| !p.is_empty()) {
        let bytes = label.as_bytes();
        out.push(bytes.len().min(63) as u8);
        out.extend_from_slice(&bytes[..bytes.len().min(63)]);
    }
    out.push(0);
    out
}

pub fn encode_query(name: &str) -> Vec<u8> {
    let mut out = vec![0u8; 12];
    out[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    out.extend_from_slice(&encode_name(name));
    out.extend_from_slice(&TYPE_PTR.to_be_bytes());
    out.extend_from_slice(&(UNICAST_RESPONSE | 1).to_be_bytes()); // QU | IN
    out
}

fn read_name(packet: &[u8], offset: usize, depth: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut at = offset;
    let mut end: Option<usize> = None;

    while at < packet.len() {
        let len = packet[at] as usize;
        if len == 0 {
            at += 1;
            break;
        }
        if (len & 0xc0) == 0xc0 {
            if depth > 10 || at + 1 >= packet.len() {
                return None;
            }
            let ptr = ((len & 0x3f) << 8) | (packet[at + 1] as usize);
            if end.is_none() {
                end = Some(at + 2);
            }
            let (rest, _) = read_name(packet, ptr, depth + 1)?;
            if !rest.is_empty() {
                labels.push(rest);
            }
            break;
        }
        let start = at + 1;
        let stop = start.checked_add(len)?;
        if stop > packet.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&packet[start..stop]).into_owned());
        at = stop;
    }

    Some((labels.join("."), end.unwrap_or(at)))
}

struct DnsRecord<'a> {
    name: String,
    rtype: u16,
    data: &'a [u8],
    data_at: usize,
}

pub fn parse_response(packet: &[u8], from: &str) -> Vec<Found> {
    if packet.len() < 12 {
        return Vec::new();
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & 0x8000) == 0 {
        return Vec::new(); // Not a response
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;
    let nscount = u16::from_be_bytes([packet[8], packet[9]]) as usize;
    let arcount = u16::from_be_bytes([packet[10], packet[11]]) as usize;

    let mut at = 12;
    for _ in 0..qdcount {
        let Some((_, next)) = read_name(packet, at, 0) else {
            return Vec::new();
        };
        at = next.saturating_add(4);
        if at > packet.len() {
            return Vec::new();
        }
    }

    let total = ancount + nscount + arcount;
    let mut records = Vec::with_capacity(total.min(64));
    for _ in 0..total {
        if at >= packet.len() {
            break;
        }
        let Some((name, next)) = read_name(packet, at, 0) else {
            break;
        };
        if next + 10 > packet.len() {
            break;
        }
        let rtype = u16::from_be_bytes([packet[next], packet[next + 1]]);
        let rdlen = u16::from_be_bytes([packet[next + 8], packet[next + 9]]) as usize;
        let data_at = next + 10;
        let Some(end) = data_at.checked_add(rdlen) else {
            break;
        };
        if end > packet.len() {
            break;
        }
        records.push(DnsRecord {
            name: name.to_ascii_lowercase(),
            rtype,
            data: &packet[data_at..end],
            data_at,
        });
        at = end;
    }

    let service = service_fqdn().to_ascii_lowercase();
    let suffix = format!(".{service}");
    let mut out = Vec::new();

    for rec in records.iter().filter(|r| r.rtype == TYPE_PTR && r.name == service) {
        let Some((instance, _)) = read_name(packet, rec.data_at, 0) else {
            continue;
        };
        let key = instance.to_ascii_lowercase();
        let Some(srv) = records.iter().find(|r| r.rtype == TYPE_SRV && r.name == key && r.data.len() >= 6) else {
            continue;
        };
        let port = u16::from_be_bytes([srv.data[4], srv.data[5]]);
        let target = read_name(packet, srv.data_at + 6, 0)
            .map(|(t, _)| t.to_ascii_lowercase())
            .unwrap_or_default();
        let host = records
            .iter()
            .find(|r| r.rtype == TYPE_A && r.name == target && r.data.len() == 4)
            .map(|a| format!("{}.{}.{}.{}", a.data[0], a.data[1], a.data[2], a.data[3]))
            .unwrap_or_else(|| from.to_owned());
        let attrs = records
            .iter()
            .find(|r| r.rtype == TYPE_TXT && r.name == key)
            .map(|t| parse_txt(t.data))
            .unwrap_or_default();
        let display_name = instance
            .strip_suffix(&suffix)
            .or_else(|| {
                if instance.len() > suffix.len()
                    && instance[instance.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
                {
                    Some(&instance[..instance.len() - suffix.len()])
                } else {
                    None
                }
            })
            .unwrap_or(&instance)
            .to_owned();

        out.push(Found {
            id: attrs.get("id").cloned(),
            name: if display_name.is_empty() { None } else { Some(display_name) },
            host,
            port,
            via: FoundVia::Mdns,
        });
    }

    out
}

fn parse_txt(data: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut at = 0;
    while at < data.len() {
        let len = data[at] as usize;
        at += 1;
        if at + len > data.len() {
            break;
        }
        let entry = String::from_utf8_lossy(&data[at..at + len]);
        if let Some((k, v)) = entry.split_once('=')
            && !k.is_empty()
        {
            out.insert(k.to_ascii_lowercase(), v.to_owned());
        }
        at += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_rr(buf: &mut Vec<u8>, name: &str, rtype: u16, rdata: &[u8]) {
        buf.extend_from_slice(&encode_name(name));
        buf.extend_from_slice(&rtype.to_be_bytes());
        buf.extend_from_slice(&1u16.to_be_bytes()); // IN
        buf.extend_from_slice(&120u32.to_be_bytes()); // TTL
        buf.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        buf.extend_from_slice(rdata);
    }

    #[test]
    fn encodes_unicast_ptr_query() {
        let q = encode_query("_bitchord._tcp.local");
        assert_eq!(u16::from_be_bytes([q[4], q[5]]), 1);
        let tail = &q[q.len() - 4..];
        assert_eq!(u16::from_be_bytes([tail[0], tail[1]]), TYPE_PTR);
        assert_eq!(u16::from_be_bytes([tail[2], tail[3]]), UNICAST_RESPONSE | 1);
    }

    #[test]
    fn parses_mdns_response_with_srv_txt_and_a() {
        let mut pkt = vec![0u8; 12];
        pkt[2] = 0x84; // QR = 1, AA = 1
        pkt[6..8].copy_from_slice(&4u16.to_be_bytes()); // ANCOUNT = 4

        let instance = "Pixel 9._bitchord._tcp.local";
        push_rr(&mut pkt, "_bitchord._tcp.local", TYPE_PTR, &encode_name(instance));

        let mut srv = vec![0, 0, 0, 0]; // prio, weight
        srv.extend_from_slice(&47231u16.to_be_bytes());
        srv.extend_from_slice(&encode_name("pixel9.local"));
        push_rr(&mut pkt, instance, TYPE_SRV, &srv);

        let mut txt = Vec::new();
        for kv in ["id=phone-abc", "v=1", "platform=android"] {
            txt.push(kv.len() as u8);
            txt.extend_from_slice(kv.as_bytes());
        }
        push_rr(&mut pkt, instance, TYPE_TXT, &txt);
        push_rr(&mut pkt, "pixel9.local", TYPE_A, &[192, 168, 1, 55]);

        let found = parse_response(&pkt, "192.168.1.99");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id.as_deref(), Some("phone-abc"));
        assert_eq!(found[0].name.as_deref(), Some("Pixel 9"));
        assert_eq!(found[0].host, "192.168.1.55");
        assert_eq!(found[0].port, 47231);
        assert_eq!(found[0].via, FoundVia::Mdns);
    }
}
