//! The soundtrack, synthesized from oscillators and seeded noise: no samples, loops or
//! third-party audio, so there is nothing to license, and the same source always gives the
//! same file. `build.rs` runs this and writes `media/soundtrack.wav`.
//!
//! 96 BPM in D major, one chord a bar: Dmaj9, Bm9, Gmaj7, A6. A warm pad and a sub carry the
//! open; from the thread on a soft kick, a shaker and a plucked arpeggio with a ping-pong
//! delay join, and they drop out for the end card's last chord. Interface sounds sit on top
//! at the times in `src/timing.rs`: change a time there and its sound follows on the next
//! build.
use crate::timing::*;
use std::f32::consts::{PI, TAU};

const SR: usize = 48_000;

// Levels.
const MUSIC: f32 = 0.5;
const SFX: f32 = 0.85;

/// One chord a bar: the pad's voicing and the bass root.
const CHORDS: [([f32; 5], f32); 4] = [
    ([146.83, 185.00, 220.00, 277.18, 329.63], 73.42), // Dmaj9
    ([123.47, 146.83, 185.00, 220.00, 277.18], 61.74), // Bm9
    ([98.00, 123.47, 146.83, 185.00, 220.00], 49.00),  // Gmaj7
    ([110.00, 138.59, 164.81, 185.00, 246.94], 55.00), // A6
];
/// Which chord tones (indexes into the voicing, an octave or two up) the arpeggio plays.
const ARP: [(usize, f32); 8] = [(0, 2.0), (2, 2.0), (3, 2.0), (4, 2.0), (1, 4.0), (4, 2.0), (3, 2.0), (2, 2.0)];

struct Mix {
    left: Vec<f32>,
    right: Vec<f32>,
    seed: u32,
}

impl Mix {
    fn new(seconds: f32) -> Self {
        let n = (seconds * SR as f32) as usize;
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
        let first = (start.max(0.0) * SR as f32) as usize;
        let count = (seconds * SR as f32) as usize;
        let (l, r) = (((1.0 - pan) * 0.5).sqrt(), ((1.0 + pan) * 0.5).sqrt());
        for i in 0..count {
            let Some(at) = first.checked_add(i).filter(|at| *at < self.left.len()) else { break };
            let s = sample(self, i as f32 / SR as f32);
            self.left[at] += s * l;
            self.right[at] += s * r;
        }
    }

    /// Mixes `other` in after a ping-pong delay of `gap` seconds.
    fn add_with_delay(&mut self, other: &Mix, gap: f32, feedback: f32, wet: f32) {
        let d = (gap * SR as f32) as usize;
        let n = self.left.len();
        let (mut dl, mut dr) = (vec![0.0_f32; n], vec![0.0_f32; n]);
        for i in 0..n {
            let (fl, fr) = if i >= d { (dr[i - d], dl[i - d]) } else { (0.0, 0.0) };
            dl[i] = other.left[i] + fl * feedback;
            dr[i] = other.right[i] + fr * feedback;
            self.left[i] += other.left[i] + if i >= d { dl[i - d] * wet } else { 0.0 };
            self.right[i] += other.right[i] + if i >= d { dr[i - d] * wet } else { 0.0 };
        }
    }

    // --- Music -------------------------------------------------------------------------

    /// A soft pad note: a few harmonics with a slow swell and a gentle shimmer.
    fn pad(&mut self, start: f32, seconds: f32, f: f32, gain: f32, pan: f32) {
        let attack = 0.6;
        let release = 0.9;
        self.add(start, seconds + release, pan, |_, t| {
            let env = (t / attack).min(1.0) * if t > seconds { (1.0 - (t - seconds) / release).max(0.0) } else { 1.0 };
            let wob = 1.0 + 0.002 * (TAU * 0.4 * t).sin();
            let s = (TAU * f * wob * t).sin() + 0.35 * (TAU * f * 2.003 * t).sin() + 0.12 * (TAU * f * 3.0 * t).sin();
            s * env * env * gain * 0.06
        });
    }

    /// A round sub note under each bar.
    fn sub(&mut self, start: f32, seconds: f32, f: f32, gain: f32) {
        self.add(start, seconds, 0.0, |_, t| {
            let env = (t / 0.03).min(1.0) * (-t * 0.9).exp() * ((seconds - t) / 0.2).clamp(0.0, 1.0);
            ((TAU * f * t).sin() * 1.4).tanh() * env * gain * 0.32
        });
    }

    /// A plucked, slightly hollow note for the arpeggio.
    fn pluck(&mut self, start: f32, f: f32, gain: f32, pan: f32) {
        self.add(start, 0.6, pan, |_, t| {
            let env = (t / 0.003).min(1.0) * (-t * 7.5).exp();
            let bright = (-t * 18.0).exp();
            ((TAU * f * t).sin() + 0.3 * bright * (TAU * f * 2.0 * t).sin() + 0.15 * bright * (TAU * f * 3.0 * t).sin()) * env * gain * 0.07
        });
    }

