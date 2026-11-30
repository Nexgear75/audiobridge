//! Capture an input device and stream it over UDP.

use crate::vsink::VirtualSink;
use crate::{
    audio, discovery,
    protocol::{self, Codec, Header},
};
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct SendOpts {
    pub device: Option<String>,
    pub peer: Option<SocketAddr>,
    pub peer_name: Option<String>,
    pub bind: Option<IpAddr>,
    pub codec: Codec,
    pub sample_rate: Option<u32>,
    pub frame_ms: f32,
    pub buffer_frames: Option<u32>,
    pub tone: bool,
    /// Linux: don't make the virtual "AudioBridge" output the default one.
    pub keep_default_output: bool,
}

/// Builds the capture stream: converts any sample format to interleaved
/// stereo f32 and pushes it into a lock-free ring buffer (no allocation,
/// no syscall in the real-time audio callback).
fn build<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut prod: rtrb::Producer<f32>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let in_ch = config.channels as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            for frame in data.chunks_exact(in_ch) {
                let l = f32::from_sample(frame[0]);
                let r = if in_ch > 1 {
                    f32::from_sample(frame[1])
                } else {
                    l
                };
                if prod.slots() >= 2 {
                    let _ = prod.push(l);
                    let _ = prod.push(r);
                }
            }
        },
        |e| log::error!("erreur de capture : {e}"),
        None,
    )?;
    Ok(stream)
}

const CH: usize = 2;
/// Peak below this (-80 dBFS) over a whole report window = silence.
const SILENCE: f32 = 1e-4;

fn packet_frames(opts: &SendOpts, sample_rate: u32) -> Result<usize> {
    let frames = ((sample_rate as f32 * opts.frame_ms / 1000.0).round() as usize).max(16);
    if frames * CH * opts.codec.bytes_per_sample() + protocol::HEADER_LEN > 1472 {
        bail!(
            "--frame-ms trop grand pour un seul paquet UDP (max ~3.8 ms en f32 / 7.6 ms en s16 à 48 kHz)"
        );
    }
    Ok(frames)
}

pub fn run(opts: SendOpts, running: Arc<AtomicBool>) -> Result<()> {
    if opts.tone {
        return run_tone(opts, running);
    }
    let host = audio::host()?;
    // Linux + PipeWire/PulseAudio, no --device: capture our own virtual output.
    let mut pattern = opts.device.clone();
    let _vsink = if cfg!(target_os = "linux")
        && pattern.is_none()
        && host.id().name().eq_ignore_ascii_case("pulseaudio")
    {
        let vs = VirtualSink::setup(!opts.keep_default_output)?;
        pattern = Some(VirtualSink::monitor());
        Some(vs)
    } else {
        None
    };
    let device = audio::find_device(true, pattern.as_deref())?;
    let dev_name = audio::device_name(&device);
    let default = device.default_input_config().with_context(|| {
        format!(
            "entrée « {dev_name} » ({}) inutilisable{}",
            host.id().name(),
            audio::hint(&host)
        )
    })?;
    let sample_rate = opts.sample_rate.unwrap_or(default.sample_rate());
    let mut config = cpal::StreamConfig {
        channels: default.channels(),
        sample_rate,
        buffer_size: audio::buffer_size(opts.buffer_frames, &host, sample_rate),
    };
    let frames = packet_frames(&opts, sample_rate)?;

    let (prod, mut cons) = rtrb::RingBuffer::<f32>::new(sample_rate as usize * CH); // 1 s of headroom
    let fmt = default.sample_format();
    let make = |config, prod| match fmt {
        cpal::SampleFormat::F32 => build::<f32>(&device, config, prod),
        cpal::SampleFormat::I16 => build::<i16>(&device, config, prod),
        cpal::SampleFormat::I32 => build::<i32>(&device, config, prod),
        cpal::SampleFormat::U16 => build::<u16>(&device, config, prod),
        other => bail!("format d'échantillon non géré : {other:?}"),
    };
    let stream = match make(config, prod) {
        Ok(s) => s,
        Err(e) if matches!(config.buffer_size, cpal::BufferSize::Fixed(_)) => {
            log::warn!("taille de buffer refusée ({e}), retour au buffer par défaut");
            config.buffer_size = cpal::BufferSize::Default;
            let (p, c) = rtrb::RingBuffer::<f32>::new(sample_rate as usize * CH);
            cons = c;
            make(config, p)?
        }
        Err(e) => {
            return Err(e.context(format!(
                "ouverture de l'entrée « {dev_name} »{}",
                audio::hint(&host)
            )));
        }
    };
    stream.play()?;
    log::info!(
        "capture : « {dev_name} » {} Hz, {} ch -> stéréo, {:?}, paquets de {} frames ({:.2} ms)",
        sample_rate,
        config.channels,
        opts.codec,
        frames,
        frames as f32 * 1000.0 / sample_rate as f32
    );

    let next = move |chunk: &mut [f32]| {
        if cons.slots() < chunk.len() {
            return false;
        }
        let read = cons.read_chunk(chunk.len()).expect("slots checked");
        let (a, b) = read.as_slices();
        chunk[..a.len()].copy_from_slice(a);
        chunk[a.len()..].copy_from_slice(b);
        read.commit_all();
        true
    };
    let silence_hint = if cfg!(target_os = "linux") {
        "rien ne joue sur cette entrée. Sans --device, c'est le micro qui est capturé : \
         pour le son système, `--device monitor` (monitor de la sortie par défaut) ; \
         vérifie aussi que tes applis jouent bien sur cette sortie par défaut"
    } else {
        "rien ne joue sur cette entrée (si c'est BlackHole : est-elle bien la sortie du Mac ?)"
    };
    let result = stream_loop(&opts, sample_rate, frames, running, next, silence_hint);
    drop(stream);
    result
}

