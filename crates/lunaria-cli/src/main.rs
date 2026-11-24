use std::process::ExitCode;

use lunaria_cli::{execute, parse_args};

fn main() -> ExitCode {
    let cmd = match parse_args(std::env::args().skip(1)) {
        Ok(cmd) => cmd,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    };

    let (code, stdout, stderr) = execute(cmd);
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
