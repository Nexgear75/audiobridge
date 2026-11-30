//! Zero-config discovery over mDNS/Bonjour. Works on a direct cable too:
//! with no DHCP, both machines get 169.254.x.x link-local addresses and mDNS
//! still resolves them, so nothing has to be configured by hand.

use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

pub fn hostname() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "audiobridge".into())
        .trim_end_matches(".local")
        .to_string()
}

/// Receiver side: announce "I can play audio on port X".
pub fn advertise(name: &str, port: u16) -> Result<ServiceDaemon> {
    let mdns = ServiceDaemon::new()?;
    let host = format!("{}.local.", hostname());
    let info = ServiceInfo::new(super::protocol::SERVICE_TYPE, name, &host, "", port, None)?
        .enable_addr_auto();
    mdns.register(info)?;
    log::info!("annoncé via mDNS sous le nom « {name} » (port {port})");
    Ok(mdns)
}

/// Picks the best address: same subnet as `bind` if given, else link-local
/// (= the direct Ethernet cable), else any IPv4.
fn pick(addrs: &[IpAddr], bind: Option<IpAddr>) -> Option<IpAddr> {
    let v4: Vec<_> = addrs
        .iter()
        .filter_map(|a| match a {
            IpAddr::V4(v) => Some(*v),
            _ => None,
        })
        .collect();
    if let Some(IpAddr::V4(b)) = bind
        && let Some(a) = v4.iter().find(|a| a.octets()[..3] == b.octets()[..3])
    {
        return Some(IpAddr::V4(*a));
    }
    v4.iter()
        .find(|a| a.is_link_local())
        .or(v4.first())
        .map(|a| IpAddr::V4(*a))
}

/// Sender side: keeps browsing in the background and updates `target` whenever
/// the receiver (re)appears, so the sender can start before the receiver.
pub fn browse(
    filter: Option<String>,
    bind: Option<IpAddr>,
    target: Arc<Mutex<Option<SocketAddr>>>,
) -> Result<ServiceDaemon> {
    let mdns = ServiceDaemon::new()?;
    let rx = mdns.browse(super::protocol::SERVICE_TYPE)?;
    let me = hostname();
    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            if let ServiceEvent::ServiceResolved(info) = event {
                let name = info.get_fullname().to_string();
                if let Some(f) = &filter {
                    if !name.to_lowercase().contains(&f.to_lowercase()) {
                        continue;
                    }
                } else if name.starts_with(&format!("{me}.")) {
                    continue; // don't stream to ourselves
                }
                let addrs: Vec<IpAddr> = info
                    .get_addresses()
                    .iter()
                    .map(|a| a.to_ip_addr())
                    .collect();
                if let Some(ip) = pick(&addrs, bind) {
                    let addr = SocketAddr::new(ip, info.get_port());
                    let mut t = target.lock().unwrap();
                    if *t != Some(addr) {
                        log::info!("récepteur trouvé : {name} -> {addr}");
                        *t = Some(addr);
                    }
                }
            }
        }
    });
    Ok(mdns)
}
