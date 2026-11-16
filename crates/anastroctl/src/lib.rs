//! What the desktop app shares with `anastroctl`: reaching the cluster over
//! iroh as this device, signing a device in with a link, the web UI's
//! loopback proxy, and the stdio MCP server.

pub mod device;
pub mod enroll;
pub mod mcp_stdio;
pub mod phone;
pub mod remote;
pub mod ui;
pub mod wellknown;
