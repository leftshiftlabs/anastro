//! The six scenes: the title drop, a cluster for your agents, git, the swarm, anywhere, and
//! the end card. Their lengths and events are in `timing.rs`.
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
        Scenes::from(vec![&Title as &dyn Scene, &Cluster, &Git, &Swarm, &Anywhere, &End])
    }

    fn render_frame<'a>(&'a self, frame: Frame, ctx: &FFramesContext<'a, '_>) -> Svgr<'a> {
        let t = frame.seconds();
        let flash = CUTS.iter().map(|c| if t >= *c { 1.0 - span(t, *c, 0.18) } else { 0.0 }).fold(0.0, f32::max);
        let [dx, dy] = shake(t);
        fframes::svgr!(
            <svg xmlns="http://www.w3.org/2000/svg" width={WIDTH} height={HEIGHT} viewBox="0 0 1920 1080">
                {defs()}
                <g transform={format!("translate({dx} {dy})")}>
                    {backdrop(t)}
                    {ctx.render_scenes(&frame)}
                </g>
                <rect width="1920" height="1080" fill={INK} opacity={flash * 0.55} />
            </svg>
        )
    }
}

/// The frame jolts on each drop and settles.
fn shake(t: f32) -> [f32; 2] {
    let mut out = [0.0, 0.0];
    for hit in DROPS {
        if t >= hit {
            let k = (-(t - hit) * 9.0).exp() * 18.0;
            out[0] += k * ((t - hit) * 71.0).sin();
            out[1] += k * ((t - hit) * 53.0).cos();
        }
    }
    out
}

