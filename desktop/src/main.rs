#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    // An MCP client launching the app (`anastro mcp serve`) gets the stdio
    // MCP server, not a window.
    if anastro_app::mcp::wanted(&std::env::args().collect::<Vec<_>>()) {
        return anastro_app::mcp::serve();
    }
    anastro_app::run();
    std::process::ExitCode::SUCCESS
}
