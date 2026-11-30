//! Capture an input device and stream it over UDP.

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
use std::time::Duration;

pub struct SendOpts {
    pub device: Option<String>,
    pub peer: Option<SocketAddr>,
    pub peer_name: Option<String>,
    pub bind: Option<IpAddr>,
    pub codec: Codec,
    pub sample_rate: Option<u32>,
    pub frame_ms: f32,
    pub buffer_frames: Option<u32>,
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

pub fn run(opts: SendOpts, running: Arc<AtomicBool>) -> Result<()> {
    let device = audio::find_device(true, opts.device.as_deref())?;
    let host = audio::host()?;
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
    const CH: usize = 2;
    let frames = ((sample_rate as f32 * opts.frame_ms / 1000.0).round() as usize).max(16);
    if frames * CH * opts.codec.bytes_per_sample() + protocol::HEADER_LEN > 1472 {
        bail!(
            "--frame-ms trop grand pour un seul paquet UDP (max ~3.8 ms en f32 / 7.6 ms en s16 à 48 kHz)"
        );
    }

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
        "capture : « {} » {} Hz, {} ch -> stéréo, {:?}, paquets de {} frames ({:.2} ms)",
        audio::device_name(&device),
        sample_rate,
        config.channels,
        opts.codec,
        frames,
        frames as f32 * 1000.0 / sample_rate as f32
    );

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

    while running.load(Ordering::Relaxed) {
        if cons.slots() < chunk.len() {
            std::thread::sleep(Duration::from_micros(250));
            continue;
        }
        let read = cons.read_chunk(chunk.len()).expect("slots checked");
        let (a, b) = read.as_slices();
        chunk[..a.len()].copy_from_slice(a);
        chunk[a.len()..].copy_from_slice(b);
        read.commit_all();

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
        if let Err(e) = socket.send_to(&packet, dest) {
            log::debug!("envoi échoué : {e}");
        }
        seq = seq.wrapping_add(1);
        timestamp += frames as u64;
    }
    Ok(())
}
