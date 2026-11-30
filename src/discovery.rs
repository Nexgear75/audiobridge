//! Zero-config discovery over mDNS/Bonjour, plus reachability probing.
//!
//! A machine advertises every address it has (Wi-Fi, direct cable, VM/Docker
//! bridges…), and many are not reachable from the other side. So the sender
//! does not trust the announced order: it pings every candidate over UDP and
//! keeps the first one that answers, i.e. the fastest path, which on a direct
//! Ethernet cable is the cable.

use crate::protocol::{PING, PONG, SERVICE_TYPE};
use anyhow::Result;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn hostname() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .unwrap_or_else(|| "audiobridge".into())
        .trim_end_matches(".local")
        .to_string()
}

/// Receiver-side announcement; withdrawn (mDNS "goodbye") when dropped, so no
/// stale receivers linger in the other machine's cache.
pub struct Advertisement {
    mdns: ServiceDaemon,
    fullname: String,
    stop: Arc<AtomicBool>,
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(rx) = self.mdns.unregister(&self.fullname) {
            let _ = rx.recv_timeout(Duration::from_secs(1));
        }
        let _ = self.mdns.shutdown();
    }
}

/// Local IPv4 addresses, e.g. "10.0.0.2,192.168.1.90". Published in the TXT
/// record so the sender gets them even if A records don't resolve.
fn local_ipv4s() -> String {
    let mut ips: Vec<String> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback() && i.ip().is_ipv4())
        .map(|i| i.ip().to_string())
        .collect();
    ips.sort();
    ips.dedup();
    ips.join(",")
}

fn service_info(name: &str, port: u16, ips: &str) -> Result<ServiceInfo> {
    // Our own mDNS host name: reusing the system's one (e.g. "MacBook.local.")
    // makes the OS see a conflict and rename the machine ("MacBook-2", "-3"…).
    let host = format!("{}-audiobridge.local.", hostname());
    Ok(
        ServiceInfo::new(SERVICE_TYPE, name, &host, "", port, &[("ip", ips)][..])?
            .enable_addr_auto(),
    )
}

/// Receiver side: announce "I can play audio on port X", and re-announce when
/// the machine's addresses change (cable plugged in later, DHCP…).
pub fn advertise(name: &str, port: u16) -> Result<Advertisement> {
    let mdns = ServiceDaemon::new()?;
    let mut ips = local_ipv4s();
    let info = service_info(name, port, &ips)?;
    let fullname = info.get_fullname().to_string();
    mdns.register(info)?;
    log::info!("annoncé via mDNS sous le nom « {name} » (port {port}, adresses {ips})");

    let stop = Arc::new(AtomicBool::new(false));
    let (m, n, st) = (mdns.clone(), name.to_string(), stop.clone());
    std::thread::spawn(move || {
        while !st.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(5));
            let now = local_ipv4s();
            if now != ips && !st.load(Ordering::Relaxed) {
                log::info!("adresses changées : {now}, nouvelle annonce");
                if let Ok(info) = service_info(&n, port, &now) {
                    let _ = m.register(info);
                }
                ips = now;
            }
        }
    });
    Ok(Advertisement {
        mdns,
        fullname,
        stop,
    })
}

type Candidates = Arc<Mutex<HashMap<String, Vec<SocketAddr>>>>;

/// Sends one PING to every candidate and returns those that answered, fastest first.
fn probe(
    socket: &UdpSocket,
    candidates: &[(String, SocketAddr)],
    round: u64,
) -> Vec<(String, SocketAddr, Duration)> {
    let mut msg = PING.to_vec();
    msg.extend_from_slice(&round.to_le_bytes());
    let start = Instant::now();
    for (_, addr) in candidates {
        let _ = socket.send_to(&msg, addr);
    }
    let mut answered = Vec::new();
    let mut buf = [0u8; 64];
    let deadline = start + Duration::from_millis(300);
    while Instant::now() < deadline {
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            continue;
        };
        let reply = &buf[..n];
        if reply.len() == PONG.len() + 8
            && reply.starts_with(PONG)
            && reply[PONG.len()..] == round.to_le_bytes()
            && !answered.iter().any(|(_, a, _)| *a == from)
            && let Some((name, _)) = candidates.iter().find(|(_, a)| *a == from)
        {
            answered.push((name.clone(), from, start.elapsed()));
        }
    }
    answered
}

