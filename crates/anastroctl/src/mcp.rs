//! `anastroctl mcp serve` (§18.2): Anastro as an MCP server for a client on
//! this device, such as Claude Code or Cursor, through `mcp_stdio`. Not
//! `anastroctl connector`, the remote MCP servers Anastro itself uses.

use anastroctl_lib::mcp_stdio;
use clap::Subcommand;

use crate::remote::Session;

#[derive(Subcommand)]
pub enum Cmd {
    /// Serve MCP on stdin and stdout, as this device. Point an MCP client's
    /// stdio command at `anastroctl mcp serve`.
    Serve,
}

pub async fn run(session: &Session, cmd: Cmd) -> anyhow::Result<()> {
    match cmd {
        Cmd::Serve => mcp_stdio::serve(session).await,
    }
}
