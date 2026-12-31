use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use clap::ValueEnum;
use serde::Deserialize;
use thiserror::Error;

use super::Cli;
use crate::core::{
    context::{
        ContextBudget, DEFAULT_APFEL_CONTEXT_BUDGET, DEFAULT_OPENAI_CONTEXT_BUDGET, TokenCounter,
    },
    events::DEFAULT_EVENT_BUFFER_SIZE,
    gateway::OpenAiConfig,
};
use crate::tools::{
    DEFAULT_MAX_TOOL_RESULT_BYTES, DEFAULT_TOOL_TIMEOUT, ToolContext, ToolRegistryConfig,
    bash::{BashPolicy, BashToolConfig},
};

const DEFAULT_MAX_ITERATIONS: usize = 8;
const DEFAULT_AGENT_TIMEOUT_SECS: u64 = 600;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 120;
const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const DEFAULT_OPENAI_MODEL: &str = "gpt-4o-mini";
const DEFAULT_APFEL_BASE_URL: &str = "http://127.0.0.1:11434/v1";
const DEFAULT_APFEL_MODEL: &str = "apple-foundationmodel";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to determine current directory: {0}")]
    CurrentDir(io::Error),
    #[error("failed to read config {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("failed to parse config {path}: invalid TOML")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("invalid value for {name}={value}: {reason}")]
    InvalidEnv {
        name: String,
        value: String,
        reason: String,
    },
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error("missing API key: set OPENAI_API_KEY")]
    MissingApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(super) enum ProviderKind {
    Openai,
    Apfel,
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Openai => f.write_str("openai"),
            Self::Apfel => f.write_str("apfel"),
        }
    }
}

impl FromStr for ProviderKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "openai" => Ok(Self::Openai),
            "apfel" => Ok(Self::Apfel),
            _ => Err("expected openai or apfel".to_string()),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct ProviderSettings {
    base_url: String,
    model: String,
}

pub struct ResolvedConfig {
    provider: ProviderKind,
    max_iterations: usize,
    agent_timeout_secs: u64,
    request_timeout_secs: u64,
    tool_timeout_secs: u64,
    tool_max_result_bytes: usize,
    bash: BashToolConfig,
    event_buffer_size: usize,
    context: ContextOverrides,
    analytics_enabled: bool,
    openai: ProviderSettings,
    apfel: ProviderSettings,
    openai_api_key: Option<String>,
}

impl Default for ResolvedConfig {
    fn default() -> Self {
        Self {
            provider: ProviderKind::Openai,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            agent_timeout_secs: DEFAULT_AGENT_TIMEOUT_SECS,
            request_timeout_secs: DEFAULT_REQUEST_TIMEOUT_SECS,
            tool_timeout_secs: DEFAULT_TOOL_TIMEOUT.as_secs(),
            tool_max_result_bytes: DEFAULT_MAX_TOOL_RESULT_BYTES,
            bash: BashToolConfig::default(),
            event_buffer_size: DEFAULT_EVENT_BUFFER_SIZE,
            context: ContextOverrides::default(),
            analytics_enabled: false,
            openai: ProviderSettings {
                base_url: DEFAULT_OPENAI_BASE_URL.to_string(),
                model: DEFAULT_OPENAI_MODEL.to_string(),
            },
            apfel: ProviderSettings {
                base_url: DEFAULT_APFEL_BASE_URL.to_string(),
                model: DEFAULT_APFEL_MODEL.to_string(),
            },
            openai_api_key: None,
        }
    }
}

impl ResolvedConfig {
    pub fn max_iterations(&self) -> usize {
        self.max_iterations
    }

    pub fn agent_timeout_secs(&self) -> u64 {
        self.agent_timeout_secs
    }

    pub fn event_buffer_size(&self) -> usize {
        self.event_buffer_size
    }

    pub fn tool_registry_config(&self, cwd: &Path) -> ToolRegistryConfig {
        ToolRegistryConfig {
            context: ToolContext::new(cwd),
            default_timeout: Duration::from_secs(self.tool_timeout_secs),
            max_result_bytes: self.tool_max_result_bytes,
            bash: self.bash.clone(),
        }
    }

    pub fn analytics_enabled(&self) -> bool {
        self.analytics_enabled
    }

    pub fn context_budget(&self) -> ContextBudget {
        let mut budget = match self.provider {
            ProviderKind::Openai => DEFAULT_OPENAI_CONTEXT_BUDGET,
            ProviderKind::Apfel => DEFAULT_APFEL_CONTEXT_BUDGET,
        };
        if let Some(max_tokens) = self.context.max_tokens {
            budget.max_tokens = max_tokens;
        }
        if let Some(reserved_output_tokens) = self.context.reserved_output_tokens {
            budget.reserved_output_tokens = reserved_output_tokens;
        }
        if let Some(max_tool_result_tokens) = self.context.max_tool_result_tokens {
            budget.max_tool_result_tokens = max_tool_result_tokens;
        }
        budget
    }

    pub fn token_counter(&self) -> TokenCounter {
        match self.provider {
            ProviderKind::Openai => TokenCounter::openai(self.openai.model.clone()),
            ProviderKind::Apfel => TokenCounter::heuristic(),
        }
    }

