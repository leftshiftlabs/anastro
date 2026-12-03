//! The Anastro app, redrawn from web/src in its dark theme (index.css): the shell and sidebar,
//! the Fleet page, a thread with subagents and the composer, the approval banner, and the
//! phone. Sizes are the app's own CSS pixels; a window scales them onto the frame.
use crate::timing::*;
use crate::*;

pub const BG: &str = "#1b1712";
pub const CARD: &str = "#221d17";
pub const POPOVER: &str = "#241f19";
pub const FG: &str = "#ede6da";
pub const FG_MUTED: &str = "#a49a8a";
/// `--agent`, the primary colour.
pub const GREEN: &str = "#52bb9c";
pub const ON_GREEN: &str = "#0f2a22";
/// `--machine`, also `--info`.
pub const PURPLE: &str = "#b59de8";
pub const INFO_FG: &str = "#c9b6f0";
pub const MESSAGE: &str = "#2a241d";
pub const SUCCESS_FG: &str = "#34d399";
pub const RUNNING: &str = "#10b981";
pub const AMBER: &str = "#fbbf24";
pub const RED: &str = "#f87171";
pub const WHITE: &str = "#ffffff";

pub const SIDEBAR_W: f32 = 256.0;

// ---------------------------------------------------------------------------------------------
// Primitives.

