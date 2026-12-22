//! 编辑区排版偏好：内容宽度比例、行距与正文字号。
//!
//! 桌面偏好窗口与 Web 外观面板共用同一组取值范围与收敛规则。
//! 运行时值放在进程级原子变量里，渲染路径（文字行高、居中列宽）直接读取，
//! 不必把偏好沿着组件树层层透传；桌面在 [`crate::config::EditorSettings`] 初始化
//! 与保存时同步，Web 在加载本地偏好与拖动滑块时同步。

// Web 端只使用偏好结构与收敛规则，运行时原子变量仅桌面渲染路径读取。
#![cfg_attr(target_family = "wasm", allow(dead_code))]

use std::sync::atomic::{AtomicU32, Ordering};

/// 内容宽度比例下限（相对默认列宽）。
pub const CONTENT_WIDTH_SCALE_MIN: f32 = 0.6;
/// 内容宽度比例上限（相对默认列宽）。
pub const CONTENT_WIDTH_SCALE_MAX: f32 = 1.4;
/// 内容宽度比例默认值（保持原有版式）。
pub const CONTENT_WIDTH_SCALE_DEFAULT: f32 = 1.0;
/// 内容宽度比例滑块步长。
pub const CONTENT_WIDTH_SCALE_STEP: f32 = 0.05;

/// 行距下限。
pub const LINE_HEIGHT_MIN: f32 = 1.2;
/// 行距上限。
pub const LINE_HEIGHT_MAX: f32 = 2.4;
/// 桌面端默认行距（与 `ThemeTypography::DEFAULT.text_line_height` 一致）。
pub const LINE_HEIGHT_DEFAULT: f32 = 1.6;
/// 行距滑块步长。
pub const LINE_HEIGHT_STEP: f32 = 0.05;

/// 正文字号下限（px）。
pub const FONT_SIZE_MIN: f32 = 12.0;
/// 正文字号上限（px）。
pub const FONT_SIZE_MAX: f32 = 22.0;
/// 桌面端默认正文字号（与 `ThemeTypography::DEFAULT.text_size` 一致）。
pub const FONT_SIZE_DEFAULT: f32 = 17.0;
/// 正文字号滑块步长（px）。
pub const FONT_SIZE_STEP: f32 = 0.5;

/// 编辑区排版偏好。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorLayoutPreferences {
    /// 编辑区内容宽度比例（默认 1.0，即沿用原自适应列宽 / 820px）。
    pub content_width_scale: f32,
    /// 正文行距倍数。
    pub line_height: f32,
    /// 正文字号（px，标题与代码字号按同比例缩放）。
    pub font_size: f32,
}

impl Default for EditorLayoutPreferences {
    /// 返回默认排版偏好。
    fn default() -> Self {
        Self {
            content_width_scale: CONTENT_WIDTH_SCALE_DEFAULT,
            line_height: LINE_HEIGHT_DEFAULT,
            font_size: FONT_SIZE_DEFAULT,
        }
    }
}

impl EditorLayoutPreferences {
    /// 默认排版偏好常量。
    pub const DEFAULT: Self = Self {
        content_width_scale: CONTENT_WIDTH_SCALE_DEFAULT,
        line_height: LINE_HEIGHT_DEFAULT,
        font_size: FONT_SIZE_DEFAULT,
    };

    /// 把数值收敛到合法范围；非有限值回退到 `fallback`。
    ///
    /// `fallback` 自身也会先收敛，避免外部传入非法默认值。
    pub fn sanitized_or(self, fallback: Self) -> Self {
        let fallback = Self {
            content_width_scale: sanitize(
                fallback.content_width_scale,
                CONTENT_WIDTH_SCALE_MIN,
                CONTENT_WIDTH_SCALE_MAX,
                CONTENT_WIDTH_SCALE_DEFAULT,
            ),
            line_height: sanitize(
                fallback.line_height,
                LINE_HEIGHT_MIN,
                LINE_HEIGHT_MAX,
                LINE_HEIGHT_DEFAULT,
            ),
            font_size: sanitize(
                fallback.font_size,
                FONT_SIZE_MIN,
                FONT_SIZE_MAX,
                FONT_SIZE_DEFAULT,
            ),
        };
        Self {
            content_width_scale: sanitize(
                self.content_width_scale,
                CONTENT_WIDTH_SCALE_MIN,
                CONTENT_WIDTH_SCALE_MAX,
                fallback.content_width_scale,
            ),
            line_height: sanitize(
                self.line_height,
                LINE_HEIGHT_MIN,
                LINE_HEIGHT_MAX,
                fallback.line_height,
            ),
            font_size: sanitize(
                self.font_size,
                FONT_SIZE_MIN,
                FONT_SIZE_MAX,
                fallback.font_size,
            ),
        }
    }

    /// 按默认值收敛非法输入。
    pub fn sanitized(self) -> Self {
        self.sanitized_or(Self::DEFAULT)
    }
}

/// 单值收敛：有限值夹到范围，非有限值取回退值（同样夹到范围）。
fn sanitize(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    }
}

