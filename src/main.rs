mod cli;
mod core;
#[allow(dead_code)] // конкретные инструменты будут зарегистрированы следующими карточками
mod tools;

use std::process::ExitCode;

fn main() -> ExitCode {
    cli::run()
}
