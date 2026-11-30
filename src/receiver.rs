//! Receive UDP audio and play it on any output device, with a small jitter
//! buffer whose size *is* the latency/robustness trade-off (`--buffer-ms`).

use crate::jitter::{Player, Stats};
use crate::{
    audio, discovery,
    protocol::{self, Header},
};
use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, StreamTrait};
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct RecvOpts {
    pub output: Option<String>,
    pub port: u16,
    pub name: Option<String>,
    pub buffer_ms: f32,
    pub buffer_frames: Option<u32>,
    pub no_discovery: bool,
}

struct Playback {
    _stream: cpal::Stream,
    prod: rtrb::Producer<f32>,
    rate: u32,
    channels: u8,
}

/// Opens the output for a given incoming format. The audio callback hands
/// the ring buffer to a `Player` (jitter.rs): adaptive resampling for clock
/// drift, fades around underruns, target growing with the link's jitter.
fn open(opts: &RecvOpts, rate: u32, in_ch: u8, stats: Arc<Stats>) -> Result<Playback> {
    let device = audio::find_device(false, opts.output.as_deref())?;
    let host = audio::host()?;
    let out_ch = device
        .default_output_config()
        .with_context(|| {
            format!(
                "sortie « {} » ({}) inutilisable{}",
                audio::device_name(&device),
                host.id().name(),
                audio::hint(&host)
            )
        })?
        .channels() as usize;
    let in_ch_us = in_ch as usize;
    let (prod, cons) = rtrb::RingBuffer::<f32>::new(rate as usize * in_ch_us); // 1 s max
    let mut config = cpal::StreamConfig {
        channels: out_ch as u16,
        sample_rate: rate,
        buffer_size: audio::buffer_size(opts.buffer_frames, &host, rate),
    };

    let (buffer_ms, max_ms) = (opts.buffer_ms, (opts.buffer_ms * 4.0).max(30.0));
    let make = |config: cpal::StreamConfig, mut cons: rtrb::Consumer<f32>, stats: Arc<Stats>| {
        let mut player = Player::new(in_ch_us, rate, buffer_ms, max_ms);
        device.build_output_stream(
            config,
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| {
                player.render(&mut cons, out, out_ch, &stats);
            },
            |e| log::error!("erreur de lecture : {e}"),
            None,
        )
    };
    let stream = match make(config, cons, stats.clone()) {
        Ok(s) => s,
        Err(e) if matches!(config.buffer_size, cpal::BufferSize::Fixed(_)) => {
            log::warn!("taille de buffer refusée ({e}), retour au buffer par défaut");
            config.buffer_size = cpal::BufferSize::Default;
            let (p, c) = rtrb::RingBuffer::<f32>::new(rate as usize * in_ch_us);
            let stream = make(config, c, stats)?;
            stream.play()?;
            return Ok(Playback {
                _stream: stream,
                prod: p,
                rate,
                channels: in_ch,
            });
        }
        Err(e) => return Err(e.into()),
    };
    stream.play()?;
    log::info!(
        "lecture sur « {} » : {rate} Hz, {in_ch} ch -> {out_ch} ch, tampon {:.1} ms",
        audio::device_name(&device),
        opts.buffer_ms
    );
    Ok(Playback {
        _stream: stream,
        prod,
        rate,
        channels: in_ch,
    })
}

pub fn run(opts: RecvOpts, running: Arc<AtomicBool>) -> Result<()> {
    let socket = UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], opts.port)))?;
    socket.set_read_timeout(Some(Duration::from_millis(200)))?;
    let name = opts.name.clone().unwrap_or_else(discovery::hostname);
    let _mdns = if opts.no_discovery {
        None
    } else {
        Some(discovery::advertise(&name, opts.port)?)
    };
    log::info!("en écoute sur UDP {}", opts.port);

    let stats = Arc::new(Stats::default());
    let mut playback: Option<Playback> = None;
    let mut buf = [0u8; 2048];
    let mut samples = Vec::with_capacity(1024);
    let (mut next_seq, mut lost, mut packets) = (None::<u32>, 0u64, 0u64);
    let mut last_report = Instant::now();
    let mut peak = 0f32;
    let mut last_packet = Instant::now();

    while running.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Some(nonce) = buf[..n].strip_prefix(protocol::PING) {
                    // PONG + nonce + our name (used by broadcast discovery).
                    let mut pong = protocol::PONG.to_vec();
                    pong.extend_from_slice(&nonce[..nonce.len().min(8)]);
                    pong.extend_from_slice(name.as_bytes());
                    let _ = socket.send_to(&pong, from);
                    continue;
                }
                let Some((h, payload)) = Header::parse(&buf[..n]) else {
                    continue;
                };
                last_packet = Instant::now();
                packets += 1;
                if playback
                    .as_ref()
                    .is_none_or(|p| p.rate != h.sample_rate || p.channels != h.channels)
                {
                    log::info!(
                        "flux reçu de {from} : {:?}, {} Hz, {} ch",
                        h.codec,
                        h.sample_rate,
                        h.channels
                    );
                    drop(playback.take()); // close the previous stream before reopening the device
                    playback = Some(open(&opts, h.sample_rate, h.channels, stats.clone())?);
                    next_seq = None;
                }
                if let Some(exp) = next_seq
                    && h.seq != exp
                {
                    lost += h.seq.wrapping_sub(exp) as u64 & 0xffff;
                }
                next_seq = Some(h.seq.wrapping_add(1));
                samples.clear();
                protocol::decode(h.codec, payload, &mut samples);
                peak = samples.iter().fold(peak, |p, s| p.max(s.abs()));
                let pb = playback.as_mut().unwrap();
                if pb.prod.slots() >= samples.len() {
                    let chunk = pb.prod.write_chunk_uninit(samples.len()).unwrap();
                    chunk.fill_from_iter(samples.iter().copied());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if playback.is_some() && last_packet.elapsed() > Duration::from_secs(5) {
                    log::info!("plus de flux depuis 5 s, sortie audio libérée");
                    playback = None;
                }
            }
            Err(e) => return Err(e.into()),
        }
        if last_report.elapsed() >= Duration::from_secs(5) {
            if let Some(pb) = &playback {
                let ms = |frames: u64| frames as f32 * 1000.0 / pb.rate as f32;
                log::info!(
                    "paquets {packets}, perdus {lost}, coupures {}, sauts {}, tampon {:.1}/{:.1} ms, \
                     bloc {:.1} ms, correction d'horloge {:+} ppm, niveau reçu : {}",
                    stats.underruns.load(Ordering::Relaxed),
                    stats.skipped.load(Ordering::Relaxed),
                    ms(stats.fill.load(Ordering::Relaxed)),
                    ms(stats.target.load(Ordering::Relaxed)),
                    ms(stats.block.load(Ordering::Relaxed)),
                    stats.ratio_ppm.load(Ordering::Relaxed),
                    audio::dbfs(peak)
                );
                if peak < 1e-4 {
                    log::warn!(
                        "le flux reçu est SILENCIEUX : le réseau marche, c'est l'émetteur qui capture du silence \
                         (essaie `audiobridge send --tone` sur l'émetteur pour tester cette sortie)"
                    );
                }
            }
            peak = 0.0;
            last_report = Instant::now();
        }
    }
    Ok(())
}
