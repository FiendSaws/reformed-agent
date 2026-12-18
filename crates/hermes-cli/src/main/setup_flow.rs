fn discover_setup_env_sources() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(explicit) = std::env::var("HERMES_SETUP_IMPORT_ENV_PATH") {
        if !explicit.trim().is_empty() {
            candidates.push(PathBuf::from(explicit));
        }
    }
    if let Ok(py_home) = std::env::var("HERMES_PYTHON_HOME") {
        if !py_home.trim().is_empty() {
            candidates.push(PathBuf::from(py_home).join(".env"));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join("Documents/Projects/hermes-agent/.env"));
        candidates.push(home.join("Projects/hermes-agent/.env"));
        candidates.push(home.join("Documents/Projects/hermes-agent-python/.env"));
    }
    if let Ok(Some(claw_dir)) = hermes_cli::claw_migrate::find_openclaw_dir(None) {
        candidates.push(claw_dir.join(".env"));
    }
    if let Some(parent) = std::env::current_dir()
        .ok()
        .and_then(|cwd| cwd.parent().map(Path::to_path_buf))
    {
        candidates.push(parent.join("hermes-agent/.env"));
    }

    let mut seen = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter(|p| p.is_file())
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

fn parse_env_assignment(line: &str) -> Option<(String, String)> {
    let (key, value) = hermes_config::dotenv_assignment(line)?;
    Some((key.to_string(), value.trim().to_string()))
}

fn normalize_env_value(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_string()
}

fn read_env_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_env_key(path: &Path, key: &str) -> Option<String> {
    let raw = read_env_text(path).ok()?;
    for line in raw.lines() {
        if let Some((k, v)) = parse_env_assignment(line) {
            if k == key {
                let value = normalize_env_value(&v);
                if !value.is_empty() {
                    return Some(value);
                }
                return None;
            }
        }
    }
    None
}

const SETUP_OPENAI_ENV_KEYS: &[&str] = &["HERMES_OPENAI_API_KEY", "OPENAI_API_KEY"];
const SETUP_OPENAI_CODEX_ENV_KEYS: &[&str] = &["HERMES_OPENAI_CODEX_API_KEY"];
const SETUP_ANTHROPIC_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
];
const SETUP_OPENROUTER_ENV_KEYS: &[&str] = &["OPENROUTER_API_KEY"];
const SETUP_GOOGLE_GEMINI_CLI_ENV_KEYS: &[&str] = &["HERMES_GEMINI_OAUTH_API_KEY"];
const SETUP_GEMINI_ENV_KEYS: &[&str] = &["GOOGLE_API_KEY", "GEMINI_API_KEY"];
const SETUP_NOUS_ENV_KEYS: &[&str] = &["NOUS_API_KEY"];
const SETUP_QWEN_ENV_KEYS: &[&str] = &["DASHSCOPE_API_KEY"];
const SETUP_QWEN_OAUTH_ENV_KEYS: &[&str] = &["HERMES_QWEN_OAUTH_API_KEY", "DASHSCOPE_API_KEY"];
const SETUP_ALIBABA_CODING_PLAN_ENV_KEYS: &[&str] = &["ALIBABA_CODING_PLAN_API_KEY"];
const SETUP_KIMI_CODING_ENV_KEYS: &[&str] =
    &["KIMI_CODING_API_KEY", "KIMI_API_KEY", "MOONSHOT_API_KEY"];
const SETUP_KIMI_CODING_CN_ENV_KEYS: &[&str] = &["KIMI_CN_API_KEY"];
const SETUP_MINIMAX_ENV_KEYS: &[&str] = &["MINIMAX_API_KEY"];
const SETUP_MINIMAX_CN_ENV_KEYS: &[&str] = &["MINIMAX_CN_API_KEY"];
const SETUP_NOVITA_ENV_KEYS: &[&str] = &["NOVITA_API_KEY"];
const SETUP_STEPFUN_ENV_KEYS: &[&str] = &["HERMES_STEPFUN_API_KEY", "STEPFUN_API_KEY"];
const SETUP_COPILOT_ENV_KEYS: &[&str] = &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];
const SETUP_AI_GATEWAY_ENV_KEYS: &[&str] = &["AI_GATEWAY_API_KEY"];
const SETUP_ARCEE_ENV_KEYS: &[&str] = &["ARCEEAI_API_KEY", "ARCEE_API_KEY"];
const SETUP_DEEPINFRA_ENV_KEYS: &[&str] = &["DEEPINFRA_API_KEY"];
const SETUP_FIREWORKS_ENV_KEYS: &[&str] = &["FIREWORKS_API_KEY"];
const SETUP_UPSTAGE_ENV_KEYS: &[&str] = &["UPSTAGE_API_KEY"];
const SETUP_DEEPSEEK_ENV_KEYS: &[&str] = &["DEEPSEEK_API_KEY"];
const SETUP_HUGGINGFACE_ENV_KEYS: &[&str] = &["HF_TOKEN"];
const SETUP_GMI_ENV_KEYS: &[&str] = &["GMI_API_KEY"];
const SETUP_KILOCODE_ENV_KEYS: &[&str] = &["KILOCODE_API_KEY"];
const SETUP_NVIDIA_ENV_KEYS: &[&str] = &["NVIDIA_API_KEY"];
const SETUP_OLLAMA_CLOUD_ENV_KEYS: &[&str] = &["OLLAMA_API_KEY"];
const SETUP_OLLAMA_LOCAL_ENV_KEYS: &[&str] = &["OLLAMA_LOCAL_API_KEY", "OLLAMA_API_KEY"];
const SETUP_LLAMA_CPP_ENV_KEYS: &[&str] = &["LLAMA_CPP_API_KEY"];
const SETUP_VLLM_ENV_KEYS: &[&str] = &["VLLM_API_KEY"];
const SETUP_MLX_ENV_KEYS: &[&str] = &["MLX_API_KEY"];
const SETUP_APPLE_ANE_ENV_KEYS: &[&str] = &["APPLE_ANE_API_KEY"];
const SETUP_SGLANG_ENV_KEYS: &[&str] = &["SGLANG_API_KEY"];
const SETUP_TGI_ENV_KEYS: &[&str] = &["TGI_API_KEY"];
const SETUP_LMSTUDIO_ENV_KEYS: &[&str] = &["LMSTUDIO_API_KEY"];
const SETUP_LMDEPLOY_ENV_KEYS: &[&str] = &["LMDEPLOY_API_KEY"];
const SETUP_LOCALAI_ENV_KEYS: &[&str] = &["LOCALAI_API_KEY"];
const SETUP_KOBOLDCPP_ENV_KEYS: &[&str] = &["KOBOLDCPP_API_KEY"];
const SETUP_TEXT_GENERATION_WEBUI_ENV_KEYS: &[&str] = &["TEXT_GENERATION_WEBUI_API_KEY"];
const SETUP_TABBYAPI_ENV_KEYS: &[&str] = &["TABBYAPI_API_KEY"];
const SETUP_OPENCODE_GO_ENV_KEYS: &[&str] = &["OPENCODE_GO_API_KEY"];
const SETUP_OPENCODE_ZEN_ENV_KEYS: &[&str] = &["OPENCODE_ZEN_API_KEY"];
const SETUP_XAI_ENV_KEYS: &[&str] = &["XAI_API_KEY"];
const SETUP_XIAOMI_ENV_KEYS: &[&str] = &["XIAOMI_API_KEY"];
const SETUP_TENCENT_TOKENHUB_ENV_KEYS: &[&str] = &["TOKENHUB_API_KEY"];
const SETUP_ZAI_ENV_KEYS: &[&str] = &["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"];
const SETUP_BEDROCK_ENV_KEYS: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
];
const SETUP_VERTEX_ENV_KEYS: &[&str] =
    &["VERTEX_CREDENTIALS_PATH", "GOOGLE_APPLICATION_CREDENTIALS"];
const HERMES_ENABLE_NOUS_MANAGED_TOOLS_ENV_KEY: &str = "HERMES_ENABLE_NOUS_MANAGED_TOOLS";

#[derive(Clone, Copy)]
struct SetupModelOption {
    provider: &'static str,
    model: &'static str,
    label: &'static str,
}

/// Setup for a provider ported from an upstream catalogue plugin: its option
/// (the label doubles as its display name), key variables and base URL. An
/// empty `model` means upstream names no default, so setup asks for one.
#[derive(Clone, Copy)]
struct CataloguePluginSetup {
    option: SetupModelOption,
    env_keys: &'static [&'static str],
    base_url: &'static str,
}

