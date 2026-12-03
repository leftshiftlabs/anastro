//! A 48-second overview of Anastro, drawn with fframes: 1920x1080 at 60 fps with an original
//! soundtrack. Nothing is a screen recording: the app is redrawn from web/src in its dark
//! theme, over a pixel kelp forest in the landing page's palette.
use fframes::{EncoderOptions, RenderOptions, Svgr, Video, cli, include_media_dir};
use fframes_skia_renderer::{SkiaFFramesRenderer, SkiaPipelineConcurrencyPolicy, SkiaPipelineConfig, metal::SkiaMetalCtx};
use std::process::ExitCode;

pub mod pixel;
pub mod scenes;
pub mod timing;
pub mod ui;

pub use scenes::Overview;

include_media_dir!(pub struct Media, "media");
// include_media_dir! only tells cargo to watch the directory on nightly; this makes a
// regenerated soundtrack rebuild the crate. Unused, so not in the binary.
const _SOUNDTRACK_DEP: &[u8] = include_bytes!("../media/soundtrack.wav");

pub const WIDTH: usize = 1920;
pub const HEIGHT: usize = 1080;

pub const SANS: &str = "Hanken Grotesk";
pub const MONO: &str = "JetBrains Mono";

// The landing page's kelp forest palette (sites/landing/src/styles.css).
pub const KELP_0: &str = "#08130f";
pub const KELP_25: &str = "#15332f";
pub const KELP_50: &str = "#51664d";
pub const KELP_75: &str = "#a5a36e";
pub const KELP_100: &str = "#e3d7a4";
pub const PANEL: &str = "#0c1a16";
pub const RAISED: &str = "#12251f";
pub const INK: &str = "#ebe3c3";
pub const MUTED: &str = "#93a08f";
pub const RULE: &str = "#1f3530";
/// Kelp, lit: threads and agents.
pub const AGENT: &str = "#c9c38a";
/// Sea teal: machines.
pub const MACHINE: &str = "#6fb3a6";

// ---------------------------------------------------------------------------------------------
// Motion. Times are seconds.

pub fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 0..1 between `start` and `start + duration`.
pub fn span(t: f32, start: f32, duration: f32) -> f32 {
    clamp01((t - start) / duration)
}

pub fn ease_out(x: f32) -> f32 {
    1.0 - (1.0 - x).powi(3)
}

pub fn ease_in_out(x: f32) -> f32 {
    if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (-2.0 * x + 2.0).powi(3) / 2.0 }
}

/// A damped spring from 0 to 1 starting at `start`; overshoots a little.
pub fn spring(t: f32, start: f32) -> f32 {
    let t = t - start;
    if t <= 0.0 {
        return 0.0;
    }
    let (stiffness, damping) = (180.0_f32, 18.0_f32);
    let w0 = stiffness.sqrt();
    let zeta = damping / (2.0 * w0);
    let wd = w0 * (1.0 - zeta * zeta).sqrt();
    1.0 - (-zeta * w0 * t).exp() * ((wd * t).cos() + zeta * w0 / wd * (wd * t).sin())
}

/// Keyframes (time, value), eased between neighbours with smoothstep; holds outside them.
pub fn curve(t: f32, keys: &[(f32, f32)]) -> f32 {
    if t <= keys[0].0 {
        return keys[0].1;
    }
    for w in keys.windows(2) {
        if t <= w[1].0 {
            let p = span(t, w[0].0, w[1].0 - w[0].0);
            return lerp(w[0].1, w[1].1, p * p * (3.0 - 2.0 * p));
        }
    }
    keys[keys.len() - 1].1
}

/// Eased keyframes: holds before the first and after the last, eases between neighbours.
pub fn track<const N: usize>(t: f32, keys: &[(f32, [f32; N])]) -> [f32; N] {
    if t <= keys[0].0 {
        return keys[0].1;
    }
    for w in keys.windows(2) {
        let (a, b) = (w[0], w[1]);
        if t <= b.0 {
            let p = ease_in_out(span(t, a.0, b.0 - a.0));
            let mut out = a.1;
            for i in 0..N {
                out[i] = lerp(a.1[i], b.1[i], p);
            }
            return out;
        }
    }
    keys[keys.len() - 1].1
}

