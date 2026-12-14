use std::process::ExitCode;

use crate::core::agent::Agent;
use crate::core::gateway::provider_from_env;

const DEFAULT_SYSTEM_PROMPT: &str = "You are windy, a headless CLI coding agent. Answer concisely.";

pub fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let Some(prompt) = parse_prompt(&args) else {
        eprintln!("Usage: windy -p <text>");
        return ExitCode::from(2);
    };

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("failed to start runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    runtime.block_on(run_inner(&prompt))
}

async fn run_inner(prompt: &str) -> ExitCode {
    let provider = match provider_from_env() {
        Ok(provider) => provider,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let model = provider.model().to_string();
    let mut agent = Agent::new(provider, model, DEFAULT_SYSTEM_PROMPT.to_string());

    match agent.run(prompt).await {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn parse_prompt(args: &[String]) -> Option<String> {
    if args.first().map(String::as_str) != Some("-p") {
        return None;
    }

    let text = args[1..].join(" ");
    (!text.is_empty()).then_some(text)
}