    fn kick(&mut self, start: f32, gain: f32) {
        let mut phase = 0.0_f32;
        self.add(start, 0.4, 0.0, |_, t| {
            let f = 46.0 + 90.0 * (-t * 38.0).exp();
            phase += TAU * f / SR as f32;
            (phase.sin() * 1.3).tanh() * (-t * 9.0).exp() * gain * 0.5
        });
    }

    /// A soft shaker: high noise with a quick swell.
    fn shaker(&mut self, start: f32, gain: f32, pan: f32) {
        let mut last = 0.0_f32;
        self.add(start, 0.09, pan, |m, t| {
            let n = m.noise();
            let high = n - last;
            last = n;
            let env = (t / 0.012).min(1.0) * (-t * 55.0).exp();
            high * env * gain * 0.05
        });
    }

    // --- Interface sounds --------------------------------------------------------------

    /// Filtered noise that swells into `at + seconds`: a transition.
    fn swell(&mut self, at: f32, seconds: f32, gain: f32) {
        let mut low = 0.0_f32;
        self.add(at, seconds + 0.15, 0.0, |m, t| {
            let p = (t / seconds).min(1.0);
            let env = p * p * if t > seconds { (1.0 - (t - seconds) / 0.15).max(0.0) } else { 1.0 };
            low += (0.01 + 0.12 * p) * (m.noise() - low);
            low * env * gain * SFX * 0.9
        });
    }

    /// A low, soft hit.
    fn thump(&mut self, at: f32, gain: f32) {
        let mut phase = 0.0_f32;
        self.add(at, 0.9, 0.0, |m, t| {
            let f = 40.0 + 70.0 * (-t * 14.0).exp();
            phase += TAU * f / SR as f32;
            let air = m.noise() * (-t * 30.0).exp() * 0.08;
            ((phase.sin() * 1.6).tanh() * (-t * 4.5).exp() + air) * gain * SFX * 0.55
        });
    }

    /// A mouse click.
    fn click(&mut self, at: f32, gain: f32) {
        self.add(at, 0.05, 0.0, |m, t| {
            let tick = m.noise() * (-t * 900.0).exp() * 0.5;
            let body = (TAU * 1900.0 * t).sin() * (-t * 220.0).exp() * 0.4 + (TAU * 320.0 * t).sin() * (-t * 120.0).exp() * 0.5;
            (tick + body) * gain * SFX * 0.45
        });
    }

    /// A key press, a little different each time.
    fn key(&mut self, at: f32) {
        let f = 1500.0 + 900.0 * self.noise().abs();
        let level = 0.6 + 0.4 * self.noise().abs();
        self.add(at, 0.03, 0.0, |m, t| (m.noise() * 0.5 + (TAU * f * t).sin() * 0.5) * (-t * 420.0).exp() * level * SFX * 0.16);
    }

    /// Something landing: a quick rounded blip, bent up or down.
    fn blip(&mut self, at: f32, pitch: f32, bend: f32, gain: f32, pan: f32) {
        let mut phase = 0.0_f32;
        self.add(at, 0.16, pan, |_, t| {
            let f = pitch * (1.0 + bend * (t / 0.06).min(1.0));
            phase += TAU * f / SR as f32;
            phase.sin() * (t / 0.002).min(1.0) * (-t * 30.0).exp() * gain * SFX * 0.3
        });
    }

    /// Bell-like notes, struck `gap` seconds apart.
    fn chime(&mut self, at: f32, notes: &[f32], gap: f32, gain: f32) {
        for (i, f) in notes.iter().copied().enumerate() {
            let pan = if notes.len() > 1 { -0.3 + 0.6 * i as f32 / (notes.len() - 1) as f32 } else { 0.0 };
            self.add(at + gap * i as f32, 1.4, pan, |_, t| {
                let env = (t / 0.003).min(1.0) * (-t * 4.0).exp();
                ((TAU * f * t).sin() + 0.3 * (TAU * f * 2.76 * t).sin() * (-t * 9.0).exp()) * env * gain * SFX * 0.16
            });
        }
    }

    /// A tone gliding from `f0` to `f1`: something growing or rewinding.
    fn glide(&mut self, at: f32, seconds: f32, f0: f32, f1: f32, gain: f32) {
        let mut phase = 0.0_f32;
        self.add(at, seconds, 0.0, |_, t| {
            let p = t / seconds;
            let f = f0 * (f1 / f0).powf(p);
            phase += TAU * f / SR as f32;
            let env = (p * PI).sin();
            (phase.sin() + 0.2 * (phase * 2.0).sin()) * env * gain * SFX * 0.12
        });
    }