const CATALOGUE_PLUGIN_SETUP: [CataloguePluginSetup; 4] = [
    CataloguePluginSetup {
        option: SetupModelOption {
            provider: "coreweave",
            model: "",
            label: "CoreWeave Inference",
        },
        env_keys: &["COREWEAVE_API_KEY"],
        base_url: provider_profiles::COREWEAVE_BASE_URL,
    },
    CataloguePluginSetup {
        option: SetupModelOption {
            provider: "together",
            model: "together:deepseek-ai/DeepSeek-V4.1-Flash",
            label: "Together AI",
        },
        env_keys: &["TOGETHER_API_KEY"],
        base_url: provider_profiles::TOGETHER_BASE_URL,
    },
    CataloguePluginSetup {
        option: SetupModelOption {
            provider: "reka",
            model: "reka:qwen3.8-27b",
            label: "Reka",
        },
        env_keys: &["REKA_API_KEY"],
        base_url: provider_profiles::REKA_BASE_URL,
    },
    CataloguePluginSetup {
        option: SetupModelOption {
            provider: "bf16",
            model: "bf16:deepseek/deepseek-v4.1-flash-uncensored",
            label: "bf16.ai",
        },
        env_keys: &["BF16_API_KEY"],
        base_url: provider_profiles::BF16_BASE_URL,
    },
];

fn catalogue_plugin_setup(provider: &str) -> Option<CataloguePluginSetup> {
    CATALOGUE_PLUGIN_SETUP
        .into_iter()
        .find(|setup| setup.option.provider == provider)
}