pub fn txt(x: f32, y: f32, s: impl Into<String>, size: f32, weight: u16, fill: &'static str, opacity: f32, anchor: &'static str, family: &'static str) -> Svgr<'static> {
    let s: String = s.into();
    fframes::svgr!(<text x={x} y={y} font-family={family} font-size={size} font-weight={format!("{weight}")} fill={fill} fill-opacity={opacity} text-anchor={anchor}>{s}</text>)
}

pub fn sans(x: f32, y: f32, s: impl Into<String>, size: f32, weight: u16, fill: &'static str) -> Svgr<'static> {
    txt(x, y, s, size, weight, fill, 1.0, "start", SANS)
}

pub fn sans_o(x: f32, y: f32, s: impl Into<String>, size: f32, weight: u16, fill: &'static str, opacity: f32) -> Svgr<'static> {
    txt(x, y, s, size, weight, fill, opacity, "start", SANS)
}

pub fn sans_end(x: f32, y: f32, s: impl Into<String>, size: f32, weight: u16, fill: &'static str) -> Svgr<'static> {
    txt(x, y, s, size, weight, fill, 1.0, "end", SANS)
}

pub fn mono(x: f32, y: f32, s: impl Into<String>, size: f32, fill: &'static str) -> Svgr<'static> {
    txt(x, y, s, size, 400, fill, 1.0, "start", MONO)
}

pub fn rect(x: f32, y: f32, w: f32, h: f32, r: f32, fill: &'static str, opacity: f32) -> Svgr<'static> {
    fframes::svgr!(<rect x={x} y={y} width={w.max(0.0)} height={h.max(0.0)} rx={r} fill={fill} fill-opacity={opacity} />)
}

pub fn outline(x: f32, y: f32, w: f32, h: f32, r: f32, stroke: &'static str, opacity: f32) -> Svgr<'static> {
    fframes::svgr!(<rect x={x + 0.5} y={y + 0.5} width={(w - 1.0).max(0.0)} height={(h - 1.0).max(0.0)} rx={r} fill="none" stroke={stroke} stroke-opacity={opacity} stroke-width="1" />)
}

pub fn hline(x1: f32, x2: f32, y: f32, opacity: f32) -> Svgr<'static> {
    fframes::svgr!(<path d={format!("M{x1} {} H{x2}", y + 0.5)} stroke={WHITE} stroke-opacity={opacity} stroke-width="1" />)
}

pub fn vline(x: f32, y1: f32, y2: f32, opacity: f32) -> Svgr<'static> {
    fframes::svgr!(<path d={format!("M{} {y1} V{y2}", x + 0.5)} stroke={WHITE} stroke-opacity={opacity} stroke-width="1" />)
}

pub fn dot(cx: f32, cy: f32, r: f32, fill: &'static str, opacity: f32) -> Svgr<'static> {
    fframes::svgr!(<circle cx={cx} cy={cy} r={r} fill={fill} fill-opacity={opacity} />)
}

/// `text` cut to `width` with an ellipsis, as `truncate` does.
pub fn fit(text: &str, size: f32, weight: u16, width: f32) -> String {
    if tw(text, size, weight) <= width {
        return text.into();
    }
    let mut out = String::new();
    for c in text.chars() {
        if tw(&format!("{out}{c}…"), size, weight) > width {
            break;
        }
        out.push(c);
    }
    format!("{}…", out.trim_end())
}

fn rr(x: f32, y: f32, w: f32, h: f32, r: f32) -> String {
    format!(
        "M{} {y}h{}a{r} {r} 0 0 1 {r} {r}v{}a{r} {r} 0 0 1 -{r} {r}h-{}a{r} {r} 0 0 1 -{r} -{r}v-{}a{r} {r} 0 0 1 {r} -{r}z",
        x + r,
        w - 2.0 * r,
        h - 2.0 * r,
        w - 2.0 * r,
        h - 2.0 * r
    )
}

fn circle(cx: f32, cy: f32, r: f32) -> String {
    format!("M{} {cy}a{r} {r} 0 1 0 {} 0a{r} {r} 0 1 0 -{} 0", cx - r, 2.0 * r, 2.0 * r)
}

/// A lucide icon (the app's icon set) at (x, y), `size` px square, stroke 2 on its 24 grid.
pub fn icon(name: &str, x: f32, y: f32, size: f32, color: &'static str) -> Svgr<'static> {
    let s = |v: &[&str]| v.iter().map(|p| p.to_string()).collect::<Vec<String>>();
    let paths: Vec<String> = match name {
        "search" => vec![circle(11.0, 11.0, 8.0), "m21 21-4.3-4.3".into()],
        "chevron-right" => s(&["m9 18 6-6-6-6"]),
        "chevron-down" => s(&["m6 9 6 6 6-6"]),
        "chevron-left" => s(&["m15 18-6-6 6-6"]),
        "folder" => s(&["M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"]),
        "hexagon" => s(&["M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16z"]),
        "server" => vec![rr(2.0, 2.0, 20.0, 8.0, 2.0), rr(2.0, 14.0, 20.0, 8.0, 2.0), "M6 6h.01".into(), "M6 18h.01".into()],
        "settings" => vec![
            "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z".into(),
            circle(12.0, 12.0, 3.0),
        ],
        "bot" => vec!["M12 8V4H8".into(), rr(4.0, 8.0, 16.0, 12.0, 2.0), "M2 14h2".into(), "M20 14h2".into(), "M15 13v2".into(), "M9 13v2".into()],
        "square-pen" => s(&["M12 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7", "M18.375 2.625a1 1 0 0 1 3 3l-9.013 9.014a2 2 0 0 1-.853.505l-2.873.84a.5.5 0 0 1-.62-.62l.84-2.873a2 2 0 0 1 .506-.852z"]),
        "panel-left" => vec![rr(3.0, 3.0, 18.0, 18.0, 2.0), "M9 3v18".into()],
        "panel-left-close" => vec![rr(3.0, 3.0, 18.0, 18.0, 2.0), "M9 3v18".into(), "m16 15-3-3 3-3".into()],
        "panel-bottom" => vec![rr(3.0, 3.0, 18.0, 18.0, 2.0), "M3 15h18".into()],
        "sun" => {
            let mut v = vec![circle(12.0, 12.0, 4.0)];
            v.extend(s(&["M12 2v2", "M12 20v2", "m4.93 4.93 1.41 1.41", "m17.66 17.66 1.41 1.41", "M2 12h2", "M20 12h2", "m6.34 17.66-1.41 1.41", "m19.07 4.93-1.41 1.41"]));
            v
        }
        "circle-dashed" => vec![circle(12.0, 12.0, 10.0)],
        "circle-check" => vec![circle(12.0, 12.0, 10.0), "m9 12 2 2 4-4".into()],
        "check" => s(&["M20 6 9 17l-5-5"]),
        "shield" => s(&["M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"]),
        "shield-question" => s(&["M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z", "M9.1 9a3 3 0 0 1 5.82 1c0 2-3 3-3 3", "M12 17h.01"]),
        "square-terminal" => vec!["m7 11 2-2-2-2".into(), "M11 13h4".into(), rr(3.0, 3.0, 18.0, 18.0, 2.0)],
        "sparkles" => s(&["M9.94 15.5A2 2 0 0 0 8.5 14.06l-6.13-1.58a.5.5 0 0 1 0-.96L8.5 9.94A2 2 0 0 0 9.94 8.5l1.58-6.13a.5.5 0 0 1 .96 0L14.06 8.5A2 2 0 0 0 15.5 9.94l6.13 1.58a.5.5 0 0 1 0 .96L15.5 14.06a2 2 0 0 0-1.44 1.44l-1.58 6.13a.5.5 0 0 1-.96 0z"]),
        "lock" => vec![rr(3.0, 11.0, 18.0, 11.0, 2.0), "M7 11V7a5 5 0 0 1 10 0v4".into()],
        "paperclip" => s(&["m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48"]),
        "mic" => s(&["M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z", "M19 10v2a7 7 0 0 1-14 0v-2", "M12 19v3"]),
        "arrow-up" => s(&["m5 12 7-7 7 7", "M12 19V5"]),
        "corner-down-left" => s(&["M20 4v7a4 4 0 0 1-4 4H4", "m9 10-5 5 5 5"]),
        "ellipsis" => s(&["M12 12h.01", "M19 12h.01", "M5 12h.01"]),
        "log-out" => s(&["M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4", "m16 17 5-5-5-5", "M21 12H9"]),
        "plus" => s(&["M5 12h14", "M12 5v14"]),
        "messages" => s(&["M14 9a2 2 0 0 1-2 2H6l-4 4V4a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2z", "M18 9h2a2 2 0 0 1 2 2v11l-4-4h-6a2 2 0 0 1-2-2v-1"]),
        "git-commit" => vec![circle(12.0, 12.0, 3.0), "M3 12h6".into(), "M15 12h6".into()],
        "globe" => vec![circle(12.0, 12.0, 10.0), "M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20".into(), "M2 12h20".into()],
        "rotate" => s(&["M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8", "M3 3v5h5"]),
        _ => Vec::new(),
    };
    let dash = if name == "circle-dashed" { "3.1 2.65" } else { "none" };
    let k = size / 24.0;
    let els: Vec<Svgr> = paths.into_iter().map(|d| fframes::svgr!(<path d={d} />)).collect();
    fframes::svgr!(<g transform={format!("translate({x} {y}) scale({k})")} fill="none" stroke={color} stroke-width="2" stroke-linecap="round" stroke-linejoin="round" stroke-dasharray={dash}>{els}</g>)
}

/// An icon turning about its centre, for live states.
pub fn spinning(name: &str, x: f32, y: f32, size: f32, color: &'static str, t: f32) -> Svgr<'static> {
    let (cx, cy) = (x + size / 2.0, y + size / 2.0);
    fframes::svgr!(<g transform={format!("rotate({} {cx} {cy})", t * 120.0)}>{icon(name, x, y, size, color)}</g>)
}

/// The brand mark at 20 px, as the sidebar draws it.
pub fn app_mark(x: f32, y: f32, size: f32) -> Svgr<'static> {
    mark(x, y, size, 1.0, 1.0, [GREEN, PURPLE, FG])
}

// ---------------------------------------------------------------------------------------------
// Windows.

#[derive(Clone, Copy, PartialEq)]
pub enum Chrome {
    /// The desktop app: a native title bar.
    Desktop,
    /// A browser at this address.
    Browser(&'static str),
}

impl Chrome {
    pub fn height(self) -> f32 {
        match self {
            Chrome::Desktop => 28.0,
            Chrome::Browser(_) => 44.0,
        }
    }
}

fn traffic_lights(x: f32, cy: f32) -> Svgr<'static> {
    fframes::svgr!(<g>
        <circle cx={x} cy={cy} r="6" fill="#ff5f57" />
        <circle cx={x + 20.0} cy={cy} r="6" fill="#febc2e" />
        <circle cx={x + 40.0} cy={cy} r="6" fill="#28c840" />
    </g>)
}

/// A window of `w` by `h` app pixels (content, below its chrome), drawn at (x, y) on the
/// frame, `k` frame pixels to an app pixel, with `body` clipped inside it.
pub fn window(id: &str, x: f32, y: f32, w: f32, h: f32, k: f32, chrome: Chrome, body: Svgr<'static>) -> Svgr<'static> {
    let ch = chrome.height();
    let total = h + ch;
    let clip = format!("win-{id}");
    let bar = match chrome {
        Chrome::Desktop => fframes::svgr!(<g>
            <rect x="0" y="0" width={w} height={ch} fill="#2b2621" />
            {traffic_lights(18.0, 14.0)}
            {txt(w / 2.0, 18.5, "Anastro", 13.0, 600, FG_MUTED, 1.0, "middle", SANS)}
            {hline(0.0, w, ch - 1.0, 0.07)}
        </g>),
        Chrome::Browser(url) => {
            let field_w = (w * 0.42).min(520.0);
            let fx = (w - field_w) / 2.0;
            fframes::svgr!(<g>
                <rect x="0" y="0" width={w} height={ch} fill="#2b2621" />
                {traffic_lights(18.0, 22.0)}
                {icon("chevron-left", 86.0, 13.0, 18.0, FG_MUTED)}
                {icon("chevron-right", 112.0, 13.0, 18.0, FG_MUTED)}
                {rect(fx, 8.0, field_w, 28.0, 8.0, WHITE, 0.07)}
                {icon("lock", fx + field_w / 2.0 - tw(url, 13.0, 400) / 2.0 - 18.0, 15.5, 12.0, FG_MUTED)}
                {txt(w / 2.0, 26.5, url, 13.0, 400, FG, 0.8, "middle", SANS)}
                {hline(0.0, w, ch - 1.0, 0.07)}
            </g>)
        }
    };
    fframes::svgr!(<g transform={format!("translate({x} {y}) scale({k})")}>
        <rect x="0" y="0" width={w} height={total} rx="12" fill={BG} filter="url(#shadow)" />
        <clipPath id={clip.clone()}><rect x="0" y="0" width={w} height={total} rx="12" /></clipPath>
        <g clip-path={format!("url(#{clip})")}>
            {bar}
            <g transform={format!("translate(0 {ch})")}>
                <rect x="0" y="0" width={w} height={h} fill={BG} />
                {body}
            </g>
        </g>
        <rect x="0.5" y="0.5" width={w - 1.0} height={total - 1.0} rx="12" fill="none" stroke={WHITE} stroke-opacity="0.12" />
    </g>)
}

// ---------------------------------------------------------------------------------------------
// The sidebar.

#[derive(Clone, Copy)]
pub enum Status {
    Working,
    Approval,
    Waiting,
    Done,
    Age(&'static str),
}

pub struct Side {
    /// Title, status, and how far it has appeared (0..1).
    pub threads: Vec<(&'static str, Status, f32)>,
    pub active: Option<usize>,
    /// Name, state dot colour, appeared.
    pub machines: Vec<(&'static str, &'static str, f32)>,
    pub machine_count: usize,
    pub fleet: bool,
    pub t: f32,
}

/// A thread row's status, right-aligned at `right`: the icon and label, and their width.
fn status_tag(right: f32, cy: f32, st: Status, t: f32) -> (Svgr<'static>, f32) {
    let (name, label, color) = match st {
        Status::Working => ("circle-dashed", "Working", INFO_FG),
        Status::Approval => ("shield-question", "Approval", AMBER),
        Status::Waiting => ("circle-dashed", "Waiting", FG_MUTED),
        Status::Done => ("circle-check", "Done", SUCCESS_FG),
        Status::Age(age) => {
            let w = tw(age, 12.0, 400);
            return (sans_o(right - w, cy + 4.0, age, 12.0, 400, FG_MUTED, 1.0), w);
        }
    };
    let lw = tw(label, 12.0, 500);
    let ix = right - lw - 18.0;
    let ic = if matches!(st, Status::Working) { spinning(name, ix, cy - 7.0, 14.0, color, t) } else { icon(name, ix, cy - 7.0, 14.0, color) };
    (fframes::svgr!(<g>{ic}{sans(right - lw, cy + 4.0, label, 12.0, 500, color)}</g>), lw + 18.0)
}

pub fn sidebar(h: f32, s: &Side) -> Svgr<'static> {
    let w = SIDEBAR_W;
    let mut els: Vec<Svgr> = vec![rect(0.0, 0.0, w, h, 0.0, CARD, 1.0), vline(w - 1.0, 0.0, h, 0.08)];

    // Top bar: the mark, the org menu, and three icon buttons.
    els.push(app_mark(16.0, 16.0, 20.0));
    els.push(sans(46.0, 31.0, "leftshift", 14.0, 600, FG));
    els.push(icon("chevron-down", 50.0 + tw("leftshift", 14.0, 600), 19.0, 14.0, FG_MUTED));
    for (i, name) in ["sun", "panel-left-close", "square-pen"].iter().enumerate() {
        els.push(icon(name, 170.0 + i as f32 * 28.0, 19.0, 14.0, FG_MUTED));
    }

    // Search and the assistant.
    els.push(rect(8.0, 56.0, w - 16.0, 32.0, 6.0, WHITE, 0.03));
    els.push(icon("search", 16.0, 64.0, 16.0, FG_MUTED));
    els.push(sans_o(40.0, 77.0, "Search", 14.0, 400, FG_MUTED, 1.0));
    els.push(icon("bot", 16.0, 100.0, 16.0, FG));
    els.push(sans_o(40.0, 113.0, "Assistant", 14.0, 500, FG, 0.9));

    // One-off threads, the Projects label, and the project.
    els.push(icon("chevron-right", 12.0, 141.0, 14.0, FG_MUTED));
    els.push(icon("folder", 30.0, 140.0, 16.0, FG_MUTED));
    els.push(sans_o(54.0, 153.0, "One-off threads", 14.0, 500, FG, 0.9));
    els.push(sans_o(16.0, 187.0, "Projects", 12.0, 500, FG_MUTED, 1.0));
    els.push(icon("plus", w - 30.0, 176.0, 14.0, FG_MUTED));
    els.push(icon("chevron-down", 12.0, 207.0, 14.0, FG_MUTED));
    els.push(icon("folder", 30.0, 206.0, 16.0, FG_MUTED));
    els.push(sans_o(54.0, 219.0, "anastro", 14.0, 500, FG, 0.9));

    let mut y = 232.0;
    for (i, (title, st, a)) in s.threads.iter().enumerate() {
        if *a <= 0.0 {
            continue;
        }
        let active = s.active == Some(i);
        let (tag, tag_w) = status_tag(w - 18.0, y + 18.0, *st, s.t);
        let strong = active || matches!(st, Status::Working | Status::Approval);
        let title = fit(title, 14.0, if strong { 500 } else { 400 }, w - 18.0 - tag_w - 10.0 - 44.0);
        let row = fframes::svgr!(<g opacity={*a} transform={format!("translate({} 0)", (1.0 - a) * -10.0)}>
            {if active { rect(8.0, y, w - 16.0, 36.0, 6.0, WHITE, 0.05) } else { Svgr::empty() }}
            {sans_o(44.0, y + 23.0, title, 14.0, if strong { 500 } else { 400 }, FG, if strong { 1.0 } else { 0.75 })}
            {tag}
        </g>);
        els.push(row);
        y += 38.0 * a.min(1.0);
    }
    y += 2.0;
    els.push(icon("chevron-right", 12.0, y + 9.0, 14.0, FG_MUTED));
    els.push(icon("folder", 30.0, y + 8.0, 16.0, FG_MUTED));
    els.push(sans_o(54.0, y + 21.0, "website", 14.0, 500, FG, 0.9));
    y += 32.0 + 16.0;

    els.push(sans_o(16.0, y + 18.0, "Machines", 12.0, 500, FG_MUTED, 1.0));
    els.push(sans_o(20.0 + tw("Machines", 12.0, 500), y + 18.0, format!("{}", s.machine_count), 12.0, 500, FG_MUTED, 0.7));
    y += 30.0;
    for (name, color, a) in &s.machines {
        if *a <= 0.0 {
            continue;
        }
        els.push(fframes::svgr!(<g opacity={*a}>
            {icon("hexagon", 16.0, y + 8.0, 16.0, PURPLE)}
            {txt(40.0, y + 20.5, *name, 12.0, 400, FG, 0.85, "start", MONO)}
            {dot(w - 22.0, y + 16.0, 4.0, color, 1.0)}
        </g>));
        y += 32.0 * a.min(1.0);
    }

    // Footer.
    let fy = h - 152.0;
    els.push(rect(0.0, fy, w - 1.0, 152.0, 0.0, CARD, 1.0));
    els.push(hline(0.0, w - 1.0, fy, 0.08));
    for (i, (name, label)) in [("hexagon", "Machines"), ("server", "Fleet"), ("settings", "Settings")].iter().enumerate() {
        let ry = fy + 8.0 + i as f32 * 34.0;
        if *label == "Fleet" && s.fleet {
            els.push(rect(8.0, ry, w - 16.0, 32.0, 6.0, WHITE, 0.05));
        }
        let c = if *name == "hexagon" { PURPLE } else { FG };
        els.push(icon(name, 16.0, ry + 8.0, 16.0, c));
        els.push(sans_o(40.0, ry + 21.0, *label, 14.0, 500, FG, 0.9));
    }
    els.push(dot(26.0, h - 24.0, 10.0, WHITE, 0.06));
    els.push(txt(26.0, h - 20.0, "A", 11.0, 600, FG, 1.0, "middle", SANS));
    els.push(sans_o(44.0, h - 20.0, "Ada", 12.0, 400, FG, 0.9));
    els.push(icon("log-out", w - 30.0, h - 31.0, 14.0, FG_MUTED));

    fframes::svgr!(<g>{els}</g>)
}

// ---------------------------------------------------------------------------------------------
// The Fleet page (routes/ops.tsx).

/// Name, architecture and size, version, CPUs, memory in GiB, and the machines it ends with.
pub const NODE_ROWS: [(&str, &str, u32, u32, u32); NODES] = [
    ("cp1", "x86_64", 32, 128, 9),
    ("cp2", "aarch64", 32, 128, 11),
    ("cp3", "x86_64", 32, 128, 8),
    ("gpu1", "x86_64", 64, 512, 18),
    ("arm1", "aarch64", 48, 192, 14),
];

/// Machines on node `i` at `lt` seconds into the cluster scene.
pub fn machines_on(i: usize, lt: f32) -> u32 {
    let p = ease_in_out(span(lt, AGENTS_AT + i as f32 * 0.12, 2.6));
    (NODE_ROWS[i].4 as f32 * p).round() as u32
}

fn stat(x: f32, y: f32, w: f32, label: &str, value: String, detail: Option<String>) -> Svgr<'static> {
    fframes::svgr!(<g>
        {rect(x, y, w, 84.0, 12.0, CARD, 0.4)}
        {outline(x, y, w, 84.0, 12.0, WHITE, 0.05)}
        {sans_o(x + 16.0, y + 28.0, label.to_string(), 12.0, 400, FG_MUTED, 1.0)}
        {sans(x + 16.0, y + 54.0, value, 18.0, 600, FG)}
        {match detail { Some(d) => sans_o(x + 16.0, y + 72.0, d, 12.0, 400, FG_MUTED, 1.0), None => Svgr::empty() }}
    </g>)
}

fn meter(x: f32, y: f32, w: f32, used: f32) -> Svgr<'static> {
    let color = if used >= 1.0 { RED } else if used > 0.8 { AMBER } else { GREEN };
    fframes::svgr!(<g>
        {rect(x, y, w, 6.0, 3.0, WHITE, 0.066)}
        {rect(x, y, w * used.clamp(0.0, 1.0), 6.0, 3.0, color, 1.0)}
    </g>)
}

/// The Fleet page, `w` wide, `lt` seconds into the cluster scene: workers join one a beat,
/// then machines start on them.
pub fn fleet(w: f32, lt: f32) -> Svgr<'static> {
    let mut els: Vec<Svgr> = Vec::new();
    // The ops tabs.
    let mut x = 16.0;
    for (i, tab) in ["Fleet", "Backups", "Upgrades", "Storage", "Users", "Audit"].iter().enumerate() {
        let bw = tw(tab, 14.0, 500) + 24.0;
        if i == 0 {
            els.push(rect(x, 16.0, bw, 32.0, 8.0, WHITE, 0.06));
        }
        els.push(sans_o(x + 12.0, 37.0, *tab, 14.0, 500, FG, if i == 0 { 1.0 } else { 0.8 }));
        x += bw + 8.0;
    }
    // Header.
    let joined: Vec<f32> = NODE_AT.iter().map(|at| ease_out(span(lt, *at, 0.5))).collect();
    let ready = joined.iter().filter(|a| **a > 0.5).count();
    els.push(hline(0.0, w, 116.0, 0.08));
    els.push(sans(20.0, 89.0, "Fleet", 14.0, 600, FG));
    els.push(sans_o(32.0 + tw("Fleet", 14.0, 600), 89.0, format!("{ready} workers"), 14.0, 400, FG_MUTED, 1.0));

    let pad = 20.0;
    let inner = w - pad * 2.0;
    els.push(sans_o(pad + 4.0, 150.0, "Every node runs v0.9.2", 14.0, 400, FG_MUTED, 1.0));

    let machines: Vec<u32> = (0..NODES).map(|i| if joined[i] > 0.0 { machines_on(i, lt) } else { 0 }).collect();
    let total: u32 = machines.iter().sum();
    let cpus: u32 = (0..NODES).filter(|i| joined[*i] > 0.5).map(|i| NODE_ROWS[i].2).sum();
    let mem: u32 = (0..NODES).filter(|i| joined[*i] > 0.5).map(|i| NODE_ROWS[i].3).sum();
    let sw = (inner - 36.0) / 4.0;
    let sy = 168.0;
    els.push(stat(pad, sy, sw, "Workers ready", format!("{ready} of {NODES}"), None));
    els.push(stat(pad + (sw + 12.0), sy, sw, "Machines on workers", format!("{total}"), None));
    els.push(stat(pad + (sw + 12.0) * 2.0, sy, sw, "CPUs allocated", format!("{} of {cpus}", total * 2), None));
    els.push(stat(pad + (sw + 12.0) * 3.0, sy, sw, "Memory allocated", format!("{} GiB", total * 4), Some(format!("of {mem} GiB"))));

    els.push(sans(pad + 4.0, 298.0, "Workers", 16.0, 600, FG));
    let ty = 314.0;
    let row_h = 60.0;
    let table_h = 36.0 + row_h * NODES as f32;
    els.push(rect(pad, ty, inner, table_h, 12.0, CARD, 0.4));
    els.push(outline(pad, ty, inner, table_h, 12.0, WHITE, 0.05));
    let cols = [16.0, inner * 0.2, inner * 0.31, inner * 0.49, inner * 0.6, inner * 0.79];
    for (c, label) in ["Node", "State", "Version", "Machines", "CPU", "Memory"].iter().enumerate() {
        els.push(sans_o(pad + cols[c], ty + 23.0, *label, 12.0, 500, FG_MUTED, 1.0));
    }
    for (i, (name, arch, cpu, gib, _)) in NODE_ROWS.iter().enumerate() {
        let a = joined[i];
        if a <= 0.0 {
            continue;
        }
        let y = ty + 36.0 + i as f32 * row_h;
        let m = machines[i];
        let flash = (1.0 - span(lt, NODE_AT[i], 0.9)) * 0.10;
        els.push(fframes::svgr!(<g opacity={a} transform={format!("translate(0 {})", (1.0 - a) * 12.0)}>
            {hline(pad, pad + inner, y, 0.08)}
            {rect(pad, y + 1.0, inner, row_h - 1.0, 0.0, GREEN, flash)}
            {icon("server", pad + cols[0], y + 13.0, 14.0, FG_MUTED)}
            {sans(pad + cols[0] + 22.0, y + 25.0, *name, 14.0, 500, FG)}
            {sans_o(pad + cols[0] + 22.0, y + 44.0, format!("{arch} · {cpu} CPU · {gib} GiB"), 12.0, 400, FG_MUTED, 1.0)}
            {rect(pad + cols[1], y + 11.0, 52.0, 20.0, 6.0, RUNNING, 0.14)}
            {sans(pad + cols[1] + 9.0, y + 25.5, "ready", 12.0, 500, SUCCESS_FG)}
            {txt(pad + cols[2], y + 25.0, "v0.9.2 · 3f2c1a0", 12.0, 400, FG, 0.85, "start", MONO)}
            {sans(pad + cols[3], y + 25.0, format!("{m}"), 14.0, 400, FG)}
            {sans(pad + cols[4], y + 25.0, format!("{} of {cpu}", m * 2), 14.0, 400, FG)}
            {meter(pad + cols[4], y + 34.0, inner * 0.15, (m * 2) as f32 / *cpu as f32)}
            {sans(pad + cols[5], y + 25.0, format!("{} of {gib} GiB", m * 4), 14.0, 400, FG)}
            {meter(pad + cols[5], y + 34.0, inner * 0.15, (m * 4) as f32 / *gib as f32)}
        </g>));
    }
    fframes::svgr!(<g>{els}</g>)
}

// ---------------------------------------------------------------------------------------------
// A thread (routes/thread.tsx, components/chat).

pub const SWARM_TITLE: &str = "Migrate every service to the new auth SDK";
pub const SWARM_PROMPT: &str = "Migrate every service to the new auth SDK. One subagent per service, each on its own machine, and open a PR for each.";
pub const SWARM_REPLY: &str = "Twelve services still use the old SDK. Starting a subagent for each, on its own machine; I'll review their PRs as they land.";
pub const SUBAGENTS: [(&str, &str); 4] = [
    ("auth-gateway", "Swapping session middleware to auth v2"),
    ("billing", "Updating token refresh in the webhook handler"),
    ("search-api", "Replacing the legacy JWT verifier"),
    ("notifications", "Migrating service-to-service credentials"),
];

/// The thread's top bar: the breadcrumb, then status and machines on the right.
fn thread_topbar(w: f32, title: &str, status: (&'static str, &'static str), machines: usize, t: f32) -> Svgr<'static> {
    let crumb_w = tw("anastro", 14.0, 500);
    let (label, color) = status;
    let lw = tw(label, 12.0, 500);
    let mlabel = format!("{machines} machine{}", if machines == 1 { "" } else { "s" });
    let mw_ = tw(&mlabel, 12.0, 400);
    let right = w - 16.0 - 16.0 - 12.0 - 16.0 - 12.0;
    let mx = right - mw_ - 40.0;
    let sx = mx - 16.0 - lw - 12.0;
    let title = fit(title, 14.0, 500, sx - (16.0 + 20.0 + crumb_w + 32.0) - 16.0);
    let pulse = if label == "Working" { 0.5 + 0.5 * ((t * 3.0).sin() * 0.5 + 0.5) } else { 1.0 };
    fframes::svgr!(<g>
        {hline(0.0, w, 51.0, 0.08)}
        {icon("folder", 16.0, 19.0, 14.0, FG_MUTED)}
        {sans_o(36.0, 31.0, "anastro", 14.0, 500, FG_MUTED, 1.0)}
        {sans_o(48.0 + crumb_w, 31.0, "/", 14.0, 500, FG_MUTED, 0.6)}
        {sans(64.0 + crumb_w, 31.0, title, 14.0, 500, FG)}
        {dot(sx + 3.0, 26.0, 3.0, color, pulse)}
        {sans(sx + 12.0, 30.0, label, 12.0, 500, color)}
        {icon("hexagon", mx, 20.0, 12.0, FG_MUTED)}
        {sans_o(mx + 18.0, 30.0, mlabel, 12.0, 400, FG_MUTED, 1.0)}
        {icon("chevron-down", mx + 22.0 + mw_, 20.0, 12.0, FG_MUTED)}
        {icon("messages", right + 12.0, 18.0, 16.0, FG_MUTED)}
        {icon("panel-bottom", right + 40.0, 18.0, 16.0, FG_MUTED)}
    </g>)
}

/// A right-aligned user message ending at `right`, from `y`; returns it and its height.
fn user_message(right: f32, y: f32, col: f32, text: &str, size: f32) -> (Svgr<'static>, f32) {
    let lh = size * 1.625;
    let lines = wrap(text, size, 400, col * 0.8 - 24.0);
    let bw = lines.iter().map(|l| tw(l, size, 400)).fold(0.0, f32::max) + 24.0;
    let bh = lines.len() as f32 * lh + 20.0;
    let x = right - bw;
    let texts: Vec<Svgr> = lines.into_iter().enumerate().map(|(i, l)| sans(x + 12.0, y + 10.0 + lh * (i as f32 + 0.72), l, size, 400, FG)).collect();
    (fframes::svgr!(<g>{rect(x, y, bw, bh, 16.0, MESSAGE, 1.0)}{texts}</g>), bh)
}

fn paragraph(x: f32, y: f32, width: f32, text: &str, size: f32) -> (Svgr<'static>, f32) {
    let lh = size * 1.625;
    let lines = wrap(text, size, 400, width);
    let n = lines.len();
    let texts: Vec<Svgr> = lines.into_iter().enumerate().map(|(i, l)| sans(x, y + lh * (i as f32 + 0.72), l, size, 400, FG)).collect();
    (fframes::svgr!(<g>{texts}</g>), n as f32 * lh)
}

/// A finished group of tool calls, folded into one row.
fn tool_row(x: f32, y: f32, label: &str, size: f32) -> Svgr<'static> {
    fframes::svgr!(<g>
        {icon("square-terminal", x + 4.0, y + 4.0, 16.0, FG_MUTED)}
        {sans_o(x + 28.0, y + 17.0, label.to_string(), size, 400, FG_MUTED, 1.0)}
        {icon("chevron-right", x + 32.0 + tw(label, size, 400), y + 6.0, 12.0, FG_MUTED)}
    </g>)
}

/// One subagent row: avatar with status dot, title and preview, status and time.
fn subagent_row(x: f32, y: f32, w: f32, title: &str, preview: &str, status: &str, dot_color: &'static str, elapsed: f32, size: f32) -> Svgr<'static> {
    let secs = elapsed.max(0.0) as u32;
    let right = format!("{status} · {}:{:02}", secs / 60, secs % 60);
    let rw = tw(&right, size, 400);
    let preview = fit(preview, size, 400, w - 44.0 - rw - 40.0);
    fframes::svgr!(<g>
        <circle cx={x + 20.0} cy={y + 22.0} r="12" fill={BG} stroke={WHITE} stroke-opacity="0.12" />
        {icon("bot", x + 13.0, y + 15.0, 14.0, FG)}
        <circle cx={x + 29.0} cy={y + 31.0} r="4" fill={dot_color} stroke={BG} stroke-width="2" />
        {sans(x + 44.0, y + 18.0, title.to_string(), size, 500, FG)}
        {sans_o(x + 44.0, y + 35.0, preview, size, 400, FG_MUTED, 1.0)}
        {sans_o(x + w - 26.0 - rw, y + 27.0, right, size, 400, FG_MUTED, 1.0)}
        {icon("chevron-right", x + w - 20.0, y + 15.0, 14.0, FG_MUTED)}
    </g>)
}

/// The composer, `w` wide at (x, y): placeholder, toolbar, and the stop or send button.
/// `compact` drops the effort chip and the mic, as the phone's narrow composer does.
fn composer(x: f32, y: f32, w: f32, working: bool, size: f32, compact: bool) -> Svgr<'static> {
    let h = 104.0;
    let tx = x + 16.0;
    let lead = "Steer the agent, or ";
    let tail = " to queue…";
    let ph = if working {
        let w1 = tw(lead, size, 400);
        let w2 = mw("⌘", size * 0.92);
        fframes::svgr!(<g>
            {sans_o(tx, y + 30.0, lead, size, 400, FG_MUTED, 0.8)}
            {txt(tx + w1, y + 30.0, "⌘", size * 0.92, 400, FG_MUTED, 0.8, "start", MONO)}
            {icon("corner-down-left", tx + w1 + w2 + 1.0, y + 30.0 - size * 0.82, size * 0.9, FG_MUTED)}
            {sans_o(tx + w1 + w2 + size * 0.9 + 2.0, y + 30.0, tail, size, 400, FG_MUTED, 0.8)}
        </g>)
    } else {
        sans_o(tx, y + 30.0, "Ask anything…", size, 400, FG_MUTED, 0.8)
    };
    let by = y + h - 40.0;
    let mut chips: Vec<Svgr> = Vec::new();
    let mut cx = x + 8.0;
    chips.push(icon("paperclip", cx + 6.0, by + 6.0, 16.0, FG_MUTED));
    cx += 36.0;
    for (ic, label) in [("sparkles", "auto"), ("", "high"), ("lock", "Supervised")] {
        if compact && ic.is_empty() {
            continue;
        }
        let lw = tw(label, 14.0, 400);
        if ic.is_empty() {
            // The effort glyph: rising bars, the first three filled.
            let bars: Vec<Svgr> = (0..4).map(|b| rect(cx + 8.0 + b as f32 * 4.0, by + 20.0 - 3.0 * (b + 1) as f32, 2.0, 3.0 * (b + 1) as f32, 0.5, FG_MUTED, if b < 3 { 1.0 } else { 0.4 })).collect();
            chips.push(fframes::svgr!(<g>{bars}</g>));
            chips.push(sans_o(cx + 30.0, by + 19.0, label, 14.0, 400, FG_MUTED, 1.0));
            cx += 30.0 + lw + 24.0;
        } else {
            chips.push(icon(ic, cx + 6.0, by + 7.0, 14.0, FG_MUTED));
            chips.push(sans_o(cx + 26.0, by + 19.0, label, 14.0, 400, FG_MUTED, 1.0));
            chips.push(icon("chevron-down", cx + 30.0 + lw, by + 9.0, 12.0, FG_MUTED));
            cx += 30.0 + lw + 24.0;
        }
    }
    let bx = x + w - 24.0;
    let button = if working {
        fframes::svgr!(<g><circle cx={bx} cy={by + 14.0} r="16" fill="#ef4444" fill-opacity="0.9" />{rect(bx - 4.0, by + 10.0, 8.0, 8.0, 1.5, WHITE, 1.0)}</g>)
    } else {
        fframes::svgr!(<g><circle cx={bx} cy={by + 14.0} r="16" fill={GREEN} /><path d={format!("M{} {} V{} M{} {} L{} {} M{} {} L{} {}", bx, by + 19.5, by + 9.5, bx, by + 9.5, bx - 4.0, by + 13.5, bx, by + 9.5, bx + 4.0, by + 13.5)} stroke={ON_GREEN} stroke-width="1.8" stroke-linecap="round" fill="none" /></g>)
    };
    fframes::svgr!(<g>
        <rect x={x} y={y} width={w} height={h} rx="16" fill="#151210" fill-opacity="0.92" stroke={WHITE} stroke-opacity="0.06" />
        {ph}
        {chips}
        {if compact { Svgr::empty() } else { icon("mic", bx - 44.0, by + 6.0, 16.0, FG_MUTED) }}
        {button}
    </g>)
}

/// The swarm's thread, `w` by `h`: the prompt, the reply, and subagents starting.
/// `reveal` brings in the prompt, the tool calls and the reply; `subs` is how far each
/// subagent row has appeared, and `extra` counts more started off-screen.
pub fn thread_swarm(w: f32, h: f32, t: f32, reveal: [f32; 3], subs: [f32; 4], extra: usize) -> Svgr<'static> {
    let col = 736.0_f32.min(w - 40.0);
    let x0 = (w - col) / 2.0 + 20.0;
    let cw = col - 40.0;
    let mut y = 52.0 + 24.0;
    let (bubble, bh) = user_message(x0 + cw, y, cw, SWARM_PROMPT, 15.0);
    y += bh + 16.0;
    let tools = tool_row(x0, y, "Ran 3 commands", 14.0);
    y += 24.0 + 12.0;
    let (reply, rh) = paragraph(x0, y, cw, SWARM_REPLY, 15.0);
    y += rh + 18.0;
    let started = subs.iter().filter(|a| **a > 0.3).count() + extra;
    let group = if started > 0 {
        let label = format!("{started} subagent{}", if started == 1 { "" } else { "s" });
        let lw = tw(&label, 13.0, 600);
        fframes::svgr!(<g>
            {sans(x0 + 2.0, y + 14.0, label, 13.0, 600, FG)}
            {sans_o(x0 + 8.0 + lw, y + 14.0, format!("· {started} working"), 13.0, 400, FG_MUTED, 1.0)}
        </g>)
    } else {
        Svgr::empty()
    };
    y += 26.0;
    let rows: Vec<Svgr> = SUBAGENTS
        .iter()
        .enumerate()
        .filter(|(i, _)| subs[*i] > 0.0)
        .map(|(i, (title, preview))| {
            let a = subs[i];
            let ry = y + i as f32 * 48.0;
            fframes::svgr!(<g opacity={a} transform={format!("translate(0 {})", (1.0 - a) * 10.0)}>
                {subagent_row(x0 + 16.0, ry, cw - 16.0, title, preview, "Running", PURPLE, (t - 0.8 * i as f32) * 2.0, 12.0)}
            </g>)
        })
        .collect();
    let rail = fframes::svgr!(<g opacity={clamp01(subs[0] * 2.0)}>{vline(x0 + 4.0, y, y + 4.0 * 48.0 - 8.0, 0.1)}</g>);
    let rise = |a: f32| format!("translate(0 {})", (1.0 - a) * 12.0);
    fframes::svgr!(<g>
        {thread_topbar(w, SWARM_TITLE, ("Working", GREEN), 1 + started, t)}
        <g opacity={reveal[0]} transform={rise(reveal[0])}>{bubble}</g>
        <g opacity={reveal[1]} transform={rise(reveal[1])}>{tools}</g>
        <g opacity={reveal[2]} transform={rise(reveal[2])}>{reply}</g>
        {group}
        {rail}
        {rows}
        {composer(x0 - 12.0, h - 120.0, cw + 24.0, true, 14.0, false)}
    </g>)
}

/// A subagent's own thread mid-run: its instruction, a live command, and the reply so far.
pub fn thread_live(w: f32, h: f32, t: f32, title: &str, prompt: &str, command: &str, output: &str, reply: &str) -> Svgr<'static> {
    let col = 736.0_f32.min(w - 40.0);
    let x0 = (w - col) / 2.0 + 20.0;
    let cw = col - 40.0;
    let mut y = 52.0 + 24.0;
    let (bubble, bh) = user_message(x0 + cw, y, cw, prompt, 15.0);
    y += bh + 16.0;
    let secs = (t * 1.0 + 12.0) as u32;
    let running = format!("Running · {secs}s");
    let live = fframes::svgr!(<g>
        {icon("square-terminal", x0 + 4.0, y + 4.0, 16.0, FG_MUTED)}
        {txt(x0 + 28.0, y + 17.0, command.to_string(), 13.0, 400, FG, 0.9, "start", MONO)}
        {sans_o(x0 + 40.0 + mw(command, 13.0), y + 17.0, running, 14.0, 400, FG_MUTED, 1.0)}
        {txt(x0 + 28.0, y + 39.0, output.to_string(), 12.0, 400, FG_MUTED, 1.0, "start", MONO)}
    </g>);
    y += 56.0;
    let (para, _) = paragraph(x0, y, cw, reply, 15.0);
    fframes::svgr!(<g>
        {thread_topbar(w, title, ("Working", GREEN), 1, t)}
        {bubble}
        {para}
        {live}
        {composer(x0 - 12.0, h - 120.0, cw + 24.0, true, 14.0, false)}
    </g>)
}

pub const MACHINES_TITLE: &str = "billing: move to auth v2";
pub const MACHINES_PROMPT: &str = "Migrate billing to the new auth SDK and open a PR.";
pub const MACHINES_REPLY: &str = "The e2e suite takes 40 minutes on one machine. Starting Postgres and Redis for it, three shards to run it in parallel, and a Mac for the iOS client tests.";
/// The machines the billing agent starts: name, environment, size.
pub const SPAWNED: [(&str, &str, &str); 6] = [
    ("billing-pg", "Nix flake", "2 CPU · 4 GiB"),
    ("billing-redis", "Base image", "1 CPU · 2 GiB"),
    ("billing-e2e-1", "Project default", "4 CPU · 8 GiB"),
    ("billing-e2e-2", "Project default", "4 CPU · 8 GiB"),
    ("billing-e2e-3", "Project default", "4 CPU · 8 GiB"),
    ("billing-ios", "macOS", "4 CPU · 8 GiB"),
];

/// A subagent's thread as it creates machines of its own. `ages` is seconds since each of
/// `SPAWNED` was created, negative before.
pub fn thread_machines(w: f32, h: f32, t: f32, ages: [f32; 6]) -> Svgr<'static> {
    let col = 736.0_f32.min(w - 40.0);
    let x0 = (w - col) / 2.0 + 20.0;
    let cw = col - 40.0;
    let mut y = 52.0 + 24.0;
    let (bubble, bh) = user_message(x0 + cw, y, cw, MACHINES_PROMPT, 15.0);
    y += bh + 16.0;
    let tools = tool_row(x0, y, "Ran 4 commands", 14.0);
    y += 36.0;
    let (para, ph) = paragraph(x0, y, cw, MACHINES_REPLY, 15.0);
    y += ph + 18.0;
    let made = ages.iter().filter(|a| **a >= 0.0).count();
    let up = ages.iter().filter(|a| **a >= 0.7).count();
    let group = if made > 0 {
        let label = format!("Created {made} machine{}", if made == 1 { "" } else { "s" });
        let lw = tw(&label, 13.0, 600);
        fframes::svgr!(<g>
            {icon("hexagon", x0 + 2.0, y + 2.0, 14.0, PURPLE)}
            {sans(x0 + 24.0, y + 14.0, label, 13.0, 600, FG)}
            {sans_o(x0 + 30.0 + lw, y + 14.0, format!("· {up} running"), 13.0, 400, FG_MUTED, 1.0)}
        </g>)
    } else {
        Svgr::empty()
    };
    y += 28.0;
    let rows: Vec<Svgr> = SPAWNED
        .iter()
        .zip(ages)
        .enumerate()
        .filter(|(_, (_, age))| *age >= 0.0)
        .map(|(i, ((name, env, spec), age))| {
            let a = ease_out(clamp01(age / 0.35));
            let ry = y + i as f32 * 44.0;
            let running = age >= 0.7;
            let (label, color) = if running { ("Running", RUNNING) } else { ("Starting", AMBER) };
            let pulse = if running { 1.0 } else { 0.55 + 0.45 * (age * 14.0).sin().abs() };
            let flash = (1.0 - clamp01(age / 0.5)) * 0.25;
            let detail = format!("{env} · {spec}");
            let lw = tw(label, 12.0, 500);
            fframes::svgr!(<g opacity={a} transform={format!("translate({} 0)", (1.0 - a) * -14.0)}>
                <rect x={x0} y={ry} width={cw} height="38" rx="8" fill={CARD} stroke={PURPLE} stroke-opacity={0.1 + flash * 2.0} />
                {rect(x0, ry, cw, 38.0, 8.0, PURPLE, flash)}
                {icon("hexagon", x0 + 12.0, ry + 11.0, 16.0, PURPLE)}
                {txt(x0 + 38.0, ry + 24.0, *name, 13.0, 400, FG, 1.0, "start", MONO)}
                {sans_o(x0 + 50.0 + mw(name, 13.0), ry + 24.0, detail, 13.0, 400, FG_MUTED, 1.0)}
                {dot(x0 + cw - 26.0 - lw, ry + 19.0, 3.5, color, pulse)}
                {sans(x0 + cw - 14.0 - lw, ry + 23.5, label, 12.0, 500, color)}
            </g>)
        })
        .collect();
    fframes::svgr!(<g>
        {thread_topbar(w, MACHINES_TITLE, ("Working", GREEN), 1 + made, t)}
        {bubble}
        {tools}
        {para}
        {group}
        {rows}
        {composer(x0 - 12.0, h - 120.0, cw + 24.0, true, 14.0, false)}
    </g>)
}

pub const APPROVAL_FROM: &str = "billing";
pub const APPROVAL_CMD: &str = "pnpm publish --tag next";

/// The approval banner on top of the composer (components/chat/approval-panel.tsx).
fn approval_banner(x: f32, y: f32, w: f32, pressed: f32, size: f32) -> Svgr<'static> {
    let h = 78.0;
    let bx = x + w - 16.0;
    let approve_w = tw("Approve", 12.0, 500) + 20.0;
    let decline_w = tw("Decline", 12.0, 500) + 20.0;
    let ax = bx - 24.0 - 8.0 - approve_w;
    let dx = ax - 8.0 - decline_w;
    fframes::svgr!(<g>
        <rect x={x} y={y} width={w} height={h + 20.0} rx="16" fill="#2a2214" stroke={AMBER} stroke-opacity="0.25" />
        {icon("shield", x + 16.0, y + 16.0, 16.0, AMBER)}
        {sans(x + 42.0, y + 22.0, format!("Approval needed from {APPROVAL_FROM}"), 12.0 * size, 500, FG)}
        {sans(x + 42.0, y + 39.0, "Command", 11.0 * size, 500, AMBER)}
        {txt(x + 42.0, y + 59.0, APPROVAL_CMD, 12.0 * size, 400, FG, 1.0, "start", MONO)}
        <rect x={dx} y={y + 26.0} width={decline_w} height="24" rx="6" fill="none" stroke={WHITE} stroke-opacity="0.14" />
        {sans(dx + 10.0, y + 42.0, "Decline", 12.0, 500, FG)}
        <rect x={ax} y={y + 26.0} width={approve_w} height="24" rx="6" fill={GREEN} fill-opacity={1.0 - 0.25 * pressed} />
        {sans(ax + 10.0, y + 42.0, "Approve", 12.0, 500, ON_GREEN)}
        <rect x={bx - 24.0} y={y + 26.0} width="24" height="24" rx="6" fill="none" stroke={WHITE} stroke-opacity="0.14" />
        {icon("ellipsis", bx - 20.0, y + 30.0, 16.0, FG)}
    </g>)
}