    /// A short low buzz: refused.
    fn buzz(&mut self, at: f32, gain: f32) {
        let mut low = 0.0_f32;
        self.add(at, 0.28, 0.2, |_, t| {
            let saw = (t * 110.0).fract() * 2.0 - 1.0;
            low += 0.2 * (saw - low);
            low * (t / 0.005).min(1.0) * (-t * 12.0).exp() * gain * SFX * 0.4
        });
    }
}

fn music(m: &mut Mix) {
    let bars = (TOTAL_SECONDS / BAR).round() as usize;
    let eighth = BEAT / 2.0;
    let mut arp = Mix::new(TOTAL_SECONDS);

    for bar in 0..bars {
        let start = bar as f32 * BAR;
        let end_card = start >= END_AT;
        // The end card holds one Dmaj9 to the end.
        if end_card && start > END_AT {
            continue;
        }
        let (voicing, root) = if end_card { CHORDS[0] } else { CHORDS[bar % 4] };
        let held = if end_card { END_SECONDS - 1.0 } else { BAR };
        for (i, f) in voicing.iter().enumerate() {
            m.pad(start, held, *f, MUSIC, -0.5 + i as f32 * 0.25);
        }
        m.sub(start, held, root, MUSIC * if start < THREAD_AT { 0.7 } else { 1.0 });

        if start < THREAD_AT || end_card {
            continue;
        }
        for beat in 0..4 {
            let at = start + beat as f32 * BEAT;
            if beat % 2 == 0 {
                m.kick(at, MUSIC);
            }
            m.shaker(at + eighth, MUSIC, 0.35);
            if start >= GITOPS_AT {
                m.shaker(at, MUSIC * 0.45, -0.35);
            }
        }
        for (step, (tone, octave)) in ARP.iter().enumerate() {
            let pan = if step % 2 == 0 { -0.35 } else { 0.35 };
            arp.pluck(start + step as f32 * eighth, voicing[*tone] * octave, MUSIC, pan);
        }
    }
    m.add_with_delay(&arp, BEAT * 0.75, 0.38, 0.45);
}

