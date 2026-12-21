//! Web 端 Mermaid 渲染器的按需加载模块。
//!
//! 这个文件被编译成独立的 wasm chunk，只有文档里出现 Mermaid 围栏时才会由
//! `mermaid-loader.js` 动态 import。主编辑器 wasm 因此不再链接 mermaid-renderer，
//! 手机首屏不必下载整套解析器与布局器。

use wasm_bindgen::prelude::*;

/// 把 Mermaid 源码渲染成 SVG 字符串。
///
/// 错误转成 JS 字符串由调用方展示，避免把 wasm panic 暴露到页面。
#[wasm_bindgen]
pub fn render_svg(source: &str) -> Result<String, JsValue> {
    mermaid_renderer::render_strict(source, mermaid_renderer::RenderOptions::default())
        .map_err(|err| JsValue::from_str(&err.to_string()))
}

fn main() {}