pub fn prefix(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// The characters typed by `t` when typing starts at `start` at `cps` a second.
pub fn typed(text: &str, t: f32, start: f32, cps: f32) -> String {
    prefix(text, ((t - start) * cps).max(0.0) as usize)
}

// ---------------------------------------------------------------------------------------------
// Text. Advance widths in thousandths of an em, from the fonts in media/, for ASCII 32..=126
// followed by the characters in `EXTRA`.

const EXTRA: &str = "’—–·→✓…•×";
const W300: [u16; 104] = [260, 218, 314, 689, 553, 743, 666, 156, 202, 202, 388, 560, 240, 327, 240, 400, 560, 560, 560, 560, 560, 560, 560, 560, 560, 560, 240, 240, 560, 560, 560, 504, 862, 619, 595, 701, 685, 587, 568, 728, 669, 235, 551, 619, 490, 828, 667, 748, 550, 768, 591, 559, 591, 654, 650, 946, 628, 593, 569, 244, 427, 244, 511, 397, 281, 537, 593, 516, 594, 539, 329, 507, 537, 217, 217, 518, 258, 820, 537, 579, 593, 594, 397, 467, 334, 537, 516, 747, 511, 516, 473, 225, 242, 225, 560, 251, 1048, 394, 310, 1077, 600, 662, 336, 560];
const W400: [u16; 104] = [260, 240, 338, 699, 560, 747, 686, 174, 222, 222, 398, 560, 240, 327, 240, 418, 560, 560, 560, 560, 560, 560, 560, 560, 560, 560, 240, 240, 560, 560, 560, 516, 874, 637, 601, 704, 682, 585, 565, 731, 678, 246, 552, 634, 495, 839, 676, 748, 554, 774, 598, 564, 587, 656, 656, 957, 641, 602, 582, 258, 448, 258, 552, 405, 292, 540, 587, 518, 587, 540, 335, 514, 547, 226, 226, 532, 265, 828, 547, 577, 587, 587, 407, 470, 346, 547, 521, 748, 520, 521, 472, 239, 258, 239, 560, 263, 1058, 412, 334, 1106, 600, 668, 353, 560];
const W500: [u16; 104] = [260, 244, 347, 697, 560, 743, 691, 180, 240, 240, 398, 560, 240, 327, 240, 419, 560, 560, 560, 560, 560, 560, 560, 560, 560, 560, 240, 240, 560, 560, 560, 516, 874, 649, 604, 706, 679, 583, 563, 732, 683, 252, 553, 644, 498, 845, 680, 748, 557, 778, 603, 568, 586, 656, 661, 964, 651, 610, 590, 272, 454, 272, 577, 434, 299, 542, 583, 519, 583, 540, 339, 517, 553, 232, 232, 541, 269, 833, 553, 575, 583, 583, 413, 471, 353, 553, 526, 750, 527, 526, 472, 254, 262, 254, 560, 265, 1058, 417, 325, 1121, 600, 676, 363, 560];
const W600: [u16; 104] = [260, 248, 357, 696, 560, 739, 696, 186, 259, 259, 399, 560, 240, 327, 240, 420, 560, 560, 560, 560, 560, 560, 560, 560, 560, 560, 240, 240, 560, 560, 560, 515, 874, 661, 608, 708, 676, 580, 560, 734, 688, 258, 554, 653, 501, 851, 685, 748, 559, 782, 607, 572, 585, 657, 666, 972, 660, 617, 598, 286, 460, 286, 602, 463, 306, 544, 579, 521, 579, 541, 344, 520, 559, 239, 239, 550, 273, 838, 559, 574, 579, 579, 420, 471, 360, 559, 530, 752, 534, 530, 471, 268, 267, 268, 560, 268, 1058, 422, 316, 1136, 600, 684, 374, 560];

/// The width of `text` in Hanken Grotesk at `size` and `weight` (300, 400, 500 or 600), with
/// `spacing` added after every character, as `letter-spacing` does.
pub fn tw_spaced(text: &str, size: f32, weight: u16, spacing: f32) -> f32 {
    let table = match weight {
        0..=349 => &W300,
        350..=449 => &W400,
        450..=549 => &W500,
        _ => &W600,
    };
    text.chars()
        .map(|c| {
            let i = match c as u32 {
                32..=126 => Some(c as usize - 32),
                _ => EXTRA.chars().position(|e| e == c).map(|p| 95 + p),
            };
            table[i.unwrap_or(0)] as f32 / 1000.0 * size + spacing
        })
        .sum()
}

pub fn tw(text: &str, size: f32, weight: u16) -> f32 {
    tw_spaced(text, size, weight, 0.0)
}

/// JetBrains Mono is 0.6 em a character.
pub fn mw(text: &str, size: f32) -> f32 {
    text.chars().count() as f32 * size * 0.6
}

/// Greedy word wrap to `width`.
pub fn wrap(text: &str, size: f32, weight: u16, width: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if !line.is_empty() && tw(&candidate, size, weight) > width {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

// ---------------------------------------------------------------------------------------------
// Shared pieces.

/// Gradients, the fluted glass ribs, and shadows.
pub fn defs() -> Svgr<'static> {
    fframes::svgr!(
        <defs>
            <linearGradient id="kelp" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0" stop-color={KELP_0} />
                <stop offset="0.25" stop-color={KELP_25} />
                <stop offset="0.5" stop-color={KELP_50} />
                <stop offset="0.75" stop-color={KELP_75} />
                <stop offset="1" stop-color={KELP_100} />
            </linearGradient>
            <linearGradient id="band" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color={KELP_0} />
                <stop offset="0.35" stop-color={KELP_25} />
                <stop offset="0.65" stop-color={KELP_25} />
                <stop offset="1" stop-color={KELP_0} />
            </linearGradient>
            <radialGradient id="glow" cx="0.5" cy="0.5" r="0.5">
                <stop offset="0" stop-color={KELP_25} stop-opacity="0.9" />
                <stop offset="1" stop-color={KELP_25} stop-opacity="0" />
            </radialGradient>
            <radialGradient id="spot" cx="0.5" cy="0.5" r="0.5">
                <stop offset="0" stop-color={INK} stop-opacity="0.55" />
                <stop offset="1" stop-color={INK} stop-opacity="0" />
            </radialGradient>
            <linearGradient id="rib" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color="#ffffff" stop-opacity="0.1" />
                <stop offset="0.11" stop-color="#ffffff" stop-opacity="0.02" />
                <stop offset="0.29" stop-color="#ffffff" stop-opacity="0" />
                <stop offset="0.64" stop-color="#000000" stop-opacity="0.06" />
                <stop offset="0.96" stop-color="#000000" stop-opacity="0.3" />
                <stop offset="1" stop-color="#ffffff" stop-opacity="0.14" />
            </linearGradient>
            <pattern id="fluted" patternUnits="userSpaceOnUse" width="14" height="40">
                <rect width="14" height="40" fill="url(#rib)" />
            </pattern>
            <linearGradient id="scrim" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0" stop-color={KELP_0} stop-opacity="0.95" />
                <stop offset="0.75" stop-color={KELP_0} stop-opacity="0.8" />
                <stop offset="1" stop-color={KELP_0} stop-opacity="0" />
            </linearGradient>
            <filter id="shadow" x="-10%" y="-10%" width="120%" height="130%">
                <feDropShadow dx="0" dy="24" stdDeviation="30" flood-color="#000" flood-opacity="0.5" />
            </filter>
            <filter id="soft" x="-30%" y="-30%" width="160%" height="170%">
                <feDropShadow dx="0" dy="6" stdDeviation="8" flood-color="#000" flood-opacity="0.35" />
            </filter>
            <filter id="blur" x="-50%" y="-50%" width="200%" height="200%">
                <feGaussianBlur stdDeviation="10" />
            </filter>
            <radialGradient id="vignette" cx="0.5" cy="0.5" r="0.75">
                <stop offset="0.5" stop-color="#000" stop-opacity="0" />
                <stop offset="1" stop-color="#000" stop-opacity="0.6" />
            </radialGradient>
            <radialGradient id="shade" cx="0.5" cy="0.5" r="0.5">
                <stop offset="0" stop-color={KELP_0} stop-opacity="0.75" />
                <stop offset="1" stop-color={KELP_0} stop-opacity="0" />
            </radialGradient>
        </defs>
    )
}

/// The brand mark (sites/brand/mark.svg) at (x, y) and `size` px. `legs` grows the two
/// hyphae from the ground up, and `bar` fuses the crossbar from the middle out.
pub fn mark(x: f32, y: f32, size: f32, legs: f32, bar: f32, colors: [&'static str; 3]) -> Svgr<'static> {
    let s = size / 48.0;
    let leg = 40.0;
    let cross = 20.0;
    let bar_scale = bar.max(0.001);
    fframes::svgr!(<g transform={format!("translate({x} {y}) scale({s})")} fill="none" stroke-linecap="round">
        <path d="M11 42C13.5 30 17 17 21.5 7" stroke={colors[0]} stroke-width="4.6" stroke-dasharray={format!("{leg} {leg}")} stroke-dashoffset={leg * (1.0 - legs)} opacity={if legs > 0.0 { 1.0 } else { 0.0 }} />
        <path d="M37 42C34.5 30 31 17 26.5 7" stroke={colors[1]} stroke-width="4.6" stroke-dasharray={format!("{leg} {leg}")} stroke-dashoffset={leg * (1.0 - legs)} opacity={if legs > 0.0 { 1.0 } else { 0.0 }} />
        <g transform={format!("translate(24 26.5) scale({bar_scale} 1) translate(-24 -26.5)")} opacity={clamp01(bar * 3.0)}>
            <path d="M15.6 28C20 25 28 25 32.4 28" stroke={colors[2]} stroke-width="5.2" stroke-dasharray={format!("{cross} {cross}")} />
        </g>
    </g>)
}

pub const MARK_COLORS: [&str; 3] = [AGENT, MACHINE, INK];

/// The landing's section mark: "02/07" in mono and a tag in a pill.
pub fn section_mark(x: f32, y: f32, n: usize, of: usize, tag: &'static str) -> Svgr<'static> {
    let num = format!("{n:02}");
    let rest = format!("/{of:02}");
    let num_w = mw(&num, 22.0);
    let pill_x = x + mw("00/00", 22.0) + 22.0;
    let pill_w = mw(tag, 16.0) + 32.0;
    fframes::svgr!(<g>
        <text x={x} y={y} font-family={MONO} font-weight="700" font-size="22" fill={INK}>{num}</text>
        <text x={x + num_w} y={y} font-family={MONO} font-size="22" fill={MUTED}>{rest}</text>
        <rect x={pill_x} y={y - 22.0} width={pill_w} height="30" rx="15" fill="none" stroke={INK} stroke-opacity="0.35" stroke-width="1.5" />
        <text x={pill_x + 16.0} y={y - 2.0} font-family={MONO} font-size="16" fill={INK}>{tag}</text>
    </g>)
}

/// A check mark in a circle, centered at (cx, cy).
pub fn check(cx: f32, cy: f32, r: f32, color: &'static str) -> Svgr<'static> {
    let s = r / 10.0;
    fframes::svgr!(<g transform={format!("translate({cx} {cy}) scale({s})")}>
        <circle r="10" fill={color} fill-opacity="0.18" stroke={color} stroke-width="1.4" />
        <path d="M-4.4 0.3 L-1.4 3.3 L4.6 -3.3" fill="none" stroke={color} stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" />
    </g>)
}

/// A spinner: an arc that turns with `t`.
pub fn spinner(cx: f32, cy: f32, r: f32, t: f32, color: &'static str) -> Svgr<'static> {
    let a = t * 360.0 * 1.4;
    fframes::svgr!(<g transform={format!("translate({cx} {cy}) rotate({a})")}>
        <circle r={r} fill="none" stroke={color} stroke-opacity="0.25" stroke-width="2" />
        <path d={format!("M{r} 0 A{r} {r} 0 0 1 0 {r}")} fill="none" stroke={color} stroke-width="2" stroke-linecap="round" />
    </g>)
}

/// The left column every feature scene has, `lt` seconds into its scene: the section mark, a
/// light display headline whose lines rise out of their own masks one after another, a muted
/// paragraph, and the command behind it.
pub fn feature_text(lt: f32, top: f32, n: usize, tag: &'static str, headline: &[&'static str], sub: &'static str, cmd: Option<(&'static str, &'static str)>) -> Svgr<'static> {
    if lt < -0.5 {
        return Svgr::empty();
    }
    let x = 120.0;
    let size = 70.0;
    let lh = 78.0;
    let mark_a = ease_out(span(lt, -0.4, 0.6));
    let key: u32 = headline[0].bytes().map(u32::from).sum();
    let lines: Vec<Svgr> = headline
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let base = top + 72.0 + i as f32 * lh;
            let p = ease_out(span(lt, -0.25 + i as f32 * 0.14, 1.0));
            let id = format!("hl-{n}-{key}-{i}");
            fframes::svgr!(<g>
                <clipPath id={id.clone()}><rect x={x - 10.0} y={base - size} width="1000" height={size + 22.0} /></clipPath>
                <g clip-path={format!("url(#{id})")}>
                    <text x={x} y={base + (1.0 - p) * (size + 24.0)} font-family={SANS} font-weight="300" font-size={size} letter-spacing="-2.4" fill={INK}>{*line}</text>
                </g>
            </g>)
        })
        .collect();
    let sub_top = top + 72.0 + (headline.len() as f32 - 1.0) * lh + 64.0;
    let sub_a = ease_out(span(lt, 0.2, 0.9));
    let sub_lines = wrap(sub, 26.0, 400, 560.0);
    let sub_n = sub_lines.len();
    let sub_els: Vec<Svgr> = sub_lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| fframes::svgr!(<text x={x} y={sub_top + i as f32 * 39.0} font-family={SANS} font-size="26" fill={MUTED}>{line}</text>))
        .collect();
    let cmd_el = match cmd {
        Some((command, result)) => {
            let a = ease_out(span(lt, 0.55, 0.8));
            let y = sub_top + sub_n as f32 * 39.0 + 34.0;
            let w = mw(command, 19.0);
            fframes::svgr!(<g opacity={a} transform={format!("translate({} 0)", (1.0 - a) * -16.0)}>
                <text x={x} y={y} font-family={MONO} font-size="19" fill={MUTED}>{command}</text>
                <text x={x + w + 16.0} y={y} font-family={MONO} font-size="19" fill={AGENT}>{format!("→ {result}")}</text>
            </g>)
        }
        None => Svgr::empty(),
    };
    fframes::svgr!(<g>
        <g opacity={mark_a}>{section_mark(x, top - 20.0, n, 4, tag)}</g>
        {lines}
        <g opacity={sub_a} transform={format!("translate(0 {})", (1.0 - sub_a) * 18.0)}>{sub_els}</g>
        {cmd_el}
    </g>)
}

/// Renders `video` with the CLI: `render`, `frame`, `strip` and the rest.
pub fn run<V: Video + Send + Sync>(video: &V, media: &Media, output: &str) -> ExitCode {
    let args = cli::parse::<cli::NoArgs>();
    let gpu = SkiaMetalCtx::new(V::WIDTH, V::HEIGHT).expect("GPU context");
    cli::new(
        video,
        RenderOptions {
            media: Some(media),
            video_encoder_options: EncoderOptions {
                preferred_encoder: Some("h264_videotoolbox"),
                bitrate: Some(16_000_000),
                codec_params: Some(&[("profile", "high"), ("allow_sw", "1")]),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .args(args)
    .default_output(output)
    .backend(
        SkiaFFramesRenderer::new_metal(
            &gpu,
            SkiaPipelineConfig { concurrency_policy: SkiaPipelineConcurrencyPolicy::MaxPerformance, ..Default::default() },
        )
        .expect("skia renderer"),
    )
    .run()
}