    pub fn provider_config(&self) -> OpenAiConfig {
        let settings = match self.provider {
            ProviderKind::Openai => &self.openai,
            ProviderKind::Apfel => &self.apfel,
        };
        OpenAiConfig {
            api_key: match self.provider {
                ProviderKind::Openai => self.openai_api_key.clone(),
                ProviderKind::Apfel => None,
            },
            base_url: settings.base_url.clone(),
            model: settings.model.clone(),
            request_timeout: Duration::from_secs(self.request_timeout_secs),
        }
    }

    fn selected_settings_mut(&mut self) -> &mut ProviderSettings {
        match self.provider {
            ProviderKind::Openai => &mut self.openai,
            ProviderKind::Apfel => &mut self.apfel,
        }
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.max_iterations == 0 {
            return Err(ConfigError::Invalid(
                "agent.max_iterations must be greater than zero".to_string(),
            ));
        }
        if self.agent_timeout_secs == 0 {
            return Err(ConfigError::Invalid(
                "agent.timeout_secs must be greater than zero".to_string(),
            ));
        }
        if self.request_timeout_secs == 0 {
            return Err(ConfigError::Invalid(
                "gateway.request_timeout_secs must be greater than zero".to_string(),
            ));
        }
        if self.tool_timeout_secs == 0 {
            return Err(ConfigError::Invalid(
                "tools.timeout_secs must be greater than zero".to_string(),
            ));
        }
        if self.tool_max_result_bytes == 0 {
            return Err(ConfigError::Invalid(
                "tools.max_result_bytes must be greater than zero".to_string(),
            ));
        }
        if self.bash.max_stdout_bytes == 0 {
            return Err(ConfigError::Invalid(
                "tools.bash.max_stdout_bytes must be greater than zero".to_string(),
            ));
        }
        if self.bash.max_stderr_bytes == 0 {
            return Err(ConfigError::Invalid(
                "tools.bash.max_stderr_bytes must be greater than zero".to_string(),
            ));
        }
        if self.event_buffer_size == 0 {
            return Err(ConfigError::Invalid(
                "events.buffer_size must be greater than zero".to_string(),
            ));
        }
        let context = self.context_budget();
        if context.max_tokens == 0 {
            return Err(ConfigError::Invalid(
                "context.max_tokens must be greater than zero".to_string(),
            ));
        }
        if context.reserved_output_tokens == 0 {
            return Err(ConfigError::Invalid(
                "context.reserved_output_tokens must be greater than zero".to_string(),
            ));
        }
        if context.max_tool_result_tokens == 0 {
            return Err(ConfigError::Invalid(
                "context.max_tool_result_tokens must be greater than zero".to_string(),
            ));
        }
        if context.reserved_output_tokens >= context.max_tokens {
            return Err(ConfigError::Invalid(
                "context.reserved_output_tokens must be less than context.max_tokens".to_string(),
            ));
        }
        if context.max_tool_result_tokens > context.max_tokens - context.reserved_output_tokens {
            return Err(ConfigError::Invalid(
                "context.max_tool_result_tokens must fit within the input token budget".to_string(),
            ));
        }
        for (name, settings) in [("openai", &self.openai), ("apfel", &self.apfel)] {
            if settings.model.trim().is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "providers.{name}.model must not be empty"
                )));
            }
            if settings.base_url.trim().is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "providers.{name}.base_url must not be empty"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FileConfig {
    provider: Option<ProviderKind>,
    agent: AgentOverrides,
    gateway: GatewayOverrides,
    tools: ToolsOverrides,
    events: EventOverrides,
    analytics: AnalyticsOverrides,
    context: ContextOverrides,
    providers: ProvidersOverrides,
}

