//! 顶层编辑器控制器与窗口状态。
//!
//! [`Editor`] 负责窗口级事务，如视图模式、保存/关闭流程、
//! 滚动状态与焦点延迟。运行时块树本身存放在
//! [`DocumentTree`] 中，由它集中处理结构变更并缓存可见
//! 顺序元数据。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rgpui::tree::TreeState;
use rgpui::*;

use self::context_menu::{ContextMenuState, LinkDialogState, TableInsertDialogState};
use self::find::FindBarState;
use self::tree::DocumentTree;
use crate::components::{
    AxisMarker, CellPosition, TableAxisHighlight, TableAxisKind, TableColumnAlignment, TableModel,
    TableRuntime, UndoKind, cell_to_markdown,
};
use crate::components::{
    Block, BlockKind, BlockRecord, FootnoteDefinitionBinding, FootnoteReferenceLocation,
    FootnoteRegistry, FootnoteResolvedOccurrence, ImageReferenceDefinitions, InlineTextTree,
    LinkReferenceDefinitions,
};
mod attachments;
mod autosave;
#[cfg(all(feature = "gui", not(target_os = "android")))]
pub(crate) use autosave::{SessionStart, begin_session, end_session};
#[cfg(all(feature = "gui", not(target_os = "android")))]
pub(crate) use autosave::{clear_drafts, read_drafts};
mod close;
mod context_menu;
mod derive;
mod document;
mod editor_context;
mod events;
mod file_drop;
mod find;
mod history;
mod image_cache;
mod image_menu;
/// 移动端（Android）专属界面：顶栏、底部工具条与底部弹层。
///
/// 模块在全部平台编译以便桌面侧也能做类型检查，实际只在 Android 渲染路径调用。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) mod mobile;
mod new_document;
mod persistence;
/// 文档读取入口：启动、菜单打开与拖放打开共用同一套 BOM / 编码处理。
pub(crate) use persistence::{read_error_detail, read_markdown_file};
#[cfg(test)]
mod perf;
mod render;
mod scroll_fling;
mod selection;
mod source_map;
mod status_bar;
#[cfg(all(not(feature = "tui"), not(target_os = "android")))]
mod tab_drag;
#[cfg(not(target_os = "android"))]
mod tabs;
#[cfg(not(target_os = "android"))]
pub(crate) use tabs::EditorTabs;
mod table_edit;
#[cfg(not(target_os = "android"))]
mod titlebar_menu;
mod touch_input;
#[cfg(not(target_family = "wasm"))]
mod update;
/// TUI 终端下的 Vim 模态编辑层（仅 TUI 构建启用）。
#[cfg(all(feature = "tui", not(target_os = "android")))]
mod vim;
#[cfg(not(target_os = "android"))]
pub(crate) mod window_order;
/// 测试用：统计右键弹出菜单的构造次数，用于回归“单次右键只弹一层菜单”。
#[cfg(test)]
pub(crate) static MENU_BUILD_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
mod tests;
mod tree;
mod version_history;
mod window_layout;
mod workspace;

/// 每个载入批次构建的根块数量。
///
/// 保持较小批次以让出 UI；实测把批次放大到 256 并不会降低 rgpui 的
/// 实体更新总成本，反而会增加单批工作。
pub(crate) const ROOT_BLOCKS_PER_CHUNK: usize = 32;

/// 单次载入 tick 的时间预算（毫秒）。
///
/// Windows 系统定时器默认约 15.6ms 才传递一次过期，逐批 sleep 会让分批载入
/// 被放大近一个数量级；每个 tick 连续处理批次直到耗尽该预算再让出主线程，
/// 既显著减少 tick 总数，也保证单次更新远小于一帧的预算以维持输入响应。
pub(crate) const DOCUMENT_LOAD_BUDGET_MS: u64 = 8;

/// 大文件加载视图的最短展示时长，确保旋转与呼吸动画能被看见。
///
/// 文档块的构建可能只耗几十毫秒，若一开始构建就立刻渲染正文，动画元素
/// 还没走完一圈就被卸载，用户只会看到一闪而过的静态文本。先展示满这段
/// 时间再开始分块构建，保证动画至少转完一圈。
pub(crate) const MIN_LOADING_DISPLAY: Duration = Duration::from_millis(900);

/// 文档达到该字节数时走分批载入路径：先展示加载视图再分块建树。
pub(crate) const DEFERRED_LOAD_THRESHOLD: usize = 128 * 1024;

use self::workspace::{WorkspaceRename, WorkspaceState};

/// 延迟到有 `Window` 可用时再执行的链接跳转请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingLinkOpen {
    pub(crate) prompt_target: String,
    pub(crate) open_target: String,
}

