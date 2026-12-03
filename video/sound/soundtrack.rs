//! The soundtrack, synthesized from oscillators and seeded noise: no samples, loops or
//! third-party audio, so there is nothing to license, and the same source always gives the
//! same file. `build.rs` runs this and writes `media/soundtrack.wav`.
//!
//! 120 BPM in D minor: Dm, Bb, Gm, A, one chord a bar. A bar of build (drone, ticking hats,
//! a snare roll and a riser) drops into a braam and an impact. From the cluster on, a
//! four-on-the-floor kick drives a distorted bass that ducks under it, with claps and hats.
//! The swarm breaks down while the camera pulls back, builds again, and drops a second time
//! with a lead. The end card is the last braam. Interface sounds sit on top at the times in
//! `src/timing.rs`: change a time there and its sound follows on the next build.
use crate::timing::*;
use std::f32::consts::{PI, TAU};

const SR: usize = 48_000;

// Levels.
const MUSIC: f32 = 1.0;
const DRUMS: f32 = 1.0;
const SFX: f32 = 0.8;

/// One chord a bar: the bass root and the chord for braams, stabs and the lead.
const PROG: [(f32, [f32; 4]); 4] = [
    (73.42, [146.83, 174.61, 220.00, 293.66]), // Dm
    (58.27, [116.54, 146.83, 174.61, 233.08]), // Bb
    (49.00, [98.00, 116.54, 146.83, 196.00]),  // Gm
    (55.00, [110.00, 138.59, 164.81, 220.00]), // A
];
/// The bass line: an octave multiple of the root on each sixteenth (0 rests).
const RIFF: [f32; 16] = [1.0, 0.0, 1.0, 1.0, 2.0, 0.0, 1.0, 1.0, 1.0, 0.0, 1.0, 2.0, 1.0, 1.0, 2.0, 1.0];
/// The lead after the second drop: chord-tone indexes and octaves on sixteenths.
const LEAD: [(usize, f32); 16] = [
    (3, 2.0), (2, 2.0), (1, 2.0), (3, 2.0), (2, 2.0), (1, 2.0), (3, 2.0), (0, 4.0),
    (3, 2.0), (2, 2.0), (1, 2.0), (3, 2.0), (0, 4.0), (3, 2.0), (2, 2.0), (1, 2.0),
];