fn effects(m: &mut Mix) {
    // Transitions: a swell into every scene after the first, and a soft hit on its downbeat.
    for at in SCENE_STARTS.iter().skip(1) {
        m.swell(at - 0.5, 0.5, 0.35);
        m.thump(*at, 0.5);
    }

    // Open: the legs grow, the crossbar fuses, the network's bridges join.
    m.thump(0.0, 0.7);
    m.glide(OPEN_AT + OPEN_LEGS_AT, OPEN_LEGS_FOR, 220.0, 440.0, 0.8);
    m.chime(OPEN_AT + OPEN_BAR_AT, &[1174.66, 1760.0], 0.06, 1.0);
    for i in 0..3 {
        m.blip(OPEN_AT + OPEN_BAR_AT + i as f32 * BEAT / 2.0, 880.0 + 110.0 * i as f32, 0.2, 0.35, -0.4 + 0.4 * i as f32);
    }
    m.blip(OPEN_AT + OPEN_WORD_AT, 330.0, -0.3, 0.6, 0.0);

    // Thread: typing, sending, rows landing, results, the steer, the fix and the rewind.
    let t0 = THREAD_AT;
    for i in 0..ASK_TEXT.chars().count() {
        m.key(t0 + ASK_TYPE_AT + i as f32 / TYPE_CPS);
    }
    m.click(t0 + ASK_SENT_AT - 0.04, 0.8);
    m.blip(t0 + ASK_SENT_AT, 520.0, 0.5, 0.7, 0.0);
    for i in [1, 2, 4, 5, 6] {
        m.blip(t0 + ROW_AT[i], 440.0, 0.3, 0.45, 0.2);
    }
    m.blip(t0 + ROW_DONE_AT[1], 660.0, 0.2, 0.5, 0.3);
    m.blip(t0 + ROW_DONE_AT[2], 300.0, -0.25, 0.7, 0.3);
    for i in 0..STEER_TEXT.chars().count() {
        m.key(t0 + STEER_TYPE_AT + i as f32 / TYPE_CPS);
    }
    m.click(t0 + STEER_SENT_AT - 0.04, 0.8);
    m.blip(t0 + STEER_SENT_AT, 520.0, 0.5, 0.7, 0.0);
    m.chime(t0 + ROW_DONE_AT[5], &[880.0, 1108.73, 1318.51], 0.07, 0.9);
    m.click(t0 + ROLLBACK_AT, 1.0);
    m.glide(t0 + ROLLBACK_AT + 0.05, 0.6, 880.0, 330.0, 1.0);
    m.swell(t0 + ROLLBACK_AT - 0.1, 0.25, 0.25);
    m.blip(t0 + ROLLBACK_AT + 0.45, 587.33, 0.1, 0.6, 0.0);

    // Machines: threads land, hyphae grow and fuse, one goes idle.
    let t0 = MACHINES_AT;
    for i in 0..3 {
        m.blip(t0 + MACHINE_THREAD_AT + i as f32 * MACHINE_THREAD_EVERY, 392.0 + 50.0 * i as f32, 0.2, 0.4, -0.5);
        let start = t0 + HYPHA_AT + i as f32 * HYPHA_EVERY;
        m.glide(start, HYPHA_FOR, 196.0 * (1.0 + 0.12 * i as f32), 392.0 * (1.0 + 0.12 * i as f32), 0.5);
        m.chime(start + HYPHA_FOR, &[[880.0, 987.77, 1174.66][i]], 0.0, 0.8);
    }
    m.glide(t0 + IDLE_AT, 0.6, 440.0, 220.0, 0.6);

    // Git-ops: lines land, the change, the command, and each node applying.
    let t0 = GITOPS_AT;
    for i in 0..11 {
        m.key(t0 + CONFIG_AT + i as f32 * CONFIG_LINE_EVERY);
    }
    m.key(t0 + CONFIG_FLIP_AT - 0.08);
    m.blip(t0 + CONFIG_FLIP_AT, 660.0, 0.3, 0.7, 0.0);
    let n = APPLY_CMD.chars().count();
    for i in 0..n {
        m.key(t0 + APPLY_TYPE_AT + i as f32 / APPLY_CPS);
    }
    m.click(t0 + APPLY_TYPE_AT + n as f32 / APPLY_CPS + 0.12, 0.8);
    for (i, at) in APPLIED_AT.iter().enumerate() {
        m.chime(t0 + at, &[[880.0, 1108.73, 1318.51][i]], 0.0, 0.85);
    }

    // Security: each layer drops onto the stack, a step higher.
    for i in 0..LAYERS {
        m.blip(SECURITY_AT + LAYER_AT + i as f32 * LAYER_EVERY, 196.0 * 1.122_f32.powi(i as i32), -0.35, 0.9, -0.3 + 0.12 * i as f32);
    }

    // Keys: two grants cross, a provider key is refused.
    for at in TOKEN_AT {
        m.swell(KEYS_AT + at, TOKEN_FOR, 0.18);
        m.blip(KEYS_AT + at + TOKEN_FOR, 784.0, 0.15, 0.6, 0.4);
    }
    m.blip(KEYS_AT + BLOCKED_AT, 330.0, 0.1, 0.4, -0.2);
    m.buzz(KEYS_AT + BLOCKED_AT + 0.45, 0.9);

    // Scale: each step out.
    for (i, at) in SCALE_STEPS_AT.iter().enumerate() {
        let notes: &[f32] = match i {
            0 => &[587.33],
            1 => &[587.33, 739.99, 880.0],
            2 => &[587.33, 659.26, 739.99, 880.0, 987.77],
            _ => &[440.0, 587.33],
        };
        m.chime(SCALE_AT + at, notes, 0.05, 0.7);
    }

    // Apps: chips land up a pentatonic scale.
    const PENTA: [f32; 6] = [587.33, 659.26, 739.99, 880.0, 987.77, 1174.66];
    for i in 0..APP_CHIPS {
        m.blip(APPS_AT + APP_CHIPS_AT + i as f32 * APP_CHIP_EVERY, PENTA[i % 6] * if i >= 6 { 2.0 } else { 1.0 } / 2.0, 0.08, 0.5, -0.5 + i as f32 / APP_CHIPS as f32);
    }

    // End: the mark again, then the name.
    m.glide(END_AT + 0.2, 0.8, 220.0, 440.0, 0.6);
    m.chime(END_AT + 0.75, &[587.33, 880.0, 1174.66, 1479.98], 0.08, 1.0);
}

/// The whole soundtrack as a 16-bit stereo WAV file.
pub fn wav() -> Vec<u8> {
    let mut m = Mix::new(TOTAL_SECONDS);
    music(&mut m);
    effects(&mut m);

    // Fade in and out, and soft-limit the mix.
    let n = m.left.len();
    let fade_in = (0.3 * SR as f32) as usize;
    let fade_out = (1.2 * SR as f32) as usize;
    let peak = m.left.iter().chain(&m.right).fold(0.0_f32, |p, s| p.max(s.abs())).max(1e-6);
    let drive = 1.4 / peak;
    let mut data = Vec::with_capacity(n * 4);
    for i in 0..n {
        let edge = (i as f32 / fade_in as f32).min(1.0) * ((n - i) as f32 / fade_out as f32).min(1.0);
        for s in [m.left[i], m.right[i]] {
            let limited = (s * drive).tanh() / 1.4_f32.tanh() * 0.6 * edge;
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