/// 后台进行中的耗时操作种类，用于渲染进度提示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusyOperation {
    /// 保存文档写盘。
    Saving,
    /// 导出（HTML / PDF / DOCX / EPUB）渲染与写盘。
    Exporting,
    /// 图片上传到图床。
    Uploading,
}

/// 正在分批构建的大型文档；块实体在载入完成前不挂入可编辑树。
struct PendingDocumentLoad {
    lines: Vec<String>,
    next_line: usize,
    root_blocks: Vec<Entity<Block>>,
    /// 已构建内容中最后一个根块是否为列表项。
    ///
    /// 批次边界的空行保留规则依赖上一根块的类型；不携带该上下文会让分批
    /// 构建出的块树与一次完整构建不一致（列表组分隔空行数量漂移）。
    previous_root_is_list_item: bool,
    file_path: Option<PathBuf>,
}

/// 顶层控制器，持有编辑器级状态并把树变更委托给 [`DocumentTree`]。
///
/// 编辑器订阅每个子块发出的 [`BlockEvent`](crate::components::BlockEvent)。
/// 结构变更集中处理，以保持焦点、滚动、脏标记与序列化同步。
pub struct Editor {
    document: DocumentTree,
    table_cells: HashMap<EntityId, CellBinding>,
    /// 编辑器当前呈现的视图。
    pub(crate) view_mode: ViewMode,
    /// 专注模式：隐藏标题栏、工作区、大纲与状态栏，只留正文。
    pub(crate) focus_mode: bool,
    /// 打字机模式：输入时把光标行保持在视口中央。
    pub(crate) typewriter_mode: bool,
    /// 有 [`Window`] 可用时在渲染阶段应用的延迟焦点目标。
    pending_focus: Option<EntityId>,
    active_entity_id: Option<EntityId>,
    pending_scroll_active_block_into_view: bool,
    pending_scroll_recheck_after_layout: bool,
    /// 目标块暂时没有绘制边界时的重试标记：只多等一帧，避免空转重绘。
    scroll_recheck_without_bounds: bool,
    pending_save: bool,
    pending_save_as: bool,
    pending_open_link: Option<PendingLinkOpen>,
    pending_document_load: Option<PendingDocumentLoad>,
    document_loading: bool,
    /// 后台保存/导出操作列表：非空时界面显示进度提示。
    busy_operations: Vec<BusyOperation>,
    /// 顶部临时提示（如复制排版的大小反馈）：(代数, 文案, 是否告警)。
    transient_notice: Option<(u64, String, bool)>,
    /// 临时提示代数：新提示覆盖旧提示后让旧定时器失效。
    notice_generation: u64,
    pending_window_edited: bool,
    pending_window_title_refresh: bool,
    document_dirty: bool,
    file_path: Option<PathBuf>,
    scroll_handle: ScrollHandle,
    last_scroll_viewport_size: Option<Size<Pixels>>,
    /// 上一帧窗口内容视口尺寸：键盘弹出/收起会改变它，需在布局完成后补一帧滚动跟随。
    last_window_viewport_size: Option<Size<Pixels>>,
    /// 上一帧文档树修订号，用于只在结构变化后刷新高度缓存。
    prev_render_tree_revision: Option<u64>,
    /// 按行缓存的占用高度（行高加尾部 gap），以行首块为键。与滚动无关，
    /// 不像原始绘制位置那样随滚动变化，因此按其累加和做窗口化始终正确。
    /// 绘制行时填充；未知行用最小高度估计。
    row_stride_cache: HashMap<EntityId, f32>,
    /// 行高前缀索引，滚动帧只更新新测量行并对数查询窗口边界。
    row_stride_index: window_layout::StrideIndex,
    /// 可复用的渲染行计划；滚动帧不再逐块读取元数据重新分组。
    render_rows_cache: Option<Arc<render::RenderRowsCache>>,
    /// 缓存占用高度时的内容列宽。行在列宽变化时会重排，因此丢弃异宽条目。
    row_stride_width: Option<f32>,
    /// 上一帧挂载区间在滚动容器子节点中的位置。
    prev_mounted_run: Option<MountedRow>,
    close_guard_installed: bool,
    /// 桌面多标签窗口的宿主弱引用；`None` 表示独立窗口根视图（或 Android 单窗编辑器）。
    #[cfg(not(target_os = "android"))]
    pub(crate) tabs_host: Option<WeakEntity<tabs::EditorTabs>>,
    /// 检查/下载更新的状态，同时驱动状态栏进度显示与重复点击门控。
    #[cfg(not(target_family = "wasm"))]
    update_status: rgpui_extra::updater::ui::UpdateStatus,
    /// 发现新版本时的对话框数据；有值时在渲染层挂载更新对话框。
    #[cfg(not(target_family = "wasm"))]
    update_dialog: Option<self::update::UpdateDialogState>,
    show_unsaved_changes_dialog: bool,
    /// 为真时，下次保存成功后关闭窗口。
    pending_close_after_save: bool,
    /// 关闭对话框取消时要恢复的焦点目标。
    close_dialog_restore_focus: Option<EntityId>,
    /// 脏文档新建时是否正显示确认框。
    show_new_document_dialog: bool,
    /// 为真时，下次保存成功后把当前窗口清空为新建空白文档。
    pending_new_document_after_save: bool,
    /// 新建确认框取消/失败时要恢复的焦点目标。
    new_document_restore_focus: Option<EntityId>,
    pending_drop_replace_path: Option<PathBuf>,
    show_drop_replace_dialog: bool,
    pending_drop_replace_after_save: bool,
    drop_replace_restore_focus: Option<EntityId>,
    workspace: WorkspaceState,
    /// 文件树就地重命名会话（输入框在侧栏行内渲染）。
    workspace_rename: Option<WorkspaceRename>,
    /// 工作区大纲 tab 的框架树状态（标题树渲染与交互由此承载）。
    /// 文件树不用框架树（命中框 id 帧内唯一会导致点击错位），改为自己摊平渲染。
    outline_tree_state: Entity<TreeState>,
    /// 从工作区搜索结果打开文档后要定位到的匹配（文档就绪后在渲染侧消费）。
    pending_reveal: Option<PendingReveal>,
    context_menu: Option<ContextMenuState>,
    /// 右键弹出菜单的关闭订阅：菜单期间保持块内选区高亮，关闭后清除。
    context_menu_subscription: Option<Subscription>,
    /// 标题栏当前展开的菜单下标（同一时刻只允许一个）。
    #[cfg(not(target_os = "android"))]
    titlebar_menu_open: Option<usize>,
    /// 展开中的标题栏下拉菜单实体。
    #[cfg(not(target_os = "android"))]
    titlebar_menu_popup: Option<Entity<PopupMenu>>,
    /// 标题栏菜单的关闭订阅（丢弃菜单实体前释放）。
    #[cfg(not(target_os = "android"))]
    titlebar_menu_subscription: Option<Subscription>,
    /// 展开标题栏菜单前的焦点，关闭后归还给文档。
    #[cfg(not(target_os = "android"))]
    titlebar_menu_restore_focus: Option<FocusHandle>,
    /// 标题栏品牌图标是否悬停：悬停时启用流光/呼吸动画，离开后回静态发光以省 CPU。
    #[cfg(all(feature = "gui", not(feature = "tui"), not(target_os = "android")))]
    titlebar_brand_hovered: bool,
    table_insert_dialog: Option<TableInsertDialogState>,
    link_dialog: Option<LinkDialogState>,
    find_bar: Option<FindBarState>,
    table_axis_preview: Option<AxisSelection>,
    table_axis_selection: Option<AxisSelection>,
    cross_block_selection: Option<CrossBlockSelection>,
    cross_block_drag: Option<CrossBlockDrag>,
    /// 拖拽选区的当前指针位置（窗口坐标），供越界自动滚动使用。
    drag_pointer: Option<Point<Pixels>>,
    /// 拖拽期间的自动滚动循环任务（拖拽结束后释放）。
    drag_autoscroll_task: Option<Task<()>>,
    /// 触摸快速滑动（fling）的速度采样与惯性状态。
    scroll_fling: scroll_fling::ScrollFlingState,
    /// 触摸编辑门控：浏览态单击不聚焦、双击进入编辑，聚焦延后到轻点抬手应用。
    touch_edit: touch_input::TouchEditState,
    scrollbar_hovered: bool,
    scrollbar_visible_until: Instant,
    scrollbar_fade_task: Option<Task<()>>,
    /// 挂起的滚动进入视口重试完成后短暂强制重绘（目标块尚无实测
    /// 边界时），让滚动在下一帧落定，而不必等光标闪烁。
    scrollbar_drag: Option<ScrollbarDrag>,
    /// 最近一帧滚动条滑块的触摸命中区（窗口坐标，移动端放宽后的热区），
    /// 用于让触摸落在这里时不参与正文轻点/双击判定。
    scrollbar_hit_bounds: Option<Bounds<Pixels>>,
    undo_history: Vec<UndoEntry>,
    redo_history: Vec<UndoEntry>,
    pending_undo_capture: Option<UndoCapture>,
    last_selection_snapshot: SelectionUndoSnapshot,
    last_stable_source_text: Arc<str>,
    /// 大文档文字输入期间延后刷新全篇历史快照与来源映射。
    stable_snapshot_stale: bool,
    /// 输入停顿后的空闲快照刷新任务：触发时若仍在输入则跳过并等下一帧重排。
    snapshot_refresh_task: Option<Task<()>>,
    /// 自动保存草稿的窗口实例 id（每个编辑器窗口唯一，草稿按 id 落盘）。
    draft_id: String,
    /// 草稿写盘代数：递增后旧任务结果作废。
    draft_generation: u64,
    /// 防抖草稿写盘任务；drop 即取消上一轮排队。
    draft_task: Option<Task<()>>,
    last_document_edit: Option<Instant>,
    history_restore_in_progress: bool,
    /// 上次为引用相关块重建树元数据时的树修订号：纯文本编辑不改变引用元数据
    /// （深度/锚点来自树结构），修订号未变时跳过每键全树重建。
    quote_metadata_revision: u64,
    image_reference_definitions: Arc<ImageReferenceDefinitions>,
    link_reference_definitions: Arc<LinkReferenceDefinitions>,
    footnote_registry: Arc<FootnoteRegistry>,
    /// 整篇文档的标题目录：`[TOC]` 段落渲染用，随文档变更重建。
    toc_entries: Arc<Vec<crate::toc::TocEntry>>,
    /// 序列化文本/源码映射/引用定义的派生缓存，按内容指纹失效。
    derive_cache: RefCell<Option<derive::DerivedDocument>>,
    /// 内容指纹快路：缓存 (全局内容纪元, 树修订号, 指纹)，二者未变时无需逐块扫描。
    fingerprint_cache: Cell<Option<(u64, u64, u64)>>,
    /// 状态栏统计缓存：字数按内容指纹、行列按光标偏移、选中字数按选区指纹失效。
    status_stats_cache: RefCell<Option<status_bar::StatusStats>>,
    /// 本窗口的图片缓存：成功结果按 LRU 限量，失败结果到期后自动重试。
    image_cache: Entity<image_cache::BoundedImageCache>,
    /// 编辑器根容器的焦点句柄。
    ///
    /// 移动端触摸开始会把当前输入框的焦点降级到最外层可聚焦祖先（而非清空），
    /// 返回键映射的 Escape 也沿焦点路径派发；根容器持久化并挂上本句柄，
    /// 触摸失焦后键盘快捷键与返回键才仍能路由到编辑器。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    root_focus: FocusHandle,
    /// 移动端底部弹层当前内容（桌面端恒为 `None`）。
    mobile_sheet: Option<mobile::MobileSheetKind>,
    /// 移动端应用菜单的分级下钻路径：元素为各级菜单项在父级中的下标。
    mobile_menu_path: Vec<usize>,
    /// 移动端阅读模式：正文覆盖只允许滚动的交互层，避免阅读时误触编辑。
    read_mode: bool,
    /// 进入阅读模式前的编辑焦点，切回编辑模式时恢复。
    read_mode_restore_focus: Option<EntityId>,
    /// 移动端软键盘展开时、底部工具条上方的横向图标菜单当前内容。
    mobile_quick_bar: Option<mobile::MobileSheetKind>,
    /// 移动端设置页的 GitHub 镜像源多行输入框（桌面端恒为 `None`）。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    mobile_mirror_input: Option<Entity<rgpui::input_ui::InputState>>,
    /// 当前文档的持久化保存目标 URI（Android SAF）：首次另存成功后记住，
    /// 后续保存直接写回该位置，不再反复弹系统另存对话框；桌面端恒为 `None`。
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    document_uri: Option<String>,
    /// 另存对话框是否正在等待用户选择：防止重复触发弹出多个系统对话框。
    save_prompt_pending: bool,
    /// TUI 终端内路径输入浮层（替代原生文件选择器）。
    #[cfg(all(feature = "tui", not(target_os = "android")))]
    pub(crate) tui_path_prompt: Option<crate::path_prompt::TuiPathPrompt>,
    /// TUI 终端下的 Vim 模态编辑状态。
    #[cfg(all(feature = "tui", not(target_os = "android")))]
    vim: Option<vim::VimState>,
}

