//! Every time in the video, in seconds. `build.rs` includes this file too, so the soundtrack
//! is synthesized from the same numbers the scenes are drawn from.
//!
//! 96 BPM: a beat is 0.625 s and a bar 2.5 s. Every scene starts on a bar. Times inside a
//! scene are seconds from that scene's start.
#![allow(dead_code)]

pub const BEAT: f32 = 0.625;
pub const BAR: f32 = BEAT * 4.0;

pub const OPEN_SECONDS: f32 = BAR * 2.0;
pub const THREAD_SECONDS: f32 = BAR * 6.0;
pub const MACHINES_SECONDS: f32 = BAR * 3.0;
pub const GITOPS_SECONDS: f32 = BAR * 3.0;
pub const SECURITY_SECONDS: f32 = BAR * 2.0;
pub const KEYS_SECONDS: f32 = BAR * 2.0;
pub const SCALE_SECONDS: f32 = BAR * 2.0;
pub const APPS_SECONDS: f32 = BAR * 2.0;
pub const END_SECONDS: f32 = BAR * 2.0;

pub const OPEN_AT: f32 = 0.0;
pub const THREAD_AT: f32 = OPEN_AT + OPEN_SECONDS;
pub const MACHINES_AT: f32 = THREAD_AT + THREAD_SECONDS;
pub const GITOPS_AT: f32 = MACHINES_AT + MACHINES_SECONDS;
pub const SECURITY_AT: f32 = GITOPS_AT + GITOPS_SECONDS;
pub const KEYS_AT: f32 = SECURITY_AT + SECURITY_SECONDS;
pub const SCALE_AT: f32 = KEYS_AT + KEYS_SECONDS;
pub const APPS_AT: f32 = SCALE_AT + SCALE_SECONDS;
pub const END_AT: f32 = APPS_AT + APPS_SECONDS;
pub const TOTAL_SECONDS: f32 = END_AT + END_SECONDS;

/// Every scene's start, in order.
pub const SCENE_STARTS: [f32; 9] = [OPEN_AT, THREAD_AT, MACHINES_AT, GITOPS_AT, SECURITY_AT, KEYS_AT, SCALE_AT, APPS_AT, END_AT];

// ---------------------------------------------------------------------------------------------
// Open: the mark grows, its crossbar fuses, then the name and the line.

pub const OPEN_LEGS_AT: f32 = 0.25;
pub const OPEN_LEGS_FOR: f32 = 1.1;
pub const OPEN_BAR_AT: f32 = BEAT * 2.0;
pub const OPEN_WORD_AT: f32 = BEAT * 3.0;
pub const OPEN_LINE_AT: f32 = BEAT * 4.0;

// ---------------------------------------------------------------------------------------------
// Thread: a question is typed and sent, the agent works (each tool row lands, then its
// result), the user steers it mid-run, it fixes the test, and then the thread is rolled back.

pub const TYPE_CPS: f32 = 40.0;
pub const ASK_TEXT: &str = "The auth test fails about one run in ten. Find out why.";
pub const ASK_TYPE_AT: f32 = 0.6;
pub const ASK_SENT_AT: f32 = 2.2;
pub const STEER_TEXT: &str = "Start with how token expiry is checked.";
pub const STEER_TYPE_AT: f32 = 4.0;
pub const STEER_SENT_AT: f32 = 5.15;

/// When each row of the thread appears, and when a tool row shows its result. Rows are in
/// the order of `ROWS` in `scenes.rs`; a row that isn't a tool shows nothing extra.
pub const ROW_AT: [f32; 7] = [ASK_SENT_AT, 2.6, 3.5, STEER_SENT_AT, 5.6, 7.3, 8.5];
pub const ROW_DONE_AT: [f32; 7] = [ASK_SENT_AT, 3.25, 4.6, STEER_SENT_AT, 7.0, 8.1, 8.5];
/// The agent's explanation streams in from its row time to its done time.
/// The headline turns from steering to rewinding, the pointer comes in, hovers the row to
/// roll back to, and clicks.
pub const REWIND_TITLE_AT: f32 = 9.4;
pub const POINTER_IN_AT: f32 = 9.8;
pub const POINTER_AT_ROW: f32 = 10.7;
pub const ROLLBACK_AT: f32 = 11.2;

// ---------------------------------------------------------------------------------------------
// Machines: three threads each grow a hypha to their own microVM; the last one goes idle.

pub const MACHINE_THREAD_AT: f32 = 0.35;
pub const MACHINE_THREAD_EVERY: f32 = 0.15;
pub const HYPHA_AT: f32 = BEAT * 2.0;
pub const HYPHA_EVERY: f32 = BEAT;
pub const HYPHA_FOR: f32 = 0.7;
pub const IDLE_AT: f32 = BAR * 2.0 + BEAT;

// ---------------------------------------------------------------------------------------------
// Git-ops: the config's lines land, then `cluster apply` is typed and each node applies.

pub const CONFIG_AT: f32 = 0.35;
pub const CONFIG_LINE_EVERY: f32 = 0.09;
/// Backups flip from off to on, the change about to be applied.
pub const CONFIG_FLIP_AT: f32 = BAR - BEAT / 2.0;
pub const APPLY_CMD: &str = "anastroctl cluster apply";
pub const APPLY_TYPE_AT: f32 = BAR + 0.4;
pub const APPLY_CPS: f32 = 32.0;
pub const APPLIED_AT: [f32; 3] = [BAR * 2.0, BAR * 2.0 + BEAT, BAR * 2.0 + BEAT * 2.0];

// ---------------------------------------------------------------------------------------------
// Security: the layers stack up from the firmware.

pub const LAYER_AT: f32 = 0.4;
pub const LAYER_EVERY: f32 = BEAT / 2.0;
pub const LAYERS: usize = 6;

// ---------------------------------------------------------------------------------------------
// Keys: two short-lived credentials cross to the machine; the provider keys don't.

pub const TOKEN_AT: [f32; 2] = [BEAT * 2.0, BEAT * 3.0];
pub const TOKEN_FOR: f32 = 0.9;
pub const BLOCKED_AT: f32 = BEAT * 5.0;

// ---------------------------------------------------------------------------------------------
// Scale: one node, then three, then five, then dedicated workers.

pub const SCALE_STEPS_AT: [f32; 4] = [0.3, BEAT * 2.0, BEAT * 4.0, BEAT * 6.0];

// ---------------------------------------------------------------------------------------------
// Apps: the places to work from land one after another.

pub const APP_CHIPS_AT: f32 = 0.45;
pub const APP_CHIP_EVERY: f32 = BEAT / 4.0;
pub const APP_CHIPS: usize = 12;

// ---------------------------------------------------------------------------------------------
// End: the mark, then the name, then where to get it.

pub const END_WORD_AT: f32 = BEAT;
pub const END_LINK_AT: f32 = BEAT * 2.0;