/// Deep water, a glow of kelp coming up from below, and the fluted glass over all of it.
fn backdrop(t: f32) -> Svgr<'static> {
    let drift = (t * 0.35).sin() * 60.0;
    fframes::svgr!(<g>
        <rect x="-40" y="-40" width="2000" height="1160" fill={KELP_0} />
        <ellipse cx={1180.0 + drift} cy="1180" rx="1300" ry="620" fill="url(#glow)" />
        <ellipse cx={300.0 - drift} cy="-120" rx="900" ry="340" fill="url(#glow)" opacity="0.45" />
        <rect x="-40" y="-40" width="2000" height="1160" fill="url(#fluted)" opacity="0.55" />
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

scene!(Title, TITLE_SECONDS, title);
scene!(Cluster, CLUSTER_SECONDS, cluster);
scene!(Git, GIT_SECONDS, git);
scene!(Swarm, SWARM_SECONDS, swarm);
scene!(Anywhere, ANYWHERE_SECONDS, anywhere);
scene!(End, END_SECONDS, end);

/// Something slamming in at `at`: its opacity, and a scale that drops from big and settles.
fn slam(t: f32, at: f32) -> (f32, f32) {
    let k = spring(t, at);
    (clamp01(k * 2.5), 1.0 + (1.0 - k) * 0.6)
}

fn hash(i: usize) -> f32 {
    ((i as f32 * 12.9898 + 4.1).sin() * 43758.547).fract().abs()
}

// ---------------------------------------------------------------------------------------------
// Title: the landing's network band builds underneath while the mark grows, then the drop.

/// The landing hero's three lanes (sites/landing/src/components/network.tsx), 1100x240.
const LANES: [(&str, &str, &str); 3] = [
    ("M-10 52 C120 62 220 42 330 72 C400 90 450 82 520 86", "M1110 62 C980 74 880 52 770 78 C700 94 640 84 580 86", "M520 86 C540 90 560 82 580 86"),
    ("M-10 132 C110 122 200 152 310 142 C390 134 450 128 515 132", "M1110 142 C990 130 900 156 790 144 C710 136 650 130 585 132", "M515 132 C540 128 560 136 585 132"),
    ("M-10 206 C130 201 230 221 340 201 C410 189 460 197 505 197", "M1110 211 C970 205 880 223 760 203 C690 191 640 197 595 197", "M505 197 C540 201 560 193 595 197"),
];

fn network_band(t: f32, y: f32, h: f32, grow_at: f32, grow_for: f32, fuse_at: f32) -> Svgr<'static> {
    let sx = 1920.0 / 1100.0;
    let sy = h / 240.0;
    let lanes: Vec<Svgr> = LANES
        .iter()
        .enumerate()
        .map(|(i, (agent, machine, bridge))| {
            let grow = ease_in_out(span(t, grow_at + i as f32 * 0.1, grow_for));
            let fuse = ease_out(span(t, fuse_at, 0.2));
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

fn title(t: f32) -> Svgr<'static> {
    let legs = ease_in_out(span(t, TITLE_LEGS_AT, TITLE_LEGS_FOR));
    let bar = spring(t, TITLE_DROP_AT);
    let glow = if t >= TITLE_DROP_AT { (1.0 - span(t, TITLE_DROP_AT, 1.0)) * 0.8 } else { 0.0 };
    let (word_a, word_k) = slam(t, TITLE_DROP_AT);
    let line = ease_out(span(t, TITLE_LINE_AT, 0.3));
    // The mark creeps toward the camera during the build, and snaps up on the drop.
    let creep = if t < TITLE_DROP_AT { 1.0 + 0.12 * ease_in_out(span(t, 0.0, TITLE_DROP_AT)) } else { 1.0 + 0.03 * span(t, TITLE_DROP_AT, 2.0) };
    let mark_y = if t < TITLE_DROP_AT { 405.0 } else { lerp(405.0, 300.0, ease_out(span(t, TITLE_DROP_AT, 0.35))) };
    fframes::svgr!(<g>
        <g transform={format!("translate(960 {mark_y}) scale({creep})")}>
            <circle cx="0" cy="0" r="300" fill="url(#spot)" opacity={glow} />
            {mark(-115.0, -125.0, 230.0, legs, bar, MARK_COLORS)}
        </g>
        <g opacity={word_a} transform={format!("translate(960 545) scale({word_k}) translate(-960 -545)")}>
            <text x="960" y="580" text-anchor="middle" font-family={SANS} font-weight="300" font-size="150" letter-spacing="-5.2" fill={INK}>"Anastro"</text>
        </g>
        <g opacity={line} transform={format!("translate(0 {})", (1.0 - line) * 14.0)}>
            <text x="960" y="660" text-anchor="middle" font-family={SANS} font-size="40" fill={INK} fill-opacity="0.85">"The cluster for your coding agents."</text>
        </g>
        {network_band(t, 830.0, 250.0, 0.0, TITLE_DROP_AT, TITLE_DROP_AT)}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Cluster: your servers slam in, link up, and fill with agents.

const CLUSTER_CENTER: [f32; 2] = [1330.0, 545.0];
const NODE_NAMES: [(&str, &str); NODES] = [
    ("cp1", "x86_64"),
    ("cp2", "aarch64"),
    ("cp3", "x86_64"),
    ("gpu1", "worker"),
    ("box5", "worker"),
];

fn node_pos(i: usize) -> [f32; 2] {
    let angle = (-90.0 + i as f32 * 72.0).to_radians();
    [CLUSTER_CENTER[0] + 265.0 * angle.cos(), CLUSTER_CENTER[1] + 265.0 * angle.sin()]
}

fn agent_at(node: usize, slot: usize) -> f32 {
    AGENTS_AT + (slot * NODES + node) as f32 * AGENT_EVERY
}

fn cluster(t: f32) -> Svgr<'static> {
    let text = ease_out(span(t, 0.0, 0.3));

    let links_p = ease_out(span(t, LINKS_AT, 0.4));
    let mut links: Vec<Svgr> = Vec::new();
    for i in 0..NODES {
        for j in (i + 1)..NODES {
            let (p, q) = (node_pos(i), node_pos(j));
            let len = ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt();
            let adjacent = j == i + 1 || (i == 0 && j == NODES - 1);
            let color = if adjacent { MACHINE } else { INK };
            let opacity = if adjacent { 0.55 } else { 0.16 };
            links.push(fframes::svgr!(<path d={format!("M{} {} L{} {}", p[0], p[1], q[0], q[1])} stroke={color} stroke-opacity={opacity} stroke-width="2" stroke-dasharray={format!("{len} {len}")} stroke-dashoffset={len * (1.0 - links_p)} />));
            // Traffic: a spark runs each adjacent link once a beat.
            if adjacent && links_p >= 1.0 {
                let u = ((t - LINKS_AT) / BEAT + i as f32 * 0.37).fract();
                let s = [lerp(p[0], q[0], u), lerp(p[1], q[1], u)];
                links.push(fframes::svgr!(<circle cx={s[0]} cy={s[1]} r="4" fill={AGENT} />));
            }
        }
    }

    let nodes: Vec<Svgr> = (0..NODES)
        .map(|i| {
            let (a, k) = slam(t, NODE_AT[i]);
            if a <= 0.0 {
                return Svgr::empty();
            }
            let [x, y] = node_pos(i);
            let (name, kind) = NODE_NAMES[i];
            let slots: Vec<Svgr> = (0..AGENT_SLOTS)
                .map(|j| {
                    let at = agent_at(i, j);
                    let (sx, sy) = (-66.0 + (j % 4) as f32 * 34.0, -12.0 + (j / 4) as f32 * 28.0);
                    if t >= at {
                        let pop = 1.0 - span(t, at, 0.2);
                        fframes::svgr!(<g>
                            <rect x={sx} y={sy} width="26" height="20" fill={MACHINE} fill-opacity={0.2 + 0.6 * pop} stroke={MACHINE} stroke-width="1.4" />
                            <circle cx={sx + 13.0} cy={sy + 10.0} r="4" fill={AGENT} />
                        </g>)
                    } else {
                        fframes::svgr!(<rect x={sx} y={sy} width="26" height="20" fill="none" stroke={RULE} stroke-width="1.4" />)
                    }
                })
                .collect();
            fframes::svgr!(<g opacity={a} transform={format!("translate({x} {y}) scale({k})")}>
                <rect x="-85" y="-80" width="170" height="160" fill={PANEL} stroke={INK} stroke-opacity="0.4" stroke-width="1.5" filter="url(#soft)" />
                <text x="-66" y="-42" font-family={MONO} font-weight="700" font-size="20" fill={INK}>{name}</text>
                <text x="66" y="-42" text-anchor="end" font-family={MONO} font-size="13" fill={MUTED}>{kind}</text>
                {slots}
            </g>)
        })
        .collect();

    let total = (0..NODES).flat_map(|i| (0..AGENT_SLOTS).map(move |j| (i, j))).filter(|(i, j)| t >= agent_at(*i, *j)).count();
    let shown = (0..NODES).filter(|i| t >= NODE_AT[*i]).count();
    let legend = format!("{shown} nodes · {total} agents");
    let legend_a = ease_out(span(t, NODE_AT[0], 0.3));
    fframes::svgr!(<g>
        {feature_text(text, 1, "cluster", &["One cluster", "for your agents."], "Boot your own servers from a signed installer. Together they run your coding agents, their machines, Postgres, and the scheduler. Nothing else to set up.")}
        {links}
        {nodes}
        <g opacity={legend_a}>
            <rect x={CLUSTER_CENTER[0] - 190.0} y={CLUSTER_CENTER[1] - 30.0} width="380" height="60" fill={KELP_0} stroke={RULE} stroke-width="1.5" />
            <text x={CLUSTER_CENTER[0]} y={CLUSTER_CENTER[1] + 10.0} text-anchor="middle" font-family={MONO} font-weight="700" font-size="28" fill={AGENT}>{legend}</text>
        </g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Git: the config, a change, and `cluster apply`.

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

fn git(t: f32) -> Svgr<'static> {
    let text = ease_out(span(t, 0.0, 0.3));
    let card = ease_out(span(t, 0.0, 0.35));
    let (x, y, w) = (800.0, 170.0, 1020.0);
    let size = 20.0;
    let ch = size * 0.6;
    let flipped = t >= CONFIG_FLIP_AT;
    let flip = ease_out(span(t, CONFIG_FLIP_AT, 0.25));

    let mut line_y = y + 104.0;
    let mut lines: Vec<Svgr> = Vec::new();
    for (i, (section, key, value, comment)) in CONFIG.iter().enumerate() {
        if !section.is_empty() && i > 0 {
            line_y += 12.0;
        }
        let appear = ease_out(span(t, CONFIG_AT + i as f32 * CONFIG_LINE_EVERY, 0.2));
        let lx = x + 64.0 + (1.0 - appear) * 30.0;
        let body = if !section.is_empty() {
            fframes::svgr!(<text x={lx} y={line_y} font-family={MONO} font-size={size} fill={AGENT}>{*section}</text>)
        } else {
            let value = if i == FLIP_LINE && !flipped { "false" } else { *value };
            fframes::svgr!(<g>
                <text x={lx} y={line_y} font-family={MONO} font-size={size} fill={INK}>{*key}</text>
                <text x={lx + 14.0 * ch} y={line_y} font-family={MONO} font-size={size} fill={MUTED}>"="</text>
                <text x={lx + 16.0 * ch} y={line_y} font-family={MONO} font-size={size} fill={MACHINE}>{value}</text>
                <text x={lx + 40.0 * ch} y={line_y} font-family={MONO} font-size={size} fill={MUTED} fill-opacity="0.75">{*comment}</text>
            </g>)
        };
        let highlight = if i == FLIP_LINE && flipped {
            fframes::svgr!(<g opacity={flip}>
                <rect x={x + 1.0} y={line_y - 23.0} width={w - 2.0} height="32" fill={AGENT} fill-opacity={0.12 + 0.3 * (1.0 - flip)} />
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
    let caret_on = t < APPLIED_AT[0] - 0.45 && ((t * 2.2).fract() < 0.55 || t >= APPLY_TYPE_AT);
    let applied: Vec<Svgr> = APPLIED_AT
        .iter()
        .enumerate()
        .map(|(i, at)| {
            let p = ease_out(span(t, *at, 0.15));
            let ly = term_y + 86.0 + i as f32 * 36.0;
            let working = t >= at - 0.45 && t < *at;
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

    fframes::svgr!(<g>
        {feature_text(text, 2, "git-ops", &["Run it", "from git."], "The whole cluster is a signed config in a repo. Commit, sign, apply. No SSH, nothing installed by hand.")}
        <g opacity={card} transform={format!("translate({} 0)", (1.0 - card) * 80.0)}>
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
// Swarm: one thread fans out to hundreds of agents, each in its own microVM.

const PANEL_NAMES: [&str; 4] = ["cp1", "cp2", "cp3", "gpu1"];
const COLS: usize = 16;
const ROWS: usize = 8;
const PITCH: f32 = 24.0;
const CELL: f32 = 18.0;
const PANEL_W: f32 = 410.0;
const PANEL_H: f32 = 250.0;
const GX: f32 = 930.0;
const GY: f32 = 285.0;
/// The thread the swarm grows from, and its first sub-agents: (panel, column, row).
const SEED: (usize, usize, usize) = (0, 8, 3);
const SUBS: [(usize, usize, usize); 4] = [(0, 7, 3), (0, 9, 3), (0, 8, 2), (0, 8, 4)];
const CALLOUT: (usize, usize, usize) = (3, 11, 5);

fn panel_xy(p: usize) -> [f32; 2] {
    [GX + (p % 2) as f32 * (PANEL_W + 24.0), GY + (p / 2) as f32 * (PANEL_H + 24.0)]
}

/// A cell's top-left corner.
fn cell_xy((p, c, r): (usize, usize, usize)) -> [f32; 2] {
    let [px, py] = panel_xy(p);
    [px + 16.0 + c as f32 * PITCH, py + 48.0 + r as f32 * PITCH]
}

fn cell_center(cell: (usize, usize, usize)) -> [f32; 2] {
    let [x, y] = cell_xy(cell);
    [x + CELL / 2.0, y + CELL / 2.0]
}

/// When each cell's agent starts: the seed, its first sub-agents, then a wave outward that
/// reaches the far corner just before the drop.
fn activation(cell: (usize, usize, usize), index: usize) -> f32 {
    if cell == SEED {
        return SEED_AT;
    }
    if let Some(i) = SUBS.iter().position(|s| *s == cell) {
        return SUB_AT[i];
    }
    let [sx, sy] = cell_center(SEED);
    let [x, y] = cell_center(cell);
    let d = ((x - sx).powi(2) + (y - sy).powi(2)).sqrt();
    SPREAD_AT + 0.1 + (SWARM_DROP_AT - SPREAD_AT - 0.35) * (d / 760.0).min(1.0).powf(0.85) + hash(index) * 0.15
}

fn all_cells() -> impl Iterator<Item = (usize, (usize, usize, usize))> {
    (0..4).flat_map(|p| (0..ROWS).flat_map(move |r| (0..COLS).map(move |c| (p, c, r)))).enumerate()
}

fn swarm(t: f32) -> Svgr<'static> {
    // The camera starts close on the seed and pulls back to the whole grid by the drop.
    let p = ease_in_out(span(t, SPREAD_AT - 0.2, SWARM_DROP_AT - SPREAD_AT + 0.2));
    let seed = cell_center(SEED);
    let home = [GX + PANEL_W + 12.0, GY + PANEL_H + 12.0];
    let zoom = lerp(5.5 + 0.4 * span(t, 0.0, SPREAD_AT), 1.0, p);
    let focus = [lerp(seed[0], home[0], p), lerp(seed[1], home[1], p)];
    let anchor = [lerp(960.0, home[0], p), lerp(540.0, home[1], p)];

    let mut count = 0;
    let cells: Vec<Svgr> = all_cells()
        .map(|(i, cell)| {
            let at = activation(cell, i);
            let [x, y] = cell_xy(cell);
            if t < at {
                return fframes::svgr!(<rect x={x} y={y} width={CELL} height={CELL} fill="none" stroke={RULE} stroke-width="1.2" />);
            }
            count += 1;
            let pop = 1.0 - span(t, at, 0.3);
            let flicker = 0.65 + 0.35 * (t * (3.0 + 4.0 * hash(i + 7)) + hash(i) * 6.28).sin().abs();
            fframes::svgr!(<g>
                <rect x={x} y={y} width={CELL} height={CELL} fill={MACHINE} fill-opacity={0.18 + 0.7 * pop} stroke={MACHINE} stroke-width="1.2" />
                <circle cx={x + CELL / 2.0} cy={y + CELL / 2.0} r="3.4" fill={AGENT} opacity={flicker} />
            </g>)
        })
        .collect();

    let panels: Vec<Svgr> = (0..4)
        .map(|p| {
            let [x, y] = panel_xy(p);
            fframes::svgr!(<g>
                <rect x={x} y={y} width={PANEL_W} height={PANEL_H} fill={PANEL} stroke={RULE} stroke-width="1.5" />
                <text x={x + 16.0} y={y + 31.0} font-family={MONO} font-weight="700" font-size="17" fill={INK}>{PANEL_NAMES[p]}</text>
                <text x={x + PANEL_W - 16.0} y={y + 31.0} text-anchor="end" font-family={MONO} font-size="13" fill={MUTED}>"128 microVMs"</text>
            </g>)
        })
        .collect();

    // The seed thread and the lines to its first sub-agents, while the camera is close.
    let close = 1.0 - p;
    let subs: Vec<Svgr> = SUBS
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let g = ease_out(span(t, SUB_AT[i] - 0.15, 0.15));
            let a = cell_center(SEED);
            let b = cell_center(*s);
            let e = [lerp(a[0], b[0], g), lerp(a[1], b[1], g)];
            fframes::svgr!(<path d={format!("M{} {} L{} {}", a[0], a[1], e[0], e[1])} stroke={AGENT} stroke-width="0.8" opacity={close} />)
        })
        .collect();
    let [sx, sy] = cell_xy(SEED);
    let seed_label = fframes::svgr!(<g opacity={close * ease_out(span(t, SEED_AT, 0.3))}>
        <rect x={sx + CELL / 2.0 - 70.0} y={sy - 40.0} width="140" height="24" fill={PANEL} stroke={AGENT} stroke-width="0.6" />
        <text x={sx + CELL / 2.0} y={sy - 29.0} text-anchor="middle" font-family={SANS} font-weight="500" font-size="6.4" fill={INK}>"Migrate every service to the new auth SDK"</text>
        <text x={sx + CELL / 2.0} y={sy - 21.0} text-anchor="middle" font-family={MONO} font-size="4.6" fill={MUTED}>"thread · fanning out to sub-agents"</text>
    </g>);

    // After the drop, one cell is singled out.
    let call = ease_out(span(t, CALLOUT_AT, 0.3));
    let callout = if call > 0.0 {
        let [cx, cy] = cell_center(CALLOUT);
        let (lx, ly) = (cx - 60.0, 880.0);
        let ring = 14.0 + 6.0 * ((t - CALLOUT_AT) * 6.0).sin().abs();
        fframes::svgr!(<g opacity={call}>
            <circle cx={cx} cy={cy} r={ring} fill="none" stroke={INK} stroke-width="2.5" />
            <path d={format!("M{cx} {} V{} H{lx}", cy + ring, ly - 8.0)} fill="none" stroke={INK} stroke-width="1.5" />
            <text x={lx - 12.0} y={ly} text-anchor="end" font-family={MONO} font-size="19" fill={INK}>"agent-317 · its own microVM on gpu1"</text>
        </g>)
    } else {
        Svgr::empty()
    };

    let text = ease_out(span(t, SWARM_DROP_AT - 0.02, 0.3));
    let counter_k = if t >= SWARM_DROP_AT { 1.0 + 0.25 * (1.0 - spring(t, SWARM_DROP_AT)).abs() } else { 1.0 };
    fframes::svgr!(<g>
        <g transform={format!("translate({} {}) scale({zoom}) translate({} {})", anchor[0], anchor[1], -focus[0], -focus[1])}>
            {panels}
            {cells}
            {subs}
            {seed_label}
        </g>
        {callout}
        <rect x="0" y="0" width="860" height="1080" fill="url(#scrim)" opacity={p} />
        {feature_text(text, 3, "swarm", &["Hundreds of agents.", "One machine each."], "Fan a task out to a swarm of agents, each in its own Linux microVM, cut off from the host, your LAN, and each other.")}
        <g transform={format!("translate(120 880) scale({counter_k})")}>
            <rect x="-20" y="-100" width="660" height="170" fill={KELP_0} fill-opacity={0.85 * close} />
            <text x="0" y="0" font-family={MONO} font-weight="700" font-size="104" fill={AGENT}>{count.to_string()}</text>
            <text x="4" y="44" font-family={MONO} font-size="22" fill={MUTED}>"agents running · each in its own VM"</text>
        </g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// Anywhere: the web, the desktop app, and the phone, all on the same cluster.

const MINI_THREADS: [(&str, &str, bool); 3] = [
    ("Migrate to the new auth SDK", "512 agents", true),
    ("Fix the flaky auth test", "running", true),
    ("Upgrade the build to Node 24", "done", false),
];
const PLATFORM_NAMES: [&str; PLATFORMS] = ["Web", "macOS", "Linux", "Windows", "iPhone", "anastroctl", "MCP clients"];

/// A short thread list, `w` wide, with its top-left at (x, y).
fn mini_threads(x: f32, y: f32, w: f32, size: f32) -> Svgr<'static> {
    let rows: Vec<Svgr> = MINI_THREADS
        .iter()
        .enumerate()
        .map(|(i, (title, status, live))| {
            let ry = y + i as f32 * size * 3.2;
            fframes::svgr!(<g>
                <rect x={x} y={ry} width={w} height={size * 2.7} fill={KELP_0} stroke={RULE} stroke-width="1.2" />
                <circle cx={x + size * 0.9} cy={ry + size * 1.35} r={size * 0.28} fill={if *live { AGENT } else { MUTED }} />
                <text x={x + size * 1.7} y={ry + size * 1.25} font-family={SANS} font-weight="500" font-size={size} fill={INK}>{*title}</text>
                <text x={x + size * 1.7} y={ry + size * 2.2} font-family={MONO} font-size={size * 0.72} fill={MUTED}>{*status}</text>
            </g>)
        })
        .collect();
    fframes::svgr!(<g>{rows}</g>)
}

/// Scales `body` about the middle of the box (x, y, w, h).
fn about(x: f32, y: f32, w: f32, h: f32, k: f32) -> String {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    format!("translate({cx} {cy}) scale({k}) translate({} {})", -cx, -cy)
}

fn anywhere(t: f32) -> Svgr<'static> {
    let text = ease_out(span(t, 0.0, 0.3));

    let (a, k) = slam(t, DEVICE_AT[0]);
    let (x, y, w, h) = (800.0, 200.0, 640.0, 420.0);
    let web = fframes::svgr!(<g opacity={a} transform={about(x, y, w, h, k)}>
        <rect x={x} y={y} width={w} height={h} rx="10" fill={PANEL} stroke={INK} stroke-opacity="0.35" stroke-width="1.5" filter="url(#shadow)" />
        <circle cx={x + 22.0} cy={y + 22.0} r="6" fill={RULE} />
        <circle cx={x + 42.0} cy={y + 22.0} r="6" fill={RULE} />
        <circle cx={x + 62.0} cy={y + 22.0} r="6" fill={RULE} />
        <rect x={x + 150.0} y={y + 10.0} width={w - 300.0} height="24" rx="12" fill={KELP_0} />
        <text x={x + w / 2.0} y={y + 27.0} text-anchor="middle" font-family={MONO} font-size="14" fill={MUTED}>"anastro · web"</text>
        <text x={x + 28.0} y={y + 84.0} font-family={SANS} font-weight="500" font-size="24" fill={INK}>"Threads"</text>
        {mini_threads(x + 28.0, y + 110.0, w - 56.0, 22.0)}
    </g>);

    let (a, k) = slam(t, DEVICE_AT[1]);
    let (x, y, w, h) = (1040.0, 450.0, 560.0, 380.0);
    let desktop = fframes::svgr!(<g opacity={a} transform={about(x, y, w, h, k)}>
        <rect x={x} y={y} width={w} height={h} rx="12" fill={RAISED} stroke={INK} stroke-opacity="0.35" stroke-width="1.5" filter="url(#shadow)" />
        <circle cx={x + 22.0} cy={y + 22.0} r="6" fill={MUTED} fill-opacity="0.5" />
        <circle cx={x + 42.0} cy={y + 22.0} r="6" fill={MUTED} fill-opacity="0.5" />
        <circle cx={x + 62.0} cy={y + 22.0} r="6" fill={MUTED} fill-opacity="0.5" />
        <text x={x + w / 2.0} y={y + 28.0} text-anchor="middle" font-family={SANS} font-weight="500" font-size="16" fill={MUTED}>"Anastro"</text>
        {mark(x + 26.0, y + 52.0, 34.0, 1.0, 1.0, MARK_COLORS)}
        <text x={x + 70.0} y={y + 78.0} font-family={SANS} font-weight="500" font-size="22" fill={INK}>"Threads"</text>
        {mini_threads(x + 26.0, y + 106.0, w - 52.0, 20.0)}
    </g>);

    let (a, k) = slam(t, DEVICE_AT[2]);
    let (x, y, w, h) = (1610.0, 300.0, 220.0, 450.0);
    let phone = fframes::svgr!(<g opacity={a} transform={about(x, y, w, h, k)}>
        <rect x={x} y={y} width={w} height={h} rx="34" fill={KELP_0} stroke={INK} stroke-opacity="0.5" stroke-width="2" filter="url(#shadow)" />
        <rect x={x + w / 2.0 - 34.0} y={y + 14.0} width="68" height="20" rx="10" fill="#000000" />
        <text x={x + 20.0} y={y + 78.0} font-family={SANS} font-weight="500" font-size="20" fill={INK}>"Threads"</text>
        {mini_threads(x + 14.0, y + 98.0, w - 28.0, 13.0)}
        <rect x={x + 14.0} y={y + h - 70.0} width={w - 28.0} height="40" rx="20" fill={PANEL} stroke={RULE} />
        <text x={x + 30.0} y={y + h - 45.0} font-family={SANS} font-size="13" fill={MUTED}>"Steer the agent…"</text>
    </g>);

    let mut px = 800.0;
    let platforms: Vec<Svgr> = PLATFORM_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let w = tw(name, 22.0, 500) + 44.0;
            let x = px;
            px += w + 12.0;
            let (a, k) = slam(t, PLATFORM_AT + i as f32 * PLATFORM_EVERY);
            let color = if i < 5 { MACHINE } else { AGENT };
            fframes::svgr!(<g opacity={a} transform={about(x, 880.0, w, 50.0, k)}>
                <rect x={x} y="880" width={w} height="50" rx="25" fill={color} fill-opacity="0.12" stroke={color} stroke-width="1.6" />
                <text x={x + w / 2.0} y="913" text-anchor="middle" font-family={SANS} font-weight="500" font-size="22" fill={INK}>{*name}</text>
            </g>)
        })
        .collect();

    fframes::svgr!(<g>
        {feature_text(text, 4, "anywhere", &["Steer them", "from anywhere."], "The web, desktop apps for macOS, Linux, and Windows, your iPhone, the CLI, or any MCP client.")}
        {web}
        {desktop}
        {phone}
        {platforms}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// End: the kelp card, full frame, on the last drop.

fn end(t: f32) -> Svgr<'static> {
    let rise = ease_out(span(t, 0.0, 0.35));
    let legs = ease_out(span(t, 0.0, 0.4));
    let bar = spring(t, END_FUSE_AT);
    let (word_a, word_k) = slam(t, END_WORD_AT);
    let link = ease_out(span(t, END_LINK_AT, 0.4));
    let out = 1.0 - ease_in_out(span(t, END_SECONDS - 1.2, 1.2));
    fframes::svgr!(<g opacity={out}>
        <g transform={format!("translate(0 {})", (1.0 - rise) * 1080.0)}>
            <rect x="-40" y="-40" width="2000" height="1160" fill="url(#kelp)" />
            <rect x="-40" y="-40" width="2000" height="1160" fill="url(#fluted)" />
        </g>
        {mark(960.0 - 90.0, 150.0, 180.0, legs, bar, MARK_COLORS)}
        <g opacity={word_a} transform={format!("translate(960 470) scale({word_k}) translate(-960 -470)")}>
            <text x="960" y="490" text-anchor="middle" font-family={SANS} font-weight="300" font-size="150" letter-spacing="-5.2" fill="#ffffff">"Anastro"</text>
            <text x="960" y="566" text-anchor="middle" font-family={SANS} font-size="40" fill="#ffffff" fill-opacity="0.9">"The cluster for your coding agents."</text>
        </g>
        <g opacity={link} transform={format!("translate(0 {})", (1.0 - link) * 16.0)}>
            <text x="960" y="790" text-anchor="middle" font-family={MONO} font-weight="700" font-size="40" fill={KELP_0}>"anastro.dev"</text>
            <text x="960" y="844" text-anchor="middle" font-family={MONO} font-size="24" fill={KELP_0} fill-opacity="0.8">"github.com/leftshiftlabs/anastro"</text>
            <text x="960" y="972" text-anchor="middle" font-family={MONO} font-size="20" fill={KELP_0} fill-opacity="0.7">"open source · AGPL-3.0 · x86_64 + aarch64"</text>
        </g>
    </g>)
}
