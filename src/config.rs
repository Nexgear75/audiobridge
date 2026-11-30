//! Config file for `audiobridge run`, the entry point of `brew services`,
//! launchd and systemd: each machine keeps its own role and settings here.

use crate::protocol::{Codec, DEFAULT_PORT};
use crate::{receiver::RecvOpts, sender::SendOpts};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

pub const DEFAULT_FRAME_MS: f32 = 2.0;
pub const DEFAULT_BUFFER_MS: f32 = 8.0;

#[derive(Clone, Copy, Debug, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Send,
    Receive,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub role: Role,
    /// Audio backend override, e.g. "alsa" or "pulseaudio".
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub send: SendCfg,
    #[serde(default)]
    pub receive: RecvCfg,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SendCfg {
    device: Option<String>,
    peer: Option<SocketAddr>,
    peer_name: Option<String>,
    bind: Option<IpAddr>,
    codec: Option<Codec>,
    sample_rate: Option<u32>,
    frame_ms: Option<f32>,
    buffer_frames: Option<u32>,
    keep_default_output: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecvCfg {
    output: Option<String>,
    port: Option<u16>,
    name: Option<String>,
    buffer_ms: Option<f32>,
    buffer_frames: Option<u32>,
    no_discovery: bool,
}

impl From<SendCfg> for SendOpts {
    fn from(c: SendCfg) -> Self {
        SendOpts {
            device: c.device,
            peer: c.peer,
            peer_name: c.peer_name,
            bind: c.bind,
            codec: c.codec.unwrap_or(Codec::Pcm16),
            sample_rate: c.sample_rate,
            frame_ms: c.frame_ms.unwrap_or(DEFAULT_FRAME_MS),
            buffer_frames: c.buffer_frames,
            tone: false,
            keep_default_output: c.keep_default_output,
        }
    }
}

impl From<RecvCfg> for RecvOpts {
    fn from(c: RecvCfg) -> Self {
        RecvOpts {
            output: c.output,
            port: c.port.unwrap_or(DEFAULT_PORT),
            name: c.name,
            buffer_ms: c.buffer_ms.unwrap_or(DEFAULT_BUFFER_MS),
            buffer_frames: c.buffer_frames,
            no_discovery: c.no_discovery,
        }
    }
}

/// `$AUDIOBRIDGE_CONFIG`, else `$XDG_CONFIG_HOME/audiobridge/config.toml`,
/// else `~/.config/audiobridge/config.toml` (same path on macOS and Linux).
pub fn default_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("AUDIOBRIDGE_CONFIG") {
        return Ok(p.into());
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x),
        _ => PathBuf::from(std::env::var_os("HOME").context("$HOME non défini")?).join(".config"),
    };
    Ok(base.join("audiobridge").join("config.toml"))
}

pub fn load(path: Option<PathBuf>) -> Result<Config> {
    let path = path.map_or_else(default_path, Ok)?;
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "config introuvable : {} (crée-la avec `audiobridge init send|receive`)",
            path.display()
        )
    })?;
    let cfg =
        toml::from_str(&text).with_context(|| format!("config invalide : {}", path.display()))?;
    log::info!("config : {}", path.display());
    Ok(cfg)
}

pub fn init(role: Role, path: Option<PathBuf>, force: bool) -> Result<PathBuf> {
    let path = path.map_or_else(default_path, Ok)?;
    if path.exists() && !force {
        bail!("{} existe déjà (--force pour l'écraser)", path.display());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, template(role))?;
    Ok(path)
}

fn template(role: Role) -> String {
    let role = match role {
        Role::Send => "send",
        Role::Receive => "receive",
    };
    format!(
        r#"# Config de `audiobridge run` (utilisée par `brew services start audiobridge`).
# Après modification : brew services restart audiobridge

role = "{role}"   # "send" = cette machine envoie son son, "receive" = elle le joue
# host = "alsa"     # forcer un backend audio (défaut : automatique)

[send]
# Linux : sans `device`, audiobridge crée la sortie virtuelle « AudioBridge », en fait la
# sortie par défaut pendant qu'il tourne, et envoie tout ce qui y joue.
# device = "BlackHole"        # entrée à capturer (voir `audiobridge devices`)
# keep_default_output = false # Linux : ne pas basculer la sortie par défaut sur AudioBridge
# peer = "169.254.10.2:47800" # sinon : découverte automatique mDNS
# peer_name = "tour"          # ne cibler que ce récepteur
# bind = "169.254.10.1"       # IP locale du câble Ethernet direct
# codec = "pcm16"             # "pcm16" ou "pcm-f32"
# sample_rate = 48000
# frame_ms = {DEFAULT_FRAME_MS:.1}
# buffer_frames = 128

[receive]
# output = "KT_USB"           # sortie audio (voir `audiobridge devices`)
# port = {DEFAULT_PORT}
# name = "tour"               # nom annoncé sur le réseau
# buffer_ms = {DEFAULT_BUFFER_MS:.1}             # latence ajoutée / robustesse
# buffer_frames = 128
# no_discovery = false
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_parse() {
        for role in [Role::Send, Role::Receive] {
            let cfg: Config = toml::from_str(&template(role)).unwrap();
            let _: SendOpts = cfg.send.into();
            let _: RecvOpts = cfg.receive.into();
        }
    }

    #[test]
    fn full_config() {
        let cfg: Config = toml::from_str(
            r#"
            role = "send"
            [send]
            device = "BlackHole"
            peer = "10.0.0.2:47800"
            codec = "pcm-f32"
            frame_ms = 1.5
            "#,
        )
        .unwrap();
        let s: SendOpts = cfg.send.into();
        assert_eq!(s.codec, Codec::PcmF32);
        assert_eq!(s.frame_ms, 1.5);
        assert!(toml::from_str::<Config>("role = \"send\"\n[send]\ntypo = 1").is_err());
    }
}