/// 从工作区搜索结果打开文档后要定位的匹配。
///
/// 只记录查询词与命中行号，等文档真正就绪后再按当前源码重算匹配区间：
/// 原始文件与规范化后的文档行号可能有微小差异，重算比直接搬运字节偏移可靠。
/// 命中路径用于确认当前文档就是目标，打开失败时不能拿旧查询在别的文档上误定位。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingReveal {
    /// 命中所在的文档路径。
    path: PathBuf,
    query: String,
    /// 原始文件中的 1 基行号。
    line: usize,
    match_case: bool,
    whole_word: bool,
}

/// 表格块与某个单元格编辑器之间的运行时绑定。
#[derive(Clone)]
struct CellBinding {
    table_block: Entity<Block>,
    cell: Entity<Block>,
    position: CellPosition,
}

/// 渲染后原生表格中选中的行或列。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AxisSelection {
    table_block_id: EntityId,
    kind: TableAxisKind,
    index: usize,
}

/// 自定义编辑器滚动条的像素几何。
#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollbarMetrics {
    track_height: f32,
    thumb_height: f32,
    thumb_top: f32,
    max_scroll_y: f32,
}

/// 窗口化结果：要挂载的行区间，以及代替裁掉行的占位高度。
/// `top_h` 是区间上方的占位，`bottom_h` 是文档末尾的占位。
#[derive(Clone, Copy, Debug, PartialEq)]
struct ViewportWindow {
    run_start: usize,
    run_end: usize,
    top_h: f32,
    bottom_h: f32,
    focus_island: Option<FocusHighlight>,
}

