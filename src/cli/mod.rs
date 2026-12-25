mod analytics;
mod config;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::Parser;

use crate::core::{
    agent::{Agent, AgentConfig},
    events::{AgentId, AgentIdentity, EventBus, SessionId},
    gateway::OpenAiProvider,
};
use crate::tools::ToolRegistry;

const DEFAULT_SYSTEM_PROMPT: &str = "You are windy, a headless CLI coding agent. Answer concisely.";

#[derive(Debug, Parser)]
#[command(name = "windy", version, about = "Headless coding agent")]
struct Cli {
    #[arg(long, value_enum)]
    provider: Option<config::ProviderKind>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long)]
    max_iterations: Option<usize>,
    #[arg(long)]
    request_timeout_secs: Option<u64>,
    #[arg(long)]
    tool_timeout_secs: Option<u64>,
    #[arg(long)]
    tool_max_result_bytes: Option<usize>,
    #[arg(long)]
    bash_policy: Option<crate::tools::bash::BashPolicy>,
    #[arg(long, value_name = "COMMAND", action = clap::ArgAction::Append)]
    bash_allow: Option<Vec<String>>,
    #[arg(long, value_name = "COMMAND", action = clap::ArgAction::Append)]
    bash_ask: Option<Vec<String>>,
    #[arg(long, value_name = "COMMAND", action = clap::ArgAction::Append)]
    bash_deny: Option<Vec<String>>,
    #[arg(long)]
    bash_max_stdout_bytes: Option<usize>,
    #[arg(long)]
    bash_max_stderr_bytes: Option<usize>,
    #[arg(long)]
    event_buffer_size: Option<usize>,
    #[arg(long)]
    context_max_tokens: Option<usize>,
    #[arg(long)]
    reserved_output_tokens: Option<usize>,
    #[arg(long)]
    max_tool_result_tokens: Option<usize>,
    #[arg(long)]
    analytics: bool,
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    #[arg(short = 'p', value_name = "TEXT", required = true, num_args = 1.., allow_hyphen_values = true)]
    prompt: Vec<String>,
}

impl Cli {
    fn prompt(&self) -> String {
        self.prompt.join(" ")
    }
}

pub fn run() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = err.exit_code() as u8;
            let _ = err.print();
            return ExitCode::from(code);
        }
    };

    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => {
            eprintln!("{}", config::ConfigError::CurrentDir(err));
            return ExitCode::FAILURE;
        }
    };
    let config = match config::load(&cli, &cwd) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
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

    runtime.block_on(run_inner(&cli.prompt(), &config, &cwd))
}

async fn run_inner(prompt: &str, config: &config::ResolvedConfig, cwd: &Path) -> ExitCode {
    let provider = match OpenAiProvider::new(config.provider_config()) {
        Ok(provider) => provider,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let events = match EventBus::with_capacity(config.event_buffer_size()) {
        Ok(events) => events,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let tools = match ToolRegistry::with_builtins(config.tool_registry_config(cwd)) {
        Ok(tools) => tools,
        Err(err) => {
            eprintln!("failed to register tools: {err}");
            return ExitCode::FAILURE;
        }
    };
    let agent_config = AgentConfig {
        model: provider.model().to_string(),
        system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
        context_budget: config.context_budget(),
        token_counter: config.token_counter(),
        max_iterations: config.max_iterations(),
    };
    let mut agent = Agent::new(
        provider,
        tools,
        agent_config,
        events,
        AgentIdentity::new(AgentId::generate(), SessionId::generate()),
    );

    let result = agent.run(prompt).await;
    if config.analytics_enabled()
        && let Err(error) =
            analytics::write_report(agent.analytics(), &mut std::io::stderr().lock())
    {
        eprintln!("failed to write analytics: {error}");
    }

    match result {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_all_prompt_arguments() {
        let cli = Cli::try_parse_from(["windy", "-p", "hello", "from", "windy"]).unwrap();

        assert_eq!(cli.prompt(), "hello from windy");
    }

    #[test]
    fn accepts_options_before_prompt() {
        let cli = Cli::try_parse_from([
            "windy",
            "--provider",
            "apfel",
            "--max-iterations",
            "4",
            "--tool-timeout-secs",
            "45",
            "--tool-max-result-bytes",
            "2048",
            "--bash-policy",
            "allow",
            "--bash-allow",
            "cargo test",
            "--bash-allow",
            "git status",
            "--bash-ask",
            "git push",
            "--bash-deny",
            "rm -rf /",
            "--bash-max-stdout-bytes",
            "4096",
            "--bash-max-stderr-bytes",
            "1024",
            "--analytics",
            "-p",
            "hello",
        ])
        .unwrap();

        assert_eq!(cli.provider, Some(config::ProviderKind::Apfel));
        assert_eq!(cli.max_iterations, Some(4));
        assert_eq!(cli.tool_timeout_secs, Some(45));
        assert_eq!(cli.tool_max_result_bytes, Some(2048));
        assert_eq!(cli.bash_policy, Some(crate::tools::bash::BashPolicy::Allow));
        assert_eq!(
            cli.bash_allow,
            Some(vec!["cargo test".to_string(), "git status".to_string()])
        );
        assert_eq!(cli.bash_ask, Some(vec!["git push".to_string()]));
        assert_eq!(cli.bash_deny, Some(vec!["rm -rf /".to_string()]));
        assert_eq!(cli.bash_max_stdout_bytes, Some(4096));
        assert_eq!(cli.bash_max_stderr_bytes, Some(1024));
        assert!(cli.analytics);
        assert_eq!(cli.prompt(), "hello");
    }

    #[test]
    fn rejects_missing_or_empty_prompt() {
        assert!(Cli::try_parse_from(["windy"]).is_err());
        assert!(Cli::try_parse_from(["windy", "-p"]).is_err());
    }
}
