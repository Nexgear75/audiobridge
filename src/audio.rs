//! Device helpers on top of cpal (CoreAudio on macOS, ALSA/PipeWire on Linux).

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait};
use std::sync::OnceLock;

static HOST_PREF: OnceLock<Option<String>> = OnceLock::new();

/// Forces an audio backend (`--host`, `host =` in the config, or
/// `$AUDIOBRIDGE_HOST`), e.g. "alsa" or "pulseaudio". Default: cpal's choice,
/// which on Linux is PulseAudio/PipeWire when its socket exists, else ALSA.
pub fn set_host_preference(name: Option<String>) {
    let _ = HOST_PREF.set(
        name.or_else(|| std::env::var("AUDIOBRIDGE_HOST").ok())
            .filter(|n| !n.is_empty()),
    );
}

fn available_host_names() -> String {
    cpal::available_hosts()
        .iter()
        .map(|h| h.name())
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn host() -> Result<cpal::Host> {
    let Some(name) = HOST_PREF.get().cloned().flatten() else {
        return Ok(cpal::default_host());
    };
    let id = cpal::available_hosts()
        .into_iter()
        .find(|h| h.name().eq_ignore_ascii_case(&name))
        .with_context(|| {
            format!(
                "backend audio « {name} » indisponible (disponibles : {})",
                available_host_names()
            )
        })?;
    cpal::host_from_id(id)
        .with_context(|| format!("impossible d'initialiser le backend audio « {name} »"))
}

/// Extra hint appended to device errors, for the cases we know about.
pub fn hint(host: &cpal::Host) -> &'static str {
    if cfg!(target_os = "linux") && host.id().name().eq_ignore_ascii_case("alsa") {
        "\nastuce : audiobridge utilise ALSA car aucun serveur PulseAudio/PipeWire n'a été trouvé \
         ($XDG_RUNTIME_DIR/pulse/native). Installe/active pipewire-pulse, ou choisis un périphérique \
         listé par `audiobridge devices`."
    } else {
        ""
    }
}

pub fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_else(|_| "<unknown>".into())
}

pub fn list_devices() -> Result<()> {
    let host = host()?;
    println!(
        "Backend audio : {} (disponibles : {})",
        host.id().name(),
        available_host_names()
    );
    let def_in = host.default_input_device().map(|d| device_name(&d));
    let def_out = host.default_output_device().map(|d| device_name(&d));
    println!("\nEntrées (pour `send --device`) :");
    for d in host.input_devices()? {
        let name = device_name(&d);
        let mark = if Some(&name) == def_in.as_ref() {
            " (défaut)"
        } else {
            ""
        };
        let cfg = d
            .default_input_config()
            .map(|c| format!("{} Hz, {} ch", c.sample_rate(), c.channels()));
        println!(
            "  - {name}{mark}  [{}]",
            cfg.unwrap_or_else(|e| e.to_string())
        );
    }
    println!("\nSorties (pour `receive --output`) :");
    for d in host.output_devices()? {
        let name = device_name(&d);
        let mark = if Some(&name) == def_out.as_ref() {
            " (défaut)"
        } else {
            ""
        };
        let cfg = d
            .default_output_config()
            .map(|c| format!("{} Hz, {} ch", c.sample_rate(), c.channels()));
        println!(
            "  - {name}{mark}  [{}]",
            cfg.unwrap_or_else(|e| e.to_string())
        );
    }
    if cfg!(target_os = "linux") {
        println!(
            "\nPour envoyer le son système de Linux : `audiobridge send --device monitor`\n\
             (les entrées « Monitor of … » capturent ce qui sort des haut-parleurs).{}",
            hint(&host)
        );
    }
    Ok(())
}

/// Finds a device whose name contains `pattern` (case-insensitive), or the default one.
pub fn find_device(input: bool, pattern: Option<&str>) -> Result<cpal::Device> {
    let host = host()?;
    match pattern {
        None => if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        }
        .ok_or_else(|| {
            anyhow!(
                "aucun périphérique {} par défaut sur {}{}",
                if input { "d'entrée" } else { "de sortie" },
                host.id().name(),
                hint(&host)
            )
        }),
        Some(p) if input && p.eq_ignore_ascii_case("monitor") => {
            // PulseAudio/PipeWire: "monitor" = the monitor of the *default* output,
            // i.e. exactly what is playing on the speakers right now.
            if let Some(sink_id) = host.default_output_device().and_then(|d| d.id().ok()) {
                let wanted = format!("{sink_id}.monitor");
                if let Some(d) = host
                    .input_devices()?
                    .find(|d| d.id().is_ok_and(|id| id.to_string() == wanted))
                {
                    log::info!("monitor de la sortie par défaut : « {} »", device_name(&d));
                    return Ok(d);
                }
            }
            find_device(input, Some("monitor of"))
        }
        Some(p) => {
            let p = p.to_lowercase();
            let mut devices = if input {
                host.input_devices()?
            } else {
                host.output_devices()?
            };
            devices
                .find(|d| {
                    // Display name ("Monitor of Built-in Audio") or backend id
                    // (e.g. the PulseAudio name "alsa_output.pci-…monitor").
                    let id = d.id().map(|i| i.to_string()).unwrap_or_default();
                    device_name(d).to_lowercase().contains(&p) || id.to_lowercase().contains(&p)
                })
                .with_context(|| {
                    format!(
                        "aucun périphérique ne correspond à « {p} » (voir `audiobridge devices`)"
                    )
                })
        }
    }
}

/// Hardware buffer request. CoreAudio and ALSA already default to small
/// buffers, but PulseAudio/pipewire-pulse lets the server pick, which can mean
/// hundreds of ms per block: there we always ask for ~5 ms.
pub fn buffer_size(frames: Option<u32>, host: &cpal::Host, sample_rate: u32) -> cpal::BufferSize {
    match frames {
        Some(n) => cpal::BufferSize::Fixed(n),
        None if host.id().name().eq_ignore_ascii_case("pulseaudio") => {
            cpal::BufferSize::Fixed((sample_rate / 200).max(64))
        }
        None => cpal::BufferSize::Default,
    }
}

pub fn dbfs(peak: f32) -> String {
    if peak <= 1e-6 {
        "silence (-inf dBFS)".into()
    } else {
        format!("crête {:.1} dBFS", 20.0 * peak.log10())
    }
}