/// `--tone`: 440 Hz beeps (0.5 s on / 0.5 s off, -12 dBFS) instead of a capture,
/// to test the network path and the receiver's output independently of capture.
fn run_tone(opts: SendOpts, running: Arc<AtomicBool>) -> Result<()> {
    let sample_rate = opts.sample_rate.unwrap_or(48_000);
    let frames = packet_frames(&opts, sample_rate)?;
    log::info!("bip de test 440 Hz (0,5 s / 0,5 s) au lieu de la capture, {sample_rate} Hz");
    let start = Instant::now();
    let mut produced: u64 = 0;
    let next = move |chunk: &mut [f32]| {
        let due = (start.elapsed().as_secs_f64() * sample_rate as f64) as u64;
        if due < produced + frames as u64 {
            return false;
        }
        for frame in chunk.as_chunks_mut::<CH>().0 {
            let on = (produced / (sample_rate as u64 / 2)).is_multiple_of(2);
            let t = produced as f64 / sample_rate as f64;
            let v = if on {
                0.25 * (std::f64::consts::TAU * 440.0 * t).sin()
            } else {
                0.0
            };
            frame.fill(v as f32);
            produced += 1;
        }
        true
    };
    stream_loop(&opts, sample_rate, frames, running, next, "")
}

/// Packs whatever `next` produces into UDP packets, follows the receiver found
/// by mDNS, and logs the sent level every 5 s.
fn stream_loop(
    opts: &SendOpts,
    sample_rate: u32,
    frames: usize,
    running: Arc<AtomicBool>,
    mut next: impl FnMut(&mut [f32]) -> bool,
    silence_hint: &str,
) -> Result<()> {
    let target = Arc::new(Mutex::new(opts.peer));
    let _mdns = if opts.peer.is_none() {
        log::info!("recherche d'un récepteur via mDNS…");
        Some(discovery::browse(
            opts.peer_name.clone(),
            opts.bind,
            target.clone(),
        )?)
    } else {
        None
    };

    let socket = UdpSocket::bind(SocketAddr::new(opts.bind.unwrap_or([0, 0, 0, 0].into()), 0))?;
    let mut chunk = vec![0f32; frames * CH];
    let mut packet = Vec::with_capacity(1500);
    let (mut seq, mut timestamp) = (0u32, 0u64);
    let (mut peak, mut sent, mut last_report) = (0f32, 0u64, Instant::now());

    while running.load(Ordering::Relaxed) {
        if last_report.elapsed() >= Duration::from_secs(5) {
            match *target.lock().unwrap() {
                None => log::info!("en attente d'un récepteur…"),
                Some(dest) if peak < SILENCE => {
                    log::warn!("SILENCE envoyé à {dest} ({sent} paquets en 5 s) : {silence_hint}")
                }
                Some(dest) => log::info!(
                    "envoi vers {dest} : {sent} paquets en 5 s, niveau {}",
                    audio::dbfs(peak)
                ),
            }
            (peak, sent, last_report) = (0.0, 0, Instant::now());
        }
        if !next(&mut chunk) {
            std::thread::sleep(Duration::from_micros(250));
            continue;
        }
        peak = chunk.iter().fold(peak, |p, s| p.max(s.abs()));

        let Some(dest) = *target.lock().unwrap() else {
            timestamp += frames as u64;
            continue; // no receiver yet: drop audio, stay real-time
        };
        packet.clear();
        Header {
            codec: opts.codec,
            channels: CH as u8,
            frames: frames as u16,
            sample_rate,
            seq,
            timestamp,
        }
        .write(&mut packet);
        protocol::encode(opts.codec, &chunk, &mut packet);
        match socket.send_to(&packet, dest) {
            Ok(_) => sent += 1,
            Err(e) => log::debug!("envoi échoué : {e}"),
        }
        seq = seq.wrapping_add(1);
        timestamp += frames as u64;
    }
    Ok(())
}