/// 一帧挂载区间在滚动容器子节点中的位置，供下一帧按下标读回
/// 实测边界。`child_count` 用于校验映射而非默认可信。
#[derive(Clone, Copy, Debug, PartialEq)]
struct MountedRow {
    row_start: usize,
    row_end: usize,
    child_base: usize,
    child_count: usize,
}

/// 单独挂载的聚焦行（不在主区间内）。它相对主区间的位置由 `row`
/// 决定，`lead_h` 是其上方的占位高度。
#[derive(Clone, Copy, Debug, PartialEq)]
struct FocusHighlight {
    row: usize,
    lead_h: f32,
}

/// 自定义滚动条滑块的活动拖拽会话。
#[derive(Clone, Copy, Debug, PartialEq)]
struct ScrollbarDrag {
    pointer_offset_y: f32,
    track_height: f32,
    thumb_height: f32,
    max_scroll_y: f32,
}

/// 随撤销历史保存的源码模式选区快照。
#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectionUndoSnapshot {
    range: std::ops::Range<usize>,
    reversed: bool,
}

/// 单条撤销历史：源码文本与选区状态。
#[derive(Clone, Debug)]
struct UndoEntry {
    /// 整篇源码快照，内容未变时与派生缓存及其他快照共享同一份内存。
    source_text: Arc<str>,
    selection: SelectionUndoSnapshot,
    timestamp: Instant,
    kind: UndoKind,
}

