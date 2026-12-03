//! The nine scenes: the mark, threads and rewinding, machines, git-ops, the security layers,
//! credentials, scaling out, where to work from, and the end card. Their lengths and events
//! are in `timing.rs`.
use crate::timing::*;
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
        Scenes::from(vec![&Open as &dyn Scene, &Thread, &Machines, &GitOps, &Security, &Keys, &Scale, &Apps, &End])
    }

    fn render_frame<'a>(&'a self, frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
        fframes::svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width={WIDTH} height={HEIGHT} viewBox="0 0 1920 1080">
                {defs()}
                {backdrop(frame.seconds())}
                {ctx.render_scenes(&frame)}
            </svg>
        )
    }
}

/// Deep water, a glow of kelp coming up from below, and the fluted glass over all of it.
fn backdrop(t: f32) -> Svgr<'static> {
    let drift = (t * 0.35).sin() * 60.0;
    fframes::svgr!(<g>
        <rect width="1920" height="1080" fill={KELP_0} />
        <ellipse cx={1180.0 + drift} cy="1180" rx="1300" ry="620" fill="url(#glow)" />
        <ellipse cx={300.0 - drift} cy="-120" rx="900" ry="340" fill="url(#glow)" opacity="0.45" />
        <rect width="1920" height="1080" fill="url(#fluted)" opacity="0.55" />
    </g>)
}

macro_rules! scene {
    ($name:ident, $seconds:expr, $body:expr) => {
        #[derive(Debug)]
        pub struct $name;
        impl Scene for $name {
            fn duration(&self) -> Duration<'_> {
                Duration::Seconds($seconds)
            }
            fn render_frame<'a>(&'a self, frame: Frame, _ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
                $body(frame.seconds())
            }
        }
    };
}

scene!(Open, OPEN_SECONDS, open);
scene!(Thread, THREAD_SECONDS, thread);
scene!(Machines, MACHINES_SECONDS, machines);
scene!(GitOps, GITOPS_SECONDS, gitops);
scene!(Security, SECURITY_SECONDS, security);
scene!(Keys, KEYS_SECONDS, keys);
scene!(Scale, SCALE_SECONDS, scale);
scene!(Apps, APPS_SECONDS, apps);
scene!(End, END_SECONDS, end);

// ---------------------------------------------------------------------------------------------
// Curves.

type Cubic = [[f32; 2]; 4];

fn bez(p: &Cubic, u: f32) -> [f32; 2] {
    let v = 1.0 - u;
    let (a, b, c, d) = (v * v * v, 3.0 * v * v * u, 3.0 * v * u * u, u * u * u);
    [a * p[0][0] + b * p[1][0] + c * p[2][0] + d * p[3][0], a * p[0][1] + b * p[1][1] + c * p[2][1] + d * p[3][1]]
}

fn bez_len(p: &Cubic) -> f32 {
    let mut len = 0.0;
    let mut last = p[0];
    for i in 1..=48 {
        let q = bez(p, i as f32 / 48.0);
        len += ((q[0] - last[0]).powi(2) + (q[1] - last[1]).powi(2)).sqrt();
        last = q;
    }
    len
}

fn bez_d(p: &Cubic) -> String {
    format!("M{} {} C{} {} {} {} {} {}", p[0][0], p[0][1], p[1][0], p[1][1], p[2][0], p[2][1], p[3][0], p[3][1])
}

/// The part of the curve between `u0` and `u1`, as a polyline.
fn bez_part(p: &Cubic, u0: f32, u1: f32) -> String {
    let mut d = String::new();
    for i in 0..=16 {
        let q = bez(p, lerp(u0, u1, i as f32 / 16.0));
        d.push_str(&format!("{}{} {} ", if i == 0 { "M" } else { "L" }, q[0], q[1]));
    }
    d
}

