//! Every time in the video, in seconds. `build.rs` includes this file too, so the soundtrack
//! is synthesized from the same numbers the scenes are drawn from.
//!
//! 120 BPM: a beat is 0.5 s and a bar 2 s. Every scene starts on a bar, and neighbours overlap
//! by `HANDOVER` on each side of the boundary while one dissolves into the next. Times inside
//! a scene are seconds from that scene's start.
#![allow(dead_code)]

pub const BEAT: f32 = 0.5;
pub const BAR: f32 = BEAT * 4.0;

pub const TITLE_SECONDS: f32 = BAR * 3.0;
pub const CLUSTER_SECONDS: f32 = BAR * 4.0;
pub const GIT_SECONDS: f32 = BAR * 4.0;
pub const SWARM_SECONDS: f32 = BAR * 6.0;
pub const ANYWHERE_SECONDS: f32 = BAR * 4.0;
pub const END_SECONDS: f32 = BAR * 3.0;

pub const TITLE_AT: f32 = 0.0;
pub const CLUSTER_AT: f32 = TITLE_AT + TITLE_SECONDS;
pub const GIT_AT: f32 = CLUSTER_AT + CLUSTER_SECONDS;
pub const SWARM_AT: f32 = GIT_AT + GIT_SECONDS;
pub const ANYWHERE_AT: f32 = SWARM_AT + SWARM_SECONDS;
pub const END_AT: f32 = ANYWHERE_AT + ANYWHERE_SECONDS;
pub const TOTAL_SECONDS: f32 = END_AT + END_SECONDS;

/// Scene starts, in order.
pub const SCENES: [f32; 6] = [TITLE_AT, CLUSTER_AT, GIT_AT, SWARM_AT, ANYWHERE_AT, END_AT];
/// How long before and after a boundary both scenes are on screen.
pub const HANDOVER: f32 = BEAT * 1.5;

// ---------------------------------------------------------------------------------------------
// Title: the camera sinks through a pixel kelp forest while the mark grows, the name rises on
// the first downbeat of bar two, and the camera dives through the kelp into the cluster.

pub const TITLE_LEGS_AT: f32 = 0.4;
pub const TITLE_LEGS_FOR: f32 = 1.6;
pub const TITLE_NAME_AT: f32 = BAR;
pub const TITLE_LINE_AT: f32 = BAR + BEAT * 2.0;

// ---------------------------------------------------------------------------------------------
// Cluster: the app's Fleet page. Nodes join one a beat, then agents start on them.

pub const NODES: usize = 5;
pub const NODE_AT: [f32; NODES] = [BEAT * 2.0, BEAT * 3.0, BEAT * 4.0, BEAT * 5.0, BEAT * 6.0];
pub const AGENTS_AT: f32 = BAR * 2.0;
pub const AGENT_SLOTS: usize = 12;
pub const AGENT_EVERY: f32 = 0.045;

// ---------------------------------------------------------------------------------------------
// Git: the change to anastro.toml as a diff, then `cluster apply` rolling it out node by node.

pub const DIFF_AT: f32 = BEAT * 2.0;
pub const DIFF_LINES: usize = 7;
pub const DIFF_LINE_EVERY: f32 = BEAT / 4.0;
pub const APPLY_CMD: &str = "anastroctl cluster apply";
pub const APPLY_TYPE_AT: f32 = BAR + BEAT * 2.0;
pub const TYPE_CPS: f32 = 24.0;
/// When the plan prints, after typing and enter.
pub const PLAN_AT: f32 = APPLY_TYPE_AT + 24.0 / TYPE_CPS + 0.25;
pub const APPLIED_AT: [f32; 3] = [BAR * 2.0 + BEAT, BAR * 2.0 + BEAT * 2.0, BAR * 2.0 + BEAT * 3.0];

// ---------------------------------------------------------------------------------------------
// Swarm: one thread spawns sub-agents, the camera pulls back through the app to hundreds of
// threads, each on its own machine, and the second drop lands as the last of them start.

pub const SWARM_THREADS: usize = 480;
pub const PROMPT_AT: f32 = BEAT;
pub const SUB_AT: [f32; 4] = [BAR, BAR + BEAT, BAR + BEAT * 2.0, BAR + BEAT * 3.0];
pub const PULL_AT: f32 = BAR * 2.0;
pub const SWARM_DROP_AT: f32 = BAR * 3.0;
pub const CALLOUT_AT: f32 = BAR * 4.0;

// ---------------------------------------------------------------------------------------------
// Anywhere: the browser, the desktop app and the phone drift in, then an approval goes from
// the phone to the thread.

pub const DEVICE_AT: [f32; 3] = [0.0, BEAT * 2.0, BEAT * 4.0];
pub const NOTIFY_AT: f32 = BAR * 2.0;
pub const APPROVE_AT: f32 = BAR * 2.0 + BEAT * 3.0;

// ---------------------------------------------------------------------------------------------
// End: back in the kelp, the mark, the name, then where to get it.

pub const END_WORD_AT: f32 = BEAT;
pub const END_LINK_AT: f32 = BEAT * 3.0;
pub const END_FADE: f32 = 1.6;

/// The two drops: the title's name and the swarm landing.
pub const DROPS: [f32; 2] = [TITLE_AT + TITLE_NAME_AT, SWARM_AT + SWARM_DROP_AT];
