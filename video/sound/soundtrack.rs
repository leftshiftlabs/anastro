//! The soundtrack, synthesized from oscillators and seeded noise: no samples, loops or
//! third-party audio, so there is nothing to license, and the same source always gives the
//! same file. `build.rs` runs this and writes `media/soundtrack.wav`.
//!
//! 120 BPM in D minor, written to flow rather than hit: a wide pad runs under the whole video
//! and glides from chord to chord instead of retriggering; a rolling bass and a plucked
//! arpeggio pump gently under a round kick; everything melodic goes through a ping-pong delay
//! and one shared hall reverb. The swarm filters down, holds on the dominant and opens into the
//! second drop with a gliding lead, then breaks down as the camera dives into one agent, builds
//! as it starts machine after machine, and bursts into the third drop. Interface sounds are soft tones from the key, placed at the
//! times in `src/timing.rs`: change a time there and its sound follows on the next build.
use crate::timing::*;
use std::f32::consts::{PI, TAU};

const SR: usize = 48_000;
const SRF: f32 = SR as f32;

#[derive(Clone, Copy)]
struct Chord {
    root: f32,
    notes: [f32; 4],
}

const DM: Chord = Chord { root: 73.42, notes: [146.83, 174.61, 220.00, 293.66] };
const BB: Chord = Chord { root: 58.27, notes: [146.83, 174.61, 233.08, 293.66] };
const FM: Chord = Chord { root: 87.31, notes: [130.81, 174.61, 220.00, 261.63] };
const CM: Chord = Chord { root: 65.41, notes: [130.81, 164.81, 196.00, 261.63] };
const GM: Chord = Chord { root: 49.00, notes: [146.83, 196.00, 233.08, 293.66] };
const AM: Chord = Chord { root: 55.00, notes: [138.59, 164.81, 220.00, 277.18] };
const CYCLE: [Chord; 4] = [DM, BB, FM, CM];

/// D minor pentatonic, two octaves up, for interface tones.
const PENTA: [f32; 6] = [587.33, 698.46, 783.99, 880.00, 1046.50, 1174.66];

/// One chord a bar: a dark Gm into Dm for the title's name, the cycle from the cluster on, the
/// dominant held under the swarm's pull back, the cycle again from its drop, Gm and A under the
/// dive, the cycle from the burst, and A resolving to Dm for the end card.
fn chord(bar: usize) -> Chord {
    match bar {
        0 => GM,
        1 => DM,
        2 => CM,
        3..=12 => CYCLE[(bar - 3) % 4],
        13 => AM,
        14..=15 => CYCLE[bar - 14],
        16 => GM,
        17 => AM,
        18..=24 => CYCLE[(bar - 18) % 4],
        25 => AM,
        _ => DM,
    }
}

fn chord_at(t: f32) -> Chord {
    chord((t / BAR).floor().max(0.0) as usize)
}

/// The lead after the swarm's drop, per chord: (frequency, start beat, beats).
fn melody(c: Chord) -> &'static [(f32, f32, f32)] {
    const A4: f32 = 440.0;
    match c.root {
        r if r == DM.root => &[(A4, 0.0, 1.5), (587.33, 1.5, 0.5), (523.25, 2.0, 1.0), (A4, 3.0, 1.0)],
        r if r == BB.root => &[(466.16, 0.0, 2.0), (A4, 2.0, 1.0), (349.23, 3.0, 1.0)],
        r if r == FM.root => &[(A4, 0.0, 1.5), (523.25, 1.5, 0.5), (A4, 2.0, 1.0), (392.0, 3.0, 1.0)],
        r if r == CM.root => &[(392.0, 0.0, 2.0), (329.63, 2.0, 1.0), (392.0, 3.0, 1.0)],
        _ => &[(329.63, 0.0, 2.0), (554.37, 2.0, 2.0)],
    }
}

/// Smoothly eased keyframes (time, value): holds outside them.
fn curve(t: f32, keys: &[(f32, f32)]) -> f32 {
    if t <= keys[0].0 {
        return keys[0].1;
    }
    for w in keys.windows(2) {
        if t <= w[1].0 {
            let p = ((t - w[0].0) / (w[1].0 - w[0].0)).clamp(0.0, 1.0);
            let s = p * p * (3.0 - 2.0 * p);
            return w[0].1 + (w[1].1 - w[0].1) * s;
        }
    }
    keys[keys.len() - 1].1
}

fn coef(cutoff: f32) -> f32 {
    1.0 - (-TAU * cutoff.clamp(10.0, SRF * 0.45) / SRF).exp()
}