/// Reads model IDs until one is not blank, for a provider with no default
/// model; the end of input is an error rather than an empty model.
fn require_model_id(input: &mut impl std::io::BufRead, label: &str) -> Result<String, AgentError> {
    loop {
        print!("Model ID for {label} (required): ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        let read = input
            .read_line(&mut line)
            .map_err(|err| AgentError::Config(format!("Could not read a model ID: {err}")))?;
        if read == 0 {
            return Err(AgentError::Config(format!("{label} needs a model ID.")));
        }
        let id = line.trim();
        if !id.is_empty() {
            return Ok(id.to_string());
        }
    }
}

enum SetupOAuth {
    Nous,
    OpenAiCodex,
    OpenAi,
    Anthropic,
    Qwen,
    GeminiCli,
}

impl SetupModelOption {
    fn oauth_flow(&self) -> Option<SetupOAuth> {
        match self.provider {
            "nous" => Some(SetupOAuth::Nous),
            "openai-codex" => Some(SetupOAuth::OpenAiCodex),
            "openai" => Some(SetupOAuth::OpenAi),
            "anthropic" => Some(SetupOAuth::Anthropic),
            "qwen-oauth" => Some(SetupOAuth::Qwen),
            "google-gemini-cli" => Some(SetupOAuth::GeminiCli),
            _ => None,
        }
    }

    fn prompt_oauth_flow(&self, reader: &mut dyn std::io::BufRead) -> Option<SetupOAuth> {
        use std::io::Write;

        let flow = self.oauth_flow()?;
        print!(
            "\nAuthenticate with {} OAuth flow now? [Y/n]: ",
            setup_provider_display(self.provider)
        );
        std::io::stdout().flush().ok();
        let mut answer = String::new();
        reader.read_line(&mut answer).ok();
        let declined = matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no");
        (!declined).then_some(flow)
    }
}

const SETUP_MODEL_OPTIONS: &[SetupModelOption] = &[
    SetupModelOption {
        provider: "openai",
        model: "openai:gpt-5.5",
        label: "OpenAI GPT-5.5 (ChatGPT Pro OAuth)",
    },
    SetupModelOption {
        provider: "openai",
        model: "openai:gpt-5.5-pro",
        label: "OpenAI GPT-5.5 Pro (ChatGPT Pro OAuth)",
    },
    SetupModelOption {
        provider: "openai",
        model: "openai:gpt-4o",
        label: "OpenAI gpt-4o",
    },
    SetupModelOption {
        provider: "openai",
        model: "openai:gpt-4o-mini",
        label: "OpenAI gpt-4o-mini (fast & cheap)",
    },
    SetupModelOption {
        provider: "nous",
        model: "nous:openai/gpt-5.5-pro",
        label: "Nous (OAuth)",
    },
    SetupModelOption {
        provider: "nous-api",
        model: "nous-api:openai/gpt-5.5-pro",
        label: "Nous Portal API key",
    },
    SetupModelOption {
        provider: "anthropic",
        model: "anthropic:claude-3-5-sonnet",
        label: "Anthropic Claude (OAuth/API key)",
    },
    SetupModelOption {
        provider: "bedrock",
        model: "bedrock:anthropic.claude-sonnet-4-6",
        label: "AWS Bedrock",
    },
    SetupModelOption {
        provider: "openrouter",
        model: "openrouter:auto",
        label: "OpenRouter auto (multi-provider)",
    },
    SetupModelOption {
        provider: "openai-codex",
        model: "openai-codex:gpt-5.3-codex",
        label: "OpenAI Codex (OAuth)",
    },
    SetupModelOption {
        provider: "google-gemini-cli",
        model: "google-gemini-cli:gemini-3.1-pro-preview",
        label: "Google Gemini CLI (OAuth)",
    },
    SetupModelOption {
        provider: "gemini",
        model: "gemini:gemini-3.1-pro-preview",
        label: "Google AI Studio Gemini (API key)",
    },
    SetupModelOption {
        provider: "vertex",
        model: "vertex:google/gemini-3-flash-preview",
        label: "Google Vertex AI (OAuth2 service account or ADC)",
    },
    SetupModelOption {
        provider: "qwen-oauth",
        model: "qwen-oauth:qwen-plus-latest",
        label: "Qwen OAuth (CLI token)",
    },
    SetupModelOption {
        provider: "qwen",
        model: "qwen:qwen-plus-latest",
        label: "Alibaba DashScope Qwen",
    },
    SetupModelOption {
        provider: "alibaba",
        model: "alibaba:qwen-plus-latest",
        label: "Alibaba Cloud DashScope",
    },
    SetupModelOption {
        provider: "alibaba-coding-plan",
        model: "alibaba-coding-plan:qwen-plus-latest",
        label: "Alibaba Coding Plan",
    },
    SetupModelOption {
        provider: "deepseek",
        model: "deepseek:deepseek-chat",
        label: "DeepSeek",
    },
    SetupModelOption {
        provider: "kimi-coding",
        model: "kimi-coding:kimi-k2.6",
        label: "Kimi Code API",
    },
    SetupModelOption {
        provider: "kimi-coding-cn",
        model: "kimi-coding-cn:kimi-k2.6",
        label: "Kimi Coding China",
    },
    SetupModelOption {
        provider: "novita",
        model: "novita:deepseek/deepseek-v3-0324",
        label: "NovitaAI",
    },
    SetupModelOption {
        provider: "stepfun",
        model: "stepfun:step-3.5-flash",
        label: "StepFun Step Plan",
    },
    SetupModelOption {
        provider: "minimax",
        model: "minimax:MiniMax-M3",
        label: "MiniMax",
    },
    SetupModelOption {
        provider: "minimax-cn",
        model: "minimax-cn:MiniMax-M3",
        label: "MiniMax China",
    },
    SetupModelOption {
        provider: "zai",
        model: "zai:glm-5.2",
        label: "Z.AI / GLM",
    },
    SetupModelOption {
        provider: "xai",
        model: "xai:grok-build-0.1",
        label: "xAI",
    },
    SetupModelOption {
        provider: "nvidia",
        model: "nvidia:nvidia/nemotron-3-super-120b-a12b",
        label: "NVIDIA NIM",
    },
    SetupModelOption {
        provider: "huggingface",
        model: "huggingface:Qwen/Qwen3.5-397B-A17B",
        label: "Hugging Face Router",
    },
    SetupModelOption {
        provider: "opencode-go",
        model: "opencode-go:kimi-k2.6",
        label: "OpenCode Go",
    },
    SetupModelOption {
        provider: "opencode-zen",
        model: "opencode-zen:gpt-5.4",
        label: "OpenCode Zen",
    },
    SetupModelOption {
        provider: "kilocode",
        model: "kilocode:openai/gpt-5.4",
        label: "KiloCode",
    },
    SetupModelOption {
        provider: "gmi",
        model: "gmi:gpt-oss-120b",
        label: "GMI Cloud",
    },
    SetupModelOption {
        provider: "ai-gateway",
        model: "ai-gateway:openai/gpt-5.4",
        label: "Vercel AI Gateway",
    },
    SetupModelOption {
        provider: "arcee",
        model: "arcee:trinity-large-preview",
        label: "Arcee AI",
    },
    SetupModelOption {
        provider: "deepinfra",
        model: "deepinfra:deepseek-ai/DeepSeek-V4-Flash",
        label: "DeepInfra",
    },
    SetupModelOption {
        provider: "fireworks",
        model: "fireworks:accounts/fireworks/models/kimi-k2p6",
        label: "Fireworks AI",
    },
    SetupModelOption {
        provider: "upstage",
        model: "upstage:solar-pro3",
        label: "Upstage Solar",
    },
    CATALOGUE_PLUGIN_SETUP[0].option,
    CATALOGUE_PLUGIN_SETUP[1].option,
    CATALOGUE_PLUGIN_SETUP[2].option,
    CATALOGUE_PLUGIN_SETUP[3].option,
    SetupModelOption {
        provider: "xiaomi",
        model: "xiaomi:mimo-v2.5-pro",
        label: "Xiaomi MiMo",
    },
    SetupModelOption {
        provider: "tencent-tokenhub",
        model: "tencent-tokenhub:hy3-preview",
        label: "Tencent TokenHub",
    },
    SetupModelOption {
        provider: "ollama-cloud",
        model: "ollama-cloud:llama3.1:8b",
        label: "Ollama Cloud",
    },
    SetupModelOption {
        provider: "ollama-local",
        model: "ollama-local:qwen3:14b",
        label: "Ollama Local (OpenAI-compatible)",
    },
    SetupModelOption {
        provider: "llama-cpp",
        model: "llama-cpp:local-gguf",
        label: "llama.cpp server (local)",
    },
    SetupModelOption {
        provider: "vllm",
        model: "vllm:NousResearch/Meta-Llama-3-8B-Instruct",
        label: "vLLM server (local/self-host)",
    },
    SetupModelOption {
        provider: "mlx",
        model: "mlx:mlx-community/Qwen3-8B-4bit",
        label: "MLX server (Apple Silicon)",
    },
    SetupModelOption {
        provider: "apple-ane",
        model: "apple-ane:ane-default",
        label: "Apple ANE private endpoint",
    },
    SetupModelOption {
        provider: "sglang",
        model: "sglang:default",
        label: "SGLang OpenAI-compatible",
    },
    SetupModelOption {
        provider: "tgi",
        model: "tgi:default",
        label: "Text Generation Inference",
    },
    SetupModelOption {
        provider: "lmstudio",
        model: "lmstudio:local-model",
        label: "LM Studio local server",
    },
    SetupModelOption {
        provider: "lmdeploy",
        model: "lmdeploy:internlm/internlm2_5-7b-chat",
        label: "LMDeploy OpenAI-compatible server",
    },
    SetupModelOption {
        provider: "localai",
        model: "localai:local-model",
        label: "LocalAI OpenAI-compatible server",
    },
    SetupModelOption {
        provider: "koboldcpp",
        model: "koboldcpp:local-model",
        label: "KoboldCpp OpenAI-compatible server",
    },
    SetupModelOption {
        provider: "text-generation-webui",
        model: "text-generation-webui:local-model",
        label: "text-generation-webui / oobabooga",
    },
    SetupModelOption {
        provider: "tabbyapi",
        model: "tabbyapi:local-model",
        label: "TabbyAPI / ExLlamaV2",
    },
    SetupModelOption {
        provider: "copilot",
        model: "copilot:gpt-5.4",
        label: "GitHub Copilot",
    },
];

fn default_setup_model_choice() -> usize {
    SETUP_MODEL_OPTIONS
        .iter()
        .position(|option| option.provider == "nous")
        .map(|idx| idx + 1)
        .unwrap_or(1)
}

fn acp_action_from_flags(
    action: Option<String>,
    check: bool,
    setup: bool,
    setup_browser: bool,
    version: bool,
) -> Option<String> {
    if version {
        Some("version".to_string())
    } else if check {
        Some("check".to_string())
    } else if setup {
        Some("setup".to_string())
    } else if setup_browser {
        Some("setup-browser".to_string())
    } else {
        // `hermes acp` alone serves, as upstream's does and as ACP clients run it.
        action.or_else(|| Some("start".to_string()))
    }
}

fn acp_setup_browser_answer_is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn setup_provider_defaults() -> Vec<SetupModelOption> {
    let mut seen = std::collections::BTreeSet::new();
    let mut providers = Vec::new();
    for option in SETUP_MODEL_OPTIONS {
        if seen.insert(option.provider) {
            providers.push(*option);
        }
    }
    providers
}

fn qualify_setup_catalog_model(selected_provider: &str, candidate: &str) -> String {
    let trimmed = candidate.trim();
    if let Some((left, _)) = trimmed.split_once(':') {
        let left = left.trim();
        if !left.is_empty()
            && (left.eq_ignore_ascii_case(selected_provider)
                || hermes_core::providers::canonical_provider_id(left).eq_ignore_ascii_case(
                    &hermes_core::providers::canonical_provider_id(selected_provider),
                ))
        {
            return trimmed.to_string();
        }
    }
    format!("{selected_provider}:{trimmed}")
}

fn qualify_setup_custom_model(selected_provider: &str, candidate: &str) -> String {
    let trimmed = candidate.trim();
    if hermes_core::providers::split_qualified_provider_model(
        trimmed,
        &[] as &[&str],
        Some(selected_provider),
    )
    .is_some()
    {
        trimmed.to_string()
    } else {
        format!("{selected_provider}:{trimmed}")
    }
}

fn setup_default_model_pick_index(
    selected_provider: &str,
    current_provider_model: &str,
    displayed_suggested_models: &[String],
) -> usize {
    if displayed_suggested_models.is_empty() {
        return 0;
    }
    let normalized_target = current_provider_model.trim().to_ascii_lowercase();
    let target_model_id = hermes_core::providers::split_qualified_provider_model(
        current_provider_model,
        &[] as &[&str],
        Some(selected_provider),
    )
    .map(|(_, model)| model.to_ascii_lowercase())
    .unwrap_or_else(|| normalized_target.clone());

    if let Some(idx) = displayed_suggested_models.iter().position(|candidate| {
        let candidate_norm = candidate.trim().to_ascii_lowercase();
        if candidate_norm == normalized_target {
            return true;
        }
        if let Some((provider, model)) = candidate_norm.split_once(':') {
            if provider == selected_provider && model == target_model_id {
                return true;
            }
        }
        candidate_norm == target_model_id
    }) {
        return idx;
    }

    if matches!(selected_provider, "nous" | "nous-api") {
        if let Some(idx) = displayed_suggested_models.iter().position(|candidate| {
            candidate
                .trim()
                .eq_ignore_ascii_case("moonshotai/kimi-k2.6")
        }) {
            return idx;
        }
    }

    0
}

fn setup_provider_display(provider: &str) -> &'static str {
    match provider {
        "openai" => "OpenAI",
        "openai-codex" => "OpenAI Codex",
        "anthropic" => "Anthropic",
        "google-gemini-cli" => "Google Gemini CLI",
        "gemini" => "Google AI Studio",
        "openrouter" => "OpenRouter",
        "nous-api" => "Nous Portal API",
        "qwen" => "Alibaba DashScope",
        "alibaba" => "Alibaba Cloud DashScope",
        "qwen-oauth" => "Qwen OAuth",
        "alibaba-coding-plan" => "Alibaba Coding Plan",
        "deepseek" => "DeepSeek",
        "kimi-coding" => "Kimi Coding",
        "kimi-coding-cn" => "Kimi Coding CN",
        "minimax" => "MiniMax",
        "minimax-cn" => "MiniMax CN",
        "novita" => "NovitaAI",
        "stepfun" => "StepFun",
        "nous" => "Nous",
        "ai-gateway" => "Vercel AI Gateway",
        "arcee" => "Arcee",
        "deepinfra" => "DeepInfra",
        "fireworks" => "Fireworks AI",
        "upstage" => "Upstage Solar",
        "bedrock" => "AWS Bedrock",
        "vertex" => "Google Vertex AI",
        "copilot" => "GitHub Copilot",
        "huggingface" => "Hugging Face",
        "kilocode" => "KiloCode",
        "gmi" => "GMI Cloud",
        "nvidia" => "NVIDIA NIM",
        "ollama-cloud" => "Ollama Cloud",
        "ollama-local" => "Ollama Local",
        "llama-cpp" => "llama.cpp Server",
        "vllm" => "vLLM Server",
        "mlx" => "MLX Server",
        "apple-ane" => "Apple ANE Endpoint",
        "sglang" => "SGLang Server",
        "tgi" => "Text Gen Inference",
        "lmstudio" => "LM Studio",
        "lmdeploy" => "LMDeploy",
        "localai" => "LocalAI",
        "koboldcpp" => "KoboldCpp",
        "text-generation-webui" => "text-generation-webui",
        "tabbyapi" => "TabbyAPI",
        "opencode-go" => "OpenCode Go",
        "opencode-zen" => "OpenCode Zen",
        "xai" => "xAI",
        "xiaomi" => "Xiaomi MiMo",
        "tencent-tokenhub" => "Tencent TokenHub",
        "zai" => "Z.AI / GLM",
        _ => catalogue_plugin_setup(provider).map_or("Provider", |setup| setup.option.label),
    }
}

