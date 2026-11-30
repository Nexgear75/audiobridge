//! Playout side of the jitter buffer, run inside the real-time audio callback.
//!
//! The sender's sound card and ours never run at exactly the same rate (tens of
//! ppm apart), so the buffer slowly fills up or drains. Dropping or repeating a
//! sample to compensate makes an audible click. Instead we resample by a ratio
//! within ±0.2% (inaudible), driven by a PI controller that keeps the buffer at
//! its target. Underruns, which also used to click, now fade out and back in,
//! and each one grows the target by 1 ms (up to a cap) so a jittery link
//! settles on a buffer that is just big enough.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

const MAX_RATIO_DEV: f64 = 0.002;
const KP: f64 = 0.001;
const KI: f64 = 2e-6;
const FILL_SMOOTHING: f64 = 0.02;

#[derive(Default)]
pub struct Stats {
    pub underruns: AtomicU64,
    pub skipped: AtomicU64,
    /// Smoothed buffer fill, in frames.
    pub fill: AtomicU64,
    /// Current target, in frames.
    pub target: AtomicU64,
    /// Resampling ratio deviation, in ppm.
    pub ratio_ppm: AtomicI64,
    /// Largest output callback seen, in frames.
    pub block: AtomicU64,
}

pub struct Player {
    ch: usize,
    target: f64,
    max_target: f64,
    step_target: f64,
    /// 4 frames: y[-1], y[0], y[1], y[2]; we interpolate between y[0] and y[1].
    hist: Vec<f32>,
    frac: f64,
    fill_avg: f64,
    integ: f64,
    gain: f32,
    gain_step: f32,
    fade_frames: usize,
    priming: bool,
    played: u64,
    warmup: u64,
}

impl Player {
    pub fn new(channels: usize, rate: u32, target_ms: f32, max_target_ms: f32) -> Self {
        let per_ms = rate as f64 / 1000.0;
        let target = (target_ms as f64 * per_ms).max(32.0);
        Player {
            ch: channels,
            target,
            max_target: (max_target_ms as f64 * per_ms).max(target),
            step_target: per_ms,
            hist: vec![0.0; 4 * channels],
            frac: 0.0,
            fill_avg: target,
            integ: 0.0,
            gain: 0.0,
            gain_step: 1.0 / (2.0 * per_ms as f32), // 2 ms fades
            fade_frames: (2.0 * per_ms) as usize,
            priming: true,
            played: 0,
            warmup: rate as u64 * 2, // no target growth during the first 2 s
        }
    }

    /// Shifts the interpolation window by one frame taken from the ring.
    fn advance(&mut self, cons: &mut rtrb::Consumer<f32>) -> bool {
        if cons.slots() < self.ch {
            return false;
        }
        self.hist.copy_within(self.ch.., 0);
        let ch = self.ch;
        let start = 3 * ch;
        for s in &mut self.hist[start..start + ch] {
            *s = cons.pop().unwrap_or(0.0);
        }
        true
    }

    /// Fills `out` (interleaved, `out_ch` channels) from the ring buffer.
    pub fn render(
        &mut self,
        cons: &mut rtrb::Consumer<f32>,
        out: &mut [f32],
        out_ch: usize,
        stats: &Stats,
    ) {
        let ch = self.ch;
        let block = (out.len() / out_ch) as f64;
        stats.block.fetch_max(block as u64, Ordering::Relaxed);
        // The buffer is sampled at the start of a callback which then consumes
        // a whole block: the target must exceed the block plus the fade and a
        // margin, whatever the user asked (some outputs use 10-20 ms blocks).
        let min_target = block + self.step_target * 4.0;
        if self.target < min_target {
            self.target = min_target;
            self.max_target = self.max_target.max(min_target * 2.0);
        }
        let avail = (cons.slots() / ch) as f64;

        // A burst far above target (e.g. after the sender was stalled):
        // jump back to target rather than play it all late.
        let hi = self.target * 3.0 + self.step_target * 20.0;
        if !self.priming && avail > hi {
            let skip = (avail - self.target) as usize * ch;
            if let Ok(c) = cons.read_chunk(skip) {
                c.commit_all();
            }
            stats
                .skipped
                .fetch_add((skip / ch) as u64, Ordering::Relaxed);
            self.fill_avg = self.target;
        }
        let avail = (cons.slots() / ch) as f64;
        self.fill_avg += FILL_SMOOTHING * (avail - self.fill_avg);

        if self.priming {
            if avail < self.target {
                out.fill(0.0);
                self.publish(stats, avail);
                return;
            }
            self.priming = false;
            // Seed the interpolation window with the first frame (peeked, not
            // consumed) so the start is not an interpolated step from zero.
            if let Ok(chunk) = cons.read_chunk(ch) {
                let (a, b) = chunk.as_slices();
                self.hist[..a.len()].copy_from_slice(a);
                self.hist[a.len()..ch].copy_from_slice(b);
                for i in 1..4 {
                    self.hist.copy_within(..ch, i * ch);
                }
            }
            self.frac = 0.0;
            self.gain = 0.0;
            self.fill_avg = avail;
        }

        // PI controller: positive error (too much buffered) -> consume faster.
        let err = (self.fill_avg - self.target) / self.target;
        self.integ = (self.integ + KI * err).clamp(-MAX_RATIO_DEV, MAX_RATIO_DEV);
        let ratio = 1.0 + (KP * err + self.integ).clamp(-MAX_RATIO_DEV, MAX_RATIO_DEV);

        for out_frame in out.chunks_exact_mut(out_ch) {
            if self.priming {
                out_frame.fill(0.0);
                continue;
            }
            self.frac += ratio;
            while self.frac >= 1.0 {
                if !self.advance(cons) {
                    // Underrun. The fade below has normally already brought the gain to ~0.
                    self.priming = true;
                    stats.underruns.fetch_add(1, Ordering::Relaxed);
                    if self.played > self.warmup {
                        self.target = (self.target + self.step_target).min(self.max_target);
                    }
                    break;
                }
                self.frac -= 1.0;
            }
            if self.priming {
                out_frame.fill(0.0);
                continue;
            }
            // Fade out when the buffer is about to run dry, fade in otherwise.
            let want = if cons.slots() / ch < self.fade_frames {
                0.0
            } else {
                1.0
            };
            self.gain = if want > self.gain {
                (self.gain + self.gain_step).min(1.0)
            } else {
                (self.gain - self.gain_step).max(0.0)
            };
            let x = self.frac as f32;
            for (c, o) in out_frame.iter_mut().enumerate() {
                *o = if c < ch {
                    let h = &self.hist;
                    let (ym1, y0, y1, y2) = (h[c], h[ch + c], h[2 * ch + c], h[3 * ch + c]);
                    // 4-point, 3rd-order Hermite interpolation between y0 and y1.
                    let c1 = 0.5 * (y1 - ym1);
                    let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
                    let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
                    (((c3 * x + c2) * x + c1) * x + y0) * self.gain
                } else {
                    0.0
                };
            }
            self.played += 1;
        }
        stats
            .ratio_ppm
            .store(((ratio - 1.0) * 1e6) as i64, Ordering::Relaxed);
        self.publish(stats, avail);
    }

