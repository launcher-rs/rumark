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

    /// 远端文件地址：目录地址 + 逐段转义的相对路径。
    pub(crate) fn file_url(&self, file_name: &str) -> String {
        let encoded = file_name
            .split('/')
            .map(encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/{}", self.url.trim().trim_end_matches('/'), encoded)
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

/// 远端目录中的一个条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteEntry {
    /// 相对同步根目录的路径（`/` 分隔，已解码）。
    pub(crate) path: String,
    /// 显示名（路径末段）。
    pub(crate) name: String,
    /// 是否为目录。
    pub(crate) is_dir: bool,
    /// 文件大小（字节，目录为 `None`）。
    pub(crate) size: Option<u64>,
}

/// PROPFIND 请求体：只要显示名、类型与大小。
const PROPFIND_BODY: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<d:propfind xmlns:d=\"DAV:\"><d:prop><d:displayname/><d:resourcetype/>\
<d:getcontentlength/></d:prop></d:propfind>";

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

/// 列出远端目录（`dir` 为相对同步根目录的路径，空串为根目录）。
///
/// 用 WebDAV 的 PROPFIND（Depth: 1）取子项，按「目录在前、名称排序」返回。
pub(crate) fn list(config: &WebDavConfig, dir: &str) -> Result<Vec<RemoteEntry>> {
    anyhow::ensure!(config.is_configured(), "WebDAV is not configured");
    let base = config.url.trim().trim_end_matches('/');
    let dir = dir.trim_matches('/');
    let url = if dir.is_empty() {
        format!("{base}/")
    } else {
        format!(
            "{base}/{}",
            dir.split('/')
                .map(encode_segment)
                .collect::<Vec<_>>()
                .join("/")
        )
    };
    let method = reqwest::Method::from_bytes(b"PROPFIND").context("invalid PROPFIND method")?;
    let response = request(config, method, &url)?
        .header("Depth", "1")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/xml; charset=utf-8",
        )
        .body(PROPFIND_BODY)
        .send()
        .with_context(|| format!("WebDAV PROPFIND {url} failed"))?;
    let status = response.status();
    let body = response.text().unwrap_or_default();
    anyhow::ensure!(
        status.is_success(),
        "WebDAV returned {status}: {}",
        body.trim()
    );
    let base_path = base
        .split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|index| &rest[index..]))
        .unwrap_or("/");
    parse_multistatus(&body, base_path)
}