fn setup_provider_env_keys(provider: &str) -> &'static [&'static str] {
    match provider {
        "openai" => SETUP_OPENAI_ENV_KEYS,
        "anthropic" => SETUP_ANTHROPIC_ENV_KEYS,
        "openai-codex" => SETUP_OPENAI_CODEX_ENV_KEYS,
        "google-gemini-cli" => SETUP_GOOGLE_GEMINI_CLI_ENV_KEYS,
        "gemini" => SETUP_GEMINI_ENV_KEYS,
        "openrouter" => SETUP_OPENROUTER_ENV_KEYS,
        "qwen" | "alibaba" => SETUP_QWEN_ENV_KEYS,
        "qwen-oauth" => SETUP_QWEN_OAUTH_ENV_KEYS,
        "alibaba-coding-plan" => SETUP_ALIBABA_CODING_PLAN_ENV_KEYS,
        "deepseek" => SETUP_DEEPSEEK_ENV_KEYS,
        "kimi-coding" => SETUP_KIMI_CODING_ENV_KEYS,
        "kimi-coding-cn" => SETUP_KIMI_CODING_CN_ENV_KEYS,
        "minimax" => SETUP_MINIMAX_ENV_KEYS,
        "minimax-cn" => SETUP_MINIMAX_CN_ENV_KEYS,
        "novita" => SETUP_NOVITA_ENV_KEYS,
        "stepfun" => SETUP_STEPFUN_ENV_KEYS,
        "nous" | "nous-api" => SETUP_NOUS_ENV_KEYS,
        "ai-gateway" => SETUP_AI_GATEWAY_ENV_KEYS,
        "arcee" => SETUP_ARCEE_ENV_KEYS,
        "deepinfra" => SETUP_DEEPINFRA_ENV_KEYS,
        "fireworks" => SETUP_FIREWORKS_ENV_KEYS,
        "upstage" => SETUP_UPSTAGE_ENV_KEYS,
        "bedrock" => SETUP_BEDROCK_ENV_KEYS,
        "vertex" => SETUP_VERTEX_ENV_KEYS,
        "copilot" => SETUP_COPILOT_ENV_KEYS,
        "huggingface" => SETUP_HUGGINGFACE_ENV_KEYS,
        "kilocode" => SETUP_KILOCODE_ENV_KEYS,
        "gmi" => SETUP_GMI_ENV_KEYS,
        "nvidia" => SETUP_NVIDIA_ENV_KEYS,
        "ollama-cloud" => SETUP_OLLAMA_CLOUD_ENV_KEYS,
        "ollama-local" => SETUP_OLLAMA_LOCAL_ENV_KEYS,
        "llama-cpp" => SETUP_LLAMA_CPP_ENV_KEYS,
        "vllm" => SETUP_VLLM_ENV_KEYS,
        "mlx" => SETUP_MLX_ENV_KEYS,
        "apple-ane" => SETUP_APPLE_ANE_ENV_KEYS,
        "sglang" => SETUP_SGLANG_ENV_KEYS,
        "tgi" => SETUP_TGI_ENV_KEYS,
        "lmstudio" => SETUP_LMSTUDIO_ENV_KEYS,
        "lmdeploy" => SETUP_LMDEPLOY_ENV_KEYS,
        "localai" => SETUP_LOCALAI_ENV_KEYS,
        "koboldcpp" => SETUP_KOBOLDCPP_ENV_KEYS,
        "text-generation-webui" => SETUP_TEXT_GENERATION_WEBUI_ENV_KEYS,
        "tabbyapi" => SETUP_TABBYAPI_ENV_KEYS,
        "opencode-go" => SETUP_OPENCODE_GO_ENV_KEYS,
        "opencode-zen" => SETUP_OPENCODE_ZEN_ENV_KEYS,
        "xai" => SETUP_XAI_ENV_KEYS,
        "xiaomi" => SETUP_XIAOMI_ENV_KEYS,
        "tencent-tokenhub" => SETUP_TENCENT_TOKENHUB_ENV_KEYS,
        "zai" => SETUP_ZAI_ENV_KEYS,
        _ => catalogue_plugin_setup(provider).map_or(&[][..], |setup| setup.env_keys),
    }
}

fn setup_provider_default_base_url(provider: &str) -> Option<&'static str> {
    match provider {
        "openai-codex" => Some("https://chatgpt.com/backend-api/codex"),
        "nous-api" => Some(DEFAULT_NOUS_INFERENCE_URL),
        "google-gemini-cli" => Some("cloudcode-pa://google"),
        "gemini" => Some(provider_profiles::GEMINI_OPENAI_BASE_URL),
        "qwen" | "alibaba" => Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
        "alibaba-coding-plan" => Some("https://coding-intl.dashscope.aliyuncs.com/v1"),
        "deepseek" => Some("https://api.deepseek.com/v1"),
        "kimi-coding" => Some(provider_profiles::KIMI_CODE_BASE_URL),
        "kimi-coding-cn" => Some(provider_profiles::KIMI_CN_BASE_URL),
        "minimax-cn" => Some("https://api.minimaxi.com/anthropic"),
        "novita" => Some("https://api.novita.ai/openai/v1"),
        "stepfun" => Some("https://api.stepfun.ai/step_plan/v1"),
        "ai-gateway" => Some("https://ai-gateway.vercel.sh/v1"),
        "arcee" => Some("https://api.arcee.ai/api/v1"),
        "deepinfra" => Some("https://api.deepinfra.com/v1/openai"),
        "fireworks" => Some("https://api.fireworks.ai/inference/v1"),
        "upstage" => Some("https://api.upstage.ai/v1"),
        "copilot" => Some("https://api.githubcopilot.com"),
        "huggingface" => Some("https://router.huggingface.co/v1"),
        "kilocode" => Some("https://api.kilo.ai/api/gateway"),
        "gmi" => Some("https://api.gmi-serving.com/v1"),
        "nvidia" => Some("https://integrate.api.nvidia.com/v1"),
        "ollama-cloud" => Some("https://ollama.com/v1"),
        "ollama-local" => Some("http://127.0.0.1:11434/v1"),
        "llama-cpp" => Some("http://127.0.0.1:8080/v1"),
        "vllm" => Some("http://127.0.0.1:8000/v1"),
        "mlx" => Some("http://127.0.0.1:8080/v1"),
        "apple-ane" => Some("http://127.0.0.1:8081/v1"),
        "sglang" => Some("http://127.0.0.1:30000/v1"),
        "tgi" => Some("http://127.0.0.1:8082/v1"),
        "lmstudio" => Some("http://127.0.0.1:1234/v1"),
        "lmdeploy" => Some("http://127.0.0.1:23333/v1"),
        "localai" => Some("http://127.0.0.1:8080/v1"),
        "koboldcpp" => Some("http://127.0.0.1:5001/v1"),
        "text-generation-webui" => Some("http://127.0.0.1:5000/v1"),
        "tabbyapi" => Some("http://127.0.0.1:5000/v1"),
        "opencode-go" => Some("https://opencode.ai/zen/go/v1"),
        "opencode-zen" => Some("https://opencode.ai/zen/v1"),
        "xai" => Some("https://api.x.ai/v1"),
        "xiaomi" => Some("https://api.xiaomimimo.com/v1"),
        "tencent-tokenhub" => Some("https://tokenhub.tencentmaas.com/v1"),
        "zai" => Some("https://api.z.ai/api/paas/v4"),
        _ => catalogue_plugin_setup(provider).map(|setup| setup.base_url),
    }
}

/// Upstream `_model_flow_vertex` steps 1 to 3: report the credential source,
/// then ask for the GCP project and region (non-secret, saved under `vertex:`).
fn prompt_vertex_setup(
    stdin: &std::io::Stdin,
    env_path: &Path,
    current: hermes_config::VertexConfig,
) -> hermes_config::VertexConfig {
    use std::io::Write;

    let credentials_path = SETUP_VERTEX_ENV_KEYS.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .or_else(|| read_env_key(env_path, key))
    });
    match credentials_path {
        Some(path) => println!("\n  Vertex credentials: service account JSON ({path}) ✓"),
        None => {
            println!("\n  Vertex credentials: Application Default Credentials (ADC)");
            println!("    Vertex uses OAuth2, not a static API key. Either:");
            println!("      • run 'gcloud auth application-default login', or");
            println!(
                "      • set VERTEX_CREDENTIALS_PATH in ~/.hermes/.env to a service account JSON"
            );
        }
    }

    let read_answer = |prompt: String| {
        print!("{prompt}");
        std::io::stdout().flush().ok();
        let mut answer = String::new();
        stdin.read_line(&mut answer).ok();
        answer.trim().to_string()
    };
    let project_default = current
        .project_id
        .clone()
        .unwrap_or_else(|| "from credentials".to_string());
    let project = read_answer(format!("  GCP project ID [{project_default}]: "));
    let region_default = current
        .region
        .clone()
        .unwrap_or_else(|| hermes_agent::vertex::VERTEX_DEFAULT_REGION.to_string());
    let region = read_answer(format!("  Vertex region [{region_default}]: "));
    hermes_config::VertexConfig {
        project_id: Some(project)
            .filter(|p| !p.is_empty())
            .or(current.project_id),
        region: Some(if region.is_empty() {
            region_default
        } else {
            region
        }),
    }
}

