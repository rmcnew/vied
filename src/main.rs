//! The `guru` binary: parses arguments, starts the async runtime, and runs the editor.
//!
//! All logic lives in the library; `guru::app::run` restores the terminal before returning.
//! Everything written to standard error goes through `guru::ui::sanitize_lines`, because error
//! messages can quote file names, environment variables, and arguments.

use std::process::ExitCode;

/// Reports an argument error, or prints the help or version text that clap returns as one.
fn argument_error(error: &clap::Error) -> ExitCode {
    let code = ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2));
    if error.use_stderr() {
        // The plain rendering, without colors: every control character is shown visibly.
        eprint!("{}", guru::ui::sanitize_lines(&error.render().to_string()));
    } else {
        // `--help` and `--version`: guru's own text, on standard output.
        let _ = error.print();
    }
    code
}

fn main() -> ExitCode {
    // Run by `ssh` as guru's askpass helper (design Q1): relay the prompt and print the answer.
    if let (Some(socket), Some(token)) = (
        std::env::var_os(guru::app::askpass::SOCKET_VAR),
        std::env::var_os(guru::app::askpass::TOKEN_VAR),
    ) {
        let prompt = std::env::args_os().nth(1).unwrap_or_default();
        let kind = std::env::var_os("SSH_ASKPASS_PROMPT");
        return guru::app::askpass::helper(
            std::path::Path::new(&socket),
            &token.to_string_lossy(),
            &prompt.to_string_lossy(),
            kind.as_deref().and_then(std::ffi::OsStr::to_str),
        );
    }
    let args = match guru::app::Args::try_parse_vim(std::env::args_os()) {
        Ok(args) => args,
        Err(error) => return argument_error(&error),
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let message = format!("guru: could not start the async runtime: {error}");
            eprintln!("{}", guru::ui::sanitize_lines(&message));
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(guru::app::run(args)) {
        Ok(code) => code,
        Err(error) => {
            // The terminal has been restored by now, so stderr is safe to write to.
            eprintln!("{}", guru::ui::sanitize_lines(&format!("guru: {error}")));
            ExitCode::FAILURE
        }
    }
}
