//! Entry point for the standalone **Bulldog Studio** native desktop application.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use bulldog_core::check_default_updates;
use bulldog_studio::state::StudioAppState;
use bulldog_studio::window::run_native_window;

fn main() -> ExitCode {
    match run_cli() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("bulldog_studio error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_cli() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut session_path: Option<PathBuf> = None;
    let mut stack_path: Option<PathBuf> = None;
    let mut plugin_id: Option<String> = None;
    let mut headless_smoke = false;
    let mut check_updates = false;

    let mut idx = 0usize;
    while let Some(arg) = args.get(idx) {
        match arg.as_str() {
            "--help" | "-h" => {
                print_usage();
                return Ok(());
            }
            "--headless-smoke" => {
                headless_smoke = true;
                idx += 1;
            }
            "--check-updates" => {
                check_updates = true;
                idx += 1;
            }
            "--session" => {
                let next = args
                    .get(idx + 1)
                    .ok_or_else(|| "--session requires a file path".to_owned())?;
                session_path = Some(PathBuf::from(next));
                idx += 2;
            }
            "--stack" => {
                let next = args
                    .get(idx + 1)
                    .ok_or_else(|| "--stack requires a file path".to_owned())?;
                stack_path = Some(PathBuf::from(next));
                idx += 2;
            }
            "--plugin" => {
                let next = args
                    .get(idx + 1)
                    .ok_or_else(|| "--plugin requires an OpenFX identifier".to_owned())?;
                plugin_id = Some(next.clone());
                idx += 2;
            }
            other => {
                return Err(format!("unknown argument '{other}'. Run with --help."));
            }
        }
    }

    if headless_smoke {
        let msg = StudioAppState::run_headless_smoke()?;
        println!("{msg}");
        return Ok(());
    }

    if check_updates {
        let status = check_default_updates().map_err(|err| err.to_string())?;
        println!("{}", status.summary_line());
        if !status.latest().notes_summary.is_empty() {
            println!("Notes: {}", status.latest().notes_summary);
        }
        return Ok(());
    }

    let mut state = StudioAppState::new_default();
    if let Some(path) = session_path {
        state
            .load_session_file(&path)
            .map_err(|err| format!("failed to load session '{}': {err}", path.display()))?;
    } else if let Some(path) = stack_path {
        state
            .load_stack_file(&path)
            .map_err(|err| format!("failed to load stack '{}': {err}", path.display()))?;
    } else if let Some(id) = plugin_id {
        if !state.open_single_plugin(&id) {
            return Err(format!("unknown plugin identifier '{id}'"));
        }
    }

    run_native_window(state)
}

fn print_usage() {
    println!(
        "bulldog_studio — Native Rust companion studio for Bulldog Complements\n\
         \n\
         USAGE:\n\
           bulldog_studio                         Launch standalone studio with Looks & Film Chain\n\
           bulldog_studio --plugin <plugin_id>    Open directly on a specific OpenFX plugin\n\
           bulldog_studio --stack <path>          Load a saved .bdstack multi-effect chain\n\
           bulldog_studio --session <path>        Open an NLE handoff session (Apply returns edits)\n\
           bulldog_studio --check-updates         Check GitHub Releases for a newer version\n\
           bulldog_studio --headless-smoke        Run deterministic headless render + handle test"
    );
}
