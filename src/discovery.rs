//! Zero-config discovery over mDNS/Bonjour, plus reachability probing.
//!
//! A machine advertises every address it has (Wi-Fi, direct cable, VM/Docker
//! bridges…), and many are not reachable from the other side. So the sender
//! does not trust the announced order: it pings every candidate over UDP and
//! keeps the first one that answers, i.e. the fastest path, which on a direct
//! Ethernet cable is the cable.

use crate::protocol::{DEFAULT_PORT, PING, PONG, SERVICE_TYPE};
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

/// Local non-loopback IPv4 addresses with their directed broadcast address.
fn local_v4() -> Vec<(std::net::Ipv4Addr, Option<std::net::Ipv4Addr>)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) => Some((a.ip, a.broadcast)),
            _ => None,
        })
        .collect()
}

/// Sockets and destinations for one probing round:
/// - the main socket: mDNS candidates + each network's directed broadcast;
/// - one socket bound to each local address, sending to 255.255.255.255: the
///   kernel then sends it out of *that* interface, which reaches a receiver on
///   a direct cable even when both ends disagree on the netmask.
fn probe_plan(
    main: &UdpSocket,
    mdns: Vec<SocketAddr>,
    bind: Option<IpAddr>,
) -> Vec<(UdpSocket, Vec<SocketAddr>)> {
    let locals: Vec<_> = local_v4()
        .into_iter()
        .filter(|(ip, _)| bind.is_none_or(|b| b == IpAddr::V4(*ip)))
        .collect();
    let mut dests = mdns;
    dests.extend(
        locals
            .iter()
            .filter_map(|(_, b)| *b)
            .map(|b| SocketAddr::new(IpAddr::V4(b), DEFAULT_PORT)),
    );
    dests.sort();
    dests.dedup();
    let mut plan = Vec::new();
    if let Ok(s) = main.try_clone() {
        plan.push((s, dests));
    }
    for (ip, _) in locals {
        if let Ok(s) = UdpSocket::bind((ip, 0))
            && s.set_broadcast(true).is_ok()
            && s.set_nonblocking(true).is_ok()
        {
            plan.push((
                s,
                vec![SocketAddr::new(
                    std::net::Ipv4Addr::BROADCAST.into(),
                    DEFAULT_PORT,
                )],
            ));
        }
    }
    plan
}

/// One probing round. Receivers answer PONG + nonce + their name. Returns the
/// answers, fastest first, as (name, address the answer came from, round-trip).
fn probe(plan: &[(UdpSocket, Vec<SocketAddr>)], round: u64) -> Vec<(String, SocketAddr, Duration)> {
    let nonce = round.to_le_bytes();
    let mut msg = PING.to_vec();
    msg.extend_from_slice(&nonce);
    let start = Instant::now();
    for (sock, dests) in plan {
        for addr in dests {
            let _ = sock.send_to(&msg, addr);
        }
    }
    let mut answered: Vec<(String, SocketAddr, Duration)> = Vec::new();
    let mut buf = [0u8; 300];
    while start.elapsed() < Duration::from_millis(300) {
        let mut got = false;
        for (sock, _) in plan {
            let Ok((n, from)) = sock.recv_from(&mut buf) else {
                continue;
            };
            got = true;
            let Some(rest) = buf[..n].strip_prefix(PONG) else {
                continue;
            };
            if rest.len() < 8 || rest[..8] != nonce || answered.iter().any(|(_, a, _)| *a == from) {
                continue;
            }
            let name = String::from_utf8_lossy(&rest[8..]).to_string();
            answered.push((name, from, start.elapsed()));
        }
        if !got {
            std::thread::sleep(Duration::from_micros(500));
        }
    }
    answered
}

/// Sender side: finds receivers by mDNS *and* by broadcast ping on every local
/// network, keeps `target` pointing to one that actually answers (the fastest,
/// i.e. the direct cable), and follows it if it stops or comes back.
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
                    log::debug!("mDNS : {name} -> {addrs:?}");
                    cands.lock().unwrap().insert(name, addrs);
                }
                ServiceEvent::ServiceRemoved(_, name) => {
                    log::debug!("mDNS retrait : {name}");
                    cands.lock().unwrap().remove(&name);
                }
                _ => {}
            }
        }
    });

    let accept = move |name: &str| match &filter {
        Some(f) => name.to_lowercase().contains(&f.to_lowercase()),
        None => !name.eq_ignore_ascii_case(&me), // don't stream to ourselves
    };

    let socket = UdpSocket::bind(SocketAddr::new(bind.unwrap_or([0, 0, 0, 0].into()), 0))?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    std::thread::spawn(move || {
        let (mut round, mut misses, mut warned) = (0u64, 0u32, false);
        loop {
            std::thread::sleep(if round == 0 {
                Duration::from_millis(300)
            } else {
                Duration::from_secs(2)
            });
            round += 1;
            let mdns_addrs: Vec<SocketAddr> = candidates
                .lock()
                .unwrap()
                .values()
                .flatten()
                .copied()
                .collect();
            let plan = probe_plan(&socket, mdns_addrs, bind);
            let all = probe(&plan, round);
            log::debug!("ping {round} : réponses {all:?}");
            let answered: Vec<_> = all.into_iter().filter(|(n, _, _)| accept(n)).collect();
            let current = *target.lock().unwrap();
            if answered.is_empty() {
                misses += 1;
                if current.is_some() && misses >= 3 {
                    log::warn!("le récepteur ne répond plus, recherche…");
                    *target.lock().unwrap() = None;
                }
                if current.is_none() && misses == 5 && !warned {
                    let ips: Vec<_> = local_v4().iter().map(|(ip, _)| ip.to_string()).collect();
                    log::warn!(
                        "aucun récepteur ne répond (broadcast depuis {}, port {DEFAULT_PORT}) : récepteur lancé ? \
                         même version des deux côtés ? Sinon : --peer IP:PORT",
                        ips.join(", ")
                    );
                    warned = true;
                }
                continue;
            }
            misses = 0;
            warned = false;
            // Keep a working target (stability); otherwise take the fastest.
            if current.is_some_and(|c| answered.iter().any(|(_, a, _)| *a == c)) {
                continue;
            }
            let (name, addr, rtt) = &answered[0];
            log::info!(
                "récepteur trouvé : {name} -> {addr} (ping {:.2} ms)",
                rtt.as_secs_f64() * 1000.0
            );
            *target.lock().unwrap() = Some(*addr);
        }
    });
    Ok(mdns)
}
