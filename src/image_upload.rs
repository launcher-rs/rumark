//! 图片上传到图床：可配置的自定义 HTTP 端点。
//!
//! 请求为 `multipart/form-data`：字段名默认 `file`，可选 `Authorization` 头。
//! 响应解析不绑定具体服务：纯文本 URL 直接使用，JSON 则取其中第一个
//! `http(s)` 字符串（PicGo / 常见自建图床都能命中）。

use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result};

/// 上传超时：图床偶发慢响应，但不该无限等待。
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// 图床配置（偏好设置 `[image_upload]` 段）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImageHostConfig {
    /// 上传端点（空串表示未配置）。
    pub(crate) endpoint: String,
    /// multipart 文件字段名（空串用默认 `file`）。
    pub(crate) field: String,
    /// 可选 `Authorization` 头原文（如 `Bearer xxx`）。
    pub(crate) token: String,
}

impl ImageHostConfig {
    /// 是否已配置可用端点。
    pub(crate) fn is_configured(&self) -> bool {
        !self.endpoint.trim().is_empty()
    }

    /// 从应用偏好读取（读盘失败时返回未配置）。
    pub(crate) fn from_preferences() -> Self {
        crate::config::read_app_preferences()
            .map(|preferences| Self {
                endpoint: preferences.image_upload_endpoint,
                field: preferences.image_upload_field,
                token: preferences.image_upload_token,
            })
            .unwrap_or_default()
    }

    /// multipart 字段名（空串回退 `file`）。
    fn field_name(&self) -> &str {
        let field = self.field.trim();
        if field.is_empty() { "file" } else { field }
    }
}

/// 按扩展名取图片 MIME（未知格式按二进制流上传）。
pub(crate) fn mime_for_path(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

/// 上传本地图片，返回图床给出的 URL。
///
/// 阻塞调用，只在后台线程运行。
pub(crate) fn upload_image(config: &ImageHostConfig, path: &Path) -> Result<String> {
    anyhow::ensure!(config.is_configured(), "image host is not configured");
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read '{}'", path.display()))?;
    anyhow::ensure!(!bytes.is_empty(), "image file is empty");
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".to_string());

    let part = reqwest::blocking::multipart::Part::bytes(bytes)
        .file_name(file_name)
        .mime_str(mime_for_path(path))
        .context("invalid image MIME type")?;
    let field = config.field_name().to_string();
    let form = reqwest::blocking::multipart::Form::new().part(field, part);

    let client = reqwest::blocking::Client::builder()
        .timeout(UPLOAD_TIMEOUT)
        .build()
        .context("failed to create upload client")?;
    let mut request = client.post(config.endpoint.trim()).multipart(form);
    if !config.token.trim().is_empty() {
        request = request.header(reqwest::header::AUTHORIZATION, config.token.trim());
    }
    let response = request.send().context("image upload request failed")?;
    let status = response.status();
    let body = response.text().unwrap_or_default();
    anyhow::ensure!(
        status.is_success(),
        "image host returned {status}: {}",
        body.trim()
    );
    extract_uploaded_url(&body)
        .with_context(|| format!("no image URL in image host response: {}", body.trim()))
}

/// 从图床响应里提取图片 URL。
///
/// 纯 URL 文本直接用；JSON 响应递归查找第一个 `http(s)` 字符串值。
pub(crate) fn extract_uploaded_url(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed
            .lines()
            .next()
            .map(|line| line.trim().trim_matches('"').to_string());
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    find_http_string(&value)
}

fn find_http_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text)
            if text.starts_with("http://") || text.starts_with("https://") =>
        {
            Some(text.clone())
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_http_string),
        serde_json::Value::Object(map) => map.values().find_map(find_http_string),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{ImageHostConfig, extract_uploaded_url, mime_for_path};
    use std::path::Path;

    #[test]
    fn mime_mapping_covers_common_images() {
        assert_eq!(mime_for_path(Path::new("a.PNG")), "image/png");
        assert_eq!(mime_for_path(Path::new("a.jpeg")), "image/jpeg");
        assert_eq!(mime_for_path(Path::new("a.svg")), "image/svg+xml");
        assert_eq!(
            mime_for_path(Path::new("a.unknown")),
            "application/octet-stream"
        );
    }

    #[test]
    fn extracts_url_from_plain_text_and_json() {
        assert_eq!(
            extract_uploaded_url("https://img.example.com/a.png\n"),
            Some("https://img.example.com/a.png".to_string())
        );
        assert_eq!(
            extract_uploaded_url(r#"{"success":true,"result":["https://img.example.com/b.png"]}"#),
            Some("https://img.example.com/b.png".to_string())
        );
        assert_eq!(
            extract_uploaded_url(r#"{"data":{"url":"https://img.example.com/c.png"}}"#),
            Some("https://img.example.com/c.png".to_string())
        );
        assert_eq!(extract_uploaded_url(r#"{"success":false}"#), None);
        assert_eq!(extract_uploaded_url("not json"), None);
    }

    #[test]
    fn config_field_falls_back_to_file() {
        let config = ImageHostConfig {
            endpoint: "https://img.example.com/upload".into(),
            field: "  ".into(),
            token: String::new(),
        };
        assert!(config.is_configured());
        assert_eq!(config.field_name(), "file");
        assert!(!ImageHostConfig::default().is_configured());
    }
}