/// The same thread later, waiting on an approval; `approved` (0..1) clears it.
pub fn thread_approval(w: f32, h: f32, t: f32, approved: f32) -> Svgr<'static> {
    let col = 736.0_f32.min(w - 40.0);
    let x0 = (w - col) / 2.0 + 20.0;
    let cw = col - 40.0;
    let mut y = 52.0 + 24.0;
    let (bubble, bh) = user_message(x0 + cw, y, cw, SWARM_PROMPT, 15.0);
    y += bh + 16.0;
    let tools = tool_row(x0, y, "Ran 3 commands", 14.0);
    y += 36.0;
    let (reply, rh) = paragraph(x0, y, cw, SWARM_REPLY, 15.0);
    y += rh + 18.0;
    let group = fframes::svgr!(<g>
        {sans(x0 + 2.0, y + 14.0, "12 subagents", 13.0, 600, FG)}
        {sans_o(x0 + 8.0 + tw("12 subagents", 13.0, 600), y + 14.0, if approved > 0.5 { "· 12 working" } else { "· 11 working · 1 needs approval" }, 13.0, 400, FG_MUTED, 1.0)}
    </g>);
    y += 26.0;
    let mut rows: Vec<Svgr> = Vec::new();
    for (i, (title, preview)) in SUBAGENTS.iter().enumerate().take(3) {
        let (status, color) = if i == 1 && approved < 0.5 { ("Waiting", AMBER) } else { ("Running", PURPLE) };
        let preview = if i == 1 && approved < 0.5 { "Waiting on a person" } else { preview };
        rows.push(subagent_row(x0 + 16.0, y + i as f32 * 48.0, cw - 16.0, title, preview, status, color, 70.0 + t * 1.0 + i as f32 * 9.0, 12.0));
    }
    let ry = y + 3.0 * 48.0 + 8.0;
    let approved_row = fframes::svgr!(<g opacity={approved}>
        {icon("check", x0 + 4.0, ry + 4.0, 16.0, SUCCESS_FG)}
        {sans_o(x0 + 28.0, ry + 17.0, "Approved", 14.0, 400, FG_MUTED, 1.0)}
        {txt(x0 + 34.0 + tw("Approved", 14.0, 400), ry + 17.0, APPROVAL_CMD, 13.0, 400, FG, 0.9, "start", MONO)}
    </g>);
    let banner_y = h - 120.0 - 86.0;
    let status = if approved > 0.5 { ("Working", GREEN) } else { ("Waiting for approval", AMBER) };
    fframes::svgr!(<g>
        {thread_topbar(w, SWARM_TITLE, status, 13, t)}
        {bubble}
        {tools}
        {reply}
        {group}
        {vline(x0 + 4.0, y, y + 3.0 * 48.0 - 8.0, 0.1)}
        {rows}
        {approved_row}
        <g opacity={1.0 - approved} transform={format!("translate(0 {})", approved * 20.0)}>
            {approval_banner(x0 - 12.0, banner_y, cw + 24.0, 0.0, 1.0)}
        </g>
        {composer(x0 - 12.0, h - 120.0, cw + 24.0, approved > 0.5, 14.0, false)}
    </g>)
}

