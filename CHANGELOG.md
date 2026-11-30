# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-11-30

First release.

### Added
- `send` / `receive`: raw PCM over UDP (s16 or f32), 2 ms packets, jitter buffer with clock-drift correction.
- Zero-config discovery over mDNS, preferring the direct Ethernet link (169.254.x.x).
- `devices`: list inputs and outputs.
- `init` / `run`: per-machine config file, used by `brew services start audiobridge`.
- `audiobridge-follow-deskflow`: run the bridge only while a Deskflow/Waynergy session is up.
