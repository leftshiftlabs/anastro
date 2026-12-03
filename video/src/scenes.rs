//! The film, as one continuous take. The pixel kelp forest runs under everything, sinking
//! after the title and rising again for the end card; the six scenes dissolve into each other
//! with a push forward instead of cutting. Their lengths and events are in `timing.rs`.
use crate::pixel::forest;
use crate::timing::*;
use crate::ui::*;
use crate::*;
use fframes::{AudioMap, AudioTimestamp, AudioTrack, Color, Duration, FFramesContext, Frame, Scene, Scenes};

pub struct Overview<'a> {
    pub media: &'a Media,
}

impl<'a> Overview<'a> {
    pub fn new(media: &'a Media) -> Self {
        Self { media }
    }
}

impl std::fmt::Debug for Overview<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overview").finish()
    }
}

impl Video for Overview<'_> {
    const FPS: usize = 60;
    const WIDTH: usize = WIDTH;
    const HEIGHT: usize = HEIGHT;
    const BACKGROUND_COLOR: Color = Color::BLACK;

    fn duration(&self) -> Duration<'_> {
        Duration::Auto
    }

    /// Music and interface sounds, synthesized to this timeline by `build.rs`.
    fn audio(&self) -> AudioMap<'_> {
        AudioMap::from([AudioTrack::new("soundtrack.wav", AudioTimestamp::Second(0.0)..AudioTimestamp::Eof)])
    }

    fn define_scenes(&self) -> Scenes<'_> {
        Scenes::from(vec![&Film as &dyn Scene])
    }

    fn render_frame<'a>(&'a self, frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
        fframes::svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width={WIDTH} height={HEIGHT} viewBox="0 0 1920 1080">
                {defs()}
                {ctx.render_scenes(&frame)}
            </svg>
        )
    }
}

/// The whole video as one scene, so neighbours can overlap.
#[derive(Debug)]
pub struct Film;

impl Scene for Film {
    fn duration(&self) -> Duration<'_> {
        Duration::Seconds(TOTAL_SECONDS)
    }

    fn render_frame<'a>(&'a self, frame: Frame, _ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
        film(frame.seconds())
    }
}

type Draw = fn(f32) -> Svgr<'static>;
const DRAW: [Draw; 6] = [title, cluster, git, swarm, anywhere, end];

fn film(t: f32) -> Svgr<'static> {
    let h = HANDOVER;
    let depth = curve(t, &[(0.0, 3.0), (TITLE_NAME_AT, 9.0), (CLUSTER_AT - h, 15.0), (CLUSTER_AT + h * 1.5, 44.0), (END_AT - h, 48.0), (END_AT + 2.5, 8.0), (TOTAL_SECONDS, 4.0)]);
    let dim = curve(t, &[(CLUSTER_AT - h, 0.0), (CLUSTER_AT + h, 0.45), (END_AT - h, 0.45), (END_AT + h, 0.0)]);

    let mut layers: Vec<Svgr> = Vec::new();
    for (i, start) in SCENES.iter().copied().enumerate() {
        let end = SCENES.get(i + 1).copied().unwrap_or(TOTAL_SECONDS);
        let (first, last) = (i == 0, i + 1 == SCENES.len());
        if (!first && t < start - h) || (!last && t > end + h) {
            continue;
        }
        let lt = t - start;
        // Coming in it grows from a little small; going out it grows past the camera.
        let p_in = if first { 1.0 } else { ease_in_out(span(t, start - h, h * 2.0)) };
        let p_out = if last { 0.0 } else { ease_in_out(span(t, end - h, h * 2.0)) };
        let a_in = if first { 1.0 } else { ease_in_out(span(t, start - h * 0.6, h * 1.4)) };
        let a_out = if last { 1.0 } else { 1.0 - ease_in_out(span(t, end - h, h * 1.4)) };
        let drift = 1.0 + 0.03 * (lt / (end - start)).clamp(-0.3, 1.3);
        let k = lerp(0.88, 1.0, p_in) * lerp(1.0, 1.16, p_out) * drift;
        let blur = (1.0 - p_in) * 7.0 + p_out * 7.0;
        let id = format!("hand-{i}");
        let filter = if blur > 0.25 { format!("url(#{id})") } else { "none".to_string() };
        let body = DRAW[i](lt);
        let camera = format!("translate(960 540) scale({k}) translate(-960 -540)");
        layers.push(fframes::svgr!(<g opacity={a_in * a_out}>
            <g transform={camera.clone()}>{glow(i, lt)}</g>
            <filter id={id.clone()} x="-5%" y="-5%" width="110%" height="110%"><feGaussianBlur stdDeviation={blur} /></filter>
            <g filter={filter} transform={camera}>{body}</g>
        </g>));
    }
    let fade = ease_in_out(span(t, TOTAL_SECONDS - END_FADE, END_FADE)).max(1.0 - ease_in_out(span(t, 0.0, 0.9)));
    fframes::svgr!(<g>
        {forest(t, depth, t * 1.6)}
        <rect width="1920" height="1080" fill={KELP_0} opacity={dim} />
        <rect width="1100" height="1080" fill="url(#scrim)" opacity={dim * 1.2} />
        {layers}
        <rect width="1920" height="1080" fill="url(#vignette)" />
        <rect width="1920" height="1080" fill="#000" opacity={fade} />
    </g>)
}

/// The soft light and shade behind the title and the end card. Kept out of the handover blur,
/// which rings on gradient fills.
fn glow(i: usize, lt: f32) -> Svgr<'static> {
    match i {
        0 => {
            let spot = curve(lt, &[(TITLE_NAME_AT - 0.6, 0.0), (TITLE_NAME_AT, 0.5), (TITLE_NAME_AT + 2.5, 0.15)]);
            let my = 255.0 + (lt * 1.1).sin() * 5.0;
            fframes::svgr!(<g>
                <ellipse cx="960" cy="520" rx="860" ry="400" fill="url(#shade)" />
                <circle cx="960" cy={my + 210.0 * 0.55} r="330" fill="url(#spot)" opacity={spot} />
            </g>)
        }
        5 => fframes::svgr!(<ellipse cx="960" cy="560" rx="900" ry="440" fill="url(#shade)" />),
        _ => Svgr::empty(),
    }
}

