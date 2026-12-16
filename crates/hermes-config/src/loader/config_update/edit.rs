//! Optimistic edits for interactive commands. Never hold the profile lock
//! across a prompt, a network operation or an async suspension.
use super::{
    editable_config, io_to_config_error, model_policy, resolve_profile, save_selection, snapshot,
    target_parent, validate_user_config_value, yaml_to_config_error, ConfigError, GatewayConfig,
    NoFollowRead, Path, PathBuf, Update, Value,
};

/// A read of the user layer only. The handle distinguishes a file replacement
/// even when a new file at the same path has byte-identical contents.
pub struct UserConfigEdit {
    path: PathBuf,
    target: Option<PathBuf>,
    before: Option<NoFollowRead>,
}

impl UserConfigEdit {
    /// Read the editable settings without creating a profile or a lock file.
    pub fn open(path: &Path) -> Result<(GatewayConfig, Self), ConfigError> {
        let path = std::path::absolute(path).map_err(io_to_config_error)?;
        let target = target_parent(&path)
            .try_exists()
            .map_err(io_to_config_error)?
            .then(|| resolve_profile(&path))
            .transpose()?;
        let before = target.as_deref().map(snapshot).transpose()?.flatten();
        let text = before.as_ref().map_or("", |read| &read.content);
        let config = validate_user_config_value(&editable_config(&path, text)?)?;
        Ok((
            config,
            Self {
                path,
                target,
                before,
            },
        ))
    }

    /// Apply only the fields the caller edited. A concurrent edit must be
    /// re-read, never silently overwritten by the earlier typed settings.
    pub fn save(self, edited: &GatewayConfig) -> Result<(), ConfigError> {
        let (update, mut root) = Update::open(&self.path)?;
        if self.target.as_ref().is_some_and(|t| t != &update.target)
            || !update.matches(self.before.as_ref())
        {
            return Err(ConfigError::MergeConflict(
                "profile changed since it was read, reload and try again".into(),
            ));
        }
        // The update holds its own handle. Without POSIX rename semantics
        // (FAT, SMB) a second one would stop the rename over this file.
        drop(self.before);

        let original = validate_user_config_value(&root)?;
        let model_changed = original.model != edited.model;
        let changed =
            patch_settings(&mut root, original, edited.clone())? || update.before.is_none();
        if model_changed {
            let selection = edited.model.as_deref().ok_or_else(|| {
                ConfigError::ValidationError("a profile edit must specify a model".into())
            })?;
            let managed = model_policy()?;
            let unqualified = !selection.contains(':')
                && managed.as_ref().is_none_or(|m| m.get("model").is_none());
            if unqualified {
                super::model::clear_explicit_provider(&mut root)?;
            }
            return save_selection(
                update,
                root,
                selection,
                managed.as_ref(),
                changed || unqualified,
            )
            .map(drop);
        }
        update.save(&root, changed)
    }
}

fn patch_settings(
    root: &mut Value,
    mut original: GatewayConfig,
    mut desired: GatewayConfig,
) -> Result<bool, ConfigError> {
    original.model = None;
    desired.model = None;
    original.home_dir = None;
    desired.home_dir = None;
    super::super::normalize_provider_secrets(&mut desired);
    check_provider_routes(&original, &desired)?;
    let old = serde_yaml::to_value(original).map_err(yaml_to_config_error)?;
    let mut new = serde_yaml::to_value(desired).map_err(yaml_to_config_error)?;
    let platforms_changed = old.get("platforms") != new.get("platforms");
    if let Some(map) = root.as_mapping_mut().filter(|_| platforms_changed) {
        crate::python_yaml_compat::lift_root_platform_blocks(map, |name| {
            old["platforms"].get(name) != new["platforms"].get(name)
        });
    }
    if old.get("mcp_servers") != new.get("mcp_servers") {
        preserve_servers(root, &old, &mut new);
    }
    apply_changes(root, &old, &new)?;
    check_aliases(root, &old, &new)?;
    Ok(old != new)
}

// A server redefinition replaces its connection settings, including headers.
// An untouched server keeps its raw entry even when sorting moved its row.
fn preserve_servers(root: &Value, old: &Value, new: &mut Value) {
    let (Some(raw), Some(before), Some(rows)) = (
        root.get("mcp_servers").and_then(Value::as_sequence),
        old.get("mcp_servers").and_then(Value::as_sequence),
        new.get_mut("mcp_servers").and_then(Value::as_sequence_mut),
    ) else {
        return;
    };
    let mut remaining: Vec<_> = before.iter().zip(raw).collect();
    for row in rows {
        if let Some(index) = remaining.iter().position(|(prior, _)| *prior == row) {
            *row = remaining.remove(index).1.clone();
        }
    }
}