/// Splits a cubic at its middle.
fn halves(p: &Cubic) -> (Cubic, Cubic) {
    let mid = |a: [f32; 2], b: [f32; 2]| [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    let (ab, bc, cd) = (mid(p[0], p[1]), mid(p[1], p[2]), mid(p[2], p[3]));
    let (abc, bcd) = (mid(ab, bc), mid(bc, cd));
    let m = mid(abc, bcd);
    ([p[0], ab, abc, m], [p[3], cd, bcd, m])
}

/// A curve drawn from its start, `grow` of the way along.
fn grown(p: &Cubic, grow: f32, color: &'static str, width: f32, opacity: f32) -> Svgr<'static> {
    if grow <= 0.0 {
        return Svgr::empty();
    }
    let len = bez_len(p) + 2.0;
    fframes::svgr!(<path d={bez_d(p)} fill="none" stroke={color} stroke-width={width} stroke-linecap="round" stroke-opacity={opacity} stroke-dasharray={format!("{len} {len}")} stroke-dashoffset={len * (1.0 - grow)} />)
}

/// An agent's hypha and a machine's growing toward each other along `p`, and the bridge
/// where they fuse. `grow` runs both strands, `fuse` the bridge.
fn hypha(p: &Cubic, grow: f32, fuse: f32, strand_opacity: f32) -> Svgr<'static> {
    let (a, m) = halves(p);
    let bridge = if fuse > 0.0 {
        let half = 0.09 * fuse.min(1.0);
        fframes::svgr!(<path d={bez_part(p, 0.5 - half, 0.5 + half)} fill="none" stroke={INK} stroke-width="5" stroke-linecap="round" opacity={clamp01(fuse * 2.0)} />)
    } else {
        Svgr::empty()
    };
    fframes::svgr!(<g>
        {grown(&a, grow, AGENT, 2.6, strand_opacity)}
        {grown(&m, grow, MACHINE, 2.6, strand_opacity)}
        {bridge}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Open: the mark grows, the name, the line, and the landing's network band underneath.

/// The landing hero's three lanes (sites/landing/src/components/network.tsx), 1100x240.
const LANES: [(&str, &str, &str); 3] = [
    ("M-10 52 C120 62 220 42 330 72 C400 90 450 82 520 86", "M1110 62 C980 74 880 52 770 78 C700 94 640 84 580 86", "M520 86 C540 90 560 82 580 86"),
    ("M-10 132 C110 122 200 152 310 142 C390 134 450 128 515 132", "M1110 142 C990 130 900 156 790 144 C710 136 650 130 585 132", "M515 132 C540 128 560 136 585 132"),
    ("M-10 206 C130 201 230 221 340 201 C410 189 460 197 505 197", "M1110 211 C970 205 880 223 760 203 C690 191 640 197 595 197", "M505 197 C540 201 560 193 595 197"),
];

fn network_band(t: f32, y: f32, h: f32, grow_at: f32, fuse_at: f32) -> Svgr<'static> {
    let sx = 1920.0 / 1100.0;
    let sy = h / 240.0;
    let lanes: Vec<Svgr> = LANES
        .iter()
        .enumerate()
        .map(|(i, (agent, machine, bridge))| {
            let grow = ease_out(span(t, grow_at + i as f32 * 0.12, 1.4));
            let fuse = ease_out(span(t, fuse_at + i as f32 * BEAT / 2.0, 0.45));
            let len = 700.0;
            fframes::svgr!(<g>
                <path d={*agent} stroke={AGENT} stroke-width="2" stroke-opacity={lerp(0.5, 1.0, fuse)} stroke-dasharray={format!("{len} {len}")} stroke-dashoffset={len * (1.0 - grow)} />
                <path d={*machine} stroke={MACHINE} stroke-width="2" stroke-opacity={lerp(0.5, 1.0, fuse)} stroke-dasharray={format!("{len} {len}")} stroke-dashoffset={len * (1.0 - grow)} />
                <path d={*bridge} stroke={INK} stroke-width="3.4" stroke-dasharray="80 80" stroke-dashoffset={80.0 * (1.0 - fuse)} opacity={clamp01(fuse * 3.0)} />
            </g>)
        })
        .collect();
    fframes::svgr!(<g>
        <rect x="0" y={y} width="1920" height={h} fill="url(#band)" />
        <g transform={format!("translate(0 {y}) scale({sx} {sy})")} fill="none" stroke-linecap="round">{lanes}</g>
        <rect x="0" y={y} width="1920" height={h} fill="url(#fluted)" />
        <path d={format!("M0 {y} H1920")} stroke={RULE} stroke-width="1.5" />
    </g>)
}

fn open(t: f32) -> Svgr<'static> {
    let legs = ease_out(span(t, OPEN_LEGS_AT, OPEN_LEGS_FOR));
    let bar = spring(t, OPEN_BAR_AT);
    let flash = if t >= OPEN_BAR_AT { (1.0 - span(t, OPEN_BAR_AT, 0.9)) * 0.55 } else { 0.0 };
    let word = ease_out(span(t, OPEN_WORD_AT, 0.7));
    let line = ease_out(span(t, OPEN_LINE_AT, 0.7));
    let band = ease_out(span(t, 0.2, 1.2));
    let out = 1.0 - ease_in_out(span(t, OPEN_SECONDS - 0.4, 0.4));
    let zoom = 1.0 + 0.012 * t;
    fframes::svgr!(<g opacity={out * ease_out(span(t, 0.0, 0.3))}>
        <g transform={format!("translate(960 430) scale({zoom}) translate(-960 -430)")}>
            <circle cx="960" cy="300" r="240" fill="url(#spot)" opacity={flash} />
            {mark(960.0 - 115.0, 300.0 - 125.0, 230.0, legs, bar, MARK_COLORS)}
            <g opacity={word} transform={format!("translate(0 {})", (1.0 - word) * 22.0)}>
                <text x="960" y="580" text-anchor="middle" font-family={SANS} font-weight="300" font-size="136" letter-spacing="-4.8" fill={INK}>"Anastro"</text>
            </g>
            <g opacity={line} transform={format!("translate(0 {})", (1.0 - line) * 16.0)}>
                <text x="960" y="656" text-anchor="middle" font-family={SANS} font-size="38" fill={INK} fill-opacity="0.82">"Coding agents on hardware you own."</text>
            </g>
        </g>
        <g transform={format!("translate(0 {})", (1.0 - band) * 220.0)}>
            {network_band(t, 830.0, 250.0, 0.4, OPEN_BAR_AT)}
        </g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Thread: the landing's thread demo, played out.

enum Row {
    You(&'static str, bool),
    Agent(&'static str),
    Tool { tool: &'static str, command: &'static str, running: &'static str, result: &'static str, snapshot: &'static str, ok: bool },
}

const ROWS: [Row; 7] = [
    Row::You(ASK_TEXT, false),
    Row::Tool { tool: "machine_create", command: "auth-repro  github:acme/envs#node", running: "booting", result: "running on cp2", snapshot: "e01b", ok: false },
    Row::Tool { tool: "bash", command: "pnpm test auth --repeat 50", running: "running", result: "5 failed, 45 passed", snapshot: "7d90", ok: false },
    Row::You(STEER_TEXT, true),
    Row::Agent("Expiry is checked against a clock read before the request is sent, so a token issued in the same second can count as expired. I'll compare against the response time instead."),
    Row::Tool { tool: "bash", command: "git apply clock-skew.patch && pnpm test auth --repeat 50", running: "running", result: "50 passed", snapshot: "c41e", ok: true },
    Row::Agent("Fixed: the test passed 50 runs in a row."),
];
/// The row the thread is rolled back to.
const HEAD: usize = 2;

const PX: f32 = 760.0;
const PY: f32 = 140.0;
const PW: f32 = 1060.0;
const PH: f32 = 800.0;
const CX: f32 = PX + 150.0;
const CW: f32 = PW - 150.0 - 30.0;
const TEXT_SIZE: f32 = 23.0;
const LINE_H: f32 = 32.0;
const ROW_GAP: f32 = 14.0;
const NOTICE_H: f32 = 60.0;

fn row_lines(row: &Row) -> Vec<String> {
    match row {
        Row::You(text, _) | Row::Agent(text) => wrap(text, TEXT_SIZE, 400, CW - 30.0),
        Row::Tool { .. } => Vec::new(),
    }
}

fn row_height(row: &Row) -> f32 {
    match row {
        Row::Tool { .. } => 74.0,
        // A steered message's label takes two lines.
        Row::You(_, true) => (row_lines(row).len() as f32 * LINE_H + 6.0).max(58.0),
        _ => row_lines(row).len() as f32 * LINE_H + 6.0,
    }
}

/// Each row's top, how far it has appeared, and how far it has gone onto the side branch.
fn layout(t: f32) -> Vec<(f32, f32, f32)> {
    let rolled = ease_in_out(span(t, ROLLBACK_AT + 0.05, 0.6));
    let mut y = PY + 92.0;
    let mut out = Vec::new();
    for (i, row) in ROWS.iter().enumerate() {
        let appear = ease_out(span(t, ROW_AT[i], 0.35));
        let branch = if i > HEAD { rolled } else { 0.0 };
        if i == HEAD + 1 {
            y += NOTICE_H * rolled;
        }
        out.push((y, appear, branch));
        y += (row_height(row) + ROW_GAP) * appear;
    }
    out
}

fn thread(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, THREAD_SECONDS);
    let steer_text = ease_out(span(t, 0.15, 0.5)) * (1.0 - ease_in_out(span(t, REWIND_TITLE_AT - 0.35, 0.35)));
    let rewind_text = ease_out(span(t, REWIND_TITLE_AT, 0.5));
    let panel = ease_out(span(t, 0.1, 0.6));
    fframes::svgr!(<g opacity={a}>
        {feature_text(steer_text, 1, "threads", &["Steer agents", "in threads."], "Talk to an agent while it works. Approve its commands, fork it, or hand it to another model mid-thread.")}
        {feature_text(rewind_text, 2, "snapshots", &["Rewind a thread,", "files and all."], "Every command that changes files snapshots the machine's workspace. Roll back, and the files go back too.")}
        <g opacity={panel} transform={format!("translate({} 0)", (1.0 - panel) * 60.0)}>
            {thread_panel(t)}
        </g>
    </g>)
}

fn thread_panel(t: f32) -> Svgr<'static> {
    let rows = layout(t);
    let rolled_back = t >= ROLLBACK_AT + 0.1;
    let snapshot = if rolled_back {
        "7d90"
    } else {
        ROWS.iter()
            .enumerate()
            .filter(|(i, _)| t >= ROW_DONE_AT[*i])
            .filter_map(|(_, r)| if let Row::Tool { snapshot, .. } = r { Some(*snapshot) } else { None })
            .last()
            .unwrap_or("")
    };
    let working = t >= ASK_SENT_AT && t < ROW_DONE_AT[6];
    let pulse = if working { 0.55 + 0.45 * (t * 6.0).sin().abs() } else { 1.0 };
    let pill_text = if snapshot.is_empty() { "auth-repro".to_string() } else { format!("auth-repro  {snapshot}") };
    let pw = mw(&pill_text, 16.0) + 52.0;
    let pill_x = PX + PW - 28.0 - pw;
    let swap = if rolled_back { 1.0 - span(t, ROLLBACK_AT + 0.1, 0.8) } else { 0.0 };

    let drawn: Vec<Svgr> = ROWS.iter().enumerate().map(|(i, row)| draw_row(t, i, row, rows[i])).collect();

    // The notice where the side branch starts.
    let rolled = ease_in_out(span(t, ROLLBACK_AT + 0.05, 0.6));
    let notice = if rolled > 0.0 {
        let y = rows[HEAD + 1].0 - NOTICE_H * rolled;
        let bx = PX + PW - 30.0 - 150.0;
        fframes::svgr!(<g opacity={rolled}>
            <path d={format!("M{} {} V{}", PX + 30.0, y + 6.0, rows[ROWS.len() - 1].0 + row_height(&ROWS[ROWS.len() - 1]))} stroke={MACHINE} stroke-width="2.5" stroke-dasharray="7 7" />
            <text x={PX + 52.0} y={y + 34.0} font-family={SANS} font-size="20" fill={MUTED}>"Rolled back to "<tspan font-family={MONO} fill={INK}>"7d90"</tspan>". These 4 steps stay on a side branch."</text>
            <rect x={bx} y={y + 8.0} width="150" height="38" fill={PANEL} stroke={RULE} stroke-width="1.5" />
            <text x={bx + 75.0} y={y + 33.0} text-anchor="middle" font-family={SANS} font-size="19" fill={INK}>"Roll forward"</text>
        </g>)
    } else {
        Svgr::empty()
    };

    // The pointer goes for the row to roll back to and clicks "Roll back here".
    let link_y = rows[HEAD].0 + 50.0;
    let hover = ease_out(span(t, POINTER_AT_ROW - 0.25, 0.25)) * (1.0 - span(t, ROLLBACK_AT + 0.05, 0.2));
    let link = if hover > 0.0 {
        fframes::svgr!(<g opacity={hover}>
            <text x={PX + 28.0} y={link_y} font-family={SANS} font-size="17" fill={AGENT} text-decoration="underline">"Roll back here"</text>
        </g>)
    } else {
        Svgr::empty()
    };
    let [x, y] = track(t, &[(POINTER_IN_AT, [1560.0, 1010.0]), (POINTER_AT_ROW, [PX + 92.0, link_y - 4.0]), (ROLLBACK_AT + 0.5, [PX + 92.0, link_y - 4.0]), (ROLLBACK_AT + 1.3, [PX + 300.0, link_y - 40.0])]);
    let pointer_a = ease_out(span(t, POINTER_IN_AT, 0.3)) * (1.0 - span(t, ROLLBACK_AT + 0.9, 0.4));
    let pressed = (t - ROLLBACK_AT).abs() < 0.09;
    let ripple = if t >= ROLLBACK_AT && t < ROLLBACK_AT + 0.5 {
        let p = ease_out(span(t, ROLLBACK_AT, 0.5));
        fframes::svgr!(<circle cx={x} cy={y} r={8.0 + 30.0 * p} fill={AGENT} fill-opacity={0.25 * (1.0 - p)} stroke={AGENT} stroke-opacity={0.7 * (1.0 - p)} stroke-width="2" />)
    } else {
        Svgr::empty()
    };
    let cursor = if pointer_a > 0.0 {
        fframes::svgr!(<g opacity={pointer_a}>{ripple}{pointer(x, y, pressed)}</g>)
    } else {
        Svgr::empty()
    };

    fframes::svgr!(<g>
        <rect x={PX} y={PY} width={PW} height={PH} fill={PANEL} stroke={RULE} stroke-width="1.5" filter="url(#shadow)" />
        <path d={format!("M{PX} {} H{}", PY + 66.0, PX + PW)} stroke={RULE} stroke-width="1.5" />
        <text x={PX + 28.0} y={PY + 42.0} font-family={SANS} font-weight="500" font-size="24" fill={INK}>"Fix the flaky auth test"</text>
        <rect x={pill_x} y={PY + 17.0} width={pw} height="32" rx="16" fill={AGENT} fill-opacity={0.25 * swap} stroke={INK} stroke-opacity="0.35" stroke-width="1.5" />
        <circle cx={pill_x + 20.0} cy={PY + 33.0} r="5" fill={AGENT} opacity={pulse} />
        <text x={pill_x + 34.0} y={PY + 39.0} font-family={MONO} font-size="16" fill={MUTED}>{pill_text}</text>
        {drawn}
        {notice}
        {link}
        {composer(t)}
        {cursor}
    </g>)
}

fn draw_row(t: f32, i: usize, row: &Row, (y, appear, branch): (f32, f32, f32)) -> Svgr<'static> {
    if appear <= 0.0 {
        return Svgr::empty();
    }
    let opacity = appear * lerp(1.0, 0.5, branch);
    let lift = (1.0 - appear) * 12.0;
    let who = if matches!(row, Row::You(..)) { "you" } else { "agent" };
    let steered = if let Row::You(_, true) = row {
        fframes::svgr!(<text x={PX + 28.0 + 24.0 * branch} y={y + 46.0} font-family={MONO} font-size="14" fill={AGENT}>"steered"</text>)
    } else {
        Svgr::empty()
    };
    let indent = 24.0 * branch;
    let body = match row {
        Row::You(..) | Row::Agent(_) => {
            // The agent's explanation streams in; everything else lands whole.
            let lines = row_lines(row);
            let total: usize = lines.iter().map(|l| l.chars().count()).sum();
            let shown = if matches!(row, Row::Agent(_)) && i == 4 {
                (total as f32 * span(t, ROW_AT[i], ROW_DONE_AT[i] - ROW_AT[i])) as usize
            } else {
                total
            };
            let mut left = shown;
            let texts: Vec<Svgr> = lines
                .into_iter()
                .enumerate()
                .map(|(k, line)| {
                    let n = line.chars().count().min(left);
                    left -= n;
                    let text = prefix(&line, n);
                    fframes::svgr!(<text x={CX + indent} y={y + 24.0 + k as f32 * LINE_H} font-family={SANS} font-size={TEXT_SIZE} fill={INK}>{text}</text>)
                })
                .collect();
            fframes::svgr!(<g>{texts}</g>)
        }
        Row::Tool { tool, command, running, result, snapshot, ok } => {
            let done = t >= ROW_DONE_AT[i];
            let land = ease_out(span(t, ROW_DONE_AT[i], 0.3));
            let x = CX + indent;
            let status = if done {
                let mark = if *ok { check(x + 26.0, y + 53.0, 9.0, AGENT) } else { Svgr::empty() };
                let rx = if *ok { x + 42.0 } else { x + 16.0 };
                fframes::svgr!(<g opacity={land}>
                    {mark}
                    <text x={rx} y={y + 59.0} font-family={MONO} font-size="17" fill={if *ok { AGENT } else { MUTED }}>{*result}</text>
                    <text x={x + CW - 16.0 - indent} y={y + 59.0} text-anchor="end" font-family={MONO} font-size="17" fill={MUTED}>"snapshot "<tspan fill={INK}>{*snapshot}</tspan></text>
                </g>)
            } else {
                fframes::svgr!(<g>
                    {spinner(x + 25.0, y + 53.0, 7.0, t, MUTED)}
                    <text x={x + 42.0} y={y + 59.0} font-family={MONO} font-size="17" fill={MUTED}>{format!("{running}…")}</text>
                </g>)
            };
            fframes::svgr!(<g>
                <rect x={x} y={y} width={CW - indent} height="74" fill={KELP_0} />
                <text x={x + 16.0} y={y + 29.0} font-family={MONO} font-size="17" fill={MUTED}>{*tool}<tspan fill={INK}>{format!(" {command}")}</tspan></text>
                {status}
            </g>)
        }
    };
    fframes::svgr!(<g opacity={opacity} transform={format!("translate(0 {lift})")}>
        <text x={PX + 28.0 + indent} y={y + 22.0} font-family={SANS} font-size="17" fill={MUTED}>{who}</text>
        {steered}
        {body}
    </g>)
}

fn composer(t: f32) -> Svgr<'static> {
    let y = PY + PH - 86.0;
    let (text, typing) = if t >= ASK_TYPE_AT && t < ASK_SENT_AT {
        (typed(ASK_TEXT, t, ASK_TYPE_AT, TYPE_CPS), true)
    } else if t >= STEER_TYPE_AT && t < STEER_SENT_AT {
        (typed(STEER_TEXT, t, STEER_TYPE_AT, TYPE_CPS), true)
    } else {
        (String::new(), false)
    };
    let working = t >= ASK_SENT_AT && t < ROW_DONE_AT[6];
    let placeholder = if working { "Steer the agent while it works…" } else { "Message the agent…" };
    let caret_x = CX - 120.0 + tw(&text, 22.0, 400) + 3.0;
    let blink = if typing || (t * 2.0).fract() < 0.5 { 1.0 } else { 0.0 };
    let has_text = !text.is_empty();
    let restored = ease_out(span(t, ROLLBACK_AT + 0.45, 0.4));
    let content = if restored > 0.0 {
        fframes::svgr!(<g opacity={restored}>
            {check(CX - 108.0, y + 29.0, 11.0, MACHINE)}
            <text x={CX - 88.0} y={y + 36.0} font-family={MONO} font-size="19" fill={MACHINE}>"workspace restored to "<tspan fill={INK}>"7d90"</tspan></text>
        </g>)
    } else if has_text {
        fframes::svgr!(<text x={CX - 120.0} y={y + 37.0} font-family={SANS} font-size="22" fill={INK}>{text}</text>)
    } else {
        fframes::svgr!(<text x={CX - 120.0} y={y + 37.0} font-family={SANS} font-size="22" fill={MUTED} fill-opacity="0.7">{placeholder}</text>)
    };
    let caret_at = if has_text { caret_x } else { CX - 120.0 };
    fframes::svgr!(<g>
        <rect x={PX + 26.0} y={y} width={PW - 52.0} height="58" fill={KELP_0} stroke={if has_text { MUTED } else { RULE }} stroke-width="1.5" />
        {content}
        <rect x={caret_at} y={y + 15.0} width="2" height="28" fill={AGENT} opacity={blink * if t >= ASK_TYPE_AT - 0.4 && restored <= 0.0 { 1.0 } else { 0.0 }} />
        <circle cx={PX + PW - 56.0} cy={y + 29.0} r="17" fill={if has_text { AGENT } else { RAISED }} />
        <path d={format!("M{} {} V{} M{} {} L{} {} L{} {}", PX + PW - 56.0, y + 37.0, y + 21.0, PX + PW - 62.0, y + 27.0, PX + PW - 56.0, y + 21.0, PX + PW - 50.0, y + 27.0)} stroke={if has_text { KELP_0 } else { MUTED }} stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" fill="none" />
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Machines: each thread grows a hypha to its own microVM.

const THREADS: [&str; 3] = ["Fix the flaky auth test", "Add rate limits to the API", "Upgrade the build to Node 24"];
const CHIP_X: f32 = 800.0;
const CHIP_W: f32 = 360.0;
const CHIP_Y: [f32; 3] = [390.0, 540.0, 690.0];
const NODE_X: f32 = 1370.0;
const NODE_W: f32 = 450.0;
/// The two hosts: name, top, and what's in their three slots ("" is a free slot).
const NODES: [(&str, &str, f32, [&str; 3]); 2] = [
    ("cp1", "x86_64 · control plane", 225.0, ["auth-repro", "", "api-limits"]),
    ("gpu1", "aarch64 · worker · GPU", 575.0, ["docs-preview", "node-24", ""]),
];
/// Which node and slot each thread attaches to.
const ATTACH: [(usize, usize); 3] = [(0, 0), (0, 2), (1, 1)];

fn slot_y(node: usize, slot: usize) -> f32 {
    NODES[node].2 + 74.0 + slot as f32 * 84.0
}

fn machines(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, MACHINES_SECONDS);
    let text = ease_out(span(t, 0.15, 0.5));
    let idle = ease_in_out(span(t, IDLE_AT, 0.6));

    let hyphae: Vec<Svgr> = (0..3)
        .map(|i| {
            let (node, slot) = ATTACH[i];
            let start = HYPHA_AT + i as f32 * HYPHA_EVERY;
            let grow = ease_in_out(span(t, start, HYPHA_FOR));
            let fuse = spring(t, start + HYPHA_FOR) * if i == 2 { 1.0 - idle } else { 1.0 };
            let (x0, y0) = (CHIP_X + CHIP_W, CHIP_Y[i]);
            let (x1, y1) = (NODE_X + 24.0, slot_y(node, slot) + 30.0);
            let p: Cubic = [[x0, y0], [x0 + 90.0, y0 + 18.0], [x1 - 100.0, y1 - 18.0], [x1, y1]];
            let opacity = if i == 2 { lerp(1.0, 0.35, idle) } else { 1.0 };
            hypha(&p, grow, fuse, opacity)
        })
        .collect();

    let chips: Vec<Svgr> = THREADS
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let appear = ease_out(span(t, MACHINE_THREAD_AT + i as f32 * MACHINE_THREAD_EVERY, 0.4));
            let y = CHIP_Y[i] - 40.0;
            let done = i == 2 && idle > 0.5;
            let status = if done { "thread · done" } else { "thread · working" };
            fframes::svgr!(<g opacity={appear} transform={format!("translate({} 0)", (1.0 - appear) * -30.0)}>
                <rect x={CHIP_X} y={y} width={CHIP_W} height="80" fill={PANEL} stroke={RULE} stroke-width="1.5" />
                <rect x={CHIP_X} y={y} width="4" height="80" fill={AGENT} />
                <text x={CHIP_X + 24.0} y={y + 34.0} font-family={SANS} font-weight="500" font-size="22" fill={INK}>{*title}</text>
                <text x={CHIP_X + 24.0} y={y + 61.0} font-family={MONO} font-size="15" fill={MUTED}>{status}</text>
            </g>)
        })
        .collect();

    let nodes: Vec<Svgr> = NODES
        .iter()
        .enumerate()
        .map(|(n, (name, kind, top, slots))| {
            let appear = ease_out(span(t, 0.45 + n as f32 * 0.15, 0.45));
            let slot_rows: Vec<Svgr> = slots
                .iter()
                .enumerate()
                .map(|(s, label)| {
                    let y = slot_y(n, s);
                    let x = NODE_X + 24.0;
                    let w = NODE_W - 48.0;
                    let attached = ATTACH.iter().position(|a| *a == (n, s));
                    if label.is_empty() {
                        return fframes::svgr!(<g>
                            <rect x={x} y={y} width={w} height="60" fill="none" stroke={RULE} stroke-width="1.5" stroke-dasharray="6 6" />
                            <text x={x + 20.0} y={y + 37.0} font-family={MONO} font-size="16" fill={MUTED} fill-opacity="0.6">"free"</text>
                        </g>);
                    }
                    let (on, state) = match attached {
                        Some(i) => {
                            let on = spring(t, HYPHA_AT + i as f32 * HYPHA_EVERY + HYPHA_FOR).min(1.0);
                            let on = if i == 2 { on * (1.0 - idle) } else { on };
                            let state = if i == 2 && idle > 0.5 {
                                "stopped · idle"
                            } else if on > 0.05 {
                                "running"
                            } else {
                                "stopped"
                            };
                            (on, state)
                        }
                        None => (0.0, "stopped · idle"),
                    };
                    fframes::svgr!(<g>
                        <rect x={x} y={y} width={w} height="60" fill={MACHINE} fill-opacity={0.06 + 0.12 * on} stroke={MACHINE} stroke-opacity={0.3 + 0.6 * on} stroke-width="1.5" />
                        <circle cx={x + 22.0} cy={y + 30.0} r="5.5" fill={MACHINE} opacity={0.3 + 0.7 * on} />
                        <text x={x + 40.0} y={y + 37.0} font-family={MONO} font-size="18" fill={INK} fill-opacity={0.55 + 0.45 * on}>{*label}</text>
                        <text x={x + w - 18.0} y={y + 37.0} text-anchor="end" font-family={MONO} font-size="15" fill={MUTED}>{state}</text>
                    </g>)
                })
                .collect();
            fframes::svgr!(<g opacity={appear} transform={format!("translate({} 0)", (1.0 - appear) * 30.0)}>
                <rect x={NODE_X} y={*top} width={NODE_W} height="324" fill={PANEL} stroke={RULE} stroke-width="1.5" filter="url(#shadow)" />
                <text x={NODE_X + 24.0} y={top + 44.0} font-family={MONO} font-weight="700" font-size="20" fill={INK}>{*name}</text>
                <text x={NODE_X + NODE_W - 24.0} y={top + 44.0} text-anchor="end" font-family={MONO} font-size="15" fill={MUTED}>{*kind}</text>
                {slot_rows}
            </g>)
        })
        .collect();

    fframes::svgr!(<g opacity={a}>
        {feature_text(text, 3, "machines", &["Every agent gets", "its own machine."], "Linux microVMs under Cloud Hypervisor, cut off from the host, your LAN, and each other. Idle machines stop to free compute.")}
        {nodes}
        {hyphae}
        {chips}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Git-ops: the config, a change, and `cluster apply`.

/// (section, key, value, comment); a section line has only `section`.
const CONFIG: [(&str, &str, &str, &str); 11] = [
    ("[cluster]", "", "", ""),
    ("", "control_plane", "[\"cp1\", \"cp2\", \"cp3\"]", "# 1 box solo, or 3 / 5 for HA"),
    ("", "operator_keys", "[\"ed25519:…\"]", "# humans sign config"),
    ("[postgres]", "", "", ""),
    ("", "mode", "\"auto\"", "# failover on 3+ nodes"),
    ("[backup]", "", "", ""),
    ("", "enabled", "true", "# encrypted PITR to S3 or R2"),
    ("", "store", "\"backups\"", ""),
    ("[machines.package_firewall]", "", "", ""),
    ("", "enabled", "true", "# block OSV malware"),
    ("", "cooldown", "\"1d\"", "# hold new releases for 24h"),
];
/// The line that changes before the apply.
const FLIP_LINE: usize = 6;

fn gitops(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, GITOPS_SECONDS);
    let text = ease_out(span(t, 0.15, 0.5));
    let card = ease_out(span(t, 0.2, 0.5));
    let (x, y, w) = (800.0, 170.0, 1020.0);
    let size = 20.0;
    let ch = size * 0.6;
    let flipped = t >= CONFIG_FLIP_AT;
    let flip = ease_out(span(t, CONFIG_FLIP_AT, 0.35));

    let mut line_y = y + 104.0;
    let mut lines: Vec<Svgr> = Vec::new();
    for (i, (section, key, value, comment)) in CONFIG.iter().enumerate() {
        if !section.is_empty() && i > 0 {
            line_y += 12.0;
        }
        let appear = ease_out(span(t, CONFIG_AT + i as f32 * CONFIG_LINE_EVERY, 0.3));
        let lx = x + 64.0 + (1.0 - appear) * 20.0;
        let body = if !section.is_empty() {
            fframes::svgr!(<text x={lx} y={line_y} font-family={MONO} font-size={size} fill={AGENT}>{*section}</text>)
        } else {
            let value = if i == FLIP_LINE && !flipped { "false" } else { *value };
            let comment_x = lx + 40.0 * ch;
            fframes::svgr!(<g>
                <text x={lx} y={line_y} font-family={MONO} font-size={size} fill={INK}>{*key}</text>
                <text x={lx + 14.0 * ch} y={line_y} font-family={MONO} font-size={size} fill={MUTED}>"="</text>
                <text x={lx + 16.0 * ch} y={line_y} font-family={MONO} font-size={size} fill={MACHINE}>{value}</text>
                <text x={comment_x} y={line_y} font-family={MONO} font-size={size} fill={MUTED} fill-opacity="0.75">{*comment}</text>
            </g>)
        };
        let highlight = if i == FLIP_LINE && flipped {
            fframes::svgr!(<g opacity={flip}>
                <rect x={x + 1.0} y={line_y - 23.0} width={w - 2.0} height="32" fill={AGENT} fill-opacity="0.12" />
                <rect x={x + 1.0} y={line_y - 23.0} width="4" height="32" fill={AGENT} />
                <text x={x + 26.0} y={line_y} font-family={MONO} font-size={size} fill={AGENT}>"+"</text>
            </g>)
        } else {
            Svgr::empty()
        };
        lines.push(fframes::svgr!(<g opacity={appear}>{highlight}{body}</g>));
        line_y += 32.0;
    }

    let term_y = line_y + 10.0;
    let cmd = typed(APPLY_CMD, t, APPLY_TYPE_AT, APPLY_CPS);
    let typing = t >= APPLY_TYPE_AT - 0.3;
    let caret_x = x + 64.0 + mw(&cmd, size) + 2.0;
    let caret_on = t < APPLIED_AT[0] && ((t * 2.2).fract() < 0.55 || (t >= APPLY_TYPE_AT && t < APPLY_TYPE_AT + 0.8));
    let applied: Vec<Svgr> = APPLIED_AT
        .iter()
        .enumerate()
        .map(|(i, at)| {
            let p = ease_out(span(t, *at, 0.3));
            let ly = term_y + 86.0 + i as f32 * 36.0;
            let working = t >= at - 0.55 && t < *at;
            let lead = if working {
                spinner(x + 72.0, ly - 7.0, 8.0, t, MUTED)
            } else if p > 0.0 {
                fframes::svgr!(<g opacity={p}>{check(x + 72.0, ly - 7.0, 11.0, AGENT)}</g>)
            } else {
                Svgr::empty()
            };
            let label = format!("cp{}: applied", i + 1);
            let note = if i == 0 { "backup: enabled" } else { "" };
            fframes::svgr!(<g>
                {lead}
                <g opacity={p}>
                    <text x={x + 96.0} y={ly} font-family={MONO} font-size={size} fill={INK}>{label}</text>
                    <text x={x + 96.0 + 16.0 * ch} y={ly} font-family={MONO} font-size={size} fill={MUTED}>{note}</text>
                </g>
            </g>)
        })
        .collect();

    fframes::svgr!(<g opacity={a}>
        {feature_text(text, 4, "git-ops", &["The cluster", "runs itself."], "Every node boots the same signed, read-only OS. Keep the config in git; anastroctl signs and applies it. No SSH.")}
        <g opacity={card} transform={format!("translate({} 0)", (1.0 - card) * 60.0)}>
            <rect x={x} y={y} width={w} height={term_y + 210.0 - y} fill={PANEL} stroke={RULE} stroke-width="1.5" filter="url(#shadow)" />
            <path d={format!("M{x} {} H{}", y + 58.0, x + w)} stroke={RULE} stroke-width="1.5" />
            <text x={x + 28.0} y={y + 37.0} font-family={MONO} font-size="18" fill={MUTED}>"prod/anastro.toml"</text>
            <text x={x + w - 28.0} y={y + 37.0} text-anchor="end" font-family={MONO} font-size="18" fill={AGENT}>"signed · git-ops"</text>
            {lines}
            <rect x={x + 1.0} y={term_y} width={w - 2.0} height="199" fill={KELP_0} fill-opacity="0.7" />
            <path d={format!("M{x} {term_y} H{}", x + w)} stroke={RULE} stroke-width="1.5" />
            <g opacity={if typing { 1.0 } else { 0.0 }}>
                <text x={x + 36.0} y={term_y + 44.0} font-family={MONO} font-size={size} fill={AGENT}>"$"</text>
                <text x={x + 64.0} y={term_y + 44.0} font-family={MONO} font-size={size} fill={INK}>{cmd}</text>
                <rect x={caret_x} y={term_y + 26.0} width="11" height="23" fill={INK} opacity={if caret_on { 0.8 } else { 0.0 }} />
            </g>
            {applied}
        </g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Security: the layers, from the firmware up.

const LAYER_ROWS: [(&str, &str); LAYERS] = [
    ("Secure Boot", "UEFI · release keys, or your own"),
    ("Read-only OS image", "erofs + dm-verity, checked per block"),
    ("Sealed data partition", "LUKS2 bound to the TPM"),
    ("Signed configs and releases", "Ed25519 keys · A/B upgrades"),
    ("Key-pinned connections", "iroh · no public IP, no open port"),
    ("Fenced-off microVMs", "no host, no LAN, no neighbors"),
];

fn security(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, SECURITY_SECONDS);
    let text = ease_out(span(t, 0.15, 0.5));
    let (x, w, h, gap, bottom) = (800.0, 1020.0, 78.0, 14.0, 900.0);
    let layers: Vec<Svgr> = LAYER_ROWS
        .iter()
        .enumerate()
        .map(|(i, (title, detail))| {
            let at = LAYER_AT + i as f32 * LAYER_EVERY;
            let drop = spring(t, at);
            let appear = ease_out(span(t, at, 0.2));
            let y = bottom - (i as f32 + 1.0) * (h + gap) + h + gap - h;
            let y = y - (1.0 - drop) * 70.0;
            let accent = if i % 2 == 0 { AGENT } else { MACHINE };
            fframes::svgr!(<g opacity={appear}>
                <rect x={x} y={y} width={w} height={h} fill={PANEL} stroke={RULE} stroke-width="1.5" />
                <rect x={x} y={y} width="5" height={h} fill={accent} />
                <text x={x + 26.0} y={y + 49.0} font-family={MONO} font-size="16" fill={MUTED}>{format!("{:02}", i + 1)}</text>
                <text x={x + 76.0} y={y + 50.0} font-family={SANS} font-weight="500" font-size="27" fill={INK}>{*title}</text>
                <text x={x + w - 28.0} y={y + 49.0} text-anchor="end" font-family={MONO} font-size="18" fill={MUTED}>{*detail}</text>
            </g>)
        })
        .collect();
    fframes::svgr!(<g opacity={a}>
        {feature_text(text, 5, "guardrails", &["Verified from", "first boot."], "No SSH daemon, no sudo, no package manager. Hard boundaries from the firmware up.")}
        {layers}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Keys: provider keys stay on the control plane; machines get short-lived credentials.

const PROVIDERS: [&str; 5] = ["Claude", "ChatGPT", "Antigravity", "OpenAI API key", "Anthropic API key"];
const GRANTS: [(&str, &str); 2] = [("GITHUB_TOKEN", "1 h · acme/api"), ("1Password", "2 project secrets")];

fn lock(x: f32, y: f32, color: &'static str) -> Svgr<'static> {
    fframes::svgr!(<g fill="none" stroke={color} stroke-width="2" stroke-linecap="round">
        <rect x={x - 8.0} y={y - 2.0} width="16" height="12" rx="2" />
        <path d={format!("M{} {} V{} A5 5 0 0 1 {} {} V{}", x - 5.0, y - 2.0, y - 6.0, x + 5.0, y - 6.0, y - 2.0)} />
    </g>)
}

fn keys(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, KEYS_SECONDS);
    let text = ease_out(span(t, 0.15, 0.5));
    let boxes = ease_out(span(t, 0.25, 0.5));
    let (cx, cy, cw, chh) = (800.0, 230.0, 420.0, 620.0);
    let (mx, my, mw_, mh) = (1440.0, 330.0, 380.0, 400.0);
    let wall = 1330.0;

    let providers: Vec<Svgr> = PROVIDERS
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let y = cy + 86.0 + i as f32 * 86.0;
            fframes::svgr!(<g>
                <rect x={cx + 24.0} y={y} width={cw - 48.0} height="66" fill={KELP_0} stroke={RULE} stroke-width="1.5" />
                {lock(cx + 52.0, y + 33.0, AGENT)}
                <text x={cx + 80.0} y={y + 41.0} font-family={SANS} font-weight="500" font-size="23" fill={INK}>{*name}</text>
            </g>)
        })
        .collect();

    // The two grants travel across, then sit in the machine.
    let grants: Vec<Svgr> = GRANTS
        .iter()
        .enumerate()
        .map(|(i, (name, detail))| {
            let p = ease_in_out(span(t, TOKEN_AT[i], TOKEN_FOR));
            if p <= 0.0 {
                return Svgr::empty();
            }
            let row_y = my + 96.0 + i as f32 * 96.0;
            let from = [cx + cw - 40.0, cy + 200.0 + i as f32 * 120.0];
            let to = [mx + 24.0, row_y];
            let x = lerp(from[0], to[0], p);
            let y = lerp(from[1], to[1], p) - (p * std::f32::consts::PI).sin() * 30.0;
            let label = format!("{name}  {detail}");
            let w = mw(&label, 16.0) + 40.0;
            let landed = p >= 1.0;
            let width = if landed { mw_ - 48.0 } else { w };
            fframes::svgr!(<g>
                <rect x={x} y={y} width={width} height="68" fill={MACHINE} fill-opacity="0.14" stroke={MACHINE} stroke-width="1.5" />
                <text x={x + 20.0} y={y + 29.0} font-family={MONO} font-weight="700" font-size="17" fill={INK}>{*name}</text>
                <text x={x + 20.0} y={y + 53.0} font-family={MONO} font-size="16" fill={MUTED}>{*detail}</text>
            </g>)
        })
        .collect();

    // A provider key tries to cross and stops at the wall.
    let bp = ease_out(span(t, BLOCKED_AT, 0.5));
    let shake = if t > BLOCKED_AT + 0.45 { (1.0 - span(t, BLOCKED_AT + 0.45, 0.4)) * ((t - BLOCKED_AT) * 60.0).sin() * 6.0 } else { 0.0 };
    let blocked = if bp > 0.0 {
        let x = lerp(cx + 24.0, wall - 190.0, bp) + shake;
        let y = cy + chh - 74.0;
        let x_mark = ease_out(span(t, BLOCKED_AT + 0.45, 0.25));
        fframes::svgr!(<g>
            <rect x={x} y={y} width="170" height="46" fill={KELP_0} stroke={AGENT} stroke-width="1.5" />
            {lock(x + 24.0, y + 23.0, AGENT)}
            <text x={x + 44.0} y={y + 29.0} font-family={MONO} font-size="16" fill={INK}>"model key"</text>
            <g opacity={x_mark} stroke={KELP_75} stroke-width="3.5" stroke-linecap="round">
                <path d={format!("M{} {} L{} {} M{} {} L{} {}", wall - 12.0, y + 11.0, wall + 12.0, y + 35.0, wall + 12.0, y + 11.0, wall - 12.0, y + 35.0)} />
            </g>
            <text x={wall + 26.0} y={y + 30.0} font-family={MONO} font-size="17" fill={KELP_75} opacity={x_mark}>"never leaves the control plane"</text>
        </g>)
    } else {
        Svgr::empty()
    };

    fframes::svgr!(<g opacity={a}>
        {feature_text(text, 6, "credentials", &["Keys stay on the", "control plane."], "Link Claude, ChatGPT, or API keys once per org. Machines get hour-long GitHub tokens and project secrets, never your provider keys.")}
        <g opacity={boxes}>
            <rect x={cx} y={cy} width={cw} height={chh} fill={PANEL} stroke={RULE} stroke-width="1.5" filter="url(#shadow)" />
            <text x={cx + 24.0} y={cy + 50.0} font-family={MONO} font-weight="700" font-size="19" fill={INK}>"control plane"</text>
            <text x={cx + cw - 24.0} y={cy + 50.0} text-anchor="end" font-family={MONO} font-size="15" fill={MUTED}>"cp1"</text>
            {providers}
            <path d={format!("M{wall} {} V{}", cy - 20.0, cy + chh + 20.0)} stroke={INK} stroke-opacity="0.3" stroke-width="2" stroke-dasharray="8 8" />
            <rect x={mx} y={my} width={mw_} height={mh} fill={PANEL} stroke={RULE} stroke-width="1.5" filter="url(#shadow)" />
            <circle cx={mx + 30.0} cy={my + 44.0} r="6" fill={MACHINE} />
            <text x={mx + 48.0} y={my + 50.0} font-family={MONO} font-weight="700" font-size="19" fill={INK}>"auth-repro"</text>
            <text x={mx + mw_ - 24.0} y={my + 50.0} text-anchor="end" font-family={MONO} font-size="15" fill={MUTED}>"microVM"</text>
            <text x={mx + 24.0} y={my + mh - 30.0} font-family={MONO} font-size="15" fill={MUTED}>"no provider keys inside"</text>
        </g>
        {grants}
        {blocked}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Scale: one node, three, five, then dedicated workers.

const SCALE_CENTER: [f32; 2] = [1260.0, 520.0];

/// Where control-plane node `i` sits with `count` nodes.
fn cp_pos(i: usize, count: usize) -> [f32; 2] {
    if count == 1 {
        return SCALE_CENTER;
    }
    let r = if count == 3 { 190.0 } else { 235.0 };
    let angle = (-90.0 + i as f32 * 360.0 / count as f32).to_radians();
    [SCALE_CENTER[0] + r * angle.cos(), SCALE_CENTER[1] + r * angle.sin()]
}

fn scale(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, SCALE_SECONDS);
    let text = ease_out(span(t, 0.15, 0.5));
    let s = SCALE_STEPS_AT;
    let to3 = spring(t, s[1]).min(1.05);
    let to5 = spring(t, s[2]).min(1.05);
    let workers = ease_out(span(t, s[3], 0.5));

    let pos = |i: usize| -> [f32; 2] {
        let p1 = cp_pos(i.min(0), 1);
        let p3 = cp_pos(i.min(2), 3);
        let p5 = cp_pos(i, 5);
        let a = [lerp(p1[0], p3[0], to3), lerp(p1[1], p3[1], to3)];
        [lerp(a[0], p5[0], to5), lerp(a[1], p5[1], to5)]
    };
    let shown = |i: usize| -> f32 {
        match i {
            0 => ease_out(span(t, s[0], 0.4)),
            1 | 2 => ease_out(span(t, s[1], 0.3)),
            _ => ease_out(span(t, s[2], 0.3)),
        }
    };

    let mut links: Vec<Svgr> = Vec::new();
    for i in 0..5 {
        for j in (i + 1)..5 {
            let o = shown(i).min(shown(j));
            if o <= 0.0 {
                continue;
            }
            let (p, q) = (pos(i), pos(j));
            links.push(fframes::svgr!(<path d={format!("M{} {} L{} {}", p[0], p[1], q[0], q[1])} stroke={INK} stroke-opacity={0.18 * o} stroke-width="1.5" />));
        }
    }

    let nodes: Vec<Svgr> = (0..5)
        .map(|i| {
            let o = shown(i);
            if o <= 0.0 {
                return Svgr::empty();
            }
            let [x, y] = pos(i);
            let k = 0.6 + 0.4 * o;
            let primary = if i == 0 {
                fframes::svgr!(<g>
                    <circle cx="34" cy="-34" r="7" fill={AGENT} />
                </g>)
            } else {
                Svgr::empty()
            };
            fframes::svgr!(<g opacity={o} transform={format!("translate({x} {y}) scale({k})")}>
                <rect x="-55" y="-55" width="110" height="110" fill={PANEL} stroke={INK} stroke-opacity="0.35" stroke-width="1.5" filter="url(#soft)" />
                {mark(-24.0, -32.0, 48.0, 1.0, 1.0, MARK_COLORS)}
                <text x="0" y="40" text-anchor="middle" font-family={MONO} font-size="17" fill={MUTED}>{format!("cp{}", i + 1)}</text>
                {primary}
            </g>)
        })
        .collect();

    let worker_nodes: Vec<Svgr> = [("gpu1", 330.0, 1), ("usb1", 710.0, 2)]
        .iter()
        .map(|(name, wy, link_to)| {
            if workers <= 0.0 {
                return Svgr::empty();
            }
            let wx = 1700.0;
            let p = pos(*link_to);
            fframes::svgr!(<g opacity={workers}>
                <path d={format!("M{} {} L{} {}", p[0] + 55.0, p[1], wx - 70.0, wy)} stroke={MACHINE} stroke-opacity="0.6" stroke-width="1.5" stroke-dasharray="6 6" />
                <rect x={wx - 70.0} y={wy - 45.0} width="140" height="90" fill={PANEL} stroke={MACHINE} stroke-width="1.5" stroke-dasharray="6 5" />
                <text x={wx} y={wy - 4.0} text-anchor="middle" font-family={MONO} font-weight="700" font-size="18" fill={INK}>{*name}</text>
                <text x={wx} y={wy + 22.0} text-anchor="middle" font-family={MONO} font-size="15" fill={MUTED}>"worker"</text>
            </g>)
        })
        .collect();

    let label = if t >= s[3] {
        "5 control-plane nodes + 2 workers"
    } else if t >= s[2] {
        "5 control-plane nodes · HA"
    } else if t >= s[1] {
        "3 control-plane nodes · HA"
    } else {
        "1 node"
    };
    let legend_a = ease_out(span(t, 0.5, 0.4));
    fframes::svgr!(<g opacity={a}>
        {feature_text(text, 7, "scale", &["Start on one box.", "Grow into an org."], "1, 3, or 5 control-plane nodes with Postgres failover, encrypted point-in-time backups, and A/B upgrades that roll back.")}
        {links}
        {worker_nodes}
        {nodes}
        <g opacity={legend_a}>
            <text x={SCALE_CENTER[0]} y="880" text-anchor="middle" font-family={MONO} font-size="20" fill={INK}>{label}</text>
            <circle cx={SCALE_CENTER[0] - 120.0} cy="921" r="6" fill={AGENT} />
            <text x={SCALE_CENTER[0] - 104.0} y="927" font-family={MONO} font-size="16" fill={MUTED}>"Postgres primary"</text>
        </g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Apps: where to work from.

const APP_ROWS: [(&str, bool); APP_CHIPS] = [
    ("Web", true),
    ("macOS", true),
    ("Linux", true),
    ("Windows", true),
    ("iPhone", true),
    ("Terminals", false),
    ("Shared browser + DevTools", false),
    ("Diffs and file editing", false),
    ("HTML previews in chat", false),
    ("GitHub PR stacks", false),
    ("Sub-agents and side chats", false),
    ("MCP, both ways", false),
];

fn apps(t: f32) -> Svgr<'static> {
    let a = fade_edges(t, APPS_SECONDS);
    let text = ease_out(span(t, 0.15, 0.5));
    let (x0, width, size, h, gap) = (800.0, 1020.0, 27.0, 66.0, 16.0);
    let mut x = x0;
    let mut row = 0;
    let mut placed = Vec::new();
    for (i, (label, app)) in APP_ROWS.iter().enumerate() {
        let w = tw(label, size, 500) + 64.0;
        // The apps get their own line.
        let new_line = (x > x0 && x + w > x0 + width) || (i == 5);
        if new_line {
            x = x0;
            row += 1;
        }
        placed.push((x, row, w, *label, *app));
        x += w + gap;
    }
    let rows = row as f32 + 1.0;
    let top = 540.0 - (rows * h + (rows - 1.0) * gap) / 2.0;
    let chips: Vec<Svgr> = placed
        .into_iter()
        .enumerate()
        .map(|(i, (x, row, w, label, app))| {
            let at = APP_CHIPS_AT + i as f32 * APP_CHIP_EVERY;
            let k = spring(t, at);
            if k <= 0.0 {
                return Svgr::empty();
            }
            let y = top + row as f32 * (h + gap);
            let color = if app { MACHINE } else { AGENT };
            fframes::svgr!(<g opacity={clamp01(k * 2.0)} transform={format!("translate({} {}) scale({}) translate({} {})", x + w / 2.0, y + h / 2.0, 0.7 + 0.3 * k, -w / 2.0, -h / 2.0)}>
                <rect x="0" y="0" width={w} height={h} rx={h / 2.0} fill={color} fill-opacity="0.1" stroke={color} stroke-width="1.6" />
                <text x={w / 2.0} y={h / 2.0 + 9.5} text-anchor="middle" font-family={SANS} font-weight="500" font-size={size} fill={INK}>{label}</text>
            </g>)
        })
        .collect();
    fframes::svgr!(<g opacity={a}>
        {feature_text(text, 8, "workspace", &["Work from", "anywhere."], "Native apps for macOS, Linux, Windows, and iPhone, a shared workspace in every thread, GitHub PR stacks, and MCP in both directions.")}
        {chips}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// End: the kelp card, full frame.

fn end(t: f32) -> Svgr<'static> {
    let rise = ease_in_out(span(t, 0.0, 0.9));
    let legs = ease_out(span(t, 0.2, 0.8));
    let bar = spring(t, 0.75);
    let word = ease_out(span(t, END_WORD_AT, 0.6));
    let link = ease_out(span(t, END_LINK_AT, 0.6));
    let out = 1.0 - ease_in_out(span(t, END_SECONDS - 0.9, 0.9));
    fframes::svgr!(<g opacity={out}>
        <g transform={format!("translate(0 {})", (1.0 - rise) * 1080.0)}>
            <rect x="0" y="0" width="1920" height="1080" fill="url(#kelp)" />
            <rect x="0" y="0" width="1920" height="1080" fill="url(#fluted)" />
        </g>
        {mark(960.0 - 90.0, 150.0, 180.0, legs, bar, MARK_COLORS)}
        <g opacity={word} transform={format!("translate(0 {})", (1.0 - word) * 20.0)}>
            <text x="960" y="490" text-anchor="middle" font-family={SANS} font-weight="300" font-size="150" letter-spacing="-5.2" fill="#ffffff">"Anastro"</text>
            <text x="960" y="566" text-anchor="middle" font-family={SANS} font-size="40" fill="#ffffff" fill-opacity="0.9">"Coding agents on hardware you own."</text>
        </g>
        <g opacity={link} transform={format!("translate(0 {})", (1.0 - link) * 16.0)}>
            <text x="960" y="790" text-anchor="middle" font-family={MONO} font-weight="700" font-size="40" fill={KELP_0}>"anastro.dev"</text>
            <text x="960" y="844" text-anchor="middle" font-family={MONO} font-size="24" fill={KELP_0} fill-opacity="0.8">"github.com/leftshiftlabs/anastro"</text>
            <text x="960" y="972" text-anchor="middle" font-family={MONO} font-size="20" fill={KELP_0} fill-opacity="0.7">"open source · AGPL-3.0 · x86_64 + aarch64"</text>
        </g>
    </g>)
}
