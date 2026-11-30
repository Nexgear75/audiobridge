mod audio;
mod config;
mod discovery;
mod jitter;
mod protocol;
mod receiver;
mod sender;
mod vsink;

use anyhow::Result;
use clap::{Parser, Subcommand};
use protocol::Codec;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pont audio réseau basse latence (macOS <-> Linux).
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Backend audio à utiliser (ex. alsa, pulseaudio). Défaut : automatique
    #[arg(long, global = true)]
    host: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Liste les périphériques audio d'entrée et de sortie
    Devices,
    /// Lance le rôle décrit dans le fichier de config (utilisé par `brew services`)
    Run {
        /// Chemin de la config (défaut : ~/.config/audiobridge/config.toml)
        #[arg(short, long)]
        config: Option<PathBuf>,
    },
    /// Crée le fichier de config pour cette machine
    Init {
        /// Rôle de cette machine
        #[arg(value_enum)]
        role: config::Role,
        #[arg(short, long)]
        config: Option<PathBuf>,
        /// Écrase une config existante
        #[arg(long)]
        force: bool,
    },
    /// Capture une entrée audio et l'envoie au récepteur
    Send {
        /// Entrée à capturer (sous-chaîne du nom ou de l'id, ex. "BlackHole", "monitor").
        /// Défaut : macOS = entrée système ; Linux = sortie virtuelle « AudioBridge »
        #[arg(short, long)]
        device: Option<String>,
        /// Adresse du récepteur (ex. 169.254.10.2:47800). Défaut : découverte mDNS
        #[arg(short, long)]
        peer: Option<SocketAddr>,
        /// Ne se connecter qu'au récepteur dont le nom contient cette chaîne
        #[arg(long)]
        peer_name: Option<String>,
        /// IP locale à utiliser (celle du câble Ethernet direct)
        #[arg(long)]
        bind: Option<IpAddr>,
        /// Qualité / format sur le fil
        #[arg(short, long, value_enum, default_value_t = Codec::Pcm16)]
        codec: Codec,
        /// Fréquence d'échantillonnage (défaut : celle du périphérique)
        #[arg(short = 'r', long)]
        sample_rate: Option<u32>,
        /// Durée audio par paquet en ms (plus petit = moins de latence, plus de paquets)
        #[arg(short, long, default_value_t = config::DEFAULT_FRAME_MS)]
        frame_ms: f32,
        /// Taille du buffer matériel en frames (ex. 64, 128). Défaut : celui du système
        #[arg(long)]
        buffer_frames: Option<u32>,
        /// Envoie des bips de test (440 Hz) au lieu de capturer : teste le réseau et la sortie du récepteur
        #[arg(long)]
        tone: bool,
        /// Linux : ne pas faire de « AudioBridge » la sortie par défaut
        #[arg(long)]
        keep_default_output: bool,
    },
    /// Reçoit le flux et le joue sur une sortie audio
    Receive {
        /// Sortie audio (sous-chaîne du nom). Défaut : sortie système
        #[arg(short, long)]
        output: Option<String>,
        #[arg(short, long, default_value_t = protocol::DEFAULT_PORT)]
        port: u16,
        /// Nom annoncé sur le réseau (défaut : nom de la machine)
        #[arg(short, long)]
        name: Option<String>,
        /// Tampon anti-gigue en ms : la latence ajoutée côté réception
        #[arg(short, long, default_value_t = config::DEFAULT_BUFFER_MS)]
        buffer_ms: f32,
        /// Taille du buffer matériel en frames (ex. 64, 128)
        #[arg(long)]
        buffer_frames: Option<u32>,
        /// Ne pas s'annoncer en mDNS
        #[arg(long)]
        no_discovery: bool,
    },
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default()
            .default_filter_or("info,pulseaudio=warn,pulseaudio::client::reactor=off"),
    )
    .init();
    let running = Arc::new(AtomicBool::new(true));
    let r = running.clone();
    ctrlc::set_handler(move || r.store(false, Ordering::Relaxed))?;

    let cli = Cli::parse();
    if !matches!(cli.cmd, Cmd::Run { .. }) {
        audio::set_host_preference(cli.host.clone());
    }
    match cli.cmd {
        Cmd::Devices => audio::list_devices(),
        Cmd::Init {
            role,
            config,
            force,
        } => {
            let path = config::init(role, config, force)?;
            println!("config créée : {}", path.display());
            println!("édite-la, puis : brew services start audiobridge   (ou `audiobridge run`)");
            Ok(())
        }
        Cmd::Run { config } => {
            let cfg = config::load(config)?;
            audio::set_host_preference(cli.host.or(cfg.host));
            match cfg.role {
                config::Role::Send => sender::run(cfg.send.into(), running),
                config::Role::Receive => receiver::run(cfg.receive.into(), running),
            }
        }
        Cmd::Send {
            device,
            peer,
            peer_name,
            bind,
            codec,
            sample_rate,
            frame_ms,
            buffer_frames,
            tone,
            keep_default_output,
        } => sender::run(
            sender::SendOpts {
                device,
                peer,
                peer_name,
                bind,
                codec,
                sample_rate,
                frame_ms,
                buffer_frames,
                tone,
                keep_default_output,
            },
            running,
        ),
        Cmd::Receive {
            output,
            port,
            name,
            buffer_ms,
            buffer_frames,
            no_discovery,
        } => receiver::run(
            receiver::RecvOpts {
                output,
                port,
                name,
                buffer_ms,
                buffer_frames,
                no_discovery,
            },
            running,
        ),
    }
}