fn setup_provider_requires_api_key(provider: &str) -> bool {
    !matches!(
        provider,
        "bedrock"
            | "vertex"
            | "ollama-local"
            | "llama-cpp"
            | "vllm"
            | "mlx"
            | "apple-ane"
            | "sglang"
            | "tgi"
            | "lmstudio"
            | "lmdeploy"
            | "localai"
            | "koboldcpp"
            | "text-generation-webui"
            | "tabbyapi"
    )
}

fn merge_missing_env_keys(src: &Path, dst: &Path, label: &str) -> Result<usize, AgentError> {
    let src_content =
        read_env_text(src).map_err(|e| AgentError::Io(format!("read {}: {}", src.display(), e)))?;
    let existing = read_env_text(dst).unwrap_or_default();

    let existing_keys: std::collections::HashSet<String> = existing
        .lines()
        .filter_map(parse_env_assignment)
        .map(|(k, _)| k)
        .collect();

    let mut to_import = Vec::new();
    for line in src_content.lines() {
        if let Some((k, v)) = parse_env_assignment(line) {
            if existing_keys.contains(&k) {
                continue;
            }
            if normalize_env_value(&v).is_empty() {
                continue;
            }
            to_import.push(line.trim().to_string());
        }
    }

    if to_import.is_empty() {
        return Ok(0);
    }

    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!("# Imported by `reformed setup` from {label}\n"));
    for line in &to_import {
        out.push_str(line);
        out.push('\n');
    }
    std::fs::write(dst, out)
        .map_err(|e| AgentError::Io(format!("write {}: {}", dst.display(), e)))?;
    Ok(to_import.len())
}

fn upsert_env_key(path: &Path, key: &str, value: &str) -> Result<(), AgentError> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let mut updated_lines = Vec::new();
    let mut replaced = false;
    for line in existing.lines() {
        if let Some((k, _)) = parse_env_assignment(line) {
            if k == key {
                updated_lines.push(format!("{key}={value}"));
                replaced = true;
                continue;
            }
        }
        updated_lines.push(line.to_string());
    }
    if !replaced {
        updated_lines.push(format!("{key}={value}"));
    }
    let mut updated = updated_lines.join("\n");
    if !updated.ends_with('\n') {
        updated.push('\n');
    }
    std::fs::write(path, updated)
        .map_err(|e| AgentError::Io(format!("write {}: {}", path.display(), e)))
}

fn maybe_import_legacy_env(
    reader: &mut dyn std::io::BufRead,
    env_path: &Path,
) -> Result<(), AgentError> {
    use std::io::Write;

    let sources: Vec<PathBuf> = discover_setup_env_sources()
        .into_iter()
        .filter(|p| p != env_path)
        .collect();
    if sources.is_empty() {
        return Ok(());
    }

    println!("\nDetected legacy environment file(s):");
    for (idx, src) in sources.iter().enumerate() {
        println!("  {}) {}", idx + 1, src.display());
    }

    print!(
        "Import missing keys into {} from the first source? [Y/n]: ",
        env_path.display()
    );
    std::io::stdout().flush().ok();
    let mut answer = String::new();
    reader.read_line(&mut answer).ok();
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no") {
        println!("Skipped legacy .env import.");
        return Ok(());
    }

    let source = &sources[0];
    let imported = merge_missing_env_keys(
        source,
        env_path,
        source
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("legacy source"),
    )?;
    if imported == 0 {
        println!("No new keys to import from {}.", source.display());
    } else {
        println!(
            "Imported {} key(s) from {} into {}.",
            imported,
            source.display(),
            env_path.display()
        );
    }
    Ok(())
}

