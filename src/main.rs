//! `foxycat-dm` greeter entry point (`SPEC-DM-001` FR-DM-002).
//!
//! `foxycat-wm --greeter` launches `foxycat-dm greeter` as a child. The
//! process speaks greetd IPC over `GREETD_SOCK` and exits 0 only after greetd
//! accepts `start_session`.

use std::process::ExitCode;

use foxycat_dm::ui::run_greeter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliAction {
    Greeter,
    Help,
    Version,
}

fn parse_args(args: &[String]) -> Result<CliAction, String> {
    match args {
        [command] if command == "greeter" => Ok(CliAction::Greeter),
        [flag] if flag == "--help" || flag == "-h" => Ok(CliAction::Help),
        [flag] if flag == "--version" || flag == "-V" => Ok(CliAction::Version),
        [] => Err("missing subcommand 'greeter'".to_owned()),
        _ => Err("usage: foxycat-dm greeter".to_owned()),
    }
}

const USAGE: &str = "foxycat-dm - FoxyCat display manager greeter (SPEC-DM-001)

Usage:
  foxycat-dm greeter    Run the greetd greeter (normally launched by foxycat-wm --greeter)
  foxycat-dm --help     Show this help
  foxycat-dm --version  Show version
";

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

fn main() -> ExitCode {
    init_logging();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(CliAction::Help) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(CliAction::Version) => {
            println!("foxycat-dm {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(CliAction::Greeter) => match run_greeter() {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                tracing::error!(%message, "foxycat-dm greeter failed");
                ExitCode::FAILURE
            }
        },
        Err(message) => {
            eprintln!("foxycat-dm: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// REQ: FR-DM-002 — only the `greeter` subcommand starts the greeter;
    /// help/version and invalid invocations are handled deterministically.
    #[test]
    fn parses_cli() {
        assert_eq!(parse_args(&args(&["greeter"])), Ok(CliAction::Greeter));
        assert_eq!(parse_args(&args(&["--help"])), Ok(CliAction::Help));
        assert_eq!(parse_args(&args(&["-h"])), Ok(CliAction::Help));
        assert_eq!(parse_args(&args(&["--version"])), Ok(CliAction::Version));
        assert!(parse_args(&args(&[])).is_err());
        assert!(parse_args(&args(&["greeter", "--extra"])).is_err());
        assert!(parse_args(&args(&["other"])).is_err());
    }
}
