use formax_bench::{run_all, run_profile_suite, run_regression_suite};
use serde::Serialize;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Profile,
    Regression,
    All,
}

struct CliConfig {
    mode: Mode,
    iters: usize,
    worker_script: Option<PathBuf>,
}

const USAGE: &str =
    "Usage: formax-bench (--profile | --regression | --all) [--iters N] [--worker-script PATH]";

fn parse_args(args: &[String]) -> Result<CliConfig, String> {
    let (mut mode, mut iters, mut worker_script, mut i) = (None, 15usize, None, 0usize);
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => mode = Some(Mode::Profile),
            "--regression" => mode = Some(Mode::Regression),
            "--all" => mode = Some(Mode::All),
            "--iters" => {
                i += 1;
                let raw = args.get(i).ok_or("--iters requires a positive integer")?;
                iters = raw
                    .parse()
                    .map_err(|_| format!("invalid --iters '{raw}'"))?;
                if iters == 0 {
                    return Err("--iters must be >= 1".into());
                }
            }
            "--worker-script" => {
                i += 1;
                let raw = args.get(i).ok_or("--worker-script requires a file path")?;
                worker_script = Some(PathBuf::from(raw));
            }
            other => return Err(format!("unknown argument: '{other}'\n{USAGE}")),
        }
        i += 1;
    }
    Ok(CliConfig {
        mode: mode.ok_or(USAGE)?,
        iters,
        worker_script,
    })
}

fn emit_json<T: Serialize>(report: &T, pass: bool) -> ExitCode {
    match serde_json::to_string_pretty(report) {
        Ok(json) => {
            println!("{json}");
            if pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(err) => {
            eprintln!("serialize error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match parse_args(&args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };
    let worker = cfg.worker_script.as_deref();
    match cfg.mode {
        Mode::Profile => run_profile_suite(cfg.iters, worker).map(|r| emit_json(&r, r.pass)),
        Mode::Regression => run_regression_suite().map(|r| emit_json(&r, r.pass)),
        Mode::All => run_all(cfg.iters, worker).map(|r| emit_json(&r, r.pass)),
    }
    .unwrap_or_else(|err| {
        eprintln!("formax-bench error: {err}");
        ExitCode::FAILURE
    })
}
