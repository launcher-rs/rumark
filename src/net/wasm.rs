//! Web 平台的 HTTP 客户端适配。
//!
//! 原生平台用 `reqwest` 安装自定义客户端以支持远端图片加载与导出抓取；
//! wasm 下 `reqwest` 的 blocking + 原生 TLS 无法编译，且浏览器已有自己的
//! 资源加载机制，故这里只保留图片来源判断所需的纯函数，安装客户端为空操作。

use std::str::FromStr;

use rgpui::App;
use rgpui::http_client;

/// Web 下无需安装自定义 HTTP 客户端：浏览器负责资源加载。
pub(crate) fn install_http_client(_cx: &mut App) {}

/// 判断图片来源是否为远端 HTTP 地址。
pub(crate) fn is_remote_image_source(source: &str) -> bool {
    http_client::Uri::from_str(source)
        .ok()
        .and_then(|uri| uri.scheme_str().map(str::to_owned))
        .is_some_and(|scheme| scheme == "http" || scheme == "https")
}