fn coef(cutoff: f32) -> f32 {
    1.0 - (-TAU * cutoff.min(SR as f32 * 0.45) / SR as f32).exp()
}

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

    /// Adds a stereo pair of samples: `sample` returns (left, right).
    fn add2(&mut self, start: f32, seconds: f32, mut sample: impl FnMut(&mut Self, f32) -> (f32, f32)) {
        let first = (start.max(0.0) * SR as f32) as usize;
        let count = (seconds * SR as f32) as usize;
        for i in 0..count {
            let Some(at) = first.checked_add(i).filter(|at| *at < self.left.len()) else { break };
            let (l, r) = sample(self, i as f32 / SR as f32);
            self.left[at] += l;
            self.right[at] += r;
        }
    }

    // --- Drums -------------------------------------------------------------------------

    /// A hard, short kick: a fast pitch drop, a click, and drive.
    fn kick(&mut self, start: f32, gain: f32) {
        let mut phase = 0.0_f32;
        self.add(start, 0.42, 0.0, |m, t| {
            let f = 42.0 + 190.0 * (-t * 32.0).exp();
            phase += TAU * f / SR as f32;
            let click = m.noise() * (-t * 700.0).exp() * 0.6;
            ((phase.sin() * 2.6).tanh() * (-t * 7.5).exp() + click) * gain * 0.9
        });
    }

    /// A clap with a snare body.
    fn clap(&mut self, start: f32, gain: f32) {
        let mut last = 0.0_f32;
        self.add(start, 0.3, 0.0, |m, t| {
            let n = m.noise();
            let bright = n - 0.5 * last;
            last = n;
            let bursts = if t < 0.03 { ((t * 100.0 * PI).sin()).abs() } else { 1.0 };
            let body = (TAU * 185.0 * t).sin() * (-t * 30.0).exp() * 0.5;
            ((bright * (-t * 16.0).exp() * bursts + body) * 1.4).tanh() * gain * 0.5
        });
    }

    /// A snare hit for rolls: shorter and brighter.
    fn snare(&mut self, start: f32, gain: f32) {
        let mut last = 0.0_f32;
        self.add(start, 0.16, 0.1, |m, t| {
            let n = m.noise();
            let bright = n - 0.4 * last;
            last = n;
            (bright * (-t * 26.0).exp() + (TAU * 210.0 * t).sin() * (-t * 45.0).exp() * 0.6) * gain * 0.38
        });
    }

    fn hat(&mut self, start: f32, gain: f32, open: bool, pan: f32) {
        let mut last = 0.0_f32;
        let decay = if open { 14.0 } else { 90.0 };
        self.add(start, if open { 0.3 } else { 0.06 }, pan, |m, t| {
            let n = m.noise();
            let high = n - last;
            last = n;
            high * (-t * decay).exp() * gain * 0.13
        });
    }

    /// A crash: bright noise with a long tail.
    fn crash(&mut self, start: f32, gain: f32) {
        let (mut last_l, mut last_r) = (0.0_f32, 0.0_f32);
        self.add2(start, 2.2, |m, t| {
            let (a, b) = (m.noise(), m.noise());
            let (l, r) = (a - 0.7 * last_l, b - 0.7 * last_r);
            last_l = a;
            last_r = b;
            let env = (-t * 2.4).exp() * gain * 0.2;
            (l * env, r * env)
        });
    }

    // --- Music -------------------------------------------------------------------------

    /// The bass: two detuned saws and a sub through a filter that snaps shut, driven hard.
    fn bass(&mut self, start: f32, seconds: f32, f: f32, gain: f32, open: f32) {
        let (mut p1, mut p2, mut low1, mut low2) = (0.0_f32, 0.3_f32, 0.0_f32, 0.0_f32);
        self.add(start, seconds, 0.0, |_, t| {
            p1 = (p1 + f * 1.004 / SR as f32).fract();
            p2 = (p2 + f * 0.996 / SR as f32).fract();
            let saw = (p1 * 2.0 - 1.0) + (p2 * 2.0 - 1.0);
            let sub = (TAU * f * t).sin() * 1.2;
            let cutoff = 180.0 + (500.0 + 2200.0 * open) * (-t * 22.0).exp();
            let c = coef(cutoff);
            low1 += c * (saw - low1);
            low2 += c * (low1 - low2);
            let env = (t / 0.003).min(1.0) * ((seconds - t) / 0.01).clamp(0.0, 1.0);
            ((low2 * 2.2 + sub) * 1.6).tanh() * env * gain * 0.42
        });
    }

    /// A braam: a wall of detuned, driven saws on a chord whose filter opens on the hit and
    /// closes slowly, over a sub.
    fn braam(&mut self, start: f32, seconds: f32, root: f32, chord: [f32; 4], gain: f32) {
        let mut voices: Vec<(f32, f32, f32)> = Vec::new();
        for f in [root, root * 2.0].into_iter().chain(chord) {
            for (d, pan) in [(0.993, -0.7), (1.0, 0.0), (1.007, 0.7)] {
                voices.push((f * d, 0.0, pan));
            }
        }
        let (mut ll1, mut ll2, mut lr1, mut lr2) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        self.add2(start, seconds, |_, t| {
            let (mut l, mut r) = (0.0, 0.0);
            for (f, phase, pan) in voices.iter_mut() {
                *phase = (*phase + *f / SR as f32).fract();
                let s = *phase * 2.0 - 1.0;
                l += s * (1.0 - *pan) * 0.5;
                r += s * (1.0 + *pan) * 0.5;
            }
            let c = coef(120.0 + 2600.0 * (-t * 2.6).exp() * (t / 0.04).min(1.0));
            ll1 += c * (l - ll1);
            ll2 += c * (ll1 - ll2);
            lr1 += c * (r - lr1);
            lr2 += c * (lr1 - lr2);
            let sub = (TAU * root * t).sin() * 0.9;
            let env = (t / 0.01).min(1.0) * ((seconds - t) / 0.6).clamp(0.0, 1.0) * (-t * 0.6).exp();
            let g = gain * 0.6 * env;
            (((ll2 * 0.5 + sub) * 1.8).tanh() * g, ((lr2 * 0.5 + sub) * 1.8).tanh() * g)
        });
    }

    /// A short brassy chord stab.
    fn stab(&mut self, start: f32, chord: [f32; 4], gain: f32) {
        let mut phases = [0.0_f32; 4];
        let mut low = 0.0_f32;
        self.add(start, 0.3, 0.0, |_, t| {
            let mut s = 0.0;
            for (i, f) in chord.iter().enumerate() {
                phases[i] = (phases[i] + f * 2.0 / SR as f32).fract();
                s += phases[i] * 2.0 - 1.0;
            }
            low += coef(300.0 + 4000.0 * (-t * 18.0).exp()) * (s - low);
            (low * 0.6).tanh() * (-t * 9.0).exp() * gain * 0.4
        });
    }

    /// The lead: a bright, plucky saw.
    fn lead(&mut self, start: f32, f: f32, gain: f32, pan: f32) {
        let (mut phase, mut low) = (0.0_f32, 0.0_f32);
        self.add(start, 0.2, pan, |_, t| {
            phase = (phase + f / SR as f32).fract();
            let saw = phase * 2.0 - 1.0 + 0.5 * if phase < 0.5 { 1.0 } else { -1.0 };
            low += coef(900.0 + 5000.0 * (-t * 25.0).exp()) * (saw - low);
            (low * 1.5).tanh() * (t / 0.002).min(1.0) * (-t * 14.0).exp() * gain * 0.2
        });
    }

    /// A held, dark drone that slowly opens.
    fn drone(&mut self, start: f32, seconds: f32, f: f32, gain: f32) {
        let (mut phase, mut low) = (0.0_f32, 0.0_f32);
        self.add(start, seconds, 0.0, |_, t| {
            phase = (phase + f / SR as f32).fract();
            let saw = phase * 2.0 - 1.0;
            low += coef(80.0 + 700.0 * (t / seconds).powi(2)) * (saw - low);
            // Swells from quiet to full, so the drop after it lands harder.
            let swell = 0.15 + 0.85 * (t / seconds).powf(1.5);
            let env = (t / 0.3).min(1.0) * ((seconds - t) / 0.02).clamp(0.0, 1.0) * swell;
            (low * 2.5).tanh() * env * gain * 0.16
        });
    }

    // --- Effects -----------------------------------------------------------------------

    /// Noise and a tone that both climb for `seconds`, ending on the next hit.
    fn riser(&mut self, at: f32, seconds: f32, gain: f32) {
        let (mut phase, mut low) = (0.0_f32, 0.0_f32);
        self.add(at, seconds, 0.0, |m, t| {
            let p = t / seconds;
            low += coef(300.0 + 9000.0 * p * p) * (m.noise() - low);
            phase += TAU * (150.0 + 1400.0 * p * p) / SR as f32;
            (low * 0.8 + (phase.sin() + 0.4 * (phase * 2.01).sin()) * 0.15) * p * p * gain * SFX * 0.6
        });
    }

    /// A sub drop with a hit on top: the downbeat of a drop.
    fn impact(&mut self, at: f32, gain: f32) {
        let (mut phase, mut low) = (0.0_f32, 0.0_f32);
        self.add(at, 2.0, 0.0, |m, t| {
            let f = 30.0 + 90.0 * (-t * 7.0).exp();
            phase += TAU * f / SR as f32;
            low += 0.3 * (m.noise() - low);
            let thud = (m.noise() - low) * (-t * 18.0).exp() * 0.6;
            ((phase.sin() * 3.0).tanh() * (-t * 1.8).exp() + thud) * gain * SFX * 0.75
        });
    }

    /// A metallic slam for something landing.
    fn slam(&mut self, at: f32, pitch: f32, gain: f32, pan: f32) {
        let mut phase = 0.0_f32;
        self.add(at, 0.35, pan, |m, t| {
            phase += TAU * pitch * (1.0 + 0.6 * (-t * 30.0).exp()) / SR as f32;
            let ring = (phase.sin() + 0.5 * (phase * 2.76).sin() + 0.3 * (phase * 5.4).sin()) * (-t * 14.0).exp();
            let hit = m.noise() * (-t * 60.0).exp();
            ((ring * 0.7 + hit * 0.6) * 1.5).tanh() * gain * SFX * 0.45
        });
    }

    /// A short, bright tick.
    fn tick(&mut self, at: f32, pitch: f32, gain: f32, pan: f32) {
        self.add(at, 0.05, pan, |_, t| (TAU * pitch * t).sin() * (-t * 90.0).exp() * gain * SFX * 0.3);
    }

    /// A key press, a little different each time.
    fn key(&mut self, at: f32) {
        let f = 1500.0 + 900.0 * self.noise().abs();
        let level = 0.6 + 0.4 * self.noise().abs();
        self.add(at, 0.03, 0.0, |m, t| (m.noise() * 0.5 + (TAU * f * t).sin() * 0.5) * (-t * 420.0).exp() * level * SFX * 0.3);
    }

    /// Filtered noise that falls away: a reverse of the riser, for the camera pulling back.
    fn whoosh(&mut self, at: f32, seconds: f32, gain: f32) {
        let mut low = 0.0_f32;
        self.add(at, seconds, 0.0, |m, t| {
            let p = t / seconds;
            let env = (p * PI).sin().powi(2);
            low += coef(400.0 + 5000.0 * (1.0 - p)) * (m.noise() - low);
            low * env * gain * SFX
        });
    }
}