fn hash(i: usize) -> f32 {
    ((i as f32 * 12.9898 + 4.1).sin() * 43758.547).fract().abs()
}

/// A word whose letters rise one after another out of a mask, centred on `cx`.
fn kinetic_word(id: &str, word: &str, cx: f32, baseline: f32, size: f32, spacing: f32, lt: f32) -> Svgr<'static> {
    let total = tw_spaced(word, size, 300, spacing) - spacing;
    let x0 = cx - total / 2.0;
    let letters: Vec<Svgr> = word
        .chars()
        .enumerate()
        .map(|(i, c)| {
            let x = x0 + tw_spaced(&prefix(word, i), size, 300, spacing);
            let p = ease_out(span(lt, i as f32 * 0.055, 1.0));
            fframes::svgr!(<text x={x} y={baseline + (1.0 - p) * size * 1.05} font-family={SANS} font-weight="300" font-size={size} fill={INK} opacity={clamp01(p * 1.8)}>{c.to_string()}</text>)
        })
        .collect();
    let clip = format!("word-{id}");
    fframes::svgr!(<g>
        <clipPath id={clip.clone()}><rect x={x0 - 60.0} y={baseline - size * 1.05} width={total + 120.0} height={size * 1.35} /></clipPath>
        <g clip-path={format!("url(#{clip})")}>{letters}</g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Title: the mark grows as we sink through the kelp, and the name rises on the first drop.

fn title(lt: f32) -> Svgr<'static> {
    let legs = ease_in_out(span(lt, TITLE_LEGS_AT, TITLE_LEGS_FOR));
    let bar = ease_in_out(span(lt, TITLE_NAME_AT - 0.35, 0.7));
    let size = 210.0;
    let my = 255.0 + (lt * 1.1).sin() * 5.0;
    let line = ease_out(span(lt, TITLE_LINE_AT, 1.0));
    fframes::svgr!(<g>
        {mark(960.0 - size / 2.0, my, size, legs, bar, MARK_COLORS)}
        {kinetic_word("title", "Anastro", 960.0, 640.0, 150.0, -5.2, lt - TITLE_NAME_AT)}
        <g opacity={line} transform={format!("translate(0 {})", (1.0 - line) * 18.0)}>
            <text x="960" y="722" text-anchor="middle" font-family={SANS} font-size="40" fill={INK} fill-opacity="0.88">"The cluster OS for your coding agents."</text>
        </g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Cluster: the desktop app's Fleet page as workers join and machines start on them.

const DESK_W: f32 = 1280.0;
const DESK_H: f32 = 820.0;

fn cluster(lt: f32) -> Svgr<'static> {
    let new_thread = |i: usize| ease_out(span(lt, AGENTS_AT + 0.25 + i as f32 * 0.4, 0.6));
    let side = Side {
        threads: vec![
            ("Migrate every service to the new auth SDK", Status::Working, new_thread(0)),
            ("Add rate limits to the public API", Status::Working, new_thread(1)),
            ("Fix flaky checkout e2e test", Status::Working, new_thread(2)),
            ("Upgrade Postgres to 17", Status::Done, 1.0),
            ("Investigate memory spike on gpu1", Status::Age("2h"), 1.0),
            ("Write the v0.9 release notes", Status::Age("1d"), 1.0),
        ],
        active: None,
        machines: vec![("auth-gateway", RUNNING, new_thread(0)), ("rate-limits", RUNNING, new_thread(1)), ("checkout-e2e", AMBER, new_thread(2))],
        machine_count: (0..3).filter(|i| new_thread(*i) > 0.5).count(),
        fleet: true,
        t: lt,
    };
    let enter = ease_out(span(lt, -0.5, 1.5));
    let k = 0.95 + 0.035 * ease_in_out(span(lt, 0.0, CLUSTER_SECONDS));
    let win = window("fleet", 760.0, 170.0 + (1.0 - enter) * 70.0, DESK_W, DESK_H, k, Chrome::Desktop, app(DESK_H, &side, fleet(DESK_W - SIDEBAR_W, lt)));
    fframes::svgr!(<g>
        {feature_text(lt, 330.0, 1, "cluster", &["One cluster", "for your agents."], "Your own servers, x86_64 or aarch64, joined into one. Every agent gets a machine wherever there's room.", Some(("$ anastroctl node list", "5 ready")))}
        <g opacity={enter}>{win}</g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Git: the change to anastro.toml, then `cluster apply` printing its plan and rolling it out.

const DIFF: [(u32, char, &str); DIFF_LINES] = [
    (67, ' ', "[backup.policy]"),
    (68, ' ', "base_backup    = \"daily 03:15\""),
    (69, '-', "retain_full    = 7"),
    (70, '-', "pitr_window    = \"7d\""),
    (69, '+', "retain_full    = 14"),
    (70, '+', "pitr_window    = \"14d\""),
    (71, ' ', "encryption_key = \"secret:backup/encryption_key\""),
];

fn diff_card(x: f32, y: f32, w: f32, lt: f32) -> Svgr<'static> {
    let row_h = 34.0;
    let h = 62.0 + row_h * DIFF_LINES as f32 + 12.0;
    let rows: Vec<Svgr> = DIFF
        .iter()
        .enumerate()
        .map(|(i, (n, sign, text))| {
            let a = ease_out(span(lt, DIFF_AT + i as f32 * DIFF_LINE_EVERY, 0.5));
            let ry = 62.0 + i as f32 * row_h;
            let (bg, sign_color) = match sign {
                '-' => ("#ef4444", RED),
                '+' => (RUNNING, SUCCESS_FG),
                _ => (BG, FG_MUTED),
            };
            let tint = if *sign == ' ' { 0.0 } else { 0.13 };
            fframes::svgr!(<g opacity={a} transform={format!("translate({} 0)", (1.0 - a) * 14.0)}>
                {rect(1.0, ry, (w - 2.0) * a, row_h, 0.0, bg, tint)}
                {txt(58.0, ry + 23.0, format!("{n}"), 15.0, 400, FG_MUTED, 0.7, "end", MONO)}
                {txt(78.0, ry + 23.0, sign.to_string(), 17.0, 400, sign_color, 1.0, "start", MONO)}
                {txt(102.0, ry + 23.0, *text, 17.0, 400, FG, if *sign == ' ' { 0.8 } else { 1.0 }, "start", MONO)}
            </g>)
        })
        .collect();
    let msg = "Keep two weeks of backups";
    fframes::svgr!(<g transform={format!("translate({x} {y})")}>
        <rect x="0" y="0" width={w} height={h} rx="14" fill={BG} filter="url(#shadow)" />
        <rect x="0.5" y="0.5" width={w - 1.0} height={h - 1.0} rx="14" fill="none" stroke={WHITE} stroke-opacity="0.12" />
        {icon("git-commit", 22.0, 17.0, 18.0, FG_MUTED)}
        {txt(50.0, 32.0, "anastro.toml", 16.0, 500, FG, 1.0, "start", MONO)}
        {txt(50.0 + mw("anastro.toml", 16.0) + 14.0, 32.0, "+2", 15.0, 500, SUCCESS_FG, 1.0, "start", MONO)}
        {txt(50.0 + mw("anastro.toml", 16.0) + 48.0, 32.0, "−2", 15.0, 500, RED, 1.0, "start", MONO)}
        {txt(w - 24.0 - mw("3f2c1a0", 14.0) - 12.0, 32.0, msg, 15.0, 400, FG_MUTED, 1.0, "end", SANS)}
        {txt(w - 24.0, 32.0, "3f2c1a0", 14.0, 400, FG_MUTED, 0.8, "end", MONO)}
        {hline(0.0, w, 50.0, 0.08)}
        {rows}
    </g>)
}

fn terminal(x: f32, y: f32, w: f32, h: f32, lt: f32) -> Svgr<'static> {
    let size = 17.0;
    let lh = 27.0;
    let typed_cmd = typed(APPLY_CMD, lt, APPLY_TYPE_AT, TYPE_CPS);
    let typing = lt < PLAN_AT - 0.25;
    let mut lines: Vec<(Line, f32)> = vec![(vec![("~/infra".into(), PURPLE), (" $ ".into(), FG_MUTED), (typed_cmd.clone(), FG)], 1.0)];
    let mut at = PLAN_AT;
    for node in ["cp1", "cp2", "cp3"] {
        lines.push((vec![(format!("{node}:"), FG)], ease_out(span(lt, at, 0.2))));
        at += 0.06;
        for (path, old, new) in [("backup.policy.retain_full", "7", "14"), ("backup.policy.pitr_window", "7d", "14d")] {
            lines.push((vec![(format!("  {path}  "), FG), ("live     ".into(), GREEN), (format!("  {old}"), FG_MUTED), (" -> ".into(), FG_MUTED), (new.into(), FG)], ease_out(span(lt, at, 0.2))));
            at += 0.06;
        }
    }
    for (i, node) in ["cp1", "cp2", "cp3"].iter().enumerate() {
        lines.push((vec![(format!("{node}: "), FG), ("applied".into(), SUCCESS_FG)], ease_out(span(lt, APPLIED_AT[i], 0.25))));
    }
    let done = APPLIED_AT[2] + 0.35;
    lines.push((vec![("~/infra".into(), PURPLE), (" $ ".into(), FG_MUTED)], if lt >= done { 1.0 } else { 0.0 }));
    let body: Vec<Svgr> = lines
        .iter()
        .enumerate()
        .filter(|(_, (_, a))| *a > 0.0)
        .map(|(i, (runs, a))| fframes::svgr!(<g opacity={*a}>{terminal_lines(22.0, 28.0 + 30.0 + i as f32 * lh, std::slice::from_ref(runs), size, lh)}</g>))
        .collect();
    let blink = if typing || (lt * 2.0).fract() < 0.55 { 1.0 } else { 0.0 };
    let shown = lines.iter().filter(|(_, a)| *a > 0.0).count() as f32;
    let (cx, cy) = if typing {
        (22.0 + mw(&format!("~/infra $ {typed_cmd}"), size), 28.0 + 30.0)
    } else if lt >= done {
        (22.0 + mw("~/infra $ ", size), 28.0 + 30.0 + (shown - 1.0) * lh)
    } else {
        (22.0, 28.0 + 30.0 + shown * lh)
    };
    fframes::svgr!(<g transform={format!("translate({x} {y})")}>
        <rect x="0" y="0" width={w} height={h} rx="12" fill="#110f0c" filter="url(#shadow)" />
        <rect x="0" y="0" width={w} height="28" rx="12" fill="#2b2621" />
        <rect x="0" y="16" width={w} height="12" fill="#2b2621" />
        <circle cx="18" cy="14" r="6" fill="#ff5f57" />
        <circle cx="38" cy="14" r="6" fill="#febc2e" />
        <circle cx="58" cy="14" r="6" fill="#28c840" />
        {txt(w / 2.0, 18.5, "infra — zsh", 13.0, 600, FG_MUTED, 1.0, "middle", SANS)}
        {body}
        {rect(cx + 1.0, cy - 15.0, 9.0, 19.0, 0.0, FG, blink * 0.85)}
        <rect x="0.5" y="0.5" width={w - 1.0} height={h - 1.0} rx="12" fill="none" stroke={WHITE} stroke-opacity="0.12" />
    </g>)
}

fn git(lt: f32) -> Svgr<'static> {
    let a = |at: f32| ease_out(span(lt, at, 1.2));
    let (d, term) = (a(-0.5), a(0.1));
    fframes::svgr!(<g>
        {feature_text(lt, 330.0, 2, "git", &["Run it", "from git."], "The whole cluster is one anastro.toml in a repo. Change it in a pull request, then apply it.", Some(("$ anastroctl cluster apply", "live on 3 nodes")))}
        <g opacity={d} transform={format!("translate({} {})", (1.0 - d) * 40.0, -lt * 3.0)}>{diff_card(800.0, 130.0, 1000.0, lt)}</g>
        <g opacity={term} transform={format!("translate({} {})", (1.0 - term) * 60.0, -lt * 5.0)}>{terminal(880.0, 470.0, 980.0, 450.0, lt)}</g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Swarm: in close on one thread as it starts subagents, then the camera pulls back until it
// is one window among hundreds, each an agent on its own machine. Then it dives into one of
// them as it starts machines of its own, and pulls back past the whole swarm as every agent
// does the same.

const GRID_C: usize = 24;
const GRID_R: usize = 20;
const CW: f32 = 80.0;
const CH: f32 = 56.0;
const GRID_Y: f32 = -20.0;
const HOME: (usize, usize) = (12, 10);
const CALLOUT: (usize, usize) = (18, 5);
/// Machines each agent starts after the burst, beyond its own. The first thread starts eight
/// and the one we dive into the six in `SPAWNED`, so the count lands on `SWARM_MACHINES`.
const EXTRA: usize = 7;
const HOME_EXTRA: usize = 8;

fn cell_rect((c, r): (usize, usize)) -> [f32; 4] {
    [c as f32 * CW + 4.0, GRID_Y + r as f32 * CH + 4.0, CW - 8.0, CH - 8.0]
}

fn cell_centre(cell: (usize, usize)) -> (f32, f32) {
    let [x, y, w, h] = cell_rect(cell);
    (x + w / 2.0, y + h / 2.0)
}

/// When the cell starts: a wave out from the first thread as the camera pulls back.
fn starts_at((c, r): (usize, usize)) -> f32 {
    let [x, y, _, _] = cell_rect((c, r));
    let [hx, hy, _, _] = cell_rect(HOME);
    let d = ((x - hx).powi(2) + (y - hy).powi(2)).sqrt() / 1100.0;
    PULL_AT + 0.25 + d.powf(0.85) * (SWARM_DROP_AT - PULL_AT) * 1.05 + hash(r * GRID_C + c) * 0.18
}

/// When a cell's `k`th extra machine starts: a wave out from the thread we dove into.
fn machine_at(cell: (usize, usize), k: usize) -> f32 {
    let (x, y) = cell_centre(cell);
    let (cx, cy) = cell_centre(CALLOUT);
    let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
    BURST_AT + 0.05 + d / 2000.0 * 1.6 + hash((cell.1 * GRID_C + cell.0) * 11 + k + 9000) * 0.8 + k as f32 * 0.1
}

/// How many extra machines the cell has by `lt`, and how bright the flash of the first is.
fn extras(cell: (usize, usize), n: usize, lt: f32) -> (usize, f32) {
    let first = machine_at(cell, 0).min(machine_at(cell, 1));
    let count = (0..n).filter(|k| lt >= machine_at(cell, *k)).count();
    let flash = if lt >= first { (1.0 - span(lt, first, 0.6)).powi(2) } else { 0.0 };
    (count, flash)
}

/// A thread window far away: chrome, sidebar, a prompt, streaming lines, a status dot and its
/// machines.
fn mini(i: usize, [x, y, w, h]: [f32; 4], act: f32, extra: usize, flash: f32, lt: f32) -> Svgr<'static> {
    let on = act > 0.0;
    let side = w * 0.2;
    let mx = x + side + 3.0;
    let lines: Vec<Svgr> = (0..4)
        .map(|j| {
            let full = (0.35 + hash(i * 7 + j) * 0.5) * (w - side - 8.0);
            let grow = clamp01((act * 4.0 - j as f32 * 0.6) / 1.0);
            rect(mx, y + 17.0 + j as f32 * 5.0, full * grow, 1.8, 0.9, FG, 0.28)
        })
        .collect();
    let rows: Vec<Svgr> = (0..5).map(|j| rect(x + 2.0, y + 6.0 + j as f32 * 4.5, side * (0.5 + hash(i + j * 3) * 0.4), 1.4, 0.7, FG, 0.18)).collect();
    let more: Vec<Svgr> = (0..extra.min(EXTRA)).map(|k| dot(x + side + 9.8 + k as f32 * 4.6, y + h - 5.0, 1.9, PURPLE, 1.0)).collect();
    let pulse = 0.6 + 0.4 * ((lt * 3.0 + hash(i) * 6.0).sin() * 0.5 + 0.5);
    let glow = if on && act < 1.0 { (1.0 - act) * 0.9 } else { 0.0 };
    let (stroke, edge) = if glow > 0.0 { (GREEN, glow) } else if flash > 0.0 { (PURPLE, flash) } else { (WHITE, 0.0) };
    fframes::svgr!(<g opacity={if on { 1.0 } else { 0.4 }}>
        <rect x={x} y={y} width={w} height={h} rx="3" fill={BG} stroke={stroke} stroke-opacity={0.12 + edge} stroke-width={0.7 + edge} />
        {rect(x, y, w, 1.8, 0.0, "#2b2621", 1.0)}
        {rect(x, y + 1.8, side, h - 1.8, 0.0, CARD, 1.0)}
        {rows}
        {rect(x + w - 4.0 - (w - side) * 0.32, y + 7.0, (w - side) * 0.32, 5.0, 2.0, MESSAGE, 1.0)}
        {lines}
        <circle cx={x + side + 5.0} cy={y + h - 5.0} r="1.6" fill={PURPLE} fill-opacity={if on { 1.0 } else { 0.4 }} />
        {more}
        <circle cx={x + w - 4.5} cy={y + 4.5} r="1.4" fill={if on { GREEN } else { FG_MUTED }} fill-opacity={if on { pulse } else { 0.5 }} />
        {rect(x, y, w, h, 3.0, PURPLE, flash * 0.22)}
    </g>)
}

/// The threads next to the first one, close enough to read while the camera is near.
const NEIGHBOURS: [(&str, &str, &str, &str); 8] = [
    ("billing", "pnpm test --filter billing", "Tests: 212 passed", "Token refresh now goes through the v2 client; updating the webhook handler next."),
    ("search-api", "cargo test -p search-api", "test result: ok. 87 passed", "The legacy JWT verifier is gone; three call sites left in the indexer."),
    ("notifications", "go test ./...", "ok  notifications/internal/push  1.9s", "Service-to-service credentials now come from the SDK's token source."),
    ("payments", "rg -l legacy_auth services/payments", "services/payments/src/session.rs", "Two modules still import the old session type; replacing them now."),
    ("web", "pnpm build", "built in 14.2s", "Login and logout use the new hooks; checking the SSR path."),
    ("ledger", "cargo clippy -p ledger", "Finished `dev` profile in 31s", "Swapped the middleware; clippy is clean. Writing the PR description."),
    ("mobile-api", "pytest tests/auth", "18 passed in 4.11s", "Refresh tokens rotate through the SDK now; adding a test for expiry."),
    ("admin", "pnpm lint --fix", "0 problems", "Moved the admin guard onto the v2 session; one route left."),
];

fn neighbour_side(lt: f32) -> Side {
    Side {
        threads: vec![
            (SWARM_TITLE, Status::Working, 1.0),
            ("Add rate limits to the public API", Status::Working, 1.0),
            ("Fix flaky checkout e2e test", Status::Approval, 1.0),
            ("Upgrade Postgres to 17", Status::Done, 1.0),
            ("Investigate memory spike on gpu1", Status::Age("2h"), 1.0),
        ],
        active: None,
        machines: vec![("auth-gateway", RUNNING, 1.0), ("billing", RUNNING, 1.0), ("search-api", RUNNING, 1.0)],
        machine_count: 5,
        fleet: false,
        t: lt,
    }
}

/// The camera through the swarm: zoom, and the world point at the centre of the frame.
/// Between keys the zoom moves in log space and whichever key is closer in stays put on screen
/// while the frame moves around it, so zooms feel like moving toward or away from something.
fn swarm_camera(lt: f32) -> (f32, f32, f32) {
    let z0 = 1400.0 / (CW - 8.0);
    let home = cell_centre(HOME);
    let call = cell_centre(CALLOUT);
    let (zo, ze) = (0.42, 0.37);
    // Time, zoom, focus, and the easing into the next key: 0 in and out, 1 linear, 2 out.
    let keys: [(f32, f32, f32, f32, u8); 8] = [
        (0.0, z0, home.0, home.1 + 0.2, 0),
        (PULL_AT, z0 * 1.05, home.0, home.1 + 0.2, 0),
        (SWARM_DROP_AT + 0.9, 1.0, 960.0, 540.0, 0),
        (DIVE_AT, 1.03, 960.0, 540.0, 0),
        (DIVE_AT + 1.4, z0, call.0, call.1, 1),
        (BURST_AT, z0 * 1.07, call.0, call.1, 2),
        (BURST_AT + 3.4, zo, 960.0 - 300.0 / zo, 540.0, 1),
        (SWARM_SECONDS + 1.0, ze, 960.0 - 300.0 / ze, 540.0, 1),
    ];
    if lt <= keys[0].0 {
        return (keys[0].1, keys[0].2, keys[0].3);
    }
    let Some(i) = keys.windows(2).position(|w| lt <= w[1].0) else {
        let k = keys[keys.len() - 1];
        return (k.1, k.2, k.3);
    };
    let (a, b) = (keys[i], keys[i + 1]);
    let p = span(lt, a.0, b.0 - a.0);
    let e = match a.4 {
        1 => p,
        2 => ease_out(p),
        _ => ease_in_out(p),
    };
    let z = lerp(a.1.ln(), b.1.ln(), e).exp();
    let (wx, wy) = if a.1 >= b.1 { (a.2, a.3) } else { (b.2, b.3) };
    let sx = lerp((wx - a.2) * a.1, (wx - b.2) * b.1, e);
    let sy = lerp((wy - a.3) * a.1, (wy - b.3) * b.1, e);
    (z, wx - sx / z, wy - sy / z)
}

/// A machine bursting out of the swarm: where it lands, the cell it leaves from, and when.
struct Spark {
    to: (f32, f32),
    from: (f32, f32),
    at: f32,
    seed: usize,
}

/// The machines that burst out past the edge of the grid: the nearest points of a hex lattice
/// around it, ragged at the edge, each launched from the closest cell, nearest first.
fn sparks() -> &'static [Spark] {
    static SPARKS: std::sync::OnceLock<Vec<Spark>> = std::sync::OnceLock::new();
    SPARKS.get_or_init(|| {
        let (gx0, gx1, gy0, gy1) = (0.0, GRID_C as f32 * CW, GRID_Y, GRID_Y + GRID_R as f32 * CH);
        let step = 46.0;
        let mut points: Vec<(f32, f32, f32, usize)> = Vec::new();
        let mut seed = 0;
        for j in -30..=54 {
            let y = j as f32 * step * 0.866;
            for i in -40..=80 {
                let x = i as f32 * step + if j % 2 == 0 { 0.0 } else { step / 2.0 };
                let dx = (gx0 - x).max(x - gx1).max(0.0);
                let dy = (gy0 - y).max(y - gy1).max(0.0);
                let d = (dx * dx + dy * dy).sqrt();
                seed += 1;
                if d < 30.0 {
                    continue;
                }
                points.push((x, y, d + hash(seed) * 160.0, seed));
            }
        }
        points.sort_by(|a, b| a.2.total_cmp(&b.2));
        points.truncate(SWARM_MACHINES - SWARM_THREADS);
        let far = points.last().map(|p| p.2).unwrap_or(1.0);
        points
            .into_iter()
            .map(|(x, y, key, seed)| {
                let c = ((x.clamp(gx0, gx1 - 1.0) - gx0) / CW) as usize;
                let r = ((y.clamp(gy0, gy1 - 1.0) - gy0) / CH) as usize;
                Spark { to: (x, y), from: cell_centre((c, r)), at: BURST_AT + 0.45 + (key / far).powf(1.3) * 2.6 + hash(seed + 77) * 0.3, seed }
            })
            .collect()
    })
}