impl FileConfig {
    fn apply(self, config: &mut ResolvedConfig) {
        if let Some(provider) = self.provider {
            config.provider = provider;
        }
        if let Some(max_iterations) = self.agent.max_iterations {
            config.max_iterations = max_iterations;
        }
        if let Some(timeout_secs) = self.agent.timeout_secs {
            config.agent_timeout_secs = timeout_secs;
        }
        if let Some(request_timeout_secs) = self.gateway.request_timeout_secs {
            config.request_timeout_secs = request_timeout_secs;
        }
        if let Some(timeout_secs) = self.tools.timeout_secs {
            config.tool_timeout_secs = timeout_secs;
        }
        if let Some(max_result_bytes) = self.tools.max_result_bytes {
            config.tool_max_result_bytes = max_result_bytes;
        }
        self.tools.bash.apply(&mut config.bash);
        if let Some(buffer_size) = self.events.buffer_size {
            config.event_buffer_size = buffer_size;
        }
        if let Some(enabled) = self.analytics.enabled {
            config.analytics_enabled = enabled;
        }
        self.context.apply(&mut config.context);
        self.providers.openai.apply(&mut config.openai);
        self.providers.apfel.apply(&mut config.apfel);
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgentOverrides {
    max_iterations: Option<usize>,
    timeout_secs: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GatewayOverrides {
    request_timeout_secs: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ToolsOverrides {
    timeout_secs: Option<u64>,
    max_result_bytes: Option<usize>,
    bash: BashOverrides,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BashOverrides {
    default_policy: Option<BashPolicy>,
    allow: Option<Vec<String>>,
    ask: Option<Vec<String>>,
    deny: Option<Vec<String>>,
    max_stdout_bytes: Option<usize>,
    max_stderr_bytes: Option<usize>,
}

impl BashOverrides {
    fn apply(self, target: &mut BashToolConfig) {
        if let Some(default_policy) = self.default_policy {
            target.default_policy = default_policy;
        }
        if let Some(allow) = self.allow {
            target.allow = allow;
        }
        if let Some(ask) = self.ask {
            target.ask = ask;
        }
        if let Some(deny) = self.deny {
            target.deny = deny;
        }
        if let Some(max_stdout_bytes) = self.max_stdout_bytes {
            target.max_stdout_bytes = max_stdout_bytes;
        }
        if let Some(max_stderr_bytes) = self.max_stderr_bytes {
            target.max_stderr_bytes = max_stderr_bytes;
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct EventOverrides {
    buffer_size: Option<usize>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AnalyticsOverrides {
    enabled: Option<bool>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ContextOverrides {
    max_tokens: Option<usize>,
    reserved_output_tokens: Option<usize>,
    max_tool_result_tokens: Option<usize>,
}

impl ContextOverrides {
    fn apply(self, target: &mut Self) {
        if let Some(max_tokens) = self.max_tokens {
            target.max_tokens = Some(max_tokens);
        }
        if let Some(reserved_output_tokens) = self.reserved_output_tokens {
            target.reserved_output_tokens = Some(reserved_output_tokens);
        }
        if let Some(max_tool_result_tokens) = self.max_tool_result_tokens {
            target.max_tool_result_tokens = Some(max_tool_result_tokens);
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProvidersOverrides {
    openai: ProviderOverrides,
    apfel: ProviderOverrides,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProviderOverrides {
    base_url: Option<String>,
    model: Option<String>,
}

impl ProviderOverrides {
    fn apply(self, settings: &mut ProviderSettings) {
        if let Some(base_url) = self.base_url {
            settings.base_url = base_url;
        }
        if let Some(model) = self.model {
            settings.model = model;
        }
    }
}

#[derive(Default)]
struct EnvConfig {
    provider: Option<ProviderKind>,
    model: Option<String>,
    base_url: Option<String>,
    max_iterations: Option<usize>,
    agent_timeout_secs: Option<u64>,
    request_timeout_secs: Option<u64>,
    tool_timeout_secs: Option<u64>,
    tool_max_result_bytes: Option<usize>,
    bash_policy: Option<BashPolicy>,
    bash_allow: Option<Vec<String>>,
    bash_ask: Option<Vec<String>>,
    bash_deny: Option<Vec<String>>,
    bash_max_stdout_bytes: Option<usize>,
    bash_max_stderr_bytes: Option<usize>,
    event_buffer_size: Option<usize>,
    analytics_enabled: Option<bool>,
    context_max_tokens: Option<usize>,
    reserved_output_tokens: Option<usize>,
    max_tool_result_tokens: Option<usize>,
    openai: ProviderOverrides,
    apfel: ProviderOverrides,
    openai_api_key: Option<String>,
}

impl EnvConfig {
    fn read(env: &impl Environment) -> Result<Self, ConfigError> {
        Ok(Self {
            provider: parse_env(env, "WINDY_PROVIDER")?,
            model: env.var("WINDY_MODEL"),
            base_url: env.var("WINDY_BASE_URL"),
            max_iterations: parse_env(env, "WINDY_MAX_ITERATIONS")?,
            agent_timeout_secs: parse_env(env, "WINDY_AGENT_TIMEOUT_SECS")?,
            request_timeout_secs: parse_env(env, "WINDY_REQUEST_TIMEOUT_SECS")?,
            tool_timeout_secs: parse_env(env, "WINDY_TOOL_TIMEOUT_SECS")?,
            tool_max_result_bytes: parse_env(env, "WINDY_TOOL_MAX_RESULT_BYTES")?,
            bash_policy: parse_env(env, "WINDY_BASH_POLICY")?,
            bash_allow: parse_string_list_env(env, "WINDY_BASH_ALLOW")?,
            bash_ask: parse_string_list_env(env, "WINDY_BASH_ASK")?,
            bash_deny: parse_string_list_env(env, "WINDY_BASH_DENY")?,
            bash_max_stdout_bytes: parse_env(env, "WINDY_BASH_MAX_STDOUT_BYTES")?,
            bash_max_stderr_bytes: parse_env(env, "WINDY_BASH_MAX_STDERR_BYTES")?,
            event_buffer_size: parse_env(env, "WINDY_EVENT_BUFFER_SIZE")?,
            analytics_enabled: parse_env(env, "WINDY_ANALYTICS")?,
            context_max_tokens: parse_env(env, "WINDY_CONTEXT_MAX_TOKENS")?,
            reserved_output_tokens: parse_env(env, "WINDY_RESERVED_OUTPUT_TOKENS")?,
            max_tool_result_tokens: parse_env(env, "WINDY_MAX_TOOL_RESULT_TOKENS")?,
            openai: ProviderOverrides {
                base_url: env.var("OPENAI_BASE_URL"),
                model: env.var("OPENAI_MODEL"),
            },
            apfel: ProviderOverrides {
                base_url: env.var("APFEL_BASE_URL"),
                model: env.var("APFEL_MODEL"),
            },
            openai_api_key: env.var("OPENAI_API_KEY"),
        })
    }
}

trait Environment {
    fn var(&self, name: &str) -> Option<String>;
}

struct ProcessEnv;

impl Environment for ProcessEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

fn parse_env<T>(env: &impl Environment, name: &str) -> Result<Option<T>, ConfigError>
where
    T: FromStr,
    T::Err: fmt::Display,
{
    env.var(name)
        .map(|value| {
            value
                .parse()
                .map_err(|err: T::Err| ConfigError::InvalidEnv {
                    name: name.to_string(),
                    value,
                    reason: err.to_string(),
                })
        })
        .transpose()
}

fn parse_string_list_env(
    env: &impl Environment,
    name: &str,
) -> Result<Option<Vec<String>>, ConfigError> {
    env.var(name)
        .map(|value| {
            serde_json::from_str(&value).map_err(|error| ConfigError::InvalidEnv {
                name: name.to_string(),
                value,
                reason: format!("expected a JSON array of strings: {error}"),
            })
        })
        .transpose()
}

pub fn load(cli: &Cli, cwd: &Path) -> Result<ResolvedConfig, ConfigError> {
    let env = ProcessEnv;
    let env_config = EnvConfig::read(&env)?;
    let paths = config_paths(cli, cwd, &env);

    let mut files = Vec::new();
    for (path, required) in paths {
        if let Some(file) = read_file(&path, required)? {
            files.push(file);
        }
    }

    resolve(cli, files, env_config)
}

fn config_paths(cli: &Cli, cwd: &Path, env: &impl Environment) -> Vec<(PathBuf, bool)> {
    if let Some(path) = &cli.config {
        return vec![(path.clone(), true)];
    }

    let mut paths = Vec::new();
    if let Some(user_path) = user_config_path(env) {
        paths.push((user_path, false));
    }
    paths.push((cwd.join(".windy/config.toml"), false));
    paths
}

fn user_config_path(env: &impl Environment) -> Option<PathBuf> {
    if let Some(path) = env.var("XDG_CONFIG_HOME").filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path).join("windy/config.toml"));
    }
    env.var("HOME")
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(path).join(".config/windy/config.toml"))
}

fn read_file(path: &Path, required: bool) -> Result<Option<FileConfig>, ConfigError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound && !required => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
}

fn resolve(
    cli: &Cli,
    files: Vec<FileConfig>,
    env: EnvConfig,
) -> Result<ResolvedConfig, ConfigError> {
    let mut config = ResolvedConfig::default();
    for file in files {
        file.apply(&mut config);
    }

    env.openai.apply(&mut config.openai);
    env.apfel.apply(&mut config.apfel);

    if let Some(provider) = cli.provider.or(env.provider) {
        config.provider = provider;
    }

    let settings = config.selected_settings_mut();
    if let Some(model) = env.model {
        settings.model = model;
    }
    if let Some(base_url) = env.base_url {
        settings.base_url = base_url;
    }
    if let Some(model) = &cli.model {
        settings.model = model.clone();
    }
    if let Some(base_url) = &cli.base_url {
        settings.base_url = base_url.clone();
    }

    if let Some(max_iterations) = env.max_iterations {
        config.max_iterations = max_iterations;
    }
    if let Some(timeout_secs) = env.agent_timeout_secs {
        config.agent_timeout_secs = timeout_secs;
    }
    if let Some(request_timeout_secs) = env.request_timeout_secs {
        config.request_timeout_secs = request_timeout_secs;
    }
    if let Some(timeout_secs) = env.tool_timeout_secs {
        config.tool_timeout_secs = timeout_secs;
    }
    if let Some(max_result_bytes) = env.tool_max_result_bytes {
        config.tool_max_result_bytes = max_result_bytes;
    }
    BashOverrides {
        default_policy: env.bash_policy,
        allow: env.bash_allow,
        ask: env.bash_ask,
        deny: env.bash_deny,
        max_stdout_bytes: env.bash_max_stdout_bytes,
        max_stderr_bytes: env.bash_max_stderr_bytes,
    }
    .apply(&mut config.bash);
    if let Some(event_buffer_size) = env.event_buffer_size {
        config.event_buffer_size = event_buffer_size;
    }
    if let Some(enabled) = env.analytics_enabled {
        config.analytics_enabled = enabled;
    }
    ContextOverrides {
        max_tokens: env.context_max_tokens,
        reserved_output_tokens: env.reserved_output_tokens,
        max_tool_result_tokens: env.max_tool_result_tokens,
    }
    .apply(&mut config.context);
    if let Some(max_iterations) = cli.max_iterations {
        config.max_iterations = max_iterations;
    }
    if let Some(timeout_secs) = cli.agent_timeout_secs {
        config.agent_timeout_secs = timeout_secs;
    }
    if let Some(request_timeout_secs) = cli.request_timeout_secs {
        config.request_timeout_secs = request_timeout_secs;
    }
    if let Some(timeout_secs) = cli.tool_timeout_secs {
        config.tool_timeout_secs = timeout_secs;
    }
    if let Some(max_result_bytes) = cli.tool_max_result_bytes {
        config.tool_max_result_bytes = max_result_bytes;
    }
    BashOverrides {
        default_policy: cli.bash_policy,
        allow: cli.bash_allow.clone(),
        ask: cli.bash_ask.clone(),
        deny: cli.bash_deny.clone(),
        max_stdout_bytes: cli.bash_max_stdout_bytes,
        max_stderr_bytes: cli.bash_max_stderr_bytes,
    }
    .apply(&mut config.bash);
    if let Some(event_buffer_size) = cli.event_buffer_size {
        config.event_buffer_size = event_buffer_size;
    }
    if cli.analytics {
        config.analytics_enabled = true;
    }
    ContextOverrides {
        max_tokens: cli.context_max_tokens,
        reserved_output_tokens: cli.reserved_output_tokens,
        max_tool_result_tokens: cli.max_tool_result_tokens,
    }
    .apply(&mut config.context);

    config.validate()?;
    config.openai_api_key = env.openai_api_key.filter(|key| !key.is_empty());
    if config.provider == ProviderKind::Openai && config.openai_api_key.is_none() {
        return Err(ConfigError::MissingApiKey);
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use clap::Parser;

    use super::*;

    impl Environment for BTreeMap<String, String> {
        fn var(&self, name: &str) -> Option<String> {
            self.get(name).cloned()
        }
    }

    fn cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).expect("valid CLI")
    }

    fn file(text: &str) -> FileConfig {
        toml::from_str(text).expect("valid TOML")
    }

    fn env() -> EnvConfig {
        EnvConfig {
            openai_api_key: Some("test-key".to_string()),
            ..EnvConfig::default()
        }
    }

    #[test]
    fn defaults_match_existing_behavior() {
        let config = resolve(&cli(&["windy", "-p", "hello"]), vec![], env()).unwrap();

        assert_eq!(config.provider, ProviderKind::Openai);
        assert_eq!(config.max_iterations, 8);
        assert_eq!(config.agent_timeout_secs, 600);
        assert_eq!(config.request_timeout_secs, 120);
        assert_eq!(config.event_buffer_size, DEFAULT_EVENT_BUFFER_SIZE);
        let tools = config.tool_registry_config(Path::new("/work"));
        assert_eq!(tools.context.cwd, Path::new("/work"));
        assert_eq!(tools.default_timeout, DEFAULT_TOOL_TIMEOUT);
        assert_eq!(tools.max_result_bytes, DEFAULT_MAX_TOOL_RESULT_BYTES);
        assert_eq!(tools.bash, BashToolConfig::default());
        assert_eq!(tools.bash.default_policy, BashPolicy::Ask);
        assert!(!config.analytics_enabled());
        assert_eq!(config.context_budget(), DEFAULT_OPENAI_CONTEXT_BUDGET);
        assert_eq!(
            config.token_counter(),
            TokenCounter::openai(DEFAULT_OPENAI_MODEL)
        );
        assert_eq!(config.openai.base_url, DEFAULT_OPENAI_BASE_URL);
        assert_eq!(config.openai.model, DEFAULT_OPENAI_MODEL);
        assert_eq!(config.apfel.base_url, DEFAULT_APFEL_BASE_URL);
        assert_eq!(config.apfel.model, DEFAULT_APFEL_MODEL);
    }

    #[test]
    fn later_files_override_individual_fields() {
        let user = file(
            r#"
            provider = "openai"
            [agent]
            max_iterations = 5
            [providers.openai]
            model = "user-model"
            base_url = "https://user.example/v1"
            "#,
        );
        let project = file(
            r#"
            provider = "apfel"
            [providers.apfel]
            model = "project-model"
            "#,
        );

        let config = resolve(&cli(&["windy", "-p", "hello"]), vec![user, project], env()).unwrap();

        assert_eq!(config.provider, ProviderKind::Apfel);
        assert_eq!(config.max_iterations, 5);
        assert_eq!(config.context_budget(), DEFAULT_APFEL_CONTEXT_BUDGET);
        assert_eq!(config.token_counter(), TokenCounter::heuristic());
        assert_eq!(config.openai.base_url, "https://user.example/v1");
        assert_eq!(config.apfel.model, "project-model");
        assert_eq!(config.apfel.base_url, DEFAULT_APFEL_BASE_URL);
    }

    #[test]
    fn cli_and_generic_env_have_the_expected_priority() {
        let file = file(
            r#"
            provider = "openai"
            [agent]
            max_iterations = 3
            timeout_secs = 300
            [gateway]
            request_timeout_secs = 30
            [tools]
            timeout_secs = 15
            max_result_bytes = 100000
            [events]
            buffer_size = 32
            [context]
            max_tokens = 20_000
            reserved_output_tokens = 2_000
            max_tool_result_tokens = 1_000
            [providers.apfel]
            model = "file-model"
            base_url = "http://file/v1"
            "#,
        );
        let env = EnvConfig {
            provider: Some(ProviderKind::Apfel),
            model: Some("env-model".to_string()),
            base_url: Some("http://env/v1".to_string()),
            max_iterations: Some(6),
            agent_timeout_secs: Some(400),
            request_timeout_secs: Some(60),
            tool_timeout_secs: Some(20),
            tool_max_result_bytes: Some(200_000),
            event_buffer_size: Some(64),
            context_max_tokens: Some(24_000),
            reserved_output_tokens: Some(3_000),
            max_tool_result_tokens: Some(1_500),
            apfel: ProviderOverrides {
                model: Some("legacy-model".to_string()),
                base_url: Some("http://legacy/v1".to_string()),
            },
            ..env()
        };
        let cli = cli(&[
            "windy",
            "--provider",
            "apfel",
            "--model",
            "cli-model",
            "--base-url",
            "http://cli/v1",
            "--max-iterations",
            "9",
            "--agent-timeout-secs",
            "500",
            "--request-timeout-secs",
            "90",
            "--tool-timeout-secs",
            "25",
            "--tool-max-result-bytes",
            "300000",
            "--event-buffer-size",
            "128",
            "--context-max-tokens",
            "30000",
            "--reserved-output-tokens",
            "4000",
            "--max-tool-result-tokens",
            "2000",
            "-p",
            "hello",
        ]);

        let config = resolve(&cli, vec![file], env).unwrap();
        let provider = config.provider_config();

        assert_eq!(provider.model, "cli-model");
        assert_eq!(provider.base_url, "http://cli/v1");
        assert_eq!(config.max_iterations, 9);
        assert_eq!(config.agent_timeout_secs, 500);
        assert_eq!(config.request_timeout_secs, 90);
        let tools = config.tool_registry_config(Path::new("/work"));
        assert_eq!(tools.default_timeout, Duration::from_secs(25));
        assert_eq!(tools.max_result_bytes, 300_000);
        assert_eq!(config.event_buffer_size, 128);
        assert_eq!(
            config.context_budget(),
            ContextBudget {
                max_tokens: 30_000,
                reserved_output_tokens: 4_000,
                max_tool_result_tokens: 2_000,
            }
        );
        assert!(provider.api_key.is_none());
    }

    #[test]
    fn analytics_uses_file_env_and_cli_priority() {
        let file_config = file("[analytics]\nenabled = false");
        let plain_cli = cli(&["windy", "-p", "hello"]);
        let config = resolve(
            &plain_cli,
            vec![file_config],
            EnvConfig {
                analytics_enabled: Some(true),
                ..env()
            },
        )
        .unwrap();
        assert!(config.analytics_enabled());

        let file_config = file("[analytics]\nenabled = true");
        let config = resolve(
            &plain_cli,
            vec![file_config],
            EnvConfig {
                analytics_enabled: Some(false),
                ..env()
            },
        )
        .unwrap();
        assert!(!config.analytics_enabled());

        let flag_cli = cli(&["windy", "--analytics", "-p", "hello"]);
        let config = resolve(
            &flag_cli,
            vec![],
            EnvConfig {
                analytics_enabled: Some(false),
                ..env()
            },
        )
        .unwrap();
        assert!(config.analytics_enabled());
    }

    #[test]
    fn bash_uses_file_env_and_cli_priority() {
        let user = file(
            r#"
            [tools.bash]
            default_policy = "deny"
            allow = ["user"]
            ask = ["user-ask"]
            deny = ["user-deny"]
            max_stdout_bytes = 1000
            max_stderr_bytes = 500
            "#,
        );
        let project = file(
            r#"
            [tools.bash]
            default_policy = "allow"
            allow = ["project"]
            deny = ["project-deny"]
            max_stdout_bytes = 2000
            "#,
        );
        let env = EnvConfig {
            bash_policy: Some(BashPolicy::Ask),
            bash_allow: Some(vec!["env".to_string()]),
            bash_deny: Some(vec!["env-deny".to_string()]),
            bash_max_stdout_bytes: Some(3000),
            bash_max_stderr_bytes: Some(1500),
            ..env()
        };
        let cli = cli(&[
            "windy",
            "--bash-policy",
            "allow",
            "--bash-allow",
            "cli-one",
            "--bash-allow",
            "cli-two",
            "--bash-ask",
            "cli-ask",
            "--bash-max-stdout-bytes",
            "4000",
            "-p",
            "hello",
        ]);

        let config = resolve(&cli, vec![user, project], env).unwrap();

        assert_eq!(config.bash.default_policy, BashPolicy::Allow);
        assert_eq!(config.bash.allow, ["cli-one", "cli-two"]);
        assert_eq!(config.bash.ask, ["cli-ask"]);
        assert_eq!(config.bash.deny, ["env-deny"]);
        assert_eq!(config.bash.max_stdout_bytes, 4000);
        assert_eq!(config.bash.max_stderr_bytes, 1500);
    }

    #[test]
    fn legacy_env_overrides_selected_provider_file() {
        let file = file(
            r#"
            provider = "apfel"
            [providers.apfel]
            model = "file-model"
            "#,
        );
        let env = EnvConfig {
            apfel: ProviderOverrides {
                model: Some("legacy-model".to_string()),
                base_url: Some("http://legacy/v1".to_string()),
            },
            ..env()
        };

        let config = resolve(&cli(&["windy", "-p", "hello"]), vec![file], env).unwrap();
        let provider = config.provider_config();

        assert_eq!(provider.model, "legacy-model");
        assert_eq!(provider.base_url, "http://legacy/v1");
    }

    #[test]
    fn generic_env_and_cli_provider_override_lower_priority_sources() {
        let file = file(
            "[context]\nmax_tokens = 9000\nreserved_output_tokens = 900\nmax_tool_result_tokens = 800\n[providers.apfel]\nmodel = \"file-model\"",
        );
        let env = EnvConfig {
            provider: Some(ProviderKind::Openai),
            model: Some("generic-model".to_string()),
            context_max_tokens: Some(10_000),
            reserved_output_tokens: Some(1_000),
            max_tool_result_tokens: Some(1_200),
            apfel: ProviderOverrides {
                model: Some("legacy-model".to_string()),
                base_url: None,
            },
            ..env()
        };

        let config = resolve(
            &cli(&["windy", "--provider", "apfel", "-p", "hello"]),
            vec![file],
            env,
        )
        .unwrap();

        assert_eq!(config.provider, ProviderKind::Apfel);
        assert_eq!(config.apfel.model, "generic-model");
        assert_eq!(
            config.context_budget(),
            ContextBudget {
                max_tokens: 10_000,
                reserved_output_tokens: 1_000,
                max_tool_result_tokens: 1_200,
            }
        );
    }

    #[test]
    fn env_parser_supports_generic_and_legacy_variables() {
        let env = BTreeMap::from([
            ("WINDY_PROVIDER".to_string(), "apfel".to_string()),
            ("WINDY_MODEL".to_string(), "generic".to_string()),
            ("WINDY_MAX_ITERATIONS".to_string(), "11".to_string()),
            ("WINDY_AGENT_TIMEOUT_SECS".to_string(), "700".to_string()),
            ("WINDY_TOOL_TIMEOUT_SECS".to_string(), "45".to_string()),
            (
                "WINDY_TOOL_MAX_RESULT_BYTES".to_string(),
                "2048".to_string(),
            ),
            ("WINDY_BASH_POLICY".to_string(), "allow".to_string()),
            (
                "WINDY_BASH_ALLOW".to_string(),
                "[\"cargo test\",\"git status\"]".to_string(),
            ),
            ("WINDY_BASH_ASK".to_string(), "[\"git push\"]".to_string()),
            ("WINDY_BASH_DENY".to_string(), "[\"rm -rf /\"]".to_string()),
            (
                "WINDY_BASH_MAX_STDOUT_BYTES".to_string(),
                "4096".to_string(),
            ),
            (
                "WINDY_BASH_MAX_STDERR_BYTES".to_string(),
                "1024".to_string(),
            ),
            ("WINDY_EVENT_BUFFER_SIZE".to_string(), "128".to_string()),
            ("WINDY_ANALYTICS".to_string(), "true".to_string()),
            ("WINDY_CONTEXT_MAX_TOKENS".to_string(), "12000".to_string()),
            (
                "WINDY_RESERVED_OUTPUT_TOKENS".to_string(),
                "1400".to_string(),
            ),
            (
                "WINDY_MAX_TOOL_RESULT_TOKENS".to_string(),
                "1600".to_string(),
            ),
            ("APFEL_MODEL".to_string(), "legacy".to_string()),
        ]);

        let config = EnvConfig::read(&env).unwrap();

        assert_eq!(config.provider, Some(ProviderKind::Apfel));
        assert_eq!(config.model.as_deref(), Some("generic"));
        assert_eq!(config.max_iterations, Some(11));
        assert_eq!(config.agent_timeout_secs, Some(700));
        assert_eq!(config.tool_timeout_secs, Some(45));
        assert_eq!(config.tool_max_result_bytes, Some(2_048));
        assert_eq!(config.bash_policy, Some(BashPolicy::Allow));
        assert_eq!(config.bash_allow.unwrap(), ["cargo test", "git status"]);
        assert_eq!(config.bash_ask.unwrap(), ["git push"]);
        assert_eq!(config.bash_deny.unwrap(), ["rm -rf /"]);
        assert_eq!(config.bash_max_stdout_bytes, Some(4096));
        assert_eq!(config.bash_max_stderr_bytes, Some(1024));
        assert_eq!(config.event_buffer_size, Some(128));
        assert_eq!(config.analytics_enabled, Some(true));
        assert_eq!(config.context_max_tokens, Some(12_000));
        assert_eq!(config.reserved_output_tokens, Some(1_400));
        assert_eq!(config.max_tool_result_tokens, Some(1_600));
        assert_eq!(config.apfel.model.as_deref(), Some("legacy"));
    }

    #[test]
    fn invalid_env_number_names_the_variable() {
        let env = BTreeMap::from([("WINDY_REQUEST_TIMEOUT_SECS".to_string(), "soon".to_string())]);

        let err = EnvConfig::read(&env)
            .err()
            .expect("expected error")
            .to_string();

        assert!(err.contains("WINDY_REQUEST_TIMEOUT_SECS=soon"));
    }

    #[test]
    fn invalid_bash_list_env_names_the_variable() {
        let env = BTreeMap::from([("WINDY_BASH_ALLOW".to_string(), "cargo test".to_string())]);

        let error = EnvConfig::read(&env).err().expect("expected error");

        assert!(error.to_string().contains("WINDY_BASH_ALLOW=cargo test"));
        assert!(error.to_string().contains("JSON array of strings"));
    }

    #[test]
    fn explicit_config_replaces_discovered_files() {
        let cli = cli(&["windy", "--config", "custom.toml", "-p", "hello"]);
        let env = BTreeMap::from([("HOME".to_string(), "/home/test".to_string())]);

        assert_eq!(
            config_paths(&cli, Path::new("/work"), &env),
            vec![(PathBuf::from("custom.toml"), true)]
        );
    }

    #[test]
    fn discovers_xdg_user_config_before_project_config() {
        let env = BTreeMap::from([("XDG_CONFIG_HOME".to_string(), "/xdg".to_string())]);

        assert_eq!(
            config_paths(&cli(&["windy", "-p", "hello"]), Path::new("/work"), &env),
            vec![
                (PathBuf::from("/xdg/windy/config.toml"), false),
                (PathBuf::from("/work/.windy/config.toml"), false),
            ]
        );
    }

    #[test]
    fn rejects_zero_limits_and_empty_provider_settings() {
        let zero_iterations = file("[agent]\nmax_iterations = 0");
        let err = resolve(
            &cli(&["windy", "-p", "hello"]),
            vec![zero_iterations],
            env(),
        )
        .err()
        .expect("expected error")
        .to_string();
        assert!(err.contains("max_iterations"));

        let zero_event_buffer = file("[events]\nbuffer_size = 0");
        let err = resolve(
            &cli(&["windy", "-p", "hello"]),
            vec![zero_event_buffer],
            env(),
        )
        .err()
        .expect("expected error")
        .to_string();
        assert!(err.contains("events.buffer_size"));

        for (source, field) in [
            ("[agent]\ntimeout_secs = 0", "agent.timeout_secs"),
            ("[tools]\ntimeout_secs = 0", "tools.timeout_secs"),
            ("[tools]\nmax_result_bytes = 0", "tools.max_result_bytes"),
            (
                "[tools.bash]\nmax_stdout_bytes = 0",
                "tools.bash.max_stdout_bytes",
            ),
            (
                "[tools.bash]\nmax_stderr_bytes = 0",
                "tools.bash.max_stderr_bytes",
            ),
        ] {
            let err = resolve(&cli(&["windy", "-p", "hello"]), vec![file(source)], env())
                .err()
                .expect("expected error")
                .to_string();
            assert!(err.contains(field), "unexpected error: {err}");
        }

        let empty_model = file("[providers.openai]\nmodel = \"\"");
        let err = resolve(&cli(&["windy", "-p", "hello"]), vec![empty_model], env())
            .err()
            .expect("expected error")
            .to_string();
        assert!(err.contains("providers.openai.model"));
    }

    #[test]
    fn rejects_invalid_context_budgets() {
        for (source, field) in [
            ("[context]\nmax_tokens = 0", "context.max_tokens"),
            (
                "[context]\nreserved_output_tokens = 0",
                "context.reserved_output_tokens",
            ),
            (
                "[context]\nmax_tool_result_tokens = 0",
                "context.max_tool_result_tokens",
            ),
            (
                "[context]\nmax_tokens = 100\nreserved_output_tokens = 100",
                "reserved_output_tokens",
            ),
            (
                "[context]\nmax_tokens = 1000\nreserved_output_tokens = 500\nmax_tool_result_tokens = 501",
                "max_tool_result_tokens",
            ),
        ] {
            let err = resolve(&cli(&["windy", "-p", "hello"]), vec![file(source)], env())
                .err()
                .expect("expected error")
                .to_string();
            assert!(err.contains(field), "unexpected error: {err}");
        }
    }

    #[test]
    fn rejects_unknown_fields_and_api_keys_in_files() {
        let unknown = toml::from_str::<FileConfig>("unknown = true")
            .err()
            .expect("expected error");
        assert!(unknown.to_string().contains("unknown"));

        let api_key =
            toml::from_str::<FileConfig>("[providers.openai]\napi_key = \"must-not-be-accepted\"")
                .err()
                .expect("expected error");
        assert!(api_key.to_string().contains("api_key"));

        let message = ConfigError::Parse {
            path: PathBuf::from("config.toml"),
            source: api_key,
        }
        .to_string();
        assert!(!message.contains("must-not-be-accepted"));
    }

    #[test]
    fn api_key_is_required_only_for_openai() {
        let err = resolve(
            &cli(&["windy", "-p", "hello"]),
            vec![],
            EnvConfig::default(),
        )
        .err()
        .expect("expected error");
        assert!(matches!(err, ConfigError::MissingApiKey));

        let apfel = file("provider = \"apfel\"");
        resolve(
            &cli(&["windy", "-p", "hello"]),
            vec![apfel],
            EnvConfig::default(),
        )
        .unwrap();
    }
}
