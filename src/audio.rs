//! Device helpers on top of cpal (CoreAudio on macOS, ALSA/PipeWire on Linux).

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait};

pub fn device_name(d: &cpal::Device) -> String {
    d.description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_else(|_| "<unknown>".into())
}

pub fn list_devices() -> Result<()> {
    let host = cpal::default_host();
    println!("Host audio : {:?}", host.id());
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
    Ok(())
}

/// Finds a device whose name contains `pattern` (case-insensitive), or the default one.
pub fn find_device(input: bool, pattern: Option<&str>) -> Result<cpal::Device> {
    let host = cpal::default_host();
    match pattern {
        None => if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        }
        .ok_or_else(|| anyhow!("aucun périphérique par défaut")),
        Some(p) => {
            let p = p.to_lowercase();
            let mut devices = if input {
                host.input_devices()?
            } else {
                host.output_devices()?
            };
            devices
                .find(|d| device_name(d).to_lowercase().contains(&p))
                .with_context(|| {
                    format!(
                        "aucun périphérique ne correspond à « {p} » (voir `audiobridge devices`)"
                    )
                })
        }
    }
}

pub fn buffer_size(frames: Option<u32>) -> cpal::BufferSize {
    match frames {
        Some(n) => cpal::BufferSize::Fixed(n),
        None => cpal::BufferSize::Default,
    }
}
