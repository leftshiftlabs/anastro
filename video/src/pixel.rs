//! The kelp forest in pixels: water lit from the surface and ordered-dithered into the
//! landing's kelp palette, light shafts and caustic streaks, two layers of swaying kelp and
//! drifting motes. Drawn as one rect per run of same-coloured cells in a row.
use crate::*;

pub const CELL: f32 = 12.0;
const COLS: usize = 161;
const ROWS: usize = 91;
const PALETTE: [&str; 8] = ["#06100c", "#0a1914", "#112a24", "#1d3d33", "#3c5a48", "#6c7c5b", "#a5a36e", "#e3d7a4"];
const BAYER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
/// Kelp grows up to here from below the frame, in rows below the surface.
const KELP_ROOT: f32 = 150.0;

fn hash(i: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9e37_79b9) ^ 0x85eb_ca6b;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2c1b_3c6d);
    x ^= x >> 12;
    (x & 0xffff) as f32 / 65535.0
}

/// Smooth value noise along one axis.
fn noise1(x: f32, seed: u32) -> f32 {
    let i = x.floor();
    let f = x - i;
    let a = hash(i as i32 as u32 ^ seed.wrapping_mul(7919));
    let b = hash((i as i32 + 1) as u32 ^ seed.wrapping_mul(7919));
    a + (b - a) * f * f * (3.0 - 2.0 * f)
}

/// How much light reaches a cell `wr` rows below the surface at column `wc`.
fn light(wc: f32, wr: f32, t: f32) -> f32 {
    let mut v = 0.92 * (-wr.max(0.0) / 34.0).exp();
    // Shafts slanting down from the surface, drifting slowly.
    let mut shafts = 0.0;
    for (k, (period, speed, weight)) in [(23.0_f32, 0.05_f32, 1.0_f32), (37.0, -0.03, 0.8), (61.0, 0.02, 0.6)].iter().enumerate() {
        let p = ((wc + wr * 0.42) / period + t * speed + k as f32 * 0.31).fract();
        let bump = (1.0 - ((p - 0.5).abs() * 2.0)).max(0.0).powf(6.0);
        shafts += bump * weight;
    }
    v += shafts * 0.2 * (-wr.max(0.0) / 55.0).exp();
    // Caustic streaks just under the surface.
    if wr < 16.0 {
        let row = wr.floor() as u32;
        let streak = noise1(wc * 0.09 + t * (0.4 + 0.2 * (row % 3) as f32), row);
        v += ((streak - 0.55) * 2.2).max(0.0) * 0.3 * (1.0 - wr / 16.0);
    }
    v
}

/// The whole forest. `depth` is how many rows below the surface the top of the frame is,
/// `pan` how far the current has carried us sideways, in cells.
pub fn forest(t: f32, depth: f32, pan: f32) -> Svgr<'static> {
    let mut grid = [[0_u8; COLS]; ROWS];
    for (r, row) in grid.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            let wr = r as f32 + depth;
            let v = light(c as f32 + pan * 0.35, wr, t);
            let d = (BAYER[r % 4][c % 4] as f32 + 0.5) / 16.0;
            *cell = (v * 7.0 + d - 0.5).round().clamp(0.0, 7.0) as u8;
        }
    }

    // Far kelp, then near: the near layer moves with the current, the far one half as much.
    for (layer, (count, parallax, width, amp)) in [(15_u32, 0.5_f32, 1_i32, 2.0_f32), (8, 1.0, 2, 3.2)].iter().enumerate() {
        for k in 0..*count {
            let seed = k * 31 + layer as u32 * 977;
            let span = COLS as f32 + 40.0;
            let base = ((hash(seed) * span + k as f32 * span / *count as f32 - pan * parallax) % span + span) % span - 20.0;
            let top = 6.0 + hash(seed + 1) * 30.0;
            let phase = hash(seed + 2) * TAU;
            for r in 0..ROWS {
                let wr = r as f32 + depth;
                if wr < top {
                    continue;
                }
                let free = ((KELP_ROOT - wr) / (KELP_ROOT - top)).clamp(0.0, 1.0);
                let x = base + amp * free.powf(1.4) * (t * 0.8 + phase + wr * 0.07).sin();
                let lit = grid[r][x.clamp(0.0, COLS as f32 - 1.0) as usize];
                // Near kelp is a dark silhouette with lighter blades; far kelp fades into the water.
                let (stalk, blade) = if layer == 0 { (lit.saturating_sub(2).clamp(1, 3), lit.saturating_sub(2).clamp(1, 3)) } else { (0, 1) };
                let x0 = x.round() as i32;
                for w in 0..*width {
                    set(&mut grid, x0 + w, r as i32, stalk);
                }
                // Lit edge on the near kelp, toward the light.
                if layer == 1 && lit >= 3 {
                    set(&mut grid, x0 - 1, r as i32, (lit - 1).min(4));
                }
                // A blade every few rows, alternating sides, curving up as it leaves the stalk,
                // with a float at its base.
                let n = wr.floor() as i32 + (hash(seed + 3) * 4.0) as i32;
                if n.rem_euclid(4) == 0 && wr > top + 1.0 {
                    let side = if (n / 4) % 2 == 0 { 1 } else { -1 };
                    let len = if layer == 0 { 3 } else { 5 };
                    let out = if side > 0 { x0 + width - 1 } else { x0 };
                    for j in 1..=len {
                        let lift = ((j * j) as f32 / (len as f32 * 1.6)).round() as i32;
                        set(&mut grid, out + side * j, r as i32 - lift, blade);
                        if j <= len / 2 + 1 {
                            set(&mut grid, out + side * j, r as i32 - lift + 1, blade);
                        }
                    }
                    if layer == 1 {
                        set(&mut grid, out + side, r as i32 + 1, 3);
                    }
                }
            }
        }
    }

    // Motes drifting up through the light.
    for k in 0..32_u32 {
        let c = (hash(k * 13 + 5) * COLS as f32 + t * (hash(k) - 0.5) * 1.5 - pan * 0.8).rem_euclid(COLS as f32);
        let r = (hash(k * 7 + 1) * ROWS as f32 - t * (0.8 + hash(k * 3) * 1.6)).rem_euclid(ROWS as f32);
        let twinkle = (t * (1.0 + hash(k * 5)) * 2.0 + k as f32).sin();
        if twinkle > -0.3 {
            set(&mut grid, c as i32, r as i32, 5);
        }
    }

    let mut rects: Vec<Svgr> = Vec::with_capacity(6000);
    for (r, row) in grid.iter().enumerate() {
        let mut c = 0;
        while c < COLS {
            let v = row[c];
            let mut end = c + 1;
            while end < COLS && row[end] == v {
                end += 1;
            }
            rects.push(fframes::svgr!(<rect x={c as f32 * CELL} y={r as f32 * CELL} width={(end - c) as f32 * CELL + 0.5} height={CELL + 0.5} fill={PALETTE[v as usize]} />));
            c = end;
        }
    }
    fframes::svgr!(<g shape-rendering="crispEdges">{rects}</g>)
}

fn set(grid: &mut [[u8; COLS]; ROWS], c: i32, r: i32, v: u8) {
    if c >= 0 && r >= 0 && (c as usize) < COLS && (r as usize) < ROWS {
        grid[r as usize][c as usize] = v;
    }
}

use std::f32::consts::TAU;
