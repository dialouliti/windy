mod analytics;
mod config;
mod output;

use std::{
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

use clap::Parser;
use thiserror::Error;

use crate::core::{
    agent::{Agent, AgentConfig, AgentError},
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
    agent_timeout_secs: Option<u64>,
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
    #[arg(long, conflicts_with = "output_format")]
    stream: bool,
    #[arg(long, value_enum, default_value_t)]
    output_format: output::OutputFormat,
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    #[arg(short = 'p', value_name = "TEXT", num_args = 1.., allow_hyphen_values = true)]
    prompt: Option<Vec<String>>,
}

impl Cli {
    fn prompt(&self) -> Option<String> {
        self.prompt.as_ref().map(|parts| parts.join(" "))
    }

    fn reads_stdin(&self) -> bool {
        self.prompt.is_none()
            || self
                .prompt
                .as_ref()
                .is_some_and(|parts| parts.len() == 1 && parts[0] == "-")
    }
}

#[derive(Debug, Error)]
enum PromptError {
    #[error("a prompt is required; pass -p <TEXT> or pipe text to stdin")]
    Missing,
    #[error("prompt must not be empty")]
    Empty,
    #[error("failed to read prompt from stdin: {0}")]
    Read(#[source] io::Error),
}

impl PromptError {
    fn exit_code(&self) -> ExitCode {
        match self {
            Self::Read(_) => ExitCode::FAILURE,
            Self::Missing | Self::Empty => ExitCode::from(2),
        }
    }
}

fn resolve_prompt(
    cli: &Cli,
    mut stdin: impl Read,
    stdin_is_terminal: bool,
) -> Result<String, PromptError> {
    if cli.prompt.is_none() && stdin_is_terminal {
        return Err(PromptError::Missing);
    }
    let prompt = if cli.reads_stdin() {
        let mut prompt = String::new();
        stdin
            .read_to_string(&mut prompt)
            .map_err(PromptError::Read)?;
        prompt
    } else {
        cli.prompt().unwrap_or_default()
    };
    if prompt.trim().is_empty() {
        return Err(PromptError::Empty);
    }
    Ok(prompt)
}

pub fn run() -> ExitCode {
    let process_started = Instant::now();
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = err.exit_code() as u8;
            let _ = err.print();
            return ExitCode::from(code);
        }
    };

    let prompt = match resolve_prompt(&cli, io::stdin(), io::stdin().is_terminal()) {
        Ok(prompt) => prompt,
        Err(err) => {
            eprintln!("error: {err}");
            return err.exit_code();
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

    runtime.block_on(run_inner(&prompt, &cli, &config, &cwd, process_started))
}

async fn run_inner(
    prompt: &str,
    cli: &Cli,
    config: &config::ResolvedConfig,
    cwd: &Path,
    process_started: Instant,
) -> ExitCode {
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
        events.clone(),
        AgentIdentity::new(AgentId::generate(), SessionId::generate()),
    );

    let startup_duration = process_started.elapsed();
    let result = {
        let stdout = io::stdout();
        let mut output = output::Output::new(cli.output_format, cli.stream, stdout.lock(), &events);
        output
            .run(agent.run_with_cancellation(prompt, cancellation(config.agent_timeout_secs())))
            .await
    };
    if config.analytics_enabled()
        && let Err(error) = analytics::write_report(
            agent.analytics(),
            analytics::ProcessMetrics::capture(startup_duration),
            &mut std::io::stderr().lock(),
        )
    {
        eprintln!("failed to write analytics: {error}");
    }

    match result {
        Ok(Ok(_)) => ExitCode::SUCCESS,
        Ok(Err(err)) => {
            let code = agent_error_exit_code(&err);
            eprintln!("{err}");
            code
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn agent_error_exit_code(error: &AgentError) -> ExitCode {
    match error {
        AgentError::Interrupted { signal: "SIGINT" } => ExitCode::from(130),
        AgentError::Interrupted { signal: "SIGTERM" } => ExitCode::from(143),
        _ => ExitCode::FAILURE,
    }
}

async fn cancellation(timeout_secs: u64) -> AgentError {
    let deadline = tokio::time::sleep(Duration::from_secs(timeout_secs));
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(error) => return AgentError::CancellationSetup(error.to_string()),
        };
        tokio::select! {
            _ = deadline => AgentError::DeadlineExceeded { timeout_secs },
            result = tokio::signal::ctrl_c() => match result {
                Ok(()) => AgentError::Interrupted { signal: "SIGINT" },
                Err(error) => AgentError::CancellationSetup(error.to_string()),
            },
            _ = terminate.recv() => AgentError::Interrupted { signal: "SIGTERM" },
        }
    }
    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = deadline => AgentError::DeadlineExceeded { timeout_secs },
            result = tokio::signal::ctrl_c() => match result {
                Ok(()) => AgentError::Interrupted { signal: "SIGINT" },
                Err(error) => AgentError::CancellationSetup(error.to_string()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_all_prompt_arguments() {
        let cli = Cli::try_parse_from(["windy", "-p", "hello", "from", "windy"]).unwrap();

        assert_eq!(cli.prompt().as_deref(), Some("hello from windy"));
    }

    #[test]
    fn accepts_options_before_prompt() {
        let cli = Cli::try_parse_from([
            "windy",
            "--provider",
            "apfel",
            "--max-iterations",
            "4",
            "--agent-timeout-secs",
            "90",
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
        assert_eq!(cli.agent_timeout_secs, Some(90));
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
        assert_eq!(cli.prompt().as_deref(), Some("hello"));
    }

    #[test]
    fn reads_prompt_from_stdin_when_prompt_is_absent_or_dash() {
        for args in [vec!["windy"], vec!["windy", "-p", "-"]] {
            let cli = Cli::try_parse_from(args).unwrap();
            let prompt =
                resolve_prompt(&cli, std::io::Cursor::new("hello\nfrom stdin"), false).unwrap();
            assert_eq!(prompt, "hello\nfrom stdin");
        }
    }

    #[test]
    fn rejects_missing_or_empty_prompt() {
        let missing = Cli::try_parse_from(["windy"]).unwrap();
        assert!(matches!(
            resolve_prompt(&missing, std::io::Cursor::new(""), true),
            Err(PromptError::Missing)
        ));
        assert_eq!(missing.prompt(), None);
        assert!(Cli::try_parse_from(["windy", "-p"]).is_err());

        for args in [vec!["windy", "-p", "  \n"], vec!["windy"]] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(matches!(
                resolve_prompt(&cli, std::io::Cursor::new(" \n"), false),
                Err(PromptError::Empty)
            ));
        }
    }

    #[test]
    fn rejects_stream_with_jsonl() {
        assert!(
            Cli::try_parse_from([
                "windy",
                "--stream",
                "--output-format",
                "jsonl",
                "-p",
                "hello",
            ])
            .is_err()
        );
    }
}
