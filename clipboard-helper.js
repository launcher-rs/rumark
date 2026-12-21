// Web 端一键复制富文本到剪贴板。
//
// 公众号 / 知乎等编辑器读取的是 text/html 分支，纯文本分支作为降级：
// 不支持富文本的目标（如普通代码编辑器）会得到原始 Markdown。
// navigator.clipboard.write 需要用户手势触发，调用方必须在 click 事件里发起。
export async function writeRichClipboard(html, plainText) {
  const item = new ClipboardItem({
    "text/html": new Blob([html], { type: "text/html" }),
    "text/plain": new Blob([plainText], { type: "text/plain" }),
  });
  await navigator.clipboard.write([item]);
}
