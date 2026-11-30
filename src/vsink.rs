//! Linux: a dedicated virtual output "AudioBridge" (a PulseAudio/PipeWire null
//! sink) whose monitor we capture. It shows up in the desktop's output picker
//! with its own volume, and capturing it does not depend on the volume or mute
//! of the real speakers (a sink monitor is post-volume, so a muted speaker
//! output would otherwise send silence).
//!
//! While audiobridge runs it becomes the default output (current streams are
//! moved to it); on exit the previous default and the streams are restored.

use anyhow::{Context, Result, bail};
use std::process::Command;

pub const SINK: &str = "audiobridge";

fn pactl(args: &[&str]) -> Result<String> {
    let out = Command::new("pactl").args(args).output().context(
        "`pactl` introuvable : installe pulseaudio-utils (Debian/Ubuntu/Fedora) ou libpulse (Arch), \
         ou passe un périphérique explicite avec --device",
    )?;
    if !out.status.success() {
        bail!(
            "pactl {} : {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn default_sink() -> Option<String> {
    pactl(&["get-default-sink"])
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            pactl(&["info"])
                .ok()?
                .lines()
                .find_map(|l| l.strip_prefix("Default Sink: ").map(str::to_string))
        })
}

fn sink_exists(name: &str) -> Result<bool> {
    Ok(pactl(&["list", "short", "sinks"])?
        .lines()
        .any(|l| l.split('\t').nth(1) == Some(name)))
}

/// Moves every playing stream to `sink`.
fn move_streams(sink: &str) {
    if let Ok(list) = pactl(&["list", "short", "sink-inputs"]) {
        for id in list.lines().filter_map(|l| l.split('\t').next()) {
            let _ = pactl(&["move-sink-input", id, sink]);
        }
    }
}

pub struct VirtualSink {
    module: Option<String>,
    previous_default: Option<String>,
}

impl VirtualSink {
    pub fn setup(make_default: bool) -> Result<Self> {
        let module = if sink_exists(SINK)? {
            log::info!("sortie virtuelle « AudioBridge » déjà présente, réutilisée");
            None
        } else {
            let idx = pactl(&[
                "load-module",
                "module-null-sink",
                &format!("sink_name={SINK}"),
                "rate=48000",
                "channels=2",
                "sink_properties=device.description=AudioBridge",
            ])?;
            log::info!("sortie virtuelle « AudioBridge » créée (module {idx})");
            Some(idx)
        };
        let mut vs = VirtualSink {
            module,
            previous_default: None,
        };
        if make_default {
            let prev = default_sink().filter(|s| s != SINK);
            pactl(&["set-default-sink", SINK])?;
            move_streams(SINK);
            log::info!(
                "« AudioBridge » est la sortie par défaut (avant : {}) : le son de Linux part vers le récepteur",
                prev.as_deref().unwrap_or("?")
            );
            vs.previous_default = prev;
        }
        Ok(vs)
    }

    pub fn monitor() -> String {
        format!("{SINK}.monitor")
    }
}

impl Drop for VirtualSink {
    fn drop(&mut self) {
        if let Some(prev) = &self.previous_default
            && default_sink().as_deref() == Some(SINK)
        {
            let _ = pactl(&["set-default-sink", prev]);
            move_streams(prev);
            log::info!("sortie par défaut restaurée : {prev}");
        }
        if let Some(idx) = &self.module {
            let _ = pactl(&["unload-module", idx]);
            log::info!("sortie virtuelle « AudioBridge » supprimée");
        }
    }
}
