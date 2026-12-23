//! WebDAV 同步：把当前文档上传 / 下载到自建服务。
//!
//! 只做单文件 PUT / GET（不遍历目录、不做双向合并）：冲突判断以「远端内容
//! 与本地不同」为准，由界面层弹确认框。配置在 `config.toml` 的 `[sync]` 段，
//! 未配置时功能不可用。阻塞调用，只在后台线程运行。

use std::time::Duration;

use anyhow::{Context as _, Result};

/// WebDAV 配置。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebDavConfig {
    /// 远端目录地址（如 `https://dav.example.com/notes`）。
    pub(crate) url: String,
    pub(crate) username: String,
    pub(crate) password: String,
}

impl WebDavConfig {
    /// 从应用偏好读取（读盘失败时为未配置）。
    pub(crate) fn from_preferences() -> Self {
        crate::config::read_app_preferences()
            .map(|preferences| Self {
                url: preferences.sync_url,
                username: preferences.sync_username,
                password: preferences.sync_password,
            })
            .unwrap_or_default()
    }

    /// 是否已配置远端地址。
    pub(crate) fn is_configured(&self) -> bool {
        !self.url.trim().is_empty()
    }

    /// 远端文件地址：目录地址 + 转义后的文件名。
    pub(crate) fn file_url(&self, file_name: &str) -> String {
        format!(
            "{}/{}",
            self.url.trim().trim_end_matches('/'),
            encode_segment(file_name)
        )
    }
}

/// 对 URL 路径段做百分号编码：保留非保留字符与常见路径字符，其余按 UTF-8 转义。
pub(crate) fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b':'
            | b'@' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 请求超时：同步偶发慢网络，但不该无限等待。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// 构造带鉴权的请求。
fn request(
    config: &WebDavConfig,
    method: reqwest::Method,
    url: &str,
) -> Result<reqwest::blocking::RequestBuilder> {
    let client = reqwest::blocking::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("failed to create sync client")?;
    let mut request = client.request(method, url);
    if !config.username.trim().is_empty() {
        request = request.basic_auth(config.username.trim(), Some(config.password.as_str()));
    }
    Ok(request)
}

/// 读取远端文件内容；不存在返回 `Ok(None)`。
pub(crate) fn download(config: &WebDavConfig, file_name: &str) -> Result<Option<String>> {
    anyhow::ensure!(config.is_configured(), "WebDAV is not configured");
    let url = config.file_url(file_name);
    let response = request(config, reqwest::Method::GET, &url)?
        .send()
        .with_context(|| format!("WebDAV GET {url} failed"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let status = response.status();
    let body = response.text().unwrap_or_default();
    anyhow::ensure!(
        status.is_success(),
        "WebDAV returned {status}: {}",
        body.trim()
    );
    Ok(Some(body))
}

/// 上传文本到远端（覆盖写入）。
pub(crate) fn upload(config: &WebDavConfig, file_name: &str, text: &str) -> Result<()> {
    anyhow::ensure!(config.is_configured(), "WebDAV is not configured");
    let url = config.file_url(file_name);
    let response = request(config, reqwest::Method::PUT, &url)?
        .header(
            reqwest::header::CONTENT_TYPE,
            "text/markdown; charset=utf-8",
        )
        .body(text.to_string())
        .send()
        .with_context(|| format!("WebDAV PUT {url} failed"))?;
    let status = response.status();
    let body = response.text().unwrap_or_default();
    anyhow::ensure!(
        status.is_success(),
        "WebDAV returned {status}: {}",
        body.trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{WebDavConfig, encode_segment};

    #[test]
    fn encodes_url_segments() {
        assert_eq!(encode_segment("note.md"), "note.md");
        assert_eq!(
            encode_segment("我的 笔记.md"),
            "%E6%88%91%E7%9A%84%20%E7%AC%94%E8%AE%B0.md"
        );
        assert_eq!(encode_segment("a?b#c"), "a%3Fb%23c");
    }

    /// 本地 WebDAV 端到端回环：先启动服务，再手动运行
    /// `RUMARK_WEBDAV_TEST_URL=http://127.0.0.1:6065 cargo test -p rumark webdav_roundtrip -- --ignored`。
    #[test]
    #[ignore = "需要本地 WebDAV 服务（RUMARK_WEBDAV_TEST_URL）"]
    fn webdav_roundtrip_against_local_server() {
        let Ok(url) = std::env::var("RUMARK_WEBDAV_TEST_URL") else {
            return;
        };
        let config = WebDavConfig {
            url,
            username: std::env::var("RUMARK_WEBDAV_TEST_USER").unwrap_or_default(),
            password: std::env::var("RUMARK_WEBDAV_TEST_PASSWORD").unwrap_or_default(),
        };
        let name = format!("rumark-sync-test-{}.md", std::process::id());
        let content = "# 同步测试\n\n正文\n";
        super::upload(&config, &name, content).expect("上传成功");
        let downloaded = super::download(&config, &name).expect("下载成功");
        assert_eq!(downloaded.as_deref(), Some(content));
        // 不存在的文件返回 None。
        assert_eq!(
            super::download(&config, "missing-file.md").expect("下载成功"),
            None
        );
    }

    #[test]
    fn file_url_joins_directory_and_escapes_name() {
        let config = WebDavConfig {
            url: "https://dav.example.com/notes/".into(),
            username: "user".into(),
            password: "secret".into(),
        };
        assert_eq!(
            config.file_url("我的 笔记.md"),
            "https://dav.example.com/notes/%E6%88%91%E7%9A%84%20%E7%AC%94%E8%AE%B0.md"
        );
        assert!(config.is_configured());
        assert!(!WebDavConfig::default().is_configured());
    }
}
