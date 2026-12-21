// Mermaid 渲染器按需加载桥接。
//
// 主 wasm 只 import 这个轻文件；真正的 mermaid_wasm.js / _bg.wasm 在第一次
// 渲染 Mermaid 图时才下载。wasm-bindgen 的 web target 需要先调用默认导出的
// init 函数，之后才能调用 Rust 导出函数。

let ready;

// Trunk 会把被 wasm-bindgen 引用的模块放到 snippets/<hash>/ 下，
// 而 mermaid_wasm.js 在站点根（Pages 下是 /rumark/），从 snippet 目录回退两层。
// 注意不要写成三层：本地根站点访问时多余 ../ 会被浏览器夹掉，Pages 子路径却会跨过 /rumark/。
const MERMAID_MODULE_URL = new URL("../../mermaid_wasm.js", import.meta.url).href;

export async function renderMermaid(source) {
  if (!ready) {
    ready = import(MERMAID_MODULE_URL)
      .then(async (module) => {
        await module.default();
        return module;
      })
      .catch((error) => {
        ready = null;
        console.error("Mermaid chunk 加载失败:", error);
        throw error;
      });
  }
  const module = await ready;
  return module.render_svg(source);
}