/// The kick's pump on the music: down hard on each kick, back up over a beat.
fn duck(kicks: &[f32], t: f32) -> f32 {
    let since = kicks.iter().rev().find(|k| **k <= t).map(|k| t - k).unwrap_or(10.0);
    1.0 - 0.75 * (-since * 9.0).exp()
}

fn chord(bar: usize) -> (f32, [f32; 4]) {
    PROG[bar % 4]
}

fn bar_of(at: f32) -> usize {
    (at / BAR).round() as usize
}

/// Bars with the full groove: the cluster through git, the swarm after its drop, anywhere.
fn groove(start: f32) -> bool {
    (start >= CLUSTER_AT && start < SWARM_AT) || (start >= SWARM_AT + SWARM_DROP_AT && start < END_AT)
}

fn score(music: &mut Mix, drums: &mut Mix, kicks: &mut Vec<f32>) {
    let bars = (TOTAL_SECONDS / BAR).round() as usize;
    let s16 = BEAT / 4.0;

    // The build: a drone, hats ticking faster, a snare roll into the drop.
    music.drone(0.0, TITLE_DROP_AT, 36.71, MUSIC);
    for i in 0..8 {
        drums.hat(i as f32 * BEAT / 2.0, DRUMS * 0.7, false, 0.3);
    }
    for i in 0..8 {
        drums.snare(BEAT * 2.0 + i as f32 * s16, DRUMS * (0.25 + 0.09 * i as f32));
    }

    for bar in 0..bars {
        let start = bar as f32 * BAR;
        let (root, notes) = chord(bar);
        // The title's drop bar: a braam with the kick on one, half time.
        if start == TITLE_AT + TITLE_DROP_AT {
            kicks.push(start);
            drums.kick(start, DRUMS);
            drums.clap(start + BEAT * 2.0, DRUMS * 0.8);
            for i in 0..4 {
                drums.hat(start + i as f32 * BEAT + BEAT / 2.0, DRUMS * 0.6, false, 0.3);
            }
            for i in 0..4 {
                drums.snare(start + BEAT * 3.0 + i as f32 * s16, DRUMS * (0.4 + 0.12 * i as f32));
            }
            continue;
        }
        if !groove(start) {
            continue;
        }
        let lead = start >= SWARM_AT + SWARM_DROP_AT && start < ANYWHERE_AT;
        for (i, mult) in RIFF.iter().enumerate() {
            if *mult > 0.0 {
                let open = if lead { 1.0 } else { 0.4 + 0.15 * (i % 4) as f32 };
                music.bass(start + i as f32 * s16, s16 * 0.9, root * mult, MUSIC, open);
            }
        }
        for beat in 0..4 {
            let at = start + beat as f32 * BEAT;
            kicks.push(at);
            drums.kick(at, DRUMS);
            if beat % 2 == 1 {
                drums.clap(at, DRUMS);
            }
            drums.hat(at + BEAT / 2.0, DRUMS, true, 0.3);
            for k in [1, 3] {
                drums.hat(at + k as f32 * s16, DRUMS * 0.55, false, -0.3);
            }
        }
        if lead {
            for (i, (tone, oct)) in LEAD.iter().enumerate() {
                let pan = if i % 2 == 0 { -0.4 } else { 0.4 };
                music.lead(start + i as f32 * s16, notes[*tone] * oct, MUSIC, pan);
            }
        }
        // A fill into the next scene.
        let next = start + BAR;
        if [GIT_AT, SWARM_AT, ANYWHERE_AT, END_AT].contains(&next) {
            for i in 0..4 {
                drums.snare(start + BEAT * 3.0 + i as f32 * s16, DRUMS * (0.5 + 0.12 * i as f32));
            }
        }
    }

    // The swarm's breakdown: a sustained, opening bass and a snare roll that speeds up into
    // the second drop.
    let bd = SWARM_AT;
    let (root, _) = chord(bar_of(bd));
    music.drone(bd, SWARM_DROP_AT, root, MUSIC);
    let mut at = bd;
    let mut step = BEAT;
    while at < bd + SWARM_DROP_AT - 0.01 {
        let p = (at - bd) / SWARM_DROP_AT;
        drums.snare(at, DRUMS * (0.25 + 0.75 * p));
        if at >= bd + BAR * 1.0 {
            step = BEAT / 4.0;
        } else if at >= bd + BAR * 0.5 {
            step = BEAT / 2.0;
        }
        if at >= bd + BAR * 1.75 {
            step = BEAT / 8.0;
        }
        at += step;
    }

    // Braams on the drops.
    for hit in DROPS {
        let (root, notes) = chord(bar_of(hit));
        let seconds = if hit == END_AT { END_SECONDS } else { BAR * 1.5 };
        music.braam(hit, seconds, root / 2.0, notes, MUSIC);
        drums.crash(hit, DRUMS);
    }
}