fn hexagon(cx: f32, cy: f32, r: f32) -> String {
    let mut d = String::new();
    for k in 0..6 {
        let a = std::f32::consts::FRAC_PI_3 * k as f32 + std::f32::consts::FRAC_PI_6;
        d.push_str(&format!("{}{:.1} {:.1}", if k == 0 { "M" } else { "L" }, cx + r * a.cos(), cy + r * a.sin()));
    }
    d.push('Z');
    d
}

fn with_commas(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn swarm(lt: f32) -> Svgr<'static> {
    let [hx, hy, hw, _] = cell_rect(HOME);
    let wk = hw / DESK_W;
    let (z, fx, fy) = swarm_camera(lt);
    let to_screen = |wx: f32, wy: f32| [960.0 + (wx - fx) * z, 540.0 + (wy - fy) * z];
    let spawn_ages = SPAWN_AT.map(|at| lt - at);
    let spawned = spawn_ages.iter().filter(|a| **a >= 0.0).count();

    let mut cells: Vec<Svgr> = Vec::new();
    let mut running = 1;
    let mut machines = 1 + extras(HOME, HOME_EXTRA, lt).0;
    for r in 0..GRID_R {
        for c in 0..GRID_C {
            if (c, r) == HOME || (c, r) == CALLOUT {
                continue;
            }
            let at = starts_at((c, r));
            let (extra, flash) = extras((c, r), EXTRA, lt);
            if lt >= at {
                running += 1;
                machines += 1 + extra;
            }
            let rect_ = cell_rect((c, r));
            let [sx, sy] = to_screen(rect_[0], rect_[1]);
            let (sw, sh) = (rect_[2] * z, rect_[3] * z);
            if sx > 1940.0 || sy > 1100.0 || sx + sw < -20.0 || sy + sh < -20.0 {
                continue;
            }
            let near = |o: (usize, usize)| c.abs_diff(o.0) <= 1 && r.abs_diff(o.1) <= 1;
            let full = if near(HOME) || near(CALLOUT) { clamp01((z - 2.5) / 2.0) } else { 0.0 };
            if full < 1.0 {
                cells.push(fframes::svgr!(<g opacity={1.0 - full}>{mini(r * GRID_C + c, rect_, ease_out(span(lt, at, 0.45)), extra, flash, lt)}</g>));
            }
            if full > 0.0 {
                let n = (r * 3 + c) % NEIGHBOURS.len();
                let (svc, cmd, out, reply) = NEIGHBOURS[n];
                let title = format!("{svc}: move to auth v2");
                let prompt = format!("Migrate {svc} to the new auth SDK and open a PR.");
                let body = app(DESK_H, &neighbour_side(lt), thread_live(DESK_W - SIDEBAR_W, DESK_H, lt + n as f32 * 3.0, &title, &prompt, cmd, out, reply));
                cells.push(fframes::svgr!(<g opacity={full}>{window(&format!("n{c}-{r}"), rect_[0], rect_[1], DESK_W, DESK_H, wk, Chrome::Desktop, body)}</g>));
            }
        }
    }

    // The thread we dive into, starting machines of its own.
    let call_at = starts_at(CALLOUT);
    if lt >= call_at {
        running += 1;
        machines += 1 + spawned;
    }
    let [cx, cy, cw, ch] = cell_rect(CALLOUT);
    let call_full = clamp01((z - 1.5) / 1.5);
    let mut call_machines = vec![("billing-317", RUNNING, 1.0)];
    for ((name, _, _), age) in SPAWNED.iter().zip(spawn_ages) {
        call_machines.push((*name, if age >= 0.7 { RUNNING } else { AMBER }, ease_out(clamp01(age / 0.35))));
    }
    let call_side = Side {
        threads: vec![(MACHINES_TITLE, Status::Working, 1.0), ("Add rate limits to the public API", Status::Working, 1.0), ("Upgrade Postgres to 17", Status::Done, 1.0)],
        active: Some(0),
        machines: call_machines,
        machine_count: 1 + spawned,
        fleet: false,
        t: lt,
    };
    let call_flash = spawn_ages.iter().map(|a| if *a >= 0.0 { 1.0 - span(*a, 0.0, 0.8) } else { 0.0 }).fold(0.0, f32::max);
    let focus = fframes::svgr!(<g>
        <g opacity={call_full}>{window("machines", cx, cy, DESK_W, DESK_H, wk, Chrome::Desktop, app(DESK_H, &call_side, thread_machines(DESK_W - SIDEBAR_W, DESK_H, lt, spawn_ages)))}</g>
        <g opacity={1.0 - call_full}>{mini(CALLOUT.1 * GRID_C + CALLOUT.0, [cx, cy, cw, ch], ease_out(span(lt, call_at, 0.45)), spawned, call_flash, lt)}</g>
    </g>);

    let side = Side {
        threads: vec![
            (SWARM_TITLE, Status::Working, 1.0),
            ("Add rate limits to the public API", Status::Working, 1.0),
            ("Fix flaky checkout e2e test", Status::Approval, 1.0),
            ("Upgrade Postgres to 17", Status::Done, 1.0),
            ("Investigate memory spike on gpu1", Status::Age("2h"), 1.0),
        ],
        active: Some(0),
        machines: vec![("auth-gateway", RUNNING, 1.0), ("billing", RUNNING, 1.0), ("search-api", RUNNING, 1.0)],
        machine_count: 5,
        fleet: false,
        t: lt,
    };
    let reveal = [ease_out(span(lt, PROMPT_AT - 0.2, 0.5)), ease_out(span(lt, PROMPT_AT + 0.4, 0.4)), ease_out(span(lt, PROMPT_AT + 0.8, 0.5))];
    let subs = SUB_AT.map(|at| ease_out(span(lt, at, 0.5)));
    let home_full = clamp01((z - 1.5) / 1.5) * if lt < DIVE_AT { 1.0 } else { 0.0 };
    let (home_extra, home_flash) = extras(HOME, HOME_EXTRA, lt);
    let home = fframes::svgr!(<g>
        <g opacity={home_full}>{window("swarm", hx, hy, DESK_W, DESK_H, wk, Chrome::Desktop, app(DESK_H, &side, thread_swarm(DESK_W - SIDEBAR_W, DESK_H, lt, reveal, subs, 0)))}</g>
        <g opacity={1.0 - home_full}>{mini(HOME.1 * GRID_C + HOME.0, cell_rect(HOME), 1.0, home_extra, home_flash, lt)}</g>
    </g>);

    // Every agent's machines bursting out past the edge of the swarm.
    let mut burst: Vec<Svgr> = Vec::new();
    if lt >= BURST_AT {
        let r = (12.0 * z).max(2.5);
        for s in sparks() {
            if lt < s.at {
                continue;
            }
            let age = lt - s.at;
            let q = ease_out(span(age, 0.0, 0.7));
            let [px, py] = to_screen(lerp(s.from.0, s.to.0, q), lerp(s.from.1, s.to.1, q));
            if px < -30.0 || px > 1950.0 || py < -30.0 || py > 1110.0 {
                continue;
            }
            if q < 1.0 {
                let q0 = ease_out(span(age - 0.14, 0.0, 0.7));
                let [tx, ty] = to_screen(lerp(s.from.0, s.to.0, q0), lerp(s.from.1, s.to.1, q0));
                burst.push(fframes::svgr!(<line x1={tx} y1={ty} x2={px} y2={py} stroke={PURPLE} stroke-width={(r * 0.35).max(1.2)} stroke-linecap="round" stroke-opacity={0.6 * (1.0 - q)} />));
            }
            let twinkle = 0.55 + 0.3 * (lt * 2.2 + hash(s.seed) * 6.3).sin();
            let flash = 1.0 - span(age, 0.5, 0.5);
            let grow = 0.6 + 0.4 * q;
            burst.push(fframes::svgr!(<path d={hexagon(px, py, r * grow)} fill={PURPLE} fill-opacity={lerp(twinkle, 1.0, flash)} />));
            if flash > 0.0 && q > 0.6 {
                burst.push(fframes::svgr!(<path d={hexagon(px, py, r * 0.55)} fill={WHITE} fill-opacity={flash * 0.8} />));
            }
        }
    }

    // The counts: agents until the dive, then machines after the burst.
    let hud = ease_out(span(lt, PULL_AT + 0.3, 0.8)) * (1.0 - ease_in_out(span(lt, DIVE_AT - 0.2, 0.5)));
    let hud2 = ease_out(span(lt, BURST_AT + 0.4, 0.8));
    let card = |a: f32, label: &'static str, value: String, detail: String| {
        let vw = tw(&value, 26.0, 600);
        fframes::svgr!(<g opacity={a} transform={format!("translate(1500 {}) scale(1.35)", 60.0 - (1.0 - a) * 20.0)}>
            {rect(0.0, 0.0, 280.0, 84.0, 12.0, CARD, 0.92)}
            {outline(0.0, 0.0, 280.0, 84.0, 12.0, WHITE, 0.1)}
            {sans_o(16.0, 28.0, label, 12.0, 400, FG_MUTED, 1.0)}
            {sans(16.0, 60.0, value, 26.0, 600, FG)}
            {sans_o(20.0 + vw, 60.0, detail, 12.0, 400, FG_MUTED, 1.0)}
        </g>)
    };
    let hud_el = if hud > 0.0 { card(hud, "Agents running", format!("{running}"), "each on its own machine".to_string()) } else { Svgr::empty() };
    let hud2_el = if hud2 > 0.0 { card(hud2, "Machines running", with_commas(machines), format!("for {running} agents")) } else { Svgr::empty() };

    let call = ease_out(span(lt, CALLOUT_AT, 0.6)) * (1.0 - ease_in_out(span(lt, DIVE_AT - 0.1, 0.4)));
    let [csx, csy] = to_screen(cx, cy);
    let callout = if call > 0.0 {
        let px = csx - 18.0 - 380.0;
        let py = csy + ch * z / 2.0 - 52.0;
        fframes::svgr!(<g opacity={call}>
            <rect x={csx - 3.0} y={csy - 3.0} width={cw * z + 6.0} height={ch * z + 6.0} rx="5" fill="none" stroke={GREEN} stroke-width="2" />
            <g transform={format!("translate({} {py})", px + (1.0 - call) * 16.0)}>
                <rect x="0" y="0" width="380" height="104" rx="10" fill={POPOVER} filter="url(#soft)" />
                {outline(0.0, 0.0, 380.0, 104.0, 10.0, WHITE, 0.1)}
                {icon("hexagon", 18.0, 18.0, 18.0, PURPLE)}
                {txt(46.0, 33.0, "billing-317", 17.0, 500, FG, 1.0, "start", MONO)}
                {sans_o(52.0 + mw("billing-317", 17.0), 33.0, "· running on gpu1", 16.0, 400, FG_MUTED, 1.0)}
                {dot(354.0, 27.0, 5.0, RUNNING, 1.0)}
                {sans_o(18.0, 62.0, "2 CPU · 4 GiB · 20 GiB", 15.0, 400, FG_MUTED, 1.0)}
                {spinning("circle-dashed", 18.0, 74.0, 16.0, INFO_FG, lt)}
                {sans(42.0, 88.0, "Working · Swap token refresh to auth v2", 15.0, 500, INFO_FG)}
            </g>
        </g>)
    } else {
        Svgr::empty()
    };

    let landed = SWARM_DROP_AT - 0.5;
    let gone = 1.0 - ease_in_out(span(lt, DIVE_AT - 0.2, 0.6));
    let first = if gone > 0.0 {
        fframes::svgr!(<g opacity={gone}>
            <rect x="0" y="0" width="1100" height="1080" fill="url(#scrim)" opacity={ease_in_out(span(lt, landed, 1.0))} />
            {feature_text(lt - landed - 0.45, 330.0, 3, "swarm", &["Hundreds of agents.", "One machine each."], "Fan one task out to as many agents as it needs. Each runs in its own microVM, with its own disk and network.", Some(("$ anastroctl machine list | wc -l", "480")))}
        </g>)
    } else {
        Svgr::empty()
    };
    let landed2 = BURST_AT + 1.4;
    let second = if lt > landed2 - 0.6 {
        fframes::svgr!(<g>
            <rect x="0" y="0" width="1100" height="1080" fill="url(#scrim)" opacity={ease_in_out(span(lt, landed2 - 0.5, 1.0))} />
            {feature_text(lt - landed2, 280.0, 3, "swarm", &["One microVM each,", "then as many more", "as it needs."], "Agents start their own machines when the work calls for it: a database, shards for a slow test suite, a Mac for the iOS build.", Some(("$ anastroctl machine list | wc -l", "3840")))}
        </g>)
    } else {
        Svgr::empty()
    };
    fframes::svgr!(<g>
        <g transform={format!("translate(960 540) scale({z}) translate({} {})", -fx, -fy)}>
            {cells}
            {home}
            {focus}
        </g>
        {burst}
        {hud_el}
        {hud2_el}
        {callout}
        {first}
        {second}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Anywhere: the same threads in a browser, the desktop app and the phone; an approval goes
// out to the phone and is answered there.

fn anywhere(lt: f32) -> Svgr<'static> {
    let notify = ease_out(span(lt, NOTIFY_AT, 0.55)) * (1.0 - ease_in_out(span(lt, NOTIFY_AT + 1.2, 0.45)));
    let tap = if lt >= APPROVE_AT { span(lt, APPROVE_AT, 0.6) } else { 0.0 };
    let approved = ease_in_out(span(lt, APPROVE_AT + 0.25, 0.5));
    let thread_status = if approved > 0.5 { Status::Working } else { Status::Approval };
    let side = |fleet: bool, active: Option<usize>| Side {
        threads: vec![
            (SWARM_TITLE, thread_status, 1.0),
            ("Add rate limits to the public API", Status::Working, 1.0),
            ("Fix flaky checkout e2e test", Status::Working, 1.0),
            ("Upgrade Postgres to 17", Status::Done, 1.0),
            ("Investigate memory spike on gpu1", Status::Age("2h"), 1.0),
        ],
        active,
        machines: vec![("auth-gateway", RUNNING, 1.0), ("billing", RUNNING, 1.0), ("search-api", RUNNING, 1.0)],
        machine_count: 13,
        fleet,
        t: lt,
    };
    let e = DEVICE_AT.map(|at| ease_out(span(lt, at - 0.5, 1.3)));
    let drift = |i: usize| -lt * [5.0, 10.0, 18.0][i];
    let lift = |i: usize| (1.0 - e[i]) * 90.0;

    let browser = window("web", 110.0 + drift(0), 520.0 + lift(0), DESK_W, DESK_H, 0.5, Chrome::Browser("127.0.0.1:7480/fleet"), app(DESK_H, &side(true, None), fleet(DESK_W - SIDEBAR_W, 100.0)));
    let desktop = window("desk", 640.0 + drift(1), 300.0 + lift(1), DESK_W, DESK_H, 0.68, Chrome::Desktop, app(DESK_H, &side(false, Some(0)), thread_approval(DESK_W - SIDEBAR_W, DESK_H, lt, approved)));
    let handset = phone(1512.0 + drift(2), 200.0 + lift(2), 0.82, notify, tap, approved);

    let head = ease_out(span(lt, -0.4, 1.0));
    let lines: Vec<Svgr> = ["Steer them", "from anywhere."]
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let p = ease_out(span(lt, -0.25 + i as f32 * 0.14, 1.0));
            let base = 250.0 + i as f32 * 74.0;
            let id = format!("any-{i}");
            fframes::svgr!(<g>
                <clipPath id={id.clone()}><rect x="100" y={base - 66.0} width="900" height="86" /></clipPath>
                <g clip-path={format!("url(#{id})")}>
                    <text x="120" y={base + (1.0 - p) * 90.0} font-family={SANS} font-weight="300" font-size="66" letter-spacing="-2.2" fill={INK}>{*line}</text>
                </g>
            </g>)
        })
        .collect();
    let sub = ease_out(span(lt, 0.25, 0.9));
    fframes::svgr!(<g>
        <g opacity={head}>{section_mark(120.0, 150.0, 4, 4, "anywhere")}</g>
        {lines}
        <g opacity={sub} transform={format!("translate(0 {})", (1.0 - sub) * 18.0)}>
            <text x="120" y="400" font-family={SANS} font-size="26" fill={MUTED}>"Web, desktop and iPhone,"</text>
            <text x="120" y="439" font-family={SANS} font-size="26" fill={MUTED}>"on the same threads."</text>
        </g>
        <g opacity={e[0]}>{browser}</g>
        <g opacity={e[1]}>{desktop}</g>
        <g opacity={e[2]}>{handset}</g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// End: back up toward the light; the mark, the name, and where to get it.

fn end(lt: f32) -> Svgr<'static> {
    let legs = ease_in_out(span(lt, -0.5, 1.3));
    let bar = ease_in_out(span(lt, 0.4, 0.7));
    let size = 170.0;
    let my = 225.0 + (lt * 1.1).sin() * 4.0;
    let line = ease_out(span(lt, END_WORD_AT + 0.6, 1.0));
    let links = ease_out(span(lt, END_LINK_AT, 1.0));
    fframes::svgr!(<g>
        {mark(960.0 - size / 2.0, my, size, legs, bar, MARK_COLORS)}
        {kinetic_word("end", "Anastro", 960.0, 560.0, 130.0, -4.5, lt - END_WORD_AT)}
        <g opacity={line} transform={format!("translate(0 {})", (1.0 - line) * 14.0)}>
            <text x="960" y="632" text-anchor="middle" font-family={SANS} font-size="36" fill={INK} fill-opacity="0.88">"The cluster OS for your coding agents."</text>
        </g>
        <g opacity={links} transform={format!("translate(0 {})", (1.0 - links) * 14.0)}>
            <text x="960" y="770" text-anchor="middle" font-family={MONO} font-size="34" fill={INK}>"anastro.dev"</text>
            <text x="960" y="822" text-anchor="middle" font-family={MONO} font-size="22" fill={MUTED}>"github.com/leftshiftlabs/anastro"</text>
            <text x="960" y="900" text-anchor="middle" font-family={SANS} font-size="20" fill={MUTED}>"open source · AGPL-3.0 · x86_64 + aarch64"</text>
        </g>
    </g>)
}
