//! Presentation copy for the bounded settings trees shared by Web and TUI.

use agena_plugin_host::sdk::{PluginManifest, SettingsNode, SettingsNodeKind};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

static CATALOGS: LazyLock<BTreeMap<String, BTreeMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/plugin-settings.json"))
        .expect("bundled settings translations must be valid JSON")
});

/// Populates `manifest.translations` with localized settings titles,
/// descriptions, and choice labels from the bundled settings translation
/// catalogs without modifying the canonical settings contract.
pub fn localize_settings_docs(manifest: &mut PluginManifest) {
    let Some(contract) = &manifest.settings else {
        return;
    };
    let mut copy = BTreeSet::new();
    collect_presentation_copy(&contract.root, &mut copy);
    copy.retain(|text| !text.trim().is_empty());
    for (locale, catalog) in CATALOGS.iter() {
        let mut matches = copy.iter().filter_map(|&source| {
            catalog
                .get(source)
                .map(|text| (source.to_owned(), text.clone()))
        });
        if let Some(first) = matches.next() {
            manifest
                .translations
                .entry(locale.clone())
                .or_default()
                .settings
                .extend(std::iter::once(first).chain(matches));
        }
    }
}

fn collect_presentation_copy<'a>(node: &'a SettingsNode, copy: &mut BTreeSet<&'a str>) {
    copy.extend([node.title.as_str(), node.description.as_str()]);
    match &node.kind {
        SettingsNodeKind::Object { fields } => {
            for field in fields {
                collect_presentation_copy(field, copy);
            }
        }
        SettingsNodeKind::List { item } | SettingsNodeKind::Record { value: item } => {
            collect_presentation_copy(item, copy);
        }
        SettingsNodeKind::Choice { options } | SettingsNodeKind::MultiChoice { options } => {
            for option in options {
                copy.extend([option.title.as_str(), option.description.as_str()]);
            }
        }
        SettingsNodeKind::TaggedVariant { variants, .. } => {
            for variant in variants {
                copy.extend([variant.title.as_str(), variant.description.as_str()]);
                for field in &variant.fields {
                    collect_presentation_copy(field, copy);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_plugin_host::sdk::{PluginManifestTranslation, SettingsContract};
    use serde_json::json;

    #[test]
    fn settings_with_no_matching_presentation_copy_create_no_locales() {
        let mut manifest = PluginManifest::new("test", "settings", "1.0.0");
        manifest.settings = Some(SettingsContract::empty_object("Fixture-only title", ""));
        let authored = PluginManifestTranslation {
            summary: Some("Résumé".into()),
            ..Default::default()
        };
        manifest
            .translations
            .insert("fr-FR".into(), authored.clone());

        localize_settings_docs(&mut manifest);

        assert_eq!(
            manifest.translations,
            BTreeMap::from([("fr-FR".into(), authored)])
        );
    }

    #[test]
    fn settings_overlay_collects_nested_choice_copy_without_changing_the_contract() {
        let mut manifest = PluginManifest::new("test", "settings", "1.0.0");
        let contract = SettingsContract::new(serde_json::from_value(json!({
            "id": "root", "path": "", "title": "Fixture-only title", "kind": "object",
            "fields": [{"id": "auth", "path": "/auth", "title": "Fixture-only choice", "kind": "choice",
                "options": [{"id": "env", "value": "env", "title": "API Key Env"}]}]
        })).unwrap());
        manifest.settings = Some(contract.clone());
        manifest
            .translations
            .entry("zh-CN".into())
            .or_default()
            .help = Some("已有说明".into());

        localize_settings_docs(&mut manifest);

        assert_eq!(manifest.settings, Some(contract));
        let translation = &manifest.translations["zh-CN"];
        assert_eq!(translation.help.as_deref(), Some("已有说明"));
        assert_eq!(
            translation.settings,
            BTreeMap::from([("API Key Env".into(), "API 密钥环境变量".into())])
        );
    }
}