/// Bars with the groove: the cluster up to the swarm's pull back, its drop up to the dive, and
/// the burst to the end card.
fn groove(t: f32) -> bool {
    (t >= CLUSTER_AT && t < SWARM_AT + PULL_AT) || (t >= SWARM_AT + SWARM_DROP_AT && t < SWARM_AT + DIVE_AT) || (t >= SWARM_AT + BURST_AT && t < END_AT)
}

struct Mix {
    left: Vec<f32>,
    right: Vec<f32>,
    seed: u32,
}

impl Mix {
    fn new() -> Self {
        let n = (TOTAL_SECONDS * SRF) as usize;
        Self { left: vec![0.0; n], right: vec![0.0; n], seed: 0x2545_f491 }
    }

    /// White noise in -1..1 from a fixed seed.
    fn noise(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        self.seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// Adds `sample(seconds since start)` from `start` for `seconds`. `pan` is -1 (left) to 1.
    fn add(&mut self, start: f32, seconds: f32, pan: f32, mut sample: impl FnMut(&mut Self, f32) -> f32) {
        let (l, r) = (((1.0 - pan) * 0.5).sqrt(), ((1.0 + pan) * 0.5).sqrt());
        self.add2(start, seconds, |m, t| {
            let s = sample(m, t);
            (s * l, s * r)
        });
    }

    /// Adds a stereo pair of samples: `sample` returns (left, right).
    fn add2(&mut self, start: f32, seconds: f32, mut sample: impl FnMut(&mut Self, f32) -> (f32, f32)) {
        let first = (start.max(0.0) * SRF) as usize;
        let count = (seconds * SRF) as usize;
        for i in 0..count {
            let Some(at) = first.checked_add(i).filter(|at| *at < self.left.len()) else { break };
            let (l, r) = sample(self, i as f32 / SRF);
            self.left[at] += l;
            self.right[at] += r;
        }
    }

    // --- Drums ---------------------------------------------------------------------------

    /// A round kick: a short pitch drop, almost no click, gently saturated.
    fn kick(&mut self, at: f32, gain: f32) {
        let mut phase = 0.0_f32;
        self.add(at, 0.5, 0.0, |_, t| {
            phase += TAU * (46.0 + 120.0 * (-t * 26.0).exp()) / SRF;
            let body = (phase.sin() * 1.4).tanh() * (-t * 5.5).exp();
            body * (t / 0.002).min(1.0) * gain * 0.8
        });
    }

    /// A soft snare: band-limited noise and a little body, left long for the reverb.
    fn snare(&mut self, at: f32, gain: f32) {
        let (mut low, mut high) = (0.0_f32, 0.0_f32);
        self.add(at, 0.45, 0.05, |m, t| {
            let n = m.noise();
            low += coef(5200.0) * (n - low);
            high += coef(700.0) * (low - high);
            let band = low - high;
            let body = (TAU * 190.0 * t).sin() * (-t * 28.0).exp() * 0.45;
            (band * (-t * 13.0).exp() + body) * (t / 0.003).min(1.0) * gain * 0.42
        });
    }

    fn hat(&mut self, at: f32, gain: f32, decay: f32, pan: f32) {
        let mut low = 0.0_f32;
        self.add(at, 0.25, pan, |m, t| {
            let n = m.noise();
            low += coef(7000.0) * (n - low);
            (n - low) * (-t * decay).exp() * (t / 0.002).min(1.0) * gain * 0.1
        });
    }

    // --- Music ---------------------------------------------------------------------------

    /// The pad, over the whole video: three detuned saws a voice, gliding to each new chord,
    /// through a filter and level that follow the arrangement.
    fn pad(&mut self) {
        let cut = [
            (0.0, 220.0), (TITLE_NAME_AT, 1300.0), (CLUSTER_AT, 1700.0), (GIT_AT, 2100.0),
            (SWARM_AT + PULL_AT, 2100.0), (SWARM_AT + PULL_AT + 0.7, 520.0), (SWARM_AT + SWARM_DROP_AT, 3400.0),
            (SWARM_AT + DIVE_AT, 2500.0), (SWARM_AT + DIVE_AT + 0.6, 600.0), (SWARM_AT + BURST_AT - 0.05, 3800.0),
            (SWARM_AT + BURST_AT + BAR, 2600.0), (END_AT, 2500.0), (TOTAL_SECONDS, 450.0),
        ];
        let level = [
            (0.0, 0.0), (1.6, 0.85), (CLUSTER_AT, 0.55), (SWARM_AT + PULL_AT, 0.55),
            (SWARM_AT + SWARM_DROP_AT - 0.2, 0.9), (SWARM_AT + SWARM_DROP_AT + 0.5, 0.6),
            (SWARM_AT + DIVE_AT, 0.6), (SWARM_AT + BURST_AT - 0.2, 0.95), (SWARM_AT + BURST_AT + 0.5, 0.6),
            (END_AT, 0.6), (END_AT + 1.0, 0.95), (TOTAL_SECONDS, 0.7),
        ];
        let spread = [(0.993_f32, -0.8_f32), (1.0, 0.0), (1.007, 0.8)];
        let mut freq = chord_at(0.0).notes;
        let mut phase = [[0.0_f32; 3]; 4];
        for (v, row) in phase.iter_mut().enumerate() {
            for (k, p) in row.iter_mut().enumerate() {
                *p = ((v * 3 + k) as f32 * 0.37).fract();
            }
        }
        let (mut l1, mut l2, mut r1, mut r2) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let glide = 1.0 - (-1.0 / (0.12 * SRF)).exp();
        self.add2(0.0, TOTAL_SECONDS, |_, t| {
            let target = chord_at(t).notes;
            let (mut l, mut r) = (0.0, 0.0);
            for v in 0..4 {
                freq[v] += (target[v] - freq[v]) * glide;
                for (k, (detune, pan)) in spread.iter().enumerate() {
                    let p = &mut phase[v][k];
                    *p = (*p + freq[v] * detune / SRF).fract();
                    let s = *p * 2.0 - 1.0;
                    l += s * (1.0 - pan) * 0.5;
                    r += s * (1.0 + pan) * 0.5;
                }
            }
            let c = coef(curve(t, &cut));
            l1 += c * (l - l1);
            l2 += c * (l1 - l2);
            r1 += c * (r - r1);
            r2 += c * (r1 - r2);
            let g = curve(t, &level) * 0.075;
            (l2 * g, r2 * g)
        });
    }

    /// A sub that follows the root where the bass isn't playing: under the title, the swarm's
    /// pull back and dive, and the end card.
    fn sub(&mut self) {
        let level = [
            (0.0, 0.0), (TITLE_NAME_AT, 0.55), (CLUSTER_AT - 0.4, 0.45), (CLUSTER_AT, 0.0),
            (SWARM_AT + PULL_AT, 0.0), (SWARM_AT + PULL_AT + 0.3, 0.5), (SWARM_AT + SWARM_DROP_AT - 0.05, 0.6),
            (SWARM_AT + SWARM_DROP_AT, 0.0), (SWARM_AT + DIVE_AT - 0.05, 0.0), (SWARM_AT + DIVE_AT + 0.3, 0.5),
            (SWARM_AT + BURST_AT - 0.05, 0.65), (SWARM_AT + BURST_AT, 0.0), (END_AT - 0.05, 0.0), (END_AT, 0.6), (TOTAL_SECONDS, 0.0),
        ];
        let (mut f, mut phase) = (chord_at(0.0).root, 0.0_f32);
        let glide = 1.0 - (-1.0 / (0.08 * SRF)).exp();
        self.add(0.0, TOTAL_SECONDS, 0.0, |_, t| {
            f += (chord_at(t).root - f) * glide;
            phase = (phase + f / SRF).fract();
            let s = (TAU * phase).sin() + 0.2 * (TAU * phase * 2.0).sin();
            (s * 1.3).tanh() * curve(t, &level) * 0.5
        });
    }

    /// A rolling bass eighth: saw and sine, legato, with a soft filter blip on each note.
    fn bass(&mut self, at: f32, seconds: f32, f: f32, gain: f32) {
        let (mut p, mut low1, mut low2) = (0.0_f32, 0.0_f32, 0.0_f32);
        self.add(at, seconds, 0.0, |_, t| {
            p = (p + f / SRF).fract();
            let saw = p * 2.0 - 1.0;
            let c = coef(160.0 + 900.0 * (-t * 14.0).exp());
            low1 += c * (saw - low1);
            low2 += c * (low1 - low2);
            let sine = (TAU * p).sin();
            let env = (t / 0.006).min(1.0) * ((seconds - t) / 0.02).clamp(0.0, 1.0);
            ((low2 * 1.4 + sine) * 1.2).tanh() * env * gain * 0.36
        });
    }

    /// An arpeggio pluck.
    fn pluck(&mut self, at: f32, f: f32, gain: f32, bright: f32, pan: f32) {
        let (mut p, mut q, mut low) = (0.0_f32, 0.25_f32, 0.0_f32);
        self.add(at, 0.5, pan, |_, t| {
            p = (p + f / SRF).fract();
            q = (q + f * 1.006 / SRF).fract();
            let s = (p * 2.0 - 1.0) + (q * 2.0 - 1.0);
            low += coef(400.0 + bright * (-t * 16.0).exp()) * (s - low);
            low * (t / 0.004).min(1.0) * (-t * 7.0).exp() * gain * 0.16
        });
    }

    /// The lead: one continuous voice that glides between notes, with a slow vibrato.
    fn lead(&mut self, from: f32, to: f32) {
        let mut notes: Vec<(f32, f32, f32)> = Vec::new();
        let mut bar = (from / BAR).round() as usize;
        while (bar as f32) * BAR < to - 0.01 {
            for (f, b, len) in melody(chord(bar)) {
                notes.push((f * 1.0, bar as f32 * BAR + b * BEAT, len * BEAT));
            }
            bar += 1;
        }
        let (mut f, mut p1, mut p2, mut low) = (notes[0].0, 0.0_f32, 0.5_f32, 0.0_f32);
        let glide = 1.0 - (-1.0 / (0.045 * SRF)).exp();
        let mut gate = 0.0_f32;
        self.add(from, to - from + 0.4, 0.0, |_, t| {
            let at = from + t;
            let note = notes.iter().rev().find(|n| n.1 <= at).copied().unwrap_or(notes[0]);
            let since = at - note.1;
            let held = at < to && since < note.2 - 0.03;
            gate += ((if held { 1.0 } else { 0.0 }) - gate) * (1.0 - (-1.0 / (0.03 * SRF)).exp());
            f += (note.0 - f) * glide;
            let vib = 1.0 + 0.004 * (TAU * 5.2 * since).sin() * ((since - 0.25) / 0.3).clamp(0.0, 1.0);
            p1 = (p1 + f * vib / SRF).fract();
            p2 = (p2 + f * vib * 1.004 / SRF).fract();
            let s = (p1 * 2.0 - 1.0) * 0.7 + if p2 < 0.5 { 0.3 } else { -0.3 };
            low += coef(1300.0 + 1400.0 * (-since * 5.0).exp()) * (s - low);
            low * gate * 0.13
        });
    }

    // --- Interface and transitions -----------------------------------------------------

    /// A soft tone: a sine with a quiet octave, ringing out into the reverb.
    fn blip(&mut self, at: f32, f: f32, gain: f32, pan: f32) {
        self.add(at, 0.9, pan, |_, t| {
            let s = (TAU * f * t).sin() + 0.25 * (TAU * f * 2.0 * t).sin() + 0.08 * (TAU * f * 3.0 * t).sin();
            s * (t / 0.004).min(1.0) * (-t * 7.0).exp() * gain * 0.16
        });
    }

    /// A key press: a muted click.
    fn key(&mut self, at: f32, gain: f32) {
        let f = 2200.0 + 600.0 * self.noise().abs();
        let level = 0.7 + 0.3 * self.noise().abs();
        let mut low = 0.0_f32;
        self.add(at, 0.04, 0.0, |m, t| {
            low += coef(4000.0) * (m.noise() - low);
            (low * 0.6 + (TAU * f * t).sin() * 0.25) * (-t * 260.0).exp() * level * gain * 0.22
        });
    }

    /// Air moving past: band-passed noise that swells and fades, panning `from` to `to`.
    fn swoosh(&mut self, at: f32, seconds: f32, gain: f32, from: f32, to: f32) {
        let (mut low, mut high) = (0.0_f32, 0.0_f32);
        self.add2(at, seconds, |m, t| {
            let p = t / seconds;
            let n = m.noise();
            let centre = 500.0 + 3500.0 * (p * PI).sin();
            low += coef(centre * 1.6) * (n - low);
            high += coef(centre * 0.6) * (low - high);
            let s = (low - high) * (p * PI).sin().powi(2) * gain * 0.5;
            let pan = from + (to - from) * p;
            (s * ((1.0 - pan) * 0.5).sqrt(), s * ((1.0 + pan) * 0.5).sqrt())
        });
    }

    /// A breath into a boundary: noise that opens and swells, ending exactly at `end`.
    fn swell(&mut self, end: f32, seconds: f32, gain: f32) {
        let mut low = 0.0_f32;
        self.add2(end - seconds, seconds, |m, t| {
            let p = t / seconds;
            let (a, b) = (m.noise(), m.noise());
            low += coef(300.0 + 7000.0 * p * p) * ((a + b) * 0.5 - low);
            let env = p.powf(2.2) * gain * 0.35;
            (low * env + a * env * 0.04, low * env + b * env * 0.04)
        });
    }

    /// The downbeat of a drop: a deep, round sub falling away and a long breath of air.
    fn boom(&mut self, at: f32, gain: f32) {
        let (mut phase, mut low) = (0.0_f32, 0.0_f32);
        self.add2(at, 3.0, |m, t| {
            phase += TAU * (34.0 + 40.0 * (-t * 6.0).exp()) / SRF;
            let sub = (phase.sin() * 1.3).tanh() * (-t * 1.6).exp() * (t / 0.004).min(1.0);
            low += coef(2500.0 * (-t * 1.2).exp() + 300.0) * (m.noise() - low);
            let air = low * (-t * 1.4).exp() * 0.35;
            ((sub + air) * gain * 0.6, (sub + air * 0.9) * gain * 0.6)
        });
    }
}

/// A stereo hall: Freeverb's eight combs and four allpasses a side.
fn reverb(input: &Mix, size: f32, damp: f32) -> (Vec<f32>, Vec<f32>) {
    const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
    const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
    let scale = SRF / 44_100.0;
    let run = |x: &[f32], spread: usize| -> Vec<f32> {
        let mut combs: Vec<(Vec<f32>, usize, f32)> = COMBS.iter().map(|n| (vec![0.0; ((n + spread) as f32 * scale) as usize], 0, 0.0)).collect();
        let mut alls: Vec<(Vec<f32>, usize)> = ALLPASSES.iter().map(|n| (vec![0.0; ((n + spread) as f32 * scale) as usize], 0)).collect();
        let mut out = vec![0.0; x.len()];
        for (i, s) in x.iter().enumerate() {
            let input = s * 0.015;
            let mut acc = 0.0;
            for (buf, at, store) in combs.iter_mut() {
                let y = buf[*at];
                *store = y * (1.0 - damp) + *store * damp;
                buf[*at] = input + *store * size;
                *at = (*at + 1) % buf.len();
                acc += y;
            }
            for (buf, at) in alls.iter_mut() {
                let b = buf[*at];
                let y = -acc + b;
                buf[*at] = acc + b * 0.5;
                *at = (*at + 1) % buf.len();
                acc = y;
            }
            out[i] = acc;
        }
        out
    };
    let mono: Vec<f32> = input.left.iter().zip(&input.right).map(|(l, r)| (l + r) * 0.5).collect();
    (run(&input.left.iter().zip(&mono).map(|(l, m)| l * 0.7 + m * 0.3).collect::<Vec<_>>(), 0), run(&input.right.iter().zip(&mono).map(|(r, m)| r * 0.7 + m * 0.3).collect::<Vec<_>>(), 23))
}

/// A ping-pong delay a dotted eighth long, darkening as it repeats.
fn ping_pong(bus: &mut Mix, feedback: f32, wet: f32) {
    let d = (BEAT * 0.75 * SRF) as usize;
    let (mut lo_l, mut lo_r) = (0.0_f32, 0.0_f32);
    let n = bus.left.len();
    let mut dl = vec![0.0_f32; n];
    let mut dr = vec![0.0_f32; n];
    for i in 0..n {
        let (from_l, from_r) = if i >= d { (dl[i - d], dr[i - d]) } else { (0.0, 0.0) };
        lo_l += coef(3000.0) * (from_r - lo_l);
        lo_r += coef(3000.0) * (from_l - lo_r);
        let mono = (bus.left[i] + bus.right[i]) * 0.5;
        dl[i] = mono + lo_l * feedback;
        dr[i] = lo_r * feedback;
    }
    for i in 0..n {
        bus.left[i] += dl[i] * wet;
        bus.right[i] += dr[i] * wet;
    }
}

/// The kick's pump on the music: a gentle dip that recovers over most of a beat.
fn pump(kicks: &[f32], t: f32, depth: f32) -> f32 {
    let since = kicks.iter().rev().find(|k| **k <= t).map(|k| t - k).unwrap_or(10.0);
    let p = (since / (BEAT * 0.8)).clamp(0.0, 1.0);
    1.0 - depth * (1.0 - p * p * (3.0 - 2.0 * p))
}

fn score(pad: &mut Mix, bass: &mut Mix, keys: &mut Mix, drums: &mut Mix, snares: &mut Mix, kicks: &mut Vec<f32>) {
    pad.pad();
    bass.sub();

    let s16 = BEAT / 4.0;
    let bars = (TOTAL_SECONDS / BAR).round() as usize;
    let arp_level = [
        (TITLE_LINE_AT, 0.0), (CLUSTER_AT, 0.4), (GIT_AT, 0.55), (SWARM_AT + PULL_AT, 0.55),
        (SWARM_AT + PULL_AT + 0.5, 0.2), (SWARM_AT + SWARM_DROP_AT - 0.1, 0.45), (SWARM_AT + SWARM_DROP_AT, 0.6),
        (SWARM_AT + DIVE_AT - 0.1, 0.6), (SWARM_AT + DIVE_AT + 0.5, 0.25), (SWARM_AT + BURST_AT - 0.1, 0.5), (SWARM_AT + BURST_AT, 0.65),
        (ANYWHERE_AT, 0.5), (END_AT, 0.35), (END_AT + BAR, 0.0),
    ];
    let arp_bright = [(TITLE_LINE_AT, 600.0), (GIT_AT, 2400.0), (SWARM_AT + PULL_AT, 2400.0), (SWARM_AT + PULL_AT + 0.6, 500.0), (SWARM_AT + SWARM_DROP_AT, 4200.0), (SWARM_AT + DIVE_AT, 4200.0), (SWARM_AT + DIVE_AT + 0.6, 500.0), (SWARM_AT + BURST_AT, 5000.0), (END_AT, 2000.0)];
    const ARP: [usize; 16] = [0, 1, 2, 3, 2, 1, 2, 3, 0, 2, 1, 3, 2, 3, 1, 2];

    for bar in 0..bars {
        let start = bar as f32 * BAR;
        let c = chord(bar);
        for (i, idx) in ARP.iter().enumerate() {
            let at = start + i as f32 * s16;
            let g = curve(at, &arp_level);
            if g > 0.01 {
                let oct = if i % 8 == 3 { 4.0 } else { 2.0 };
                keys.pluck(at, c.notes[*idx] * oct, g, curve(at, &arp_bright), if i % 2 == 0 { -0.25 } else { 0.25 });
                // An octave up and wide after the burst, as the machines pour out.
                if at >= SWARM_AT + BURST_AT && at < ANYWHERE_AT + BAR * 2.0 && i % 2 == 1 {
                    keys.pluck(at, c.notes[3 - *idx] * 8.0, g * 0.4, 3000.0, if i % 4 == 1 { -0.7 } else { 0.7 });
                }
            }
        }
        if !groove(start) {
            continue;
        }
        const ROLL: [f32; 8] = [1.0, 1.0, 2.0, 1.0, 1.0, 1.0, 2.0, 1.0];
        for (i, mult) in ROLL.iter().enumerate() {
            bass.bass(start + i as f32 * BEAT / 2.0, BEAT / 2.0 - 0.01, c.root * mult, 1.0);
        }
        for beat in 0..4 {
            let at = start + beat as f32 * BEAT;
            kicks.push(at);
            drums.kick(at, 1.0);
            if beat % 2 == 1 && start >= CLUSTER_AT + BAR {
                snares.snare(at, 1.0);
            }
            drums.hat(at + BEAT / 2.0, 0.8, 30.0, 0.3);
            if start >= GIT_AT {
                for k in [1, 3] {
                    drums.hat(at + k as f32 * s16, 0.35, 70.0, -0.35);
                }
            }
        }
    }

    // A roll in the last bar of the pull back, soft and wet, building into the drop.
    let roll_from = SWARM_AT + SWARM_DROP_AT - BAR;
    let mut at = roll_from;
    while at < SWARM_AT + SWARM_DROP_AT - 0.01 {
        let p = (at - roll_from) / BAR;
        snares.snare(at, 0.15 + 0.55 * p * p);
        at += if p < 0.5 { BEAT / 2.0 } else { s16 };
    }

    // The dive: a bar with only the sub, the pad and the arp, then a soft kick on every beat
    // and a roll that doubles twice into the burst.
    let build = SWARM_AT + BURST_AT - BAR;
    for beat in 0..4 {
        let at = build + beat as f32 * BEAT;
        kicks.push(at);
        drums.kick(at, 0.55 + 0.1 * beat as f32);
    }
    let mut at = build;
    while at < SWARM_AT + BURST_AT - 0.01 {
        let p = (at - build) / BAR;
        snares.snare(at, 0.12 + 0.7 * p * p);
        at += if p < 0.5 { BEAT / 2.0 } else if p < 0.75 { s16 } else { s16 / 2.0 };
    }

    keys.lead(SWARM_AT + SWARM_DROP_AT, SWARM_AT + DIVE_AT);
    keys.lead(SWARM_AT + BURST_AT, END_AT);
}

fn effects(ui: &mut Mix, fx: &mut Mix) {
    // A breath into each boundary, and a boom on the drops and the end card.
    for at in [CLUSTER_AT, GIT_AT, SWARM_AT, ANYWHERE_AT, END_AT] {
        fx.swell(at, BEAT * 1.5, 0.5);
    }
    fx.swell(SWARM_AT + SWARM_DROP_AT, BAR, 1.0);
    fx.swell(TITLE_AT + TITLE_NAME_AT, BAR * 0.75, 0.6);
    for at in DROPS.into_iter().chain([END_AT]) {
        fx.boom(at, 1.0);
    }

    // Cluster: a rising tone as each node joins, then a shimmer as agents start.
    for (i, at) in NODE_AT.iter().enumerate() {
        ui.blip(CLUSTER_AT + at, PENTA[i], 1.0, -0.5 + 0.25 * i as f32);
    }
    for i in (0..AGENT_SLOTS * NODES).step_by(3) {
        let f = PENTA[(i * 7) % PENTA.len()] * 2.0;
        ui.blip(CLUSTER_AT + AGENTS_AT + i as f32 * AGENT_EVERY, f, 0.18, -0.6 + 1.2 * ((i * 37) % 11) as f32 / 10.0);
    }

    // Git: the diff landing, `cluster apply` typed, and each node applying it.
    for i in 0..DIFF_LINES {
        ui.key(GIT_AT + DIFF_AT + i as f32 * DIFF_LINE_EVERY, 0.6);
    }
    let n = APPLY_CMD.chars().count();
    for i in 0..n {
        ui.key(GIT_AT + APPLY_TYPE_AT + i as f32 / TYPE_CPS, 1.0);
    }
    ui.key(GIT_AT + PLAN_AT - 0.25, 1.3);
    ui.blip(GIT_AT + PLAN_AT, PENTA[0], 0.5, 0.0);
    for (i, at) in APPLIED_AT.iter().enumerate() {
        ui.blip(GIT_AT + at, PENTA[i * 2], 0.9, -0.4 + 0.4 * i as f32);
    }

    // Swarm: the prompt sent, its sub-agents starting, the camera pulling back, the callout.
    ui.blip(SWARM_AT + PROMPT_AT, PENTA[3], 0.7, 0.0);
    for (i, at) in SUB_AT.iter().enumerate() {
        ui.blip(SWARM_AT + at, PENTA[1 + i], 0.8, -0.45 + 0.3 * i as f32);
    }
    fx.swoosh(SWARM_AT + PULL_AT, SWARM_DROP_AT - PULL_AT, 0.7, 0.4, -0.4);
    ui.blip(SWARM_AT + CALLOUT_AT, PENTA[5], 0.7, 0.3);

    // The dive into one agent, a rising tone for each machine it starts, the rush up into the
    // burst, and a shower of tones as every agent's machines pour out.
    fx.swoosh(SWARM_AT + DIVE_AT - 0.2, 1.7, 0.8, -0.2, 0.5);
    for (i, at) in SPAWN_AT.iter().enumerate() {
        ui.blip(SWARM_AT + at, PENTA[i], 0.9, -0.5 + 0.2 * i as f32);
        ui.blip(SWARM_AT + at + 0.06, PENTA[i] * 2.0, 0.35, 0.5 - 0.2 * i as f32);
    }
    fx.swell(SWARM_AT + BURST_AT, BAR, 1.1);
    fx.swoosh(SWARM_AT + BURST_AT, 2.4, 0.7, 0.0, 0.0);
    for i in 0..160 {
        let p = i as f32 / 160.0;
        let at = SWARM_AT + BURST_AT + 0.1 + p.powf(1.4) * 3.2;
        let f = PENTA[(i * 7) % PENTA.len()] * if i % 3 == 0 { 4.0 } else { 2.0 };
        ui.blip(at, f, 0.16 * (1.0 - p * 0.6), -0.8 + 1.6 * ((i * 37) % 13) as f32 / 12.0);
    }

    // Anywhere: each device drifts in, a notification, and the approval.
    for (i, at) in DEVICE_AT.iter().enumerate() {
        let pan = [-0.6, 0.6, 0.0][i];
        fx.swoosh(ANYWHERE_AT + at - 0.3, 1.1, 0.45, pan * 1.4, pan);
    }
    ui.blip(ANYWHERE_AT + NOTIFY_AT, PENTA[3], 0.9, 0.35);
    ui.blip(ANYWHERE_AT + NOTIFY_AT + 0.14, PENTA[5], 0.8, 0.35);
    ui.key(ANYWHERE_AT + APPROVE_AT, 1.4);
    ui.blip(ANYWHERE_AT + APPROVE_AT + 0.05, PENTA[0], 0.8, 0.0);
    ui.blip(ANYWHERE_AT + APPROVE_AT + 0.17, PENTA[3], 0.8, 0.0);
}

/// The whole soundtrack as a 16-bit stereo WAV file.
pub fn wav() -> Vec<u8> {
    let (mut pad, mut bass, mut keys, mut drums, mut snares, mut ui, mut fx) = (Mix::new(), Mix::new(), Mix::new(), Mix::new(), Mix::new(), Mix::new(), Mix::new());
    let mut kicks = Vec::new();
    score(&mut pad, &mut bass, &mut keys, &mut drums, &mut snares, &mut kicks);
    effects(&mut ui, &mut fx);
    kicks.sort_by(|a, b| a.total_cmp(b));
    ping_pong(&mut keys, 0.42, 0.45);

    // One hall for everything melodic, the snare, the interface and the transitions.
    let n = pad.left.len();
    let mut send = Mix::new();
    for i in 0..n {
        send.left[i] = pad.left[i] * 0.5 + keys.left[i] * 0.6 + snares.left[i] * 0.7 + ui.left[i] * 0.9 + fx.left[i] * 0.5;
        send.right[i] = pad.right[i] * 0.5 + keys.right[i] * 0.6 + snares.right[i] * 0.7 + ui.right[i] * 0.9 + fx.right[i] * 0.5;
    }
    let (wet_l, wet_r) = reverb(&send, 0.88, 0.35);

    let mut left = vec![0.0_f32; n];
    let mut right = vec![0.0_f32; n];
    for i in 0..n {
        let t = i as f32 / SRF;
        let g = pump(&kicks, t, 0.45);
        let wet = 0.9 * pump(&kicks, t, 0.25);
        left[i] = (pad.left[i] + keys.left[i]) * g + bass.left[i] * pump(&kicks, t, 0.6) + drums.left[i] + snares.left[i] + ui.left[i] + fx.left[i] + wet_l[i] * wet;
        right[i] = (pad.right[i] + keys.right[i]) * g + bass.right[i] * pump(&kicks, t, 0.6) + drums.right[i] + snares.right[i] + ui.right[i] + fx.right[i] + wet_r[i] * wet;
    }

    // Glue: a slow compressor on the sum, then a gentle soft clip to a -1 dB ceiling.
    let (attack, release) = (1.0 - (-1.0 / (0.01 * SRF)).exp(), 1.0 - (-1.0 / (0.25 * SRF)).exp());
    let mut env = 0.0_f32;
    let rms = (left.iter().chain(&right).map(|s| s * s).sum::<f32>() / (2 * n) as f32).sqrt().max(1e-6);
    let threshold = rms * 2.0;
    for i in 0..n {
        let level = left[i].abs().max(right[i].abs());
        env += (level - env) * if level > env { attack } else { release };
        let over = (env / threshold).max(1.0);
        let gain = over.powf(1.0 / 2.0 - 1.0);
        left[i] *= gain;
        right[i] *= gain;
    }
    let peak = left.iter().chain(&right).fold(0.0_f32, |p, s| p.max(s.abs())).max(1e-6);
    let drive = 1.1 / peak;
    let fade_in = (0.05 * SRF) as usize;
    let fade_out = (END_FADE * SRF) as usize;
    let ceiling = 10f32.powf(-1.0 / 20.0);
    let mut data = Vec::with_capacity(n * 4);
    for i in 0..n {
        let edge = ((n - i) as f32 / fade_out as f32).min(1.0).powi(2) * (i as f32 / fade_in as f32).min(1.0);
        for s in [left[i], right[i]] {
            let limited = (s * drive).tanh() / 1.1_f32.tanh() * ceiling * edge;
            data.extend_from_slice(&((limited * i16::MAX as f32) as i16).to_le_bytes());
        }
    }

    let mut out = Vec::with_capacity(data.len() + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&(SR as u32).to_le_bytes());
    out.extend_from_slice(&(SR as u32 * 4).to_le_bytes());
    out.extend_from_slice(&4_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    out
}
