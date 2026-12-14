mod core;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let Some(prompt) = parse_prompt(&args) else {
        eprintln!("Usage: windy -p <text>");
        return ExitCode::from(2);
    };

    println!("{prompt}");
    ExitCode::SUCCESS
}

fn parse_prompt(args: &[String]) -> Option<String> {
    if args.first().map(String::as_str) != Some("-p") {
        return None;
    }

    let text = args[1..].join(" ");
    (!text.is_empty()).then_some(text)
}
