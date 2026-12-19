//! The `vied` binary: parses arguments, starts the async runtime, and runs the editor.
//!
//! All logic lives in the library; `vied::app::run` restores the terminal before returning.
//! Everything written to standard error goes through `vied::ui::sanitize_lines`, because error
//! messages can quote file names, environment variables, and arguments.

use std::process::ExitCode;

/// Reports an argument error, or prints the help or version text that clap returns as one.
fn argument_error(error: &clap::Error) -> ExitCode {
    let code = ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2));
    if error.use_stderr() {
        // The plain rendering, without colors: every control character is shown visibly.
        eprint!("{}", vied::ui::sanitize_lines(&error.render().to_string()));
    } else {
        // `--help` and `--version`: vied's own text, on standard output.
        let _ = error.print();
    }
    code
}

fn main() -> ExitCode {
    let args = match vied::app::Args::try_parse_vim(std::env::args_os()) {
        Ok(args) => args,
        Err(error) => return argument_error(&error),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let message = format!("vied: could not start the async runtime: {error}");
            eprintln!("{}", vied::ui::sanitize_lines(&message));
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(vied::app::run(args)) {
        Ok(code) => code,
        Err(error) => {
            // The terminal has been restored by now, so stderr is safe to write to.
            eprintln!("{}", vied::ui::sanitize_lines(&format!("vied: {error}")));
            ExitCode::FAILURE
        }
    }
}