fn effects(m: &mut Mix) {
    // Risers into the drops and into every cut.
    m.riser(TITLE_DROP_AT - BAR, BAR, 1.0);
    m.riser(SWARM_AT + SPREAD_AT, SWARM_DROP_AT - SPREAD_AT, 1.1);
    m.riser(END_AT - BAR, BAR, 0.9);
    for at in [CLUSTER_AT, GIT_AT, SWARM_AT, ANYWHERE_AT] {
        m.riser(at - BEAT, BEAT, 0.5);
    }
    for hit in DROPS {
        m.impact(hit, 1.0);
    }
    for at in [CLUSTER_AT, GIT_AT, SWARM_AT, ANYWHERE_AT] {
        m.impact(at, 0.45);
    }

    // Cluster: each node slams in, then the agents tick in, rising.
    for (i, at) in NODE_AT.iter().enumerate() {
        m.slam(CLUSTER_AT + at, 140.0 + 18.0 * i as f32, 1.0, -0.4 + 0.2 * i as f32);
    }
    for slot in 0..AGENT_SLOTS {
        for node in 0..NODES {
            let i = slot * NODES + node;
            m.tick(CLUSTER_AT + AGENTS_AT + i as f32 * AGENT_EVERY, 900.0 + 14.0 * i as f32, 0.35, -0.5 + 0.25 * node as f32);
        }
    }

    // Git: lines land, the change, the command, and each node applying.
    for i in 0..11 {
        m.key(GIT_AT + CONFIG_AT + i as f32 * CONFIG_LINE_EVERY);
    }
    m.slam(GIT_AT + CONFIG_FLIP_AT, 330.0, 0.8, 0.0);
    let n = APPLY_CMD.chars().count();
    for i in 0..n {
        m.key(GIT_AT + APPLY_TYPE_AT + i as f32 / APPLY_CPS);
    }
    m.key(GIT_AT + APPLY_TYPE_AT + n as f32 / APPLY_CPS + 0.1);
    for at in APPLIED_AT {
        let (_, notes) = chord(bar_of(GIT_AT + at - BAR / 2.0));
        m.stab(GIT_AT + at, notes, SFX);
    }

    // Swarm: the seed, its sub-agents, and the camera pulling back.
    m.slam(SWARM_AT + SEED_AT, 220.0, 0.9, 0.0);
    for (i, at) in SUB_AT.iter().enumerate() {
        m.tick(SWARM_AT + at, 1200.0 + 150.0 * i as f32, 0.8, -0.3 + 0.2 * i as f32);
    }
    m.whoosh(SWARM_AT + SPREAD_AT - 0.2, SWARM_DROP_AT - SPREAD_AT + 0.2, 0.25);
    m.slam(SWARM_AT + CALLOUT_AT, 440.0, 0.6, 0.3);

    // Anywhere: each device and platform lands.
    for (i, at) in DEVICE_AT.iter().enumerate() {
        m.slam(ANYWHERE_AT + at, 160.0 + 30.0 * i as f32, 1.0, -0.3 + 0.3 * i as f32);
    }
    for i in 0..PLATFORMS {
        m.tick(ANYWHERE_AT + PLATFORM_AT + i as f32 * PLATFORM_EVERY, 880.0 + 110.0 * i as f32, 0.7, -0.5 + i as f32 / PLATFORMS as f32);
    }
}