/// The desktop app: sidebar and a page.
pub fn app(h: f32, side: &Side, main: Svgr<'static>) -> Svgr<'static> {
    fframes::svgr!(<g>
        {sidebar(h, side)}
        <g transform={format!("translate({SIDEBAR_W} 0)")}>{main}</g>
    </g>)
}

// ---------------------------------------------------------------------------------------------
// The phone: the same thread on iPhone, an approval notification, and the tap.

pub const PHONE_W: f32 = 390.0;
pub const PHONE_H: f32 = 844.0;

/// The iPhone, screen at (x, y) scaled by `k`. `notify` drops the banner in, `tap` presses
/// Approve, `approved` clears the request.
pub fn phone(x: f32, y: f32, k: f32, notify: f32, tap: f32, approved: f32) -> Svgr<'static> {
    let (w, h) = (PHONE_W, PHONE_H);
    let size = 16.0;
    let pad = 16.0;
    let cw = w - pad * 2.0;
    let mut y0 = 54.0;
    let mut els: Vec<Svgr> = Vec::new();
    // Status bar and the island.
    els.push(sans(52.0, 36.0, "9:41", 17.0, 600, WHITE));
    els.push(rect(w / 2.0 - 63.0, 11.0, 126.0, 37.0, 18.5, "#000000", 1.0));
    let bars: Vec<Svgr> = (0..4).map(|b| rect(w - 104.0 + b as f32 * 5.0, 31.0 - 3.0 * (b + 1) as f32, 3.0, 3.0 * (b + 1) as f32, 1.0, WHITE, 1.0)).collect();
    els.push(fframes::svgr!(<g>{bars}</g>));
    els.push(fframes::svgr!(<g>
        <rect x={w - 58.0} y="21" width="25" height="12" rx="3.5" fill="none" stroke={WHITE} stroke-opacity="0.4" />
        {rect(w - 56.0, 23.0, 18.0, 8.0, 2.0, WHITE, 1.0)}
    </g>));
    // Top bar.
    els.push(icon("panel-left", 16.0, y0 + 17.0, 22.0, FG));
    els.push(sans(52.0, y0 + 34.0, fit(SWARM_TITLE, 16.0, 500, w - 52.0 - 52.0), 16.0, 500, FG));
    els.push(icon("hexagon", w - 38.0, y0 + 18.0, 20.0, FG_MUTED));
    els.push(hline(0.0, w, y0 + 55.0, 0.08));
    y0 += 56.0 + 18.0;
    let (bubble, bh) = user_message(w - pad, y0, cw, SWARM_PROMPT, size);
    els.push(bubble);
    y0 += bh + 14.0;
    els.push(tool_row(pad, y0, "Ran 3 commands", 14.0));
    y0 += 34.0;
    let (reply, rh) = paragraph(pad, y0, cw, SWARM_REPLY, size);
    els.push(reply);
    y0 += rh + 14.0;
    els.push(sans(pad + 2.0, y0 + 14.0, "12 subagents", 14.0, 600, FG));
    els.push(sans_o(pad + 8.0 + tw("12 subagents", 14.0, 600), y0 + 14.0, if approved > 0.5 { "· 12 working" } else { "· 1 needs approval" }, 14.0, 400, FG_MUTED, 1.0));

    // The approval banner above the composer, and the composer.
    let comp_y = h - 34.0 - 104.0;
    let banner_y = comp_y - 116.0;
    els.push(fframes::svgr!(<g opacity={1.0 - approved} transform={format!("translate(0 {})", approved * 20.0)}>{phone_banner(pad - 4.0, banner_y, cw + 8.0, tap)}</g>));
    els.push(composer(pad - 4.0, comp_y, cw + 8.0, approved > 0.5, 14.0, true));
    els.push(rect(w / 2.0 - 67.0, h - 13.0, 134.0, 5.0, 2.5, WHITE, 0.9));

    // The notification.
    let ny = lerp(-110.0, 10.0, notify);
    let notification = fframes::svgr!(<g transform={format!("translate(0 {ny})")} opacity={clamp01(notify * 1.5)}>
        <rect x="10" y="0" width={w - 20.0} height="84" rx="24" fill="#2c2c2e" fill-opacity="0.97" />
        <rect x="24" y="16" width="38" height="38" rx="9" fill={BG} stroke={WHITE} stroke-opacity="0.1" />
        {app_mark(31.0, 23.0, 24.0)}
        {sans(74.0, 32.0, "Approval needed", 15.0, 600, WHITE)}
        {txt(w - 26.0, 32.0, "now", 13.0, 400, "#98989f", 1.0, "end", SANS)}
        {sans(74.0, 52.0, fit(&format!("{APPROVAL_FROM} wants to run {APPROVAL_CMD}"), 15.0, 400, w - 74.0 - 30.0), 15.0, 400, WHITE)}
        {sans_o(74.0, 70.0, fit(SWARM_TITLE, 13.0, 400, w - 74.0 - 30.0), 13.0, 400, "#98989f", 1.0)}
    </g>);
    els.push(notification);

    let r = 55.0;
    let clip = "phone-screen".to_string();
    fframes::svgr!(<g transform={format!("translate({x} {y}) scale({k})")}>
        <rect x="-14" y="-14" width={w + 28.0} height={h + 28.0} rx={r + 14.0} fill="#0d0d0f" filter="url(#shadow)" />
        <rect x="-14" y="-14" width={w + 28.0} height={h + 28.0} rx={r + 14.0} fill="none" stroke="#3a3a3e" stroke-width="2.5" />
        <rect x="-5" y="-5" width={w + 10.0} height={h + 10.0} rx={r + 5.0} fill="#000" />
        <clipPath id={clip.clone()}><rect x="0" y="0" width={w} height={h} rx={r} /></clipPath>
        <g clip-path={format!("url(#{clip})")}>
            <rect x="0" y="0" width={w} height={h} fill={BG} />
            {els}
        </g>
    </g>)
}

