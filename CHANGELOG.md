# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.5] - 2026-11-30

### Fixed
- Small pops during playback. Clock drift between the two sound cards was corrected by dropping
  single samples, and underruns cut the sound abruptly; both made clicks. The receiver now
  resamples continuously (±0.2% max, 4-point Hermite, PI controller on the buffer fill), fades
  out/in over 2 ms around underruns, and grows its target by 1 ms per underrun (capped).
- The buffer target now always exceeds the output's callback size (some outputs ask for
  10-20 ms at once, which caused constant underruns with an 8 ms target).
- Automatic discovery across a direct cable when mDNS doesn't get through: the sender also
  pings every local network by broadcast (directed and 255.255.255.255 from each interface),
  and receivers answer with their name.

### Changed
- Receiver stats: underruns ("coupures"), skips, buffer fill/target, output block size and
  clock correction in ppm.

## [0.1.4] - 2026-11-30

### Fixed
- macOS renamed the machine ("MacBook-2", "-3"…) each time a receiver started: the receiver
  announced the system's own mDNS host name, which the OS saw as a conflict. It now uses
  `<host>-audiobridge.local`.
- The sender could pick an unreachable address (VM/Docker bridge) among the many a machine
  announces. It now pings every announced address and keeps the first that answers, i.e. the
  fastest path (the direct cable); it notices when the receiver stops and finds it again.
- Receivers withdraw their announcement on exit: no more stale receivers.

### Changed
- The receiver publishes its IPv4 addresses in the TXT record and re-announces when they change.
- Discovery protocol: receivers answer a UDP ping. Update both machines together.

## [0.1.3] - 2026-11-30

### Changed
- Linux: `send` without `--device` now creates a virtual output "AudioBridge" (PipeWire/PulseAudio
  null sink, via `pactl`), makes it the default output while running, moves playing streams to it,
  and restores everything on exit. Previously it captured the microphone, and capturing a speaker
  monitor sent silence whenever the speakers were muted or turned down (monitors are post-volume).
  `--keep-default-output` / `keep_default_output = true` keeps the current default.

### Fixed
- SIGTERM (`brew services stop`, systemd) now stops cleanly, so the virtual output is cleaned up.

## [0.1.2] - 2026-11-30

### Added
- Level meter in the logs every 5 s, on both sides, with an explicit warning when silence is
  sent or received (the network works but the capture is silent).
- `send --tone`: 440 Hz test beeps instead of a capture, to test the network and the
  receiver's output on their own.

### Fixed
- `send --device monitor` now captures the monitor of the *default* output (what is actually
  playing), instead of the first monitor source found (often an unused HDMI output).

## [0.1.1] - 2026-11-30

### Fixed
- Linux: `send`/`receive` failed with "The requested audio device is not available" when
  ALSA's `default` device is not routed to PipeWire/PulseAudio. audiobridge now talks to
  PipeWire/PulseAudio natively (pipewire-pulse) and only falls back to ALSA without a server.
- PulseAudio backend: request ~5 ms buffers instead of the server default, which made
  audio arrive in bursts.

### Added
- Linux: capture the system output with `send --device monitor` ("Monitor of …" sources).
- `--host` option / `host =` config key / `$AUDIOBRIDGE_HOST` to force an audio backend.
- Devices can be selected by backend id (e.g. the PulseAudio sink name) as well as by display name.
- Clearer device errors, with a hint when falling back to ALSA.

## [0.1.0] - 2026-11-30

First release.

### Added
- `send` / `receive`: raw PCM over UDP (s16 or f32), 2 ms packets, jitter buffer with clock-drift correction.
- Zero-config discovery over mDNS, preferring the direct Ethernet link (169.254.x.x).
- `devices`: list inputs and outputs.
- `init` / `run`: per-machine config file, used by `brew services start audiobridge`.
- `audiobridge-follow-deskflow`: run the bridge only while a Deskflow/Waynergy session is up.