/// 挂起的撤销捕获，用于合并相邻输入编辑。
#[derive(Clone, Debug)]
struct UndoCapture {
    snapshot: UndoEntry,
    block_version: Option<(EntityId, u64)>,
}

/// 可见块顺序下的跨块选区端点。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CrossBlockSelectionEndpoint {
    pub(super) entity_id: EntityId,
    pub(super) offset: usize,
}

/// 横跨两个可见块端点的编辑器级选区。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CrossBlockSelection {
    pub(super) anchor: CrossBlockSelectionEndpoint,
    pub(super) focus: CrossBlockSelectionEndpoint,
}

/// 创建或扩展跨块选区时的拖拽状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CrossBlockDrag {
    pub(super) anchor: CrossBlockSelectionEndpoint,
}

/// 单个可见块文本区间到规范 Markdown 偏移的映射。
/// 逐字符偏移表用 `Arc` 共享，使整份映射可以廉价克隆进缓存。
#[derive(Clone)]
pub(super) struct SourceMapEntry {
    entity: Entity<Block>,
    full_source_range: std::ops::Range<usize>,
    content_to_source: Arc<Vec<usize>>,
    source_to_content: Arc<Vec<usize>>,
}

/// 编辑器可呈现的两种编辑视图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// 富文本渲染视图：按语义类型为每个块设置样式。
    Rendered,
    /// 纯源码视图：整个 Markdown 文档作为单个原始缓冲区编辑。
    Source,
}

/// Web 下更新检查整体禁用：编辑器不再有更新状态与对话框，这里给出同签名空实现，
/// 让菜单与渲染层可以无条件调用（原生实现在 `editor/update.rs`）。
#[cfg(target_family = "wasm")]
impl Editor {
    #[allow(dead_code)]
    pub(crate) fn update_restart_document_path(&self) -> Option<PathBuf> {
        None
    }

    pub(crate) fn check_for_updates(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}

    pub(crate) fn render_update_dialog_overlay(
        &self,
        _i18n: &crate::i18n::I18nSnapshot,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }
}

impl Editor {
    /// 当前文档对应的磁盘路径（单实例激活、窗口合并列表等场景使用）。
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn document_path(&self) -> Option<&Path> {
        self.file_path.as_deref()
    }

    const UNDO_LIMIT: usize = 200;
    /// 单条历史栈（撤销/重做各自）最多保留的源码字节总量。
    const HISTORY_BYTES_LIMIT: usize = 64 * 1024 * 1024;
    const UNDO_COALESCE_WINDOW: Duration = Duration::from_millis(1_000);