    fn publish(&self, stats: &Stats, avail: f64) {
        stats.fill.store(avail as u64, Ordering::Relaxed);
        stats.target.store(self.target as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Simulates `seconds` of playback with a sender running `drift` faster
    /// (e.g. 1.0001 = +100 ppm) and returns (outputs, stats, max fill seen).
    fn simulate(drift: f64, seconds: f64, input: impl Fn(u64) -> f32) -> (Vec<f32>, Stats, f64) {
        let (mut prod, mut cons) = rtrb::RingBuffer::<f32>::new(RATE as usize * 2);
        let mut player = Player::new(2, RATE, 8.0, 40.0);
        let stats = Stats::default();
        let block = 128; // output callback size
        let packet = 96; // 2 ms packets
        let mut out = vec![0.0; block * 2];
        let mut all = Vec::new();
        let (mut produced, mut sent_time, mut max_fill) = (0u64, 0.0f64, 0.0f64);
        let callbacks = (seconds * RATE as f64 / block as f64) as usize;
        for i in 0..callbacks {
            let now = (i * block) as f64 / RATE as f64;
            // The sender produces packets at its own (drifted) clock.
            while sent_time <= now {
                for _ in 0..packet {
                    let v = input(produced);
                    let _ = prod.push(v);
                    let _ = prod.push(v);
                    produced += 1;
                }
                sent_time += packet as f64 / (RATE as f64 * drift);
            }
            player.render(&mut cons, &mut out, 2, &stats);
            all.extend(out.iter().step_by(2).copied());
            if i * block > RATE as usize * 5 {
                max_fill = max_fill.max(stats.fill.load(Ordering::Relaxed) as f64);
            }
        }
        (all, stats, max_fill)
    }

    fn max_jump(v: &[f32]) -> f32 {
        v.windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn absorbs_clock_drift_without_skips_or_underruns() {
        for drift in [1.0, 1.0002, 0.9998] {
            let (_, stats, max_fill) = simulate(drift, 60.0, |_| 0.1);
            assert_eq!(stats.skipped.load(Ordering::Relaxed), 0, "drift {drift}");
            assert!(
                stats.underruns.load(Ordering::Relaxed) <= 1,
                "drift {drift}"
            );
            // stays near the 8 ms target (384 frames)
            assert!(max_fill < 384.0 * 2.0, "drift {drift}: fill {max_fill}");
        }
    }

    #[test]
    fn output_is_smooth_for_a_smooth_input() {
        // 440 Hz sine with +200 ppm drift: no sample-to-sample jump beyond the
        // sine's own slope (2π·440/48000·0.5 ≈ 0.029), i.e. no clicks.
        let sine =
            |n: u64| 0.5 * (std::f64::consts::TAU * 440.0 * n as f64 / RATE as f64).sin() as f32;
        let (out, _, _) = simulate(1.0002, 20.0, sine);
        let steady = &out[RATE as usize..];
        assert!(max_jump(steady) < 0.035, "jump {}", max_jump(steady));
    }

    #[test]
    fn underrun_fades_instead_of_clicking() {
        let (mut prod, mut cons) = rtrb::RingBuffer::<f32>::new(RATE as usize * 2);
        let mut player = Player::new(1, RATE, 4.0, 40.0);
        let stats = Stats::default();
        for _ in 0..(RATE / 10) {
            prod.push(0.8).unwrap(); // 100 ms of DC, then nothing
        }
        let mut out = vec![0.0; 128];
        let mut all = Vec::new();
        for _ in 0..60 {
            player.render(&mut cons, &mut out, 1, &stats);
            all.extend_from_slice(&out);
        }
        assert_eq!(stats.underruns.load(Ordering::Relaxed), 1);
        // fade in and fade out: never a step bigger than one 2 ms ramp step (~0.8/96)
        assert!(max_jump(&all) < 0.02, "jump {}", max_jump(&all));
    }
}
