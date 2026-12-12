use formax_mcp::schema::{dump_tools_json, measure_tool_cost, validate_gemini_compat};
use formax_mcp::McpServer;
use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] => {
            let mut server = McpServer::new();
            let stdin = io::stdin();
            let stdout = io::stdout();
            if let Err(e) = server.run_stdio(stdin.lock(), stdout.lock()) {
                eprintln!("formax-mcp stdio error: {e}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        ["--dump-tools"] => {
            println!("{}", dump_tools_json());
            ExitCode::SUCCESS
        }
        ["--schema-compat", "gemini"] => {
            let report = validate_gemini_compat();
            println!(
                "{}",
                serde_json::to_string(&report).unwrap_or_else(|_| "{}".into())
            );
            if report.pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        ["--measure-tool-cost"] => {
            let report = measure_tool_cost();
            println!(
                "{}",
                serde_json::to_string(&report).unwrap_or_else(|_| "{}".into())
            );
            if report.pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        _ => {
            eprintln!(
                "Usage: formax-mcp [--dump-tools | --schema-compat gemini | --measure-tool-cost]"
            );
            ExitCode::FAILURE
        }
    }
}