/// 当前内容宽度比例（原子存储，默认 1.0）。
static CONTENT_WIDTH_SCALE_BITS: AtomicU32 =
    AtomicU32::new(f32::to_bits(CONTENT_WIDTH_SCALE_DEFAULT));
/// 当前正文行距（原子存储，默认 1.6）。
static LINE_HEIGHT_BITS: AtomicU32 = AtomicU32::new(f32::to_bits(LINE_HEIGHT_DEFAULT));
/// 当前正文字号（原子存储，默认 17px）。
static FONT_SIZE_BITS: AtomicU32 = AtomicU32::new(f32::to_bits(FONT_SIZE_DEFAULT));

/// 读取当前生效的排版偏好。
pub fn current() -> EditorLayoutPreferences {
    EditorLayoutPreferences {
        content_width_scale: content_width_scale(),
        line_height: line_height(),
        font_size: font_size(),
    }
}

/// 写入当前生效的排版偏好（非法值按默认值收敛）。
pub fn set_current(preferences: EditorLayoutPreferences) {
    let preferences = preferences.sanitized();
    CONTENT_WIDTH_SCALE_BITS.store(
        f32::to_bits(preferences.content_width_scale),
        Ordering::Relaxed,
    );
    LINE_HEIGHT_BITS.store(f32::to_bits(preferences.line_height), Ordering::Relaxed);
    FONT_SIZE_BITS.store(f32::to_bits(preferences.font_size), Ordering::Relaxed);
}

/// 当前内容宽度比例。
pub fn content_width_scale() -> f32 {
    f32::from_bits(CONTENT_WIDTH_SCALE_BITS.load(Ordering::Relaxed))
}

/// 当前正文行距。
pub fn line_height() -> f32 {
    f32::from_bits(LINE_HEIGHT_BITS.load(Ordering::Relaxed))
}

/// 当前正文字号（px）。
pub fn font_size() -> f32 {
    f32::from_bits(FONT_SIZE_BITS.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_documented_ranges() {
        let defaults = EditorLayoutPreferences::default();
        assert_eq!(defaults.content_width_scale, 1.0);
        assert_eq!(defaults.line_height, 1.6);
        assert_eq!(defaults.font_size, 17.0);
        assert!(CONTENT_WIDTH_SCALE_MIN < defaults.content_width_scale);
        assert!(defaults.content_width_scale < CONTENT_WIDTH_SCALE_MAX);
        assert!(LINE_HEIGHT_MIN < defaults.line_height);
        assert!(defaults.line_height < LINE_HEIGHT_MAX);
        assert!(FONT_SIZE_MIN < defaults.font_size);
        assert!(defaults.font_size < FONT_SIZE_MAX);
    }

    #[test]
    fn sanitize_clamps_out_of_range_values() {
        let low = EditorLayoutPreferences {
            content_width_scale: 0.1,
            line_height: 0.5,
            font_size: 4.0,
        }
        .sanitized();
        assert_eq!(low.content_width_scale, CONTENT_WIDTH_SCALE_MIN);
        assert_eq!(low.line_height, LINE_HEIGHT_MIN);
        assert_eq!(low.font_size, FONT_SIZE_MIN);

        let high = EditorLayoutPreferences {
            content_width_scale: 9.0,
            line_height: 5.0,
            font_size: 80.0,
        }
        .sanitized();
        assert_eq!(high.content_width_scale, CONTENT_WIDTH_SCALE_MAX);
        assert_eq!(high.line_height, LINE_HEIGHT_MAX);
        assert_eq!(high.font_size, FONT_SIZE_MAX);
    }

    #[test]
    fn sanitize_replaces_non_finite_values_with_fallback() {
        let base = EditorLayoutPreferences {
            content_width_scale: 1.0,
            line_height: 1.75,
            font_size: 15.0,
        };
        let broken = EditorLayoutPreferences {
            content_width_scale: f32::NAN,
            line_height: f32::INFINITY,
            font_size: f32::NAN,
        };
        let fixed = broken.sanitized_or(base);
        assert_eq!(fixed.content_width_scale, base.content_width_scale);
        assert_eq!(fixed.line_height, base.line_height);
        assert_eq!(fixed.font_size, base.font_size);
    }

    #[test]
    fn runtime_value_roundtrips_and_rejects_invalid_input() {
        let previous = current();
        set_current(EditorLayoutPreferences {
            content_width_scale: 1.25,
            line_height: 2.0,
            font_size: 19.5,
        });
        assert_eq!(content_width_scale(), 1.25);
        assert_eq!(line_height(), 2.0);
        assert_eq!(font_size(), 19.5);

        set_current(EditorLayoutPreferences {
            content_width_scale: f32::NAN,
            line_height: 99.0,
            font_size: f32::NAN,
        });
        assert_eq!(content_width_scale(), 1.0);
        assert_eq!(line_height(), LINE_HEIGHT_MAX);
        assert_eq!(font_size(), FONT_SIZE_DEFAULT);
        set_current(previous);
    }
}
