pub use rumark_core::i18n::*;

use rgpui::App;
use std::path::Path;

/// 以指定默认语言安装到全局状态，并加载系统目录中的自定义语言包。
pub fn init_with_language_id(cx: &mut App, language_id: &str) {
    rumark_core::i18n::I18nManager::init_with_language_id(cx, "en-US");
    load_custom_language_packs_from_system(cx);
    let _ = cx
        .global_mut::<rumark_core::i18n::I18nManager>()
        .set_language_by_id(language_id);
}

/// 从系统配置目录加载自定义语言包。
pub fn load_custom_language_packs_from_system(cx: &mut App) {
    let Ok(dirs) = crate::config::RumarkConfigDirs::from_system() else {
        return;
    };
    let _ = load_custom_languages_from_dirs(cx, &dirs);
}

/// 导入用户语言包（按规范命名复制到本地）。
pub fn load_language_config(
    manager: &mut rumark_core::i18n::I18nManager,
    path: impl AsRef<Path>,
) -> anyhow::Result<String> {
    let dirs = crate::config::RumarkConfigDirs::from_system()?;
    import_language_config_with_dirs(manager, path, &dirs)
}

fn import_language_config_with_dirs(
    manager: &mut rumark_core::i18n::I18nManager,
    path: impl AsRef<Path>,
    dirs: &crate::config::RumarkConfigDirs,
) -> anyhow::Result<String> {
    let raw = crate::config::read_json_or_jsonc(path.as_ref())?;
    let (id, name, strings, normalized) = rumark_core::i18n::custom_language_pack_from_value(raw)?;
    let file_name = format!("{}.json", crate::config::sanitize_config_stem(&id));
    let languages_dir = dirs.languages_dir();
    crate::atomic_file::write_text(
        &languages_dir.join(file_name),
        &serde_json::to_string_pretty(&normalized)?,
    )?;
    manager.apply_custom_map(&id, &name, strings);
    manager.set_language_by_id(&id);
    Ok(id)
}

fn load_custom_languages_from_dirs(
    cx: &mut App,
    dirs: &crate::config::RumarkConfigDirs,
) -> anyhow::Result<()> {
    let languages_dir = dirs.languages_dir();
    if !languages_dir.exists() {
        return Ok(());
    }

    let mut loaded = Vec::new();
    for entry in std::fs::read_dir(&languages_dir)? {
        let path = entry?.path();
        if path.is_file()
            && let Ok((id, name, strings, _)) = crate::config::read_json_or_jsonc(&path)
                .and_then(rumark_core::i18n::custom_language_pack_from_value)
        {
            loaded.push((id, name, strings));
        }
    }
    loaded.sort_by(|left, right| left.1.cmp(&right.1).then(left.0.cmp(&right.0)));
    let manager = cx.global_mut::<rumark_core::i18n::I18nManager>();
    for (id, name, strings) in loaded {
        manager.apply_custom_map(&id, &name, strings);
    }
    Ok(())
}
