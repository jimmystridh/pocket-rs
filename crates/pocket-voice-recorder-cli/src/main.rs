#![forbid(unsafe_code)]

use std::io::{IsTerminal as _, Write as _};
use std::process::ExitCode;

use pocket_voice_recorder_cli::{RealPlatform, Terminal, Ui, Vars, verbosity};
use tracing_subscriber::EnvFilter;

fn init_logging(verbose: u8) {
    // btleplug logs its own internal errors (on every macOS disconnect, for one); what
    // matters reaches the user as this program's errors, except that it dropped
    // notifications, which leaves a download short. Shown from -vv.
    let default = match verbose {
        0 => "warn,btleplug=off,btleplug::common=warn",
        1 => {
            "warn,btleplug=off,btleplug::common=warn,pocket_voice_recorder=info,pocket_voice_recorder_cli=info"
        }
        2 => "warn,pocket_voice_recorder=debug,pocket_voice_recorder_cli=debug",
        _ => "info,pocket_voice_recorder=trace,pocket_voice_recorder_cli=trace",
    };
    let filter = EnvFilter::try_from_env("POCKET_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_target(verbose > 1)
        .init();
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    init_logging(verbosity(&args));

    let vars = Vars::from_env();
    let stderr_tty = std::io::stderr().is_terminal();
    let color = stderr_tty && vars.get("NO_COLOR").is_none_or(str::is_empty);
    let ui = Ui::new(
        Box::new(std::io::stdout()),
        Box::new(std::io::stderr()),
        false,
        color,
        stderr_tty,
    );
    let mut prompter = Terminal::new(std::io::stdin().is_terminal() && stderr_tty);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "error: could not start the async runtime: {error}"
            );
            return ExitCode::FAILURE;
        }
    };
    let platform = RealPlatform::default();
    let code = runtime.block_on(pocket_voice_recorder_cli::run(
        args,
        &platform,
        &ui,
        &mut prompter,
        vars,
    ));
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
