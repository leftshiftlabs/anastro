//! Every time in the video, in seconds. `build.rs` includes this file too, so the soundtrack
//! is synthesized from the same numbers the scenes are drawn from.
//!
//! 120 BPM: a beat is 0.5 s and a bar 2 s. Every scene starts on a bar. Times inside a scene
//! are seconds from that scene's start.
#![allow(dead_code)]

pub const BEAT: f32 = 0.5;
pub const BAR: f32 = BEAT * 4.0;

pub const TITLE_SECONDS: f32 = BAR * 2.0;
pub const CLUSTER_SECONDS: f32 = BAR * 3.0;
pub const GIT_SECONDS: f32 = BAR * 4.0;
pub const SWARM_SECONDS: f32 = BAR * 5.0;
pub const ANYWHERE_SECONDS: f32 = BAR * 3.0;
pub const END_SECONDS: f32 = BAR * 3.0;

pub const TITLE_AT: f32 = 0.0;
pub const CLUSTER_AT: f32 = TITLE_AT + TITLE_SECONDS;
pub const GIT_AT: f32 = CLUSTER_AT + CLUSTER_SECONDS;
pub const SWARM_AT: f32 = GIT_AT + GIT_SECONDS;
pub const ANYWHERE_AT: f32 = SWARM_AT + SWARM_SECONDS;
pub const END_AT: f32 = ANYWHERE_AT + ANYWHERE_SECONDS;
pub const TOTAL_SECONDS: f32 = END_AT + END_SECONDS;

// ---------------------------------------------------------------------------------------------
// Title: a bar of build while the mark grows, then the drop: the crossbar fuses and the name
// slams in.

pub const TITLE_LEGS_AT: f32 = 0.15;
pub const TITLE_LEGS_FOR: f32 = 1.75;
pub const TITLE_DROP_AT: f32 = BAR;
pub const TITLE_LINE_AT: f32 = BAR + BEAT * 2.0;

// ---------------------------------------------------------------------------------------------
// Cluster: the servers slam in one a beat, link up, and fill with agents.

pub const NODES: usize = 5;
pub const NODE_AT: [f32; NODES] = [BEAT, BEAT * 2.0, BEAT * 3.0, BEAT * 4.0, BEAT * 5.0];
pub const LINKS_AT: f32 = BEAT * 6.0;
pub const AGENTS_AT: f32 = BEAT * 7.0;
pub const AGENT_SLOTS: usize = 12;
pub const AGENT_EVERY: f32 = 0.035;

// ---------------------------------------------------------------------------------------------
// Git: the config lands, backups flip on, and `cluster apply` rolls it out node by node.

pub const CONFIG_AT: f32 = 0.3;
pub const CONFIG_LINE_EVERY: f32 = BEAT / 8.0;
pub const CONFIG_FLIP_AT: f32 = BAR;
pub const APPLY_CMD: &str = "anastroctl cluster apply";
pub const APPLY_TYPE_AT: f32 = BAR + BEAT * 2.0;
pub const APPLY_CPS: f32 = 40.0;
pub const APPLIED_AT: [f32; 3] = [BAR * 2.0 + BEAT, BAR * 2.0 + BEAT * 2.0, BAR * 2.0 + BEAT * 3.0];

// ---------------------------------------------------------------------------------------------
// Swarm: close in on one thread, it spawns sub-agents, then the camera pulls back while the
// swarm spreads to every cell, and the second drop lands as it settles.

pub const SWARM_CELLS: usize = 512;
pub const SEED_AT: f32 = 0.3;
pub const SUB_AT: [f32; 4] = [BEAT * 2.0, BEAT * 2.5, BEAT * 3.0, BEAT * 3.5];
pub const SPREAD_AT: f32 = BAR;
pub const SWARM_DROP_AT: f32 = BAR * 2.0;
pub const CALLOUT_AT: f32 = BAR * 3.0;

// ---------------------------------------------------------------------------------------------
// Anywhere: the devices slam in one a beat, then the platforms.

pub const DEVICE_AT: [f32; 3] = [BEAT, BEAT * 2.0, BEAT * 3.0];
pub const PLATFORMS: usize = 7;
pub const PLATFORM_AT: f32 = BAR;
pub const PLATFORM_EVERY: f32 = BEAT / 2.0;

// ---------------------------------------------------------------------------------------------
// End: the last drop, the mark fuses, the name, then where to get it.

pub const END_FUSE_AT: f32 = BEAT;
pub const END_WORD_AT: f32 = BEAT;
pub const END_LINK_AT: f32 = BEAT * 3.0;

/// Where the frame cuts in with a flash.
pub const CUTS: [f32; 7] = [TITLE_AT + TITLE_DROP_AT, CLUSTER_AT, GIT_AT, SWARM_AT, SWARM_AT + SWARM_DROP_AT, ANYWHERE_AT, END_AT];
/// The big hits: the drops and the end card. The frame shakes on these.
pub const DROPS: [f32; 3] = [TITLE_AT + TITLE_DROP_AT, SWARM_AT + SWARM_DROP_AT, END_AT];
