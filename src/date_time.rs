//! 无第三方依赖的 UTC 时间换算：EPUB 时间戳与博客 Front Matter 日期共用。

// Web 端暂不使用（发布与 EPUB 导出都只在桌面 / Android 编译）。
#![cfg_attr(target_family = "wasm", allow(dead_code))]

/// 自 1970-01-01 起的天数转公历日期（Howard Hinnant 的 civil_from_days）。
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// 当前 Unix 毫秒时间。
///
/// wasm32-unknown-unknown 没有系统时钟（`SystemTime::now` 会 panic），
/// 浏览器里改用 JS 的 `Date.now()`。
fn now_millis() -> u64 {
    #[cfg(target_family = "wasm")]
    {
        js_sys::Date::now().max(0.0) as u64
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// 当前 UTC 时间：(年, 月, 日, 时, 分, 秒)。
pub(crate) fn utc_now() -> (i64, u32, u32, u32, u32, u32) {
    let secs = now_millis() / 1000;
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        (rest / 3600) as u32,
        ((rest % 3600) / 60) as u32,
        (rest % 60) as u32,
    )
}

/// EPUB 要求的 `dcterms:modified` 时间戳（`YYYY-MM-DDTHH:MM:SSZ`）。
#[cfg(feature = "export-epub")]
pub(crate) fn utc_timestamp() -> String {
    let (year, month, day, hour, minute, second) = utc_now();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// 博客 Front Matter 用的当天日期（`YYYY-MM-DD`）。
pub(crate) fn today_utc() -> String {
    let (year, month, day, ..) = utc_now();
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::civil_from_days;

    #[test]
    fn civil_dates_cover_epoch_and_leap_years() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(20_697), (2026, 9, 1));
    }
}