// Compare the saved sources, without expanding variables or storing their values.
#[derive(Eq, Hash, PartialEq)]
enum Binding<'a> {
    Literal(&'a str),
    Environment(String),
}

fn bindings(provider: &crate::LlmProviderConfig) -> impl Iterator<Item = Binding<'_>> {
    let environment = |name: &str| Binding::Environment(super::super::env_name_key(name.trim()));
    let keys = provider
        .api_key
        .iter()
        .chain(&provider.credential_pool)
        .map(move |key| {
            let key = key.trim();
            key.strip_prefix("${")
                .and_then(|name| name.strip_suffix('}'))
                .map_or(Binding::Literal(key), environment)
        });
    keys.chain(provider.api_key_env.as_deref().map(environment))
}

// Look up the destination by credential, not by the editable provider name.
// Keep existing shared keys valid at each of their original destinations.
pub(crate) fn check_provider_routes(
    old: &GatewayConfig,
    new: &GatewayConfig,
) -> Result<(), ConfigError> {
    let mut routes = std::collections::HashMap::<_, Vec<_>>::new();
    for (name, provider) in &old.llm_providers {
        for key in bindings(provider) {
            routes.entry(key).or_default().push((name, provider));
        }
    }
    for (name, after) in &new.llm_providers {
        for key in bindings(after) {
            let Some(previous) = routes.get(&key) else {
                continue;
            };
            if !previous.iter().any(|&(old_name, before)| {
                (name == old_name || after.base_url.is_some() || after.command.is_some())
                    && before.base_url == after.base_url
                    && before.command == after.command
                    && before.args == after.args
            }) {
                return Err(ConfigError::ValidationError(
                    "remove or replace the previous credential before changing the provider endpoint, command or arguments"
                        .into(),
                ));
            }
        }
    }
    Ok(())
}

// Compare the complete edited maps after reading through legacy aliases. This
// also catches a removed provider or platform becoming active again.
fn check_aliases(root: &Value, old: &Value, new: &Value) -> Result<(), ConfigError> {
    let keys = ["llm_providers", "platforms"];
    if keys.iter().all(|key| old.get(*key) == new.get(*key)) {
        return Ok(());
    }
    let mut actual =
        serde_yaml::to_value(validate_user_config_value(root)?).map_err(yaml_to_config_error)?;
    let mut expected = new.clone();
    strip_enabled_markers(&mut actual);
    strip_enabled_markers(&mut expected);
    for key in keys {
        if old.get(key) != new.get(key) && actual.get(key) != expected.get(key) {
            return Err(ConfigError::ValidationError(format!(
                "another setting overrides this edit to {key}, check the profile before retrying"
            )));
        }
    }
    Ok(())
}

// Reading marks a written `enabled` on these platforms. The marker records
// the raw shape, so enabling one is not a value another setting overrides.
fn strip_enabled_markers(config: &mut Value) {
    for name in ["slack", "ntfy"] {
        let Some(block) = config
            .get_mut("platforms")
            .and_then(|platforms| platforms.get_mut(name))
            .and_then(Value::as_mapping_mut)
        else {
            continue;
        };
        block.remove("_enabled_explicit");
        if let Some(extra) = block.get_mut("extra").and_then(Value::as_mapping_mut) {
            extra.remove("_enabled_explicit");
            if extra.is_empty() {
                block.remove("extra");
            }
        }
    }
}

// The typed view contains defaults, normalised aliases and only known fields.
// Walk the difference so an unrelated edit cannot replace a raw model block,
// inject defaults or remove keys belonging to a newer version of the profile.
pub(super) fn apply_changes(raw: &mut Value, old: &Value, new: &Value) -> Result<(), ConfigError> {
    if old == new {
        return Ok(());
    }
    // An unknown-only map may disappear from the typed view. Adding its
    // first recognised field must not replace the raw map.
    let empty = serde_yaml::Mapping::new();
    let old = old.as_mapping().or_else(|| old.is_null().then_some(&empty));
    let (Some(old), Value::Mapping(new)) = (old, new) else {
        if raw.is_mapping() && !new.is_mapping() {
            return Err(ConfigError::ValidationError(
                "cannot replace a structured profile setting with a scalar".into(),
            ));
        }
        *raw = new.clone();
        return Ok(());
    };
    if raw.is_null() {
        *raw = Value::Mapping(Default::default());
    }
    let map = raw.as_mapping_mut().ok_or_else(|| {
        ConfigError::ValidationError("cannot edit a mapping over a scalar profile value".into())
    })?;
    for key in old.keys().filter(|key| !new.contains_key(key)) {
        map.remove(key);
    }
    for (key, value) in new {
        let previous = old.get(key).unwrap_or(&Value::Null);
        if previous != value {
            apply_changes(
                map.entry(key.clone()).or_insert(Value::Null),
                previous,
                value,
            )?;
        }
    }
    Ok(())
}