/// Handle `hermes setup`.
async fn run_setup(cli: Cli) -> Result<(), AgentError> {
    use std::io::{self, Write};

    println!("Reformed Agent — Setup Wizard");
    println!("===========================\n");

    let config_dir = hermes_state_root(&cli);
    println!("Config directory: {}", config_dir.display());

    // 1. Create directory structure
    let subdirs = ["profiles", "sessions", "logs", "skills"];
    for dir in [config_dir.clone()]
        .into_iter()
        .chain(subdirs.iter().map(|d| config_dir.join(d)))
    {
        if dir.exists() {
            println!("  ✓ {} exists", dir.display());
        } else {
            tokio::fs::create_dir_all(&dir).await.map_err(|e| {
                AgentError::Io(format!("Failed to create {}: {}", dir.display(), e))
            })?;
            println!("  ✓ Created {}", dir.display());
        }
    }

    let config_path = config_dir.join("config.yaml");
    let env_path = config_dir.join(".env");
    let stdin = io::stdin();

    // 2. Optional import from legacy Python/OpenClaw .env files
    {
        let mut reader = stdin.lock();
        maybe_import_legacy_env(&mut reader, &env_path)?;
    }

    // 3. Choose setup depth first (upstream parity: quick/full first).
    let mode_labels = vec![
        "Quick setup (recommended) — provider, auth, model".to_string(),
        "Full setup — quick + personality + optional sections".to_string(),
    ];
    let mode_pick = hermes_cli::curses_select("Choose setup mode", &mode_labels, 0);
    let full_setup = mode_pick.confirmed && mode_pick.index == 1;

    // 4. Prompt for provider first (upstream parity: provider before model).
    let provider_defaults = setup_provider_defaults();
    let default_provider = SETUP_MODEL_OPTIONS
        .get(default_setup_model_choice().saturating_sub(1))
        .map(|option| option.provider)
        .unwrap_or("nous");
    let default_provider_index = provider_defaults
        .iter()
        .position(|option| option.provider == default_provider)
        .unwrap_or(0);
    let provider_labels: Vec<String> = provider_defaults
        .iter()
        .map(|option| {
            let auth_label = if option.oauth_flow().is_some() {
                "OAuth/API key"
            } else if option.provider == "bedrock" {
                "AWS credentials"
            } else if option.provider == "vertex" {
                "OAuth2 / ADC"
            } else if !setup_provider_requires_api_key(option.provider) {
                "Local / optional key"
            } else {
                "API key"
            };
            format!(
                "{:<22} {:<18} {} | default {}",
                setup_provider_display(option.provider),
                format!("({auth_label})"),
                provider_picker_description(option.provider),
                option.label
            )
        })
        .collect();
    println!("\nSetup order: provider -> auth -> model.");
    let selected =
        hermes_cli::curses_select("Select provider", &provider_labels, default_provider_index);
    let selected_option = provider_defaults
        .get(selected.index)
        .unwrap_or(&provider_defaults[default_provider_index]);
    let mut model = selected_option.model.to_string();
    let selected_provider = selected_option.provider.to_string();
    let selected_provider_label = setup_provider_display(&selected_provider);
    let selected_provider_env_keys = setup_provider_env_keys(&selected_provider);
    let env_keys_display = selected_provider_env_keys.join("/");

    // 5. Prompt for selected provider API key (or OAuth device login where supported)
    let has_selected_provider_env_key = selected_provider_env_keys.iter().any(|key| {
        std::env::var(key)
            .ok()
            .is_some_and(|v| !v.trim().is_empty())
            || read_env_key(&env_path, key).is_some()
    });
    let mut api_key = String::new();
    let mut stored_provider_secret_in_vault = false;
    let mut selected_base_url_override =
        setup_provider_default_base_url(&selected_provider).map(ToString::to_string);
    let mut selected_oauth_token_url: Option<String> = None;
    let mut selected_oauth_client_id: Option<String> = None;
    let mut selected_nous_oauth_authenticated = false;
    let mut selected_nous_managed_tools_enabled: Option<bool> = None;
    let mut selected_vertex_config: Option<hermes_config::VertexConfig> = None;

    let oauth_flow = selected_option.prompt_oauth_flow(&mut stdin.lock());
    if let Some(flow) = oauth_flow {
        let store = FileTokenStore::new(config_dir.join("auth").join("tokens.json")).await?;
        let manager = AuthManager::new(store);
        match flow {
            SetupOAuth::Nous => {
                let (resolved, auth_path, _imported_existing, state) =
                    resolve_or_fresh_login_nous(&manager, true).await?;
                println!("  ✓ Saved Nous OAuth state: {}", auth_path.display());
                selected_base_url_override = Some(resolved.base_url);
                let portal = Some(state.portal_base_url.trim().trim_end_matches('/'))
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_NOUS_PORTAL_URL);
                selected_oauth_token_url = Some(format!("{portal}/api/oauth/token"));
                let client_id = Some(state.client_id.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_NOUS_CLIENT_ID);
                selected_oauth_client_id = Some(client_id.to_string());
                selected_nous_oauth_authenticated = true;
            }
            SetupOAuth::OpenAiCodex => {
                let imported = discover_existing_openai_codex_oauth()?;
                let state = if let Some(imported) = imported {
                    println!(
                        "  ✓ Detected existing OpenAI Codex OAuth session: {}",
                        imported.source_path.display()
                    );
                    imported.state
                } else {
                    login_openai_codex_device_code(CodexDeviceCodeOptions::default()).await?
                };
                let auth_path = save_codex_auth_state(&state)?;
                println!(
                    "  ✓ Saved OpenAI Codex OAuth state: {}",
                    auth_path.display()
                );
                manager
                    .save_credential(OAuthCredential {
                        provider: "openai-codex".to_string(),
                        access_token: state.tokens.access_token.clone(),
                        refresh_token: state.tokens.refresh_token.clone(),
                        token_type: "bearer".to_string(),
                        scope: None,
                        expires_at: state
                            .tokens
                            .expires_in
                            .filter(|secs| *secs > 0)
                            .map(hermes_core::time::now_plus_secs),
                    })
                    .await?;
                selected_oauth_token_url = Some(CODEX_OAUTH_TOKEN_URL.to_string());
                selected_oauth_client_id = Some(CODEX_OAUTH_CLIENT_ID.to_string());
                selected_base_url_override = Some(DEFAULT_CODEX_BASE_URL.to_string());
            }
            SetupOAuth::OpenAi => {
                let imported = discover_existing_openai_oauth()?;
                let state = if let Some(imported) = imported {
                    println!(
                        "  ✓ Detected existing OpenAI OAuth session: {}",
                        imported.source_path.display()
                    );
                    imported.state
                } else {
                    login_openai_device_code(CodexDeviceCodeOptions::default()).await?
                };
                let auth_path = save_openai_auth_state(&state)?;
                println!("  ✓ Saved OpenAI OAuth state: {}", auth_path.display());
                manager
                    .save_credential(OAuthCredential {
                        provider: "openai".to_string(),
                        access_token: state.tokens.access_token.clone(),
                        refresh_token: state.tokens.refresh_token.clone(),
                        token_type: "bearer".to_string(),
                        scope: None,
                        expires_at: state
                            .tokens
                            .expires_in
                            .filter(|secs| *secs > 0)
                            .map(hermes_core::time::now_plus_secs),
                    })
                    .await?;
                selected_oauth_token_url = Some(CODEX_OAUTH_TOKEN_URL.to_string());
                selected_oauth_client_id = Some(CODEX_OAUTH_CLIENT_ID.to_string());
                selected_base_url_override = Some(DEFAULT_CODEX_BASE_URL.to_string());
            }
            SetupOAuth::Anthropic => {
                let imported = discover_existing_anthropic_oauth()?;
                let (source_label, state) = if let Some(imported) = imported {
                    println!(
                        "  ✓ Detected existing Anthropic OAuth session: {}",
                        imported.source_path.display()
                    );
                    (imported.source, imported.state)
                } else {
                    (
                        "hermes_pkce".to_string(),
                        login_anthropic_oauth(AnthropicOAuthLoginOptions::default()).await?,
                    )
                };
                let auth_state = serde_json::json!({
                    "access_token": state.access_token.clone(),
                    "refresh_token": state.refresh_token.clone(),
                    "expires_at_ms": state.expires_at_ms,
                    "source": source_label,
                });
                let auth_path = save_provider_auth_state("anthropic", auth_state)?;
                println!("  ✓ Saved Anthropic OAuth state: {}", auth_path.display());
                manager
                    .save_credential(OAuthCredential {
                        provider: "anthropic".to_string(),
                        access_token: state.access_token.clone(),
                        refresh_token: state.refresh_token.clone(),
                        token_type: "bearer".to_string(),
                        scope: None,
                        expires_at: parse_unix_millis_utc(state.expires_at_ms),
                    })
                    .await?;
                selected_oauth_token_url = Some(ANTHROPIC_OAUTH_TOKEN_URL.to_string());
                selected_oauth_client_id = Some(ANTHROPIC_OAUTH_CLIENT_ID.to_string());
            }
            SetupOAuth::Qwen => {
                let creds = resolve_qwen_runtime_credentials(
                    false,
                    true,
                    QWEN_ACCESS_TOKEN_REFRESH_SKEW_SECONDS,
                )
                .await?;
                let auth_state = serde_json::to_value(&creds.tokens)
                    .map_err(|e| AgentError::Config(format!("encode state: {}", e)))?;
                let auth_path = save_provider_auth_state("qwen-oauth", auth_state)?;
                println!("  ✓ Saved Qwen OAuth state: {}", auth_path.display());
                manager
                    .save_credential(OAuthCredential {
                        provider: "qwen-oauth".to_string(),
                        access_token: creds.api_key.clone(),
                        refresh_token: creds.refresh_token.clone(),
                        token_type: creds.token_type.clone(),
                        scope: None,
                        expires_at: parse_unix_millis_utc(creds.expires_at_ms),
                    })
                    .await?;
                selected_base_url_override = Some(creds.base_url.clone());
                selected_oauth_token_url = Some(QWEN_OAUTH_TOKEN_URL.to_string());
                selected_oauth_client_id = Some(QWEN_OAUTH_CLIENT_ID.to_string());
            }
            SetupOAuth::GeminiCli => {
                let creds =
                    login_google_gemini_cli_oauth(GeminiOAuthLoginOptions::default()).await?;
                let auth_state = serde_json::json!({
                    "access_token": creds.api_key.clone(),
                    "refresh_token": creds.refresh_token.clone(),
                    "expires_at_ms": creds.expires_at_ms,
                    "email": creds.email.clone(),
                    "project_id": creds.project_id.clone(),
                    "source": creds.source.clone(),
                });
                let auth_path = save_provider_auth_state("google-gemini-cli", auth_state)?;
                println!(
                    "  ✓ Saved Google Gemini OAuth state: {}",
                    auth_path.display()
                );
                manager
                    .save_credential(OAuthCredential {
                        provider: "google-gemini-cli".to_string(),
                        access_token: creds.api_key.clone(),
                        refresh_token: creds.refresh_token.clone(),
                        token_type: "bearer".to_string(),
                        scope: None,
                        expires_at: parse_unix_millis_utc(creds.expires_at_ms),
                    })
                    .await?;
                selected_base_url_override = Some(creds.base_url.clone());
            }
        }
        stored_provider_secret_in_vault = true;
    }

    if selected_provider == "nous" {
        if selected_nous_oauth_authenticated {
            print!("\nEnable Nous managed tool-gateway integrations (recommended) [Y/n]: ");
            io::stdout().flush().ok();
            let mut answer = String::new();
            stdin.read_line(&mut answer).ok();
            let enable = !matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no");
            selected_nous_managed_tools_enabled = Some(enable);
        } else {
            println!(
                "\nNote: Nous managed tool-gateway integrations require Nous OAuth login in setup."
            );
            println!(
                "      Re-run setup with Nous OAuth, then set {}=1 if needed.",
                HERMES_ENABLE_NOUS_MANAGED_TOOLS_ENV_KEY
            );
        }
    }

    if selected_provider == "bedrock" {
        println!(
            "\nAWS Bedrock uses AWS credential chain (env/profile/role). Skipping API key prompt."
        );
    } else if selected_provider == "vertex" {
        let current = load_user_config_file(&config_path)
            .map(|cfg| cfg.vertex)
            .unwrap_or_default();
        selected_vertex_config = Some(prompt_vertex_setup(&stdin, &env_path, current));
    } else if !setup_provider_requires_api_key(&selected_provider) {
        println!(
            "\n{} is a local/self-host OpenAI-compatible backend. API key is optional.",
            selected_provider_label
        );
        if has_selected_provider_env_key {
            print!(
                "{} API key (optional, leave blank to keep {} from environment/{}): ",
                selected_provider_label,
                env_keys_display,
                env_path.display()
            );
            io::stdout().flush().ok();
            stdin.read_line(&mut api_key).ok();
            api_key = api_key.trim().to_string();
        }
    } else if !stored_provider_secret_in_vault {
        if has_selected_provider_env_key {
            print!(
                "\n{} API key (leave blank to keep {} from environment/{}): ",
                selected_provider_label,
                env_keys_display,
                env_path.display()
            );
        } else {
            print!(
                "\n{} API key (leave blank to skip): ",
                selected_provider_label
            );
        }
        io::stdout().flush().ok();
        stdin.read_line(&mut api_key).ok();
        api_key = api_key.trim().to_string();
    }

    if !api_key.is_empty() {
        print!(
            "Store {} key in encrypted vault (recommended) [Y/n]: ",
            selected_provider_label
        );
        io::stdout().flush().ok();
        let mut answer = String::new();
        stdin.read_line(&mut answer).ok();
        let use_vault = !matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no");
        if use_vault {
            let store = FileTokenStore::new(config_dir.join("auth").join("tokens.json")).await?;
            let manager = AuthManager::new(store);
            manager
                .save_credential(OAuthCredential {
                    provider: selected_provider.clone(),
                    access_token: api_key.clone(),
                    refresh_token: None,
                    token_type: "bearer".to_string(),
                    scope: None,
                    expires_at: None,
                })
                .await?;
            stored_provider_secret_in_vault = true;
        }
    }

    // 6. Prompt for model after provider auth is established.
    let suggested_provider_models = provider_model_ids(&selected_provider).await;
    let suggested_limit = if matches!(selected_provider.as_str(), "nous" | "nous-api") {
        usize::MAX
    } else {
        25
    };
    let displayed_suggested_models: Vec<String> = suggested_provider_models
        .into_iter()
        .take(suggested_limit)
        .collect();
    if displayed_suggested_models.is_empty() {
        print!("Model ID for {} [{}]: ", selected_provider_label, model);
        io::stdout().flush().ok();
        let mut model_override = String::new();
        stdin.read_line(&mut model_override).ok();
        let model_override = model_override.trim();
        if !model_override.is_empty() {
            model = normalize_provider_model(&qualify_setup_custom_model(
                &selected_provider,
                model_override,
            ))?;
        }
    } else {
        let mut suggested_labels: Vec<String> = displayed_suggested_models
            .iter()
            .map(|candidate| qualify_setup_catalog_model(&selected_provider, candidate))
            .collect();
        suggested_labels.push("Custom model ID…".to_string());
        let model_title = if matches!(selected_provider.as_str(), "nous" | "nous-api") {
            format!(
                "Select {} model ({} available)",
                selected_provider_label,
                displayed_suggested_models.len()
            )
        } else {
            format!("Select {} model", selected_provider_label)
        };
        let default_model_index =
            setup_default_model_pick_index(&selected_provider, &model, &displayed_suggested_models);
        let suggested_pick =
            hermes_cli::curses_select(&model_title, &suggested_labels, default_model_index);
        if suggested_pick.confirmed && suggested_pick.index < displayed_suggested_models.len() {
            model = qualify_setup_catalog_model(
                &selected_provider,
                &displayed_suggested_models[suggested_pick.index],
            );
        } else if suggested_pick.confirmed {
            print!(
                "Custom model ID for {} (provider prefix optional) [{}]: ",
                selected_provider_label, model
            );
            io::stdout().flush().ok();
            let mut model_override = String::new();
            stdin.read_line(&mut model_override).ok();
            let model_override = model_override.trim();
            if !model_override.is_empty() {
                model = normalize_provider_model(&qualify_setup_custom_model(
                    &selected_provider,
                    model_override,
                ))?;
            }
        }
    }
    if model.is_empty() {
        let id = require_model_id(&mut stdin.lock(), selected_provider_label)?;
        model = normalize_provider_model(&qualify_setup_custom_model(&selected_provider, &id))?;
    }

    // 7. Prompt for personality (full setup only).
    let personality = if full_setup {
        let builtin_personalities = hermes_agent::builtin_personality_names();
        let builtin_descriptions = hermes_agent::builtin_personality_descriptions();
        println!("\nBuilt-in personality guide:");
        for (name, usage) in builtin_descriptions {
            println!("  - {:<14} {}", name, usage);
        }
        print!(
            "\nPersonality (default, {}) [default]: ",
            builtin_personalities.join(", ")
        );
        io::stdout().flush().ok();
        let mut personality = String::new();
        stdin.read_line(&mut personality).ok();
        let personality = personality.trim();
        if personality.is_empty() {
            "default".to_string()
        } else {
            if !personality.contains(char::is_whitespace)
                && !personality.eq_ignore_ascii_case("default")
                && !builtin_personalities
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(personality))
            {
                println!(
                    "  ! '{}' is not built-in. Hermes will look for personalities/{}.md.",
                    personality, personality
                );
            }
            personality.to_string()
        }
    } else {
        println!("\nQuick setup: using default personality.");
        "default".to_string()
    };

    // 8. Write config.yaml
    let mut overwrite_config = true;
    if config_path.exists() {
        print!("\nconfig.yaml already exists. Overwrite? [y/N]: ");
        io::stdout().flush().ok();
        let mut answer = String::new();
        stdin.read_line(&mut answer).ok();
        if !answer.trim().eq_ignore_ascii_case("y") {
            overwrite_config = false;
            println!("Keeping existing config.yaml.");
        }
    }

    // Preserve existing fields (including platform_toolsets) instead of
    // rewriting config.yaml from scratch.
    let (mut disk, edit) = hermes_config::UserConfigEdit::open(&config_path).map_err(|e| AgentError::Config(e.to_string()))?;
    if overwrite_config {
        disk.model = Some(model.clone());
        disk.personality = Some(personality.to_string());
        disk.max_turns = 250;

        let _ = upsert_env_key(
            &env_path,
            "HERMES_AUTH_DEFAULT_PROVIDER",
            selected_provider.as_str(),
        );

        if !api_key.is_empty() && !stored_provider_secret_in_vault {
            let provider = disk
                .llm_providers
                .entry(selected_provider.clone())
                .or_insert_with(hermes_config::LlmProviderConfig::default);
            provider.api_key = Some(api_key.clone());
        } else if stored_provider_secret_in_vault {
            println!(
                "  ✓ Stored {} key in encrypted vault: {}",
                selected_provider_label,
                config_dir.join("auth").join("tokens.json").display()
            );
        } else if has_selected_provider_env_key {
            println!(
                "  ✓ Keeping {} from environment/{} for runtime auth",
                env_keys_display,
                env_path.display(),
            );
        }
        let provider = disk
            .llm_providers
            .entry(selected_provider.clone())
            .or_insert_with(hermes_config::LlmProviderConfig::default);
        if let Some(base_url) = selected_base_url_override {
            provider.base_url = Some(base_url);
        }
        if let Some(token_url) = selected_oauth_token_url {
            provider.oauth_token_url = Some(token_url);
        }
        if let Some(client_id) = selected_oauth_client_id {
            provider.oauth_client_id = Some(client_id);
        }
        if let Some(vertex) = selected_vertex_config {
            disk.vertex = vertex;
        }
        validate_config(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
        edit.save(&disk).map_err(|e| AgentError::Config(e.to_string()))?;
        println!("\n  ✓ Wrote config.yaml");
    }

    if let Some(enabled) = selected_nous_managed_tools_enabled {
        let flag = if enabled { "1" } else { "0" };
        upsert_env_key(&env_path, HERMES_ENABLE_NOUS_MANAGED_TOOLS_ENV_KEY, flag)?;
        println!("  ✓ {}={}", HERMES_ENABLE_NOUS_MANAGED_TOOLS_ENV_KEY, flag);
    }

    // 6. Write default profile
    let default_profile = config_dir.join("profiles").join("default.yaml");
    if !default_profile.exists() {
        let profile_model = disk.model.clone().unwrap_or_else(|| model.clone());
        let profile_personality = disk
            .personality
            .clone()
            .unwrap_or_else(|| personality.to_string());
        let profile_content = format!(
            "# Default Hermes Profile\nname: default\nmodel: {}\npersonality: {}\n",
            profile_model, profile_personality,
        );
        tokio::fs::write(&default_profile, profile_content)
            .await
            .map_err(|e| AgentError::Io(format!("Failed to write profile: {}", e)))?;
        println!("  ✓ Created default profile");
    }

    // 7. Ensure SOUL.md contains a real default persona. Exact legacy
    // comment-only scaffolds are safe to upgrade; customized files are kept.
    match hermes_agent::ensure_default_soul_md(&config_dir)
        .map_err(|e| AgentError::Io(format!("Failed to initialize SOUL.md: {}", e)))?
    {
        hermes_agent::SoulSeedOutcome::Created => println!("  ✓ Created SOUL.md"),
        hermes_agent::SoulSeedOutcome::UpgradedLegacy => {
            println!("  ✓ Upgraded legacy SOUL.md template")
        }
        hermes_agent::SoulSeedOutcome::Preserved => {}
    }

    if full_setup && prompt_yes_no("\nConfigure optional setup sections now?", true).await? {
        run_optional_setup_sections(&cli, &disk).await?;
    } else if !full_setup {
        println!("Skipped optional setup sections (quick setup mode).");
    }

    println!("\nSetup complete! Run `reformed` to start an interactive session.");
    println!("Run `reformed doctor` to check system requirements.");
    Ok(())
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "setup_flow_coverage_gen.rs"]
mod coverage_gen_main_setup_flow;