fn phone_banner(x: f32, y: f32, w: f32, tap: f32) -> Svgr<'static> {
    let h = 108.0;
    let approve_w = tw("Approve", 14.0, 500) + 26.0;
    let decline_w = tw("Decline", 14.0, 500) + 26.0;
    let ax = x + w - 12.0 - approve_w;
    let dx = ax - 8.0 - decline_w;
    let by = y + h - 42.0;
    let ripple = if tap > 0.0 && tap < 1.0 {
        fframes::svgr!(<circle cx={ax + approve_w / 2.0} cy={by + 15.0} r={10.0 + tap * 50.0} fill={WHITE} fill-opacity={(1.0 - tap) * 0.25} />)
    } else {
        Svgr::empty()
    };
    let pressed = if tap > 0.0 { (1.0 - tap) * 0.3 } else { 0.0 };
    fframes::svgr!(<g>
        <rect x={x} y={y} width={w} height={h} rx="16" fill="#2a2214" stroke={AMBER} stroke-opacity="0.25" />
        {icon("shield", x + 14.0, y + 13.0, 16.0, AMBER)}
        {sans(x + 38.0, y + 26.0, format!("Approval needed from {APPROVAL_FROM}"), 14.0, 500, FG)}
        {txt(x + 14.0, y + 52.0, APPROVAL_CMD, 13.0, 400, FG, 1.0, "start", MONO)}
        <rect x={dx} y={by} width={decline_w} height="30" rx="7" fill="none" stroke={WHITE} stroke-opacity="0.14" />
        {sans(dx + 13.0, by + 20.0, "Decline", 14.0, 500, FG)}
        <rect x={ax} y={by} width={approve_w} height="30" rx="7" fill={GREEN} fill-opacity={1.0 - pressed} />
        {sans(ax + 13.0, by + 20.0, "Approve", 14.0, 500, ON_GREEN)}
        {ripple}
    </g>)
}

// ---------------------------------------------------------------------------------------------
// The operator's terminal and the config diff, for the git scene.

/// A line of coloured runs.
pub type Line = Vec<(String, &'static str)>;

pub fn terminal_lines(x: f32, y: f32, lines: &[Line], size: f32, lh: f32) -> Svgr<'static> {
    let rows: Vec<Svgr> = lines
        .iter()
        .enumerate()
        .map(|(i, runs)| {
            let mut cx = x;
            let parts: Vec<Svgr> = runs
                .iter()
                .map(|(s, c)| {
                    let el = txt(cx, y + i as f32 * lh, s.clone(), size, 400, c, 1.0, "start", MONO);
                    cx += mw(s, size);
                    el
                })
                .collect();
            fframes::svgr!(<g>{parts}</g>)
        })
        .collect();
    fframes::svgr!(<g>{rows}</g>)
}
