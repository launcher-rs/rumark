//! AI 写作辅助：OpenAI 兼容的 chat completions 客户端。
//!
//! 配置在 `config.toml` 的 `[ai]` 段（`endpoint` / `api_key` / `model`）：
//! 未配置时功能不可用，编辑体验保持原样。请求在后台线程执行，
//! 结果由 AI 助手窗口展示并可替换回文档。

use std::time::Duration;

use anyhow::{Context as _, Result};

/// AI 服务配置。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AiConfig {
    /// 完整的 chat completions 地址（如 `https://api.openai.com/v1/chat/completions`）。
    pub(crate) endpoint: String,
    /// API Key（可空：本地服务通常不需要）。
    pub(crate) api_key: String,
    /// 模型名。
    pub(crate) model: String,
}

impl AiConfig {
    /// 从应用偏好读取（读盘失败时为未配置）。
    pub(crate) fn from_preferences() -> Self {
        crate::config::read_app_preferences()
            .map(|preferences| Self {
                endpoint: preferences.ai_endpoint,
                api_key: preferences.ai_api_key,
                model: preferences.ai_model,
            })
            .unwrap_or_default()
    }

    /// 端点与模型都填了才可用。
    pub(crate) fn is_configured(&self) -> bool {
        !self.endpoint.trim().is_empty() && !self.model.trim().is_empty()
    }
}

/// 请求超时：模型生成可能较慢，但不该无限等待。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// 把用户填写的地址规范成完整的 chat completions URL。
///
/// 允许只填服务根地址或 `.../v1` 基础地址（如 `https://api.openai.com/v1`、
/// `http://localhost:11434/v1`、`https://api.deepseek.com`），自动补
/// `/v1/chat/completions` 或 `/chat/completions`，避免因地址不完整得到 404。
pub(crate) fn normalize_endpoint(endpoint: &str) -> String {
    let endpoint = endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return String::new();
    }
    if endpoint.ends_with("/chat/completions") {
        return endpoint.to_string();
    }
    if endpoint.ends_with("/v1") || endpoint.ends_with("/v1beta") {
        return format!("{endpoint}/chat/completions");
    }
    format!("{endpoint}/v1/chat/completions")
}

/// 构造 chat completions 请求体（纯函数，便于单测）。
///
/// `context` 是可选的全文档上下文：只供模型理解语气与术语，提示中明确要求不要改写它。
pub(crate) fn request_body(
    model: &str,
    instruction: &str,
    text: &str,
    context: Option<&str>,
) -> String {
    let instruction = instruction.trim();
    let instruction = if instruction.is_empty() {
        "润色这段文字，保持 Markdown 格式。"
    } else {
        instruction
    };
    let mut user = format!("{instruction}\n\n---\n{text}");
    if let Some(context) = context.map(str::trim).filter(|context| !context.is_empty()) {
        user.push_str("\n\n文档上下文（仅供参考，不要改写它）：\n");
        user.push_str(context);
    }
    serde_json::json!({
        "model": model,
        "temperature": 0.3,
        "messages": [
            {
                "role": "system",
                "content": "你是 Markdown 编辑器里的写作助手。直接输出改写后的正文，保留 Markdown 语法，不要解释过程。"
            },
            {
                "role": "user",
                "content": user
            }
        ]
    })
    .to_string()
}

/// 从响应 JSON 中取第一个回复文本（纯函数，便于单测）。
pub(crate) fn extract_reply(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

/// 调用模型并返回回复文本（阻塞调用，只在后台线程运行）。
pub(crate) fn complete(
    config: &AiConfig,
    instruction: &str,
    text: &str,
    context: Option<&str>,
) -> Result<String> {
    anyhow::ensure!(config.is_configured(), "AI service is not configured");
    let client = reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("failed to create AI client")?;
    let endpoint = normalize_endpoint(&config.endpoint);
    anyhow::ensure!(!endpoint.is_empty(), "AI endpoint is empty");
    let mut request = client
        .post(&endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(request_body(
            config.model.trim(),
            instruction,
            text,
            context,
        ));
    if !config.api_key.trim().is_empty() {
        request = request.header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", config.api_key.trim()),
        );
    }
    let response = request.send().context("AI request failed")?;
    let status = response.status();
    let body = response.text().unwrap_or_default();
    anyhow::ensure!(
        status.is_success(),
        "AI service returned {status} for {endpoint}: {}",
        body.trim()
    );
    extract_reply(&body).context("no reply text in AI response")
}

#[cfg(test)]
mod tests {
    use super::{AiConfig, extract_reply, request_body};

    #[test]
    fn request_body_carries_model_instruction_and_text() {
        let body = request_body("test-model", "改成更简洁的表达", "原文 **加粗**", None);
        let value: serde_json::Value = serde_json::from_str(&body).expect("合法 JSON");
        assert_eq!(value["model"], "test-model");
        let user = value["messages"][1]["content"].as_str().expect("user 消息");
        assert!(user.contains("改成更简洁的表达"));
        assert!(user.contains("原文 **加粗**"));
        // 空指令回退到默认润色提示。
        let fallback = request_body("m", "  ", "文本", None);
        assert!(fallback.contains("润色"));
        // 附带全文上下文时放在正文之后。
        let with_context = request_body("m", "润色", "选中文字", Some("整篇文档"));
        let value: serde_json::Value = serde_json::from_str(&with_context).expect("合法 JSON");
        let user = value["messages"][1]["content"].as_str().expect("user 消息");
        assert!(user.contains("选中文字"));
        assert!(user.contains("整篇文档"));
        assert!(user.find("选中文字") < user.find("整篇文档"));
    }

    #[test]
    fn extract_reply_reads_first_choice_content() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"改写结果"}}]}"#;
        assert_eq!(extract_reply(body), Some("改写结果".to_string()));
        assert_eq!(extract_reply(r#"{"choices":[]}"#), None);
        assert_eq!(extract_reply("not json"), None);
    }

    #[test]
    fn endpoint_is_normalized_to_chat_completions() {
        use super::normalize_endpoint;

        assert_eq!(
            normalize_endpoint("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_endpoint("https://api.deepseek.com/"),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_endpoint("http://localhost:11434/v1/"),
            "http://localhost:11434/v1/chat/completions"
        );
        // 已经是完整地址时保持原样。
        assert_eq!(
            normalize_endpoint("https://api.example.com/v1/chat/completions"),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(normalize_endpoint("  "), "");
    }

    #[test]
    fn config_requires_endpoint_and_model() {
        assert!(!AiConfig::default().is_configured());
        let config = AiConfig {
            endpoint: "https://api.example.com/v1/chat/completions".into(),
            api_key: String::new(),
            model: "demo".into(),
        };
        assert!(config.is_configured());
        let missing_model = AiConfig {
            model: "  ".into(),
            ..config
        };
        assert!(!missing_model.is_configured());
    }
}