#[cfg(test)]
mod setup_flow_cov_tests {
    use super::*;

    #[test]
    fn setup_offers_a_login_flow_for_every_oauth_provider() {
        let defaults = setup_provider_defaults();
        for option in &defaults {
            assert_eq!(
                option.oauth_flow().is_some(),
                provider_supports_oauth(option.provider),
                "{}",
                option.provider
            );
        }
        let offered: std::collections::BTreeSet<_> = defaults
            .into_iter()
            .filter(|option| option.oauth_flow().is_some())
            .map(|option| option.provider)
            .collect();
        let supported: std::collections::BTreeSet<_> =
            hermes_cli::providers::OAUTH_CAPABLE_PROVIDERS
                .iter()
                .copied()
                .collect();
        assert_eq!(offered, supported);
    }

    #[test]
    fn setup_oauth_prompt_only_consumes_an_answer_for_supported_providers() {
        let providers = setup_provider_defaults();
        let option = |name| {
            providers
                .iter()
                .find(|option| option.provider == name)
                .unwrap()
        };
        let mut input = &b"No\n\nnext\n"[..];
        assert!(option("openrouter").prompt_oauth_flow(&mut input).is_none());
        assert!(option("nous").prompt_oauth_flow(&mut input).is_none());
        assert!(matches!(
            option("google-gemini-cli").prompt_oauth_flow(&mut input),
            Some(SetupOAuth::GeminiCli)
        ));
        assert_eq!(input, b"next\n");
    }