/// The whole soundtrack as a 16-bit stereo WAV file.
pub fn wav() -> Vec<u8> {
    let mut music = Mix::new(TOTAL_SECONDS);
    let mut drums = Mix::new(TOTAL_SECONDS);
    let mut sfx = Mix::new(TOTAL_SECONDS);
    let mut kicks = Vec::new();
    score(&mut music, &mut drums, &mut kicks);
    effects(&mut sfx);
    kicks.sort_by(|a, b| a.total_cmp(b));

    // Mix with the music ducking under the kick, then glue it with a soft clipper.
    let n = music.left.len();
    let mut left = vec![0.0_f32; n];
    let mut right = vec![0.0_f32; n];
    for i in 0..n {
        let g = duck(&kicks, i as f32 / SR as f32);
        left[i] = music.left[i] * g + drums.left[i] + sfx.left[i];
        right[i] = music.right[i] * g + drums.right[i] + sfx.right[i];
    }
    let fade_out = (1.0 * SR as f32) as usize;
    let peak = left.iter().chain(&right).fold(0.0_f32, |p, s| p.max(s.abs())).max(1e-6);
    let drive = 2.2 / peak;
    let mut data = Vec::with_capacity(n * 4);
    for i in 0..n {
        let edge = ((n - i) as f32 / fade_out as f32).min(1.0);
        for s in [left[i], right[i]] {
            let limited = (s * drive).tanh() / 2.2_f32.tanh() * 0.75 * edge;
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
