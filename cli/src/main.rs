mod gnu_sort;
mod live;
mod options;
mod screen;

use std::env;
use std::io::{self, IsTerminal, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "sortnow: {error}");
            ExitCode::from(2)
        }
    }
}

fn run() -> io::Result<ExitCode> {
    let program = gnu_sort::find()?;
    let args: Vec<_> = env::args_os().skip(1).collect();
    if io::stdout().is_terminal()
        && env::var_os("TERM").as_deref() != Some("dumb".as_ref())
        && let Some(options) = options::LiveOptions::parse(&args)
        && let Some(status) = live::run(&program, &args, options)?
    {
        if let Some(signal) = status.signal() {
            // Preserve the sort subprocess's termination status.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                libc::raise(signal);
            }
            return Ok(ExitCode::from((128 + signal) as u8));
        }
        return Ok(ExitCode::from(status.code().unwrap_or(2) as u8));
    }
    Err(gnu_sort::command(&program).args(args).exec())
}