/// 解析 PROPFIND 的 multistatus 响应（纯函数，便于单测）。
///
/// 以 `href` 相对同步根路径计算相对路径；根目录自身与列表外的条目被跳过。
pub(crate) fn parse_multistatus(xml: &str, base_path: &str) -> Result<Vec<RemoteEntry>> {
    // roxmltree 在最小构建里没有 std feature，其错误不实现 std::error::Error，不能用 anyhow 的 context。
    let document = roxmltree::Document::parse(xml)
        .map_err(|err| anyhow::anyhow!("invalid WebDAV XML: {err}"))?;
    let base = base_path.trim_end_matches('/');
    let mut entries = Vec::new();
    for response in document
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "response")
    {
        let Some(href) = response
            .descendants()
            .find(|node| node.is_element() && node.tag_name().name() == "href")
            .and_then(|node| node.text())
        else {
            continue;
        };
        let href = percent_decode(href.trim());
        // 只收同步根目录下的条目：根自身与列表外的路径都跳过。
        let base_prefix = format!("{base}/");
        if href.trim_end_matches('/') == base {
            continue;
        }
        let Some(relative) = href.strip_prefix(&base_prefix) else {
            continue;
        };
        let relative = relative.trim_matches('/').to_string();
        if relative.is_empty() {
            continue;
        }
        let is_dir = response
            .descendants()
            .filter(|node| node.is_element() && node.tag_name().name() == "resourcetype")
            .any(|node| {
                node.children()
                    .any(|child| child.is_element() && child.tag_name().name() == "collection")
            });
        let name = relative
            .rsplit('/')
            .next()
            .unwrap_or(relative.as_str())
            .to_string();
        let size = response
            .descendants()
            .find(|node| node.is_element() && node.tag_name().name() == "getcontentlength")
            .and_then(|node| node.text())
            .and_then(|text| text.trim().parse::<u64>().ok())
            .filter(|_| !is_dir);
        entries.push(RemoteEntry {
            path: relative,
            name,
            is_dir,
            size,
        });
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

/// 百分号解码（WebDAV href 是 URL 编码的 UTF-8）。
pub(crate) fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (
                (bytes[index + 1] as char).to_digit(16),
                (bytes[index + 2] as char).to_digit(16),
            )
        {
            out.push((high * 16 + low) as u8);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 读取远端文件的二进制内容；不存在返回 `Ok(None)`（图片等附件用）。
pub(crate) fn download_bytes(config: &WebDavConfig, file_name: &str) -> Result<Option<Vec<u8>>> {
    anyhow::ensure!(config.is_configured(), "WebDAV is not configured");
    let url = config.file_url(file_name);
    let response = request(config, reqwest::Method::GET, &url)?
        .send()
        .with_context(|| format!("WebDAV GET {url} failed"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let status = response.status();
    anyhow::ensure!(status.is_success(), "WebDAV returned {status}");
    Ok(Some(response.bytes().context("读取远端内容失败")?.to_vec()))
}

/// 以 `/` 分隔的远端路径拼接，处理 `.` / `..`（`..` 不会越过根）。
pub(crate) fn join_remote_path(base: &str, relative: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(relative.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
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
    fn multistatus_parses_entries_inside_base() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response><D:href>/notes/</D:href><D:propstat><D:prop>
    <D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
  <D:response><D:href>/notes/sub/</D:href><D:propstat><D:prop>
    <D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
  <D:response><D:href>/notes/a%20b.md</D:href><D:propstat><D:prop>
    <D:resourcetype/><D:getcontentlength>123</D:getcontentlength></D:prop></D:propstat></D:response>
  <D:response><D:href>/other/c.md</D:href><D:propstat><D:prop>
    <D:resourcetype/></D:prop></D:propstat></D:response>
</D:multistatus>"#;
        let entries = super::parse_multistatus(xml, "/notes").expect("解析成功");
        assert_eq!(entries.len(), 2, "{entries:?}");
        // 目录在前，其余按名称排序。
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].path, "sub");
        assert_eq!(entries[1].path, "a b.md");
        assert_eq!(entries[1].name, "a b.md");
        assert_eq!(entries[1].size, Some(123));
        assert!(!entries[1].is_dir);
    }

    #[test]
    fn percent_decoding_handles_utf8_and_plain_text() {
        assert_eq!(super::percent_decode("a%20b"), "a b");
        assert_eq!(super::percent_decode("%E4%B8%AD%E6%96%87.md"), "中文.md");
        assert_eq!(super::percent_decode("plain"), "plain");
        assert_eq!(super::percent_decode("bad%2"), "bad%2");
    }

    #[test]
    fn joins_remote_paths_without_escaping_root() {
        assert_eq!(
            super::join_remote_path("notes/sub", "../img/a.png"),
            "notes/img/a.png"
        );
        assert_eq!(super::join_remote_path("", "./a.png"), "a.png");
        assert_eq!(super::join_remote_path("notes", "../../a.png"), "a.png");
        assert_eq!(
            super::join_remote_path("notes", "sub//b.md"),
            "notes/sub/b.md"
        );
    }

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
        // 目录列表里能看到刚上传的文件。
        let entries = super::list(&config, "").expect("列出目录");
        assert!(
            entries
                .iter()
                .any(|entry| entry.name == name && !entry.is_dir),
            "entries: {entries:?}"
        );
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
        // 子目录路径逐段转义，斜杠本身保留。
        assert_eq!(
            config.file_url("sub/a b.md"),
            "https://dav.example.com/notes/sub/a%20b.md"
        );
        assert!(config.is_configured());
        assert!(!WebDavConfig::default().is_configured());
    }
}