    /// 对话框按钮统一路由：持有实体直接更新。
    ///
    /// 框架 `Dialog` 的构建闭包只有 `&mut App`，拿不到实体上下文；
    /// 但按钮点击发生在事件派发中，此时窗口正被 `take`，
    /// `downcast` + `WindowHandle::update` 必失败（app_menu 的 F12 教训），
    /// 故调用方在有 `Context` 处取出实体并在此直连更新。
    pub(super) fn dialog_button_click(
        editor: Entity<Self>,
        op: fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>),
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
        move |event, window, cx| {
            editor.update(cx, |editor, cx| {
                op(editor, event, window, cx);
            });
        }
    }

    /// 从 Markdown 文本构造编辑器（含文件路径）。
    pub fn from_markdown(
        cx: &mut Context<Self>,
        markdown: String,
        file_path: Option<PathBuf>,
    ) -> Self {
        let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
        let mut roots = Self::build_root_blocks_from_markdown(cx, &normalized);
        if roots.is_empty() {
            roots.push(Self::new_block(cx, BlockRecord::paragraph(String::new())));
        }

        let outline_tree_state = cx.new(|cx| TreeState::new(cx));
        let image_cache = cx.new(|_cx| image_cache::BoundedImageCache::new());
        #[cfg(target_os = "android")]
        let document_uri = file_path
            .as_deref()
            .and_then(crate::android_paths::document_uri_for_path);
        #[cfg(not(target_os = "android"))]
        let document_uri = None;

        let mut document = DocumentTree::new(roots);
        document.rebuild_metadata_and_snapshot(cx);
        let mut editor = Self {
            document,
            table_cells: HashMap::new(),
            view_mode: ViewMode::Rendered,
            focus_mode: false,
            typewriter_mode: false,
            pending_focus: None,
            active_entity_id: None,
            pending_scroll_active_block_into_view: true,
            pending_scroll_recheck_after_layout: true,
            scroll_recheck_without_bounds: false,
            pending_save: false,
            pending_save_as: false,
            pending_open_link: None,
            pending_document_load: None,
            document_loading: false,
            busy_operations: Vec::new(),
            transient_notice: None,
            notice_generation: 0,
            pending_window_edited: false,
            pending_window_title_refresh: false,
            document_dirty: false,
            file_path,
            scroll_handle: ScrollHandle::new(),
            last_scroll_viewport_size: None,
            last_window_viewport_size: None,
            prev_render_tree_revision: None,
            row_stride_cache: HashMap::new(),
            row_stride_index: window_layout::StrideIndex::default(),
            render_rows_cache: None,
            row_stride_width: None,
            prev_mounted_run: None,
            close_guard_installed: false,
            #[cfg(not(target_os = "android"))]
            tabs_host: None,
            #[cfg(not(target_family = "wasm"))]
            update_status: rgpui_extra::updater::ui::UpdateStatus::default(),
            #[cfg(not(target_family = "wasm"))]
            update_dialog: None,
            show_unsaved_changes_dialog: false,
            pending_close_after_save: false,
            close_dialog_restore_focus: None,
            show_new_document_dialog: false,
            pending_new_document_after_save: false,
            new_document_restore_focus: None,
            pending_drop_replace_path: None,
            show_drop_replace_dialog: false,
            pending_drop_replace_after_save: false,
            drop_replace_restore_focus: None,
            workspace: WorkspaceState::default(),
            workspace_rename: None,
            outline_tree_state: outline_tree_state.clone(),
            pending_reveal: None,
            context_menu: None,
            context_menu_subscription: None,
            #[cfg(not(target_os = "android"))]
            titlebar_menu_open: None,
            #[cfg(not(target_os = "android"))]
            titlebar_menu_popup: None,
            #[cfg(not(target_os = "android"))]
            titlebar_menu_subscription: None,
            #[cfg(not(target_os = "android"))]
            titlebar_menu_restore_focus: None,
            #[cfg(all(feature = "gui", not(feature = "tui"), not(target_os = "android")))]
            titlebar_brand_hovered: false,
            table_insert_dialog: None,
            link_dialog: None,
            find_bar: None,
            table_axis_preview: None,
            table_axis_selection: None,
            cross_block_selection: None,
            cross_block_drag: None,
            drag_pointer: None,
            drag_autoscroll_task: None,
            scroll_fling: scroll_fling::ScrollFlingState::default(),
            touch_edit: touch_input::TouchEditState::default(),
            scrollbar_hovered: false,
            scrollbar_visible_until: Instant::now(),
            scrollbar_fade_task: None,
            scrollbar_drag: None,
            scrollbar_hit_bounds: None,
            undo_history: Vec::new(),
            redo_history: Vec::new(),
            pending_undo_capture: None,
            last_selection_snapshot: Self::empty_selection_snapshot(),
            last_stable_source_text: Arc::from(normalized),
            stable_snapshot_stale: false,
            snapshot_refresh_task: None,
            draft_id: uuid::Uuid::new_v4().to_string(),
            draft_generation: 0,
            draft_task: None,
            last_document_edit: None,
            history_restore_in_progress: false,
            quote_metadata_revision: 0,
            image_reference_definitions: Arc::default(),
            link_reference_definitions: Arc::default(),
            footnote_registry: Arc::default(),
            toc_entries: Arc::default(),
            derive_cache: RefCell::new(None),
            fingerprint_cache: Cell::new(None),
            status_stats_cache: RefCell::new(None),
            image_cache,
            root_focus: cx.focus_handle(),
            mobile_sheet: None,
            mobile_menu_path: Vec::new(),
            read_mode: false,
            read_mode_restore_focus: None,
            mobile_quick_bar: None,
            mobile_mirror_input: None,
            document_uri,
            save_prompt_pending: false,
            #[cfg(all(feature = "tui", not(target_os = "android")))]
            tui_path_prompt: None,
            #[cfg(all(feature = "tui", not(target_os = "android")))]
            vim: Some(vim::VimState::new(cx)),
        };
        // TUI 单测直接模拟普通键入；Vim 默认 Normal 模式会拦截字母键，
        // 故测试构造的编辑器先关闭 Vim（Vim 自身逻辑由 vim.rs 单测覆盖）。
        #[cfg(all(test, feature = "tui", not(target_os = "android")))]
        if let Some(vim) = editor.vim.as_mut() {
            vim.enabled = false;
        }
        editor.rebuild_table_runtimes(cx);
        editor.rebuild_image_runtimes(cx);
        cx.subscribe(&outline_tree_state, Self::on_outline_tree_event)
            .detach();
        // 文档以 Mermaid 图开头时先展示图表预览，避免启动后自动进入源码编辑态。
        // Android 启动时不自动聚焦首块：否则系统软键盘会立刻弹出盖住半屏文档。
        editor.pending_focus = if cfg!(target_os = "android") {
            None
        } else {
            editor.first_focusable_entity_id(cx).filter(|entity_id| {
                editor
                    .focusable_entity_by_id(*entity_id)
                    .is_some_and(|block| block.read(cx).kind() != BlockKind::MermaidBlock)
            })
        };
        editor.active_entity_id = editor.pending_focus;
        // 常规构造保留稳定快照初始化；大文档窗口先构造轻量占位符，成本很低。
        editor.refresh_stable_document_snapshot(cx);
        editor
    }

    /// 登记一个后台耗时操作并刷新进度提示。
    pub(super) fn begin_busy(&mut self, operation: BusyOperation, cx: &mut Context<Self>) {
        self.busy_operations.push(operation);
        cx.notify();
    }

    /// 弹出一条自动消失的顶部临时提示（几秒后清除，不阻塞交互）。
    pub(super) fn show_transient_notice(
        &mut self,
        text: String,
        warning: bool,
        cx: &mut Context<Self>,
    ) {
        self.notice_generation = self.notice_generation.wrapping_add(1);
        let generation = self.notice_generation;
        self.transient_notice = Some((generation, text, warning));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(4500))
                .await;
            let _ = this.update(cx, |editor, cx| {
                if editor.notice_generation == generation {
                    editor.transient_notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 结束后台耗时操作并刷新进度提示。
    pub(super) fn end_busy(&mut self, operation: BusyOperation, cx: &mut Context<Self>) {
        if let Some(index) = self
            .busy_operations
            .iter()
            .position(|item| *item == operation)
        {
            self.busy_operations.remove(index);
            cx.notify();
        }
    }

    /// 是否有保存写盘正在后台进行。
    pub(super) fn is_saving(&self) -> bool {
        self.busy_operations.contains(&BusyOperation::Saving)
    }

    /// 是否正显示 TUI 终端内模态浮层（路径输入）。
    pub(crate) fn has_tui_modal_prompt(&self) -> bool {
        #[cfg(all(feature = "tui", not(target_os = "android")))]
        {
            self.tui_path_prompt.is_some()
        }
        #[cfg(not(all(feature = "tui", not(target_os = "android"))))]
        {
            false
        }
    }

    /// 启动/打开文件时先出窗显示加载态，再在后台读取文件后载入文档。
    ///
    /// 读盘与建块都不再挡在首帧之前；读取失败时保留空文档并在窗口弹窗说明。
    pub(crate) fn load_document_from_path_async(
        &mut self,
        path: PathBuf,
        window_handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        self.document_loading = true;
        cx.notify();
        let editor = cx.entity().downgrade();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |_this, cx| {
            let read_path = path.clone();
            let result = executor
                .spawn(async move { read_markdown_file(&read_path) })
                .await;
            let markdown = match result {
                Ok(markdown) => markdown,
                Err(err) => {
                    let _ = editor.update(cx, |this, cx| {
                        this.document_loading = false;
                        cx.notify();
                    });
                    cx.update(|cx| {
                        crate::app_menu::show_read_failure_prompt(
                            Some(window_handle),
                            &path,
                            &err,
                            cx,
                        );
                    });
                    return;
                }
            };
            let load_path = path.clone();
            let _ = editor.update(cx, move |this, cx| {
                if markdown.len() >= DEFERRED_LOAD_THRESHOLD {
                    this.defer_large_document_load(markdown, Some(load_path), cx);
                } else {
                    this.replace_document_from_markdown(markdown, Some(load_path), cx);
                    // 记录实际生效的路径（Android 私有副本等），保证重启恢复命中同一份。
                    if let Some(effective) = this.file_path.clone() {
                        crate::app_menu::record_recent_file_from_editor(&effective, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// 延后载入大型文档，先让窗口显示可见的加载提示并完成首帧。
    pub(crate) fn defer_large_document_load(
        &mut self,
        markdown: String,
        file_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.document_loading = true;
        // 立即重绘，让加载动画在窗口首帧就出现，而不是等 100ms 后才显形。
        cx.notify();
        let editor = cx.entity().downgrade();
        cx.spawn(async move |_this, cx| {
            // 先展示满一个动画周期再开始构建块：加载本身可能只要几十毫秒，
            // 太早切回正文会让 Spinner 与呼吸动画几乎没有可见的转动。
            cx.background_executor().timer(MIN_LOADING_DISPLAY).await;
            if editor
                .update(cx, move |this, cx| {
                    this.begin_pending_document_load(markdown, file_path, cx);
                })
                .is_err()
            {
                return;
            }

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(2))
                    .await;
                let finished = editor
                    .update(cx, |this, cx| {
                        // Windows 默认定时器粒度约 15.6ms，逐批等待会把 2ms 批间隔
                        // 放大近一个数量级（万级块文档载入实测 4.4s）。改为按时间
                        // 预算在一次更新里连续处理多个批次再让出主线程，tick 数
                        // 随预算成倍减少，UI 仍保持可响应。
                        let budget_start = Instant::now();
                        let mut finished = false;
                        while !finished
                            && budget_start.elapsed()
                                < Duration::from_millis(DOCUMENT_LOAD_BUDGET_MS)
                        {
                            finished = this.load_next_document_chunk(cx);
                        }
                        finished
                    })
                    .unwrap_or(true);
                if finished {
                    break;
                }
            }
        })
        .detach();
    }

    /// 切分大型文档并开始分批构造块；未完成前只展示加载占位块。
    fn begin_pending_document_load(
        &mut self,
        markdown: String,
        file_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
        self.pending_document_load = Some(PendingDocumentLoad {
            lines: normalized.split('\n').map(ToOwned::to_owned).collect(),
            next_line: 0,
            root_blocks: Vec::new(),
            previous_root_is_list_item: false,
            file_path,
        });
        self.pending_focus = None;
        self.active_entity_id = None;
        cx.notify();
    }

    /// 在一次 UI 更新中解析有限数量的根块，返回是否已全部载入。
    fn load_next_document_chunk(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pending) = self.pending_document_load.as_ref() else {
            return true;
        };
        let (blocks, next_line) = Self::build_root_blocks_chunk(
            cx,
            &pending.lines,
            pending.next_line,
            ROOT_BLOCKS_PER_CHUNK,
            pending.previous_root_is_list_item,
        );
        let is_complete = next_line >= pending.lines.len();

        let pending = self
            .pending_document_load
            .as_mut()
            .expect("载入任务在同一实体更新中保持存在");
        pending.root_blocks.extend(blocks);
        pending.next_line = next_line;
        if let Some(last) = pending.root_blocks.last() {
            pending.previous_root_is_list_item = last.read(cx).kind().is_list_item();
        }
        if !is_complete {
            return false;
        }

        let pending = self
            .pending_document_load
            .take()
            .expect("已完成任务应仍存在");
        let source = pending.lines.join("\n");
        self.replace_document_from_root_blocks(
            pending.root_blocks,
            pending.file_path,
            Arc::from(source),
            cx,
        );
        // 大型文档分批载入完成后再记最近文件，确保记录的是最终生效的路径。
        if let Some(effective) = self.file_path.clone() {
            crate::app_menu::record_recent_file_from_editor(&effective, cx);
        }
        true
    }
}