/// Sender side: browses in the background and keeps `target` pointing to a
/// receiver that actually answers, so the sender can start before the
/// receiver and survives it restarting or changing address.
pub fn browse(
    filter: Option<String>,
    bind: Option<IpAddr>,
    target: Arc<Mutex<Option<SocketAddr>>>,
) -> Result<ServiceDaemon> {
    let mdns = ServiceDaemon::new()?;
    let rx = mdns.browse(SERVICE_TYPE)?;
    let me = hostname();
    let candidates: Candidates = Arc::default();

    let cands = candidates.clone();
    std::thread::spawn(move || {
        while let Ok(event) = rx.recv() {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let name = info.get_fullname().to_string();
                    if let Some(f) = &filter {
                        if !name.to_lowercase().contains(&f.to_lowercase()) {
                            continue;
                        }
                    } else if name.starts_with(&format!("{me}.")) {
                        continue; // don't stream to ourselves
                    }
                    let port = info.get_port();
                    // A records ∪ the "ip" TXT list, deduplicated.
                    let txt = info.get_property_val_str("ip").unwrap_or("");
                    let mut addrs: Vec<SocketAddr> = info
                        .get_addresses()
                        .iter()
                        .map(|a| a.to_ip_addr())
                        .chain(txt.split(',').filter_map(|s| s.trim().parse().ok()))
                        .filter(|ip: &IpAddr| ip.is_ipv4() && !ip.is_loopback())
                        .map(|ip| SocketAddr::new(ip, port))
                        .collect();
                    addrs.sort();
                    addrs.dedup();
                    log::debug!("annonce : {name} -> {addrs:?}");
                    cands.lock().unwrap().insert(name, addrs);
                }
                ServiceEvent::ServiceRemoved(_, name) => {
                    log::debug!("retrait : {name}");
                    cands.lock().unwrap().remove(&name);
                }
                _ => {}
            }
        }
    });

    let socket = UdpSocket::bind(SocketAddr::new(bind.unwrap_or([0, 0, 0, 0].into()), 0))?;
    socket.set_read_timeout(Some(Duration::from_millis(20)))?;
    std::thread::spawn(move || {
        let (mut round, mut misses, mut announced_wait) = (0u64, 0u32, false);
        loop {
            std::thread::sleep(Duration::from_secs(2));
            round += 1;
            let list: Vec<(String, SocketAddr)> = candidates
                .lock()
                .unwrap()
                .iter()
                .flat_map(|(n, addrs)| addrs.iter().map(move |a| (n.clone(), *a)))
                .collect();
            if list.is_empty() {
                // The receiver said goodbye (or was never seen).
                if target.lock().unwrap().take().is_some() {
                    log::warn!("le récepteur s'est arrêté, en attente de son retour…");
                }
                misses = 0;
                continue;
            }
            let answered = probe(&socket, &list, round);
            let current = *target.lock().unwrap();
            if answered.is_empty() {
                misses += 1;
                if current.is_none() && misses == 3 && !announced_wait {
                    let all: Vec<_> = list.iter().map(|(_, a)| a.to_string()).collect();
                    log::warn!(
                        "récepteur annoncé mais injoignable sur {} : récepteur arrêté, version trop ancienne \
                         (mets les deux machines à jour), ou pare-feu bloquant UDP {}",
                        all.join(", "),
                        list[0].1.port()
                    );
                    announced_wait = true;
                }
                if current.is_some() && misses >= 3 {
                    log::warn!("le récepteur ne répond plus, recherche…");
                    *target.lock().unwrap() = None;
                }
                continue;
            }
            misses = 0;
            announced_wait = false;
            // Keep a working target (stability); otherwise take the fastest.
            if current.is_some_and(|c| answered.iter().any(|(_, a, _)| *a == c)) {
                continue;
            }
            let (name, addr, rtt) = &answered[0];
            log::info!(
                "récepteur trouvé : {} -> {addr} (ping {:.2} ms)",
                name.split('.').next().unwrap_or(name),
                rtt.as_secs_f64() * 1000.0
            );
            *target.lock().unwrap() = Some(*addr);
        }
    });
    Ok(mdns)
}
