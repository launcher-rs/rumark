//! Web 平台的更新检查 stub。
//!
//! 原生平台通过 `rgpui-extra` 的 updater 检查 GitHub Release、下载并解压安装包，
//! 这条链路依赖 reqwest(blocking + 原生 TLS) 与 zip(bzip2/zstd/lzma C 库)，
//! 均无法编译到 wasm。Web 下不做更新检查：偏好设置仍能保留镜像相关字段，
//! 这里提供同签名的最小实现，让配置读写与设置页面照常编译。

/// 当前程序版本（来自 Cargo.toml）。Web 下不检查更新，仅保留符号兼容性。
#[allow(dead_code)]
pub(crate) const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 实测可用的镜像前缀；Web 下仅作为偏好默认值保留，不发起探测。
pub(crate) const RECOMMENDED_MIRRORS: &[&str] = &[
    "https://gh-proxy.com",
    "https://gh-proxy.org",
    "https://ghfast.top",
    "https://ghproxy.net",
];

/// 返回默认镜像列表。
pub(crate) fn recommended_mirrors() -> Vec<String> {
    RECOMMENDED_MIRRORS
        .iter()
        .map(|mirror| (*mirror).to_string())
        .collect()
}

/// 更新配置的占位类型。Web 下构造后不用于任何网络操作。
#[derive(Clone)]
pub(crate) struct Config;

/// 单个镜像的探测结果；Web 下永不产生，字段仅供设置页渲染编译。
#[derive(Clone, Debug)]
pub(crate) struct MirrorProbe {
    pub(crate) mirror: String,
    pub(crate) api_ok: bool,
    pub(crate) download_ok: bool,
    pub(crate) detail: String,
}

/// 构造占位配置。
pub(crate) fn updater_config(_custom_mirrors: Vec<String>, _use_mirrors: bool) -> Config {
    Config
}

/// 在后台执行占位探测：Web 下直接返回空结果。
pub(crate) async fn run_blocking<T, F>(job: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    job()
}

/// 镜像探测：Web 下不探测，返回空列表。
pub(crate) fn probe_mirrors(_config: &Config) -> Vec<MirrorProbe> {
    Vec::new()
}