    #[test]
    fn env_helpers_and_nous_default_pick_cover_edge_cases() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.env");
        let dst = dir.path().join("dst.env");
        std::fs::write(&src, "# comment\nOTHER=1\nTARGET=val\n").unwrap();
        assert_eq!(read_env_key(&src, "TARGET").as_deref(), Some("val"));
        assert_eq!(merge_missing_env_keys(&src, &dst, "src.env").unwrap(), 2);
        upsert_env_key(&dst, "TARGET", "updated").unwrap();
        assert_eq!(read_env_key(&dst, "TARGET").as_deref(), Some("updated"));
        assert_eq!(
            setup_default_model_pick_index(
                "nous",
                "nous:other",
                &["first".to_string(), "moonshotai/kimi-k2.6".to_string()],
            ),
            1
        );
    }

    #[tokio::test]
    async fn run_setup_fails_when_config_dir_is_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        let mut cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
        cli.config_dir = Some(blocker.to_str().unwrap().to_string());
        assert!(run_setup(cli).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_setup_oauth_fallbacks_env_key_custom_model_and_legacy_soul() {
        const MODE: &str = "HERMES_SETUP_FLOW_COV_MODE";
        const PASS: &str = "setup_flow_cov_pass";
        if let Ok(mode) = std::env::var(MODE) {
            let cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
            if mode == "legacy-import-err" {
                let dir = hermes_state_root(&cli).join("env-dir");
                std::fs::create_dir_all(&dir).unwrap();
                let mut reader = std::io::Cursor::new(b"y\n");
                assert!(maybe_import_legacy_env(&mut reader, &dir).is_err());
            } else if mode == "run-err" {
                assert!(run_setup(cli).await.is_err());
            } else {
                run_setup(cli).await.expect("setup should succeed");
            }
            println!("{PASS}");
            return;
        }

        let (_, module) = module_path!().split_once("::").unwrap();
        let provider_idx = |name: &str| {
            setup_provider_defaults()
                .iter()
                .position(|o| o.provider == name)
                .unwrap()
                + 1
        };
        let run_child = |mode: &str, stdin_bytes: &str, extra_env: &[(&str, &str)]| {
            let home = tempfile::tempdir().unwrap();
            let config_dir = home.path().join(".hermes");
            std::fs::create_dir_all(&config_dir).unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
            cmd.arg("--exact")
                .arg(format!(
                    "{module}::run_setup_oauth_fallbacks_env_key_custom_model_and_legacy_soul"
                ))
                .arg("--nocapture")
                .env_clear()
                .current_dir(home.path())
                .env(MODE, mode)
                .env("HOME", home.path())
                .env("HERMES_HOME", &config_dir)
                .env("XDG_CONFIG_HOME", home.path().join("config"))
                .env("XDG_DATA_HOME", home.path().join("data"))
                .env("XDG_STATE_HOME", home.path().join("state"))
                .env("XDG_CACHE_HOME", home.path().join("cache"))
                .env("HTTPS_PROXY", "http://127.0.0.1:9")
                .env("ALL_PROXY", "http://127.0.0.1:9")
                .env("HERMES_ANTHROPIC_OAUTH_AUTHORIZE_URL", "not a valid url");
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
                cmd.env("LLVM_PROFILE_FILE", std::path::absolute(profile).unwrap());
            }
            let (status, stdout, stderr) = crate::test_subprocess_helpers::run_bounded(
                &mut cmd,
                Some(stdin_bytes.as_bytes()),
                std::time::Duration::from_secs(15),
                &format!("mode={mode}"),
            );
            assert!(
                status.success() && stdout.contains(PASS),
                "mode={mode} failed ({status}):\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        };

        let legacy_src = tempfile::tempdir().unwrap();
        let legacy_file = legacy_src.path().join("legacy.env");
        std::fs::write(&legacy_file, "FOO=bar\n").unwrap();
        run_child(
            "legacy-import-err",
            "",
            &[(
                "HERMES_SETUP_IMPORT_ENV_PATH",
                legacy_file.to_str().unwrap(),
            )],
        );

        for provider in ["openai-codex", "openai", "anthropic"] {
            let input = format!("1\n{}\ny\n", provider_idx(provider));
            run_child("run-err", &input, &[]);
        }

        let coreweave_input = format!("1\n{}\n\n\ncw-required-model\n", provider_idx("coreweave"));
        run_child(
            "run-ok",
            &coreweave_input,
            &[("COREWEAVE_API_KEY", "cw-test-env")],
        );

        let openrouter_idx = provider_idx("openrouter");
        let default_model = setup_provider_defaults()[openrouter_idx - 1].model;
        for (custom_input, expected_model) in [
            (Some("openrouter:custom-1"), "openrouter:custom-1"),
            (Some(""), default_model),
            (None, default_model),
        ] {
            let home = tempfile::tempdir().unwrap();
            let config_dir = home.path().join(".hermes");
            std::fs::create_dir_all(&config_dir).unwrap();
            std::fs::write(
                config_dir.join("SOUL.md"),
                "# Hermes Agent Persona\n\n<!--\nCustomize this file to control how Hermes communicates.\nThis file is loaded every message; no restart needed.\nDelete this file (or leave it empty) to use the default personality.\n-->",
            )
            .unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
            cmd.arg("--exact")
                .arg(format!(
                    "{module}::run_setup_oauth_fallbacks_env_key_custom_model_and_legacy_soul"
                ))
                .arg("--nocapture")
                .env_clear()
                .current_dir(home.path())
                .env(MODE, "run-ok")
                .env("HOME", home.path())
                .env("HERMES_HOME", &config_dir)
                .env("XDG_CONFIG_HOME", home.path().join("config"))
                .env("XDG_DATA_HOME", home.path().join("data"))
                .env("XDG_STATE_HOME", home.path().join("state"))
                .env("XDG_CACHE_HOME", home.path().join("cache"))
                .env("HTTPS_PROXY", "http://127.0.0.1:9")
                .env("ALL_PROXY", "http://127.0.0.1:9")
                .env("OPENROUTER_API_KEY", "sk-test-env")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
                cmd.env("LLVM_PROFILE_FILE", std::path::absolute(profile).unwrap());
            }
            let mut child = cmd.spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let stdout_pipe = child.stdout.take().unwrap();
            let stderr_pipe = child.stderr.take().unwrap();
            let (stdout_tx, stdout_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let res: std::io::Result<Vec<u8>> = (|| {
                    use std::io::{BufRead, Write};
                    writeln!(stdin, "1\n{openrouter_idx}\n")?;
                    stdin.flush()?;
                    let mut reader = std::io::BufReader::new(stdout_pipe);
                    let mut line = String::new();
                    let mut captured = String::new();
                    while reader.read_line(&mut line)? > 0 {
                        captured.push_str(&line);
                        if let Some(num) = line.trim().strip_suffix(". Custom model ID…") {
                            if let Some(model) = custom_input {
                                let index =
                                    num.trim().parse::<usize>().map_err(std::io::Error::other)?;
                                writeln!(stdin, "{index}\n{model}")?;
                            } else {
                                writeln!(stdin, "invalid")?;
                            }
                            stdin.flush()?;
                        }
                        line.clear();
                    }
                    drop(stdin);
                    Ok(captured.into_bytes())
                })();
                let _ = stdout_tx.send(res);
            });
            let stderr_rx = crate::test_subprocess_helpers::spawn_pipe_reader(stderr_pipe);
            let (status, stdout, stderr) = crate::test_subprocess_helpers::wait_bounded(
                child,
                std::time::Duration::from_secs(15),
                "mode=run-ok",
                stdout_rx,
                stderr_rx,
            );
            assert!(
                status.success() && stdout.contains(PASS),
                "mode=run-ok failed ({status}):\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
            assert_eq!(
                stdout.contains("Custom model ID for OpenRouter"),
                custom_input.is_some(),
                "{stdout}"
            );
            let config = load_user_config_file(&config_dir.join("config.yaml")).unwrap();
            assert_eq!(config.model.as_deref(), Some(expected_model));
        }
    }
}
