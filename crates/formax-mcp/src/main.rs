use formax_mcp::schema::{dump_tools_json, measure_tool_cost, validate_gemini_compat};
use formax_mcp::McpServer;
use std::io;
use std::process::ExitCode;

fn print_report<T: serde::Serialize>(report: &T, pass: bool) -> ExitCode {
    println!(
        "{}",
        serde_json::to_string(report).unwrap_or_else(|_| "{}".into())
    );
    if pass {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match refs.as_slice() {
        [] => {
            let mut server = match McpServer::from_env() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("formax-mcp config error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if let Err(e) = server.run_stdio(io::stdin().lock(), io::stdout().lock()) {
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
            let r = validate_gemini_compat();
            print_report(&r, r.pass)
        }
        ["--measure-tool-cost"] => {
            let r = measure_tool_cost();
            print_report(&r, r.pass)
        }
        _ => {
            eprintln!(
                "Usage: formax-mcp [--dump-tools | --schema-compat gemini | --measure-tool-cost]"
            );
            ExitCode::FAILURE
        }
    }
}
