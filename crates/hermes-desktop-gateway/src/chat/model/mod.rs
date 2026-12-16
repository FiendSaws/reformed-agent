//! The model picker's methods and a session's model switch, as upstream's tui_gateway answers
//! them (`methods_complete.py` for `model.options`, `model.save_key` and `model.disconnect`;
//! `methods_tools.py` for `reload.env`; `methods_config_set.py` and `model_switch.py` for
//! `config.set model`).
//!
//! Each acts on this gateway's own home: its `config.yaml` and its `.env`, read and written
//! through `hermes_config`'s `.env` code (another profile is served by its own process). A key
//! changed after start-up is kept in [`Keys`], never set in the process environment, which other
//! threads and C libraries read whilst turns run. The key methods serve only clients on this
//! machine. The picker lists what the configuration names and which keys are set; it fetches
//! no live model catalogue, prices or usage. A provider's key is changed where it is set, never
//! here, when the managed `.env` pins any of its key variables or `config.yaml` sets it.
//! `model.disconnect` removes `.env` keys only, not a stored OAuth grant (upstream clears that
//! too).

mod keys;
mod options;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_reload;

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

use hermes_agent::provider_profiles::canonical_provider_profile_id;
use hermes_config::loader::{
    dotenv_values_in, env_name_key, env_name_writable, env_value_round_trips, set_env_file_value,
};
use hermes_config::{GatewayConfig, LlmProviderConfig};
use hermes_core::providers::{canonical_provider_id, provider_api_key_env_vars, KNOWN_PROVIDERS};
use serde_json::{json, Map, Value};

pub(super) use keys::Keys;
use keys::{
    config_keys, env_file_values, env_value, env_write, home_env_names, managed_config_keys,
    PROJECT,
};
pub(super) use options::parse_switch;
use options::{key_vars, literal_source, option_rows, reference, row, sets_key};

use super::{ready, Chat, Handler, Origin, Reply, Request, RpcError, SESSION_NOT_FOUND};

/// Upstream's codes.
const REQUIRED: i64 = 4001;
const UNKNOWN: i64 = 4002;
const CONFIGURED_IN_FILE: i64 = 4003;
const NO_KEY_VARIABLE: i64 = 4004;
const NOTHING_SAVED: i64 = 4005;
const OPTIONS_FAILED: i64 = 5033;
const SAVE_FAILED: i64 = 5034;
const DISCONNECT_FAILED: i64 = 5035;
const RELOAD_FAILED: i64 = 5015;
/// A key method asked by a client that is not on this machine.
const LOCAL_ONLY: i64 = 4031;

/// This area's methods.
pub(super) const METHODS: &[(&str, Handler)] = &[
    ("model.options", |r| {
        let include_unconfigured = flag(&r.params, "include_unconfigured");
        let conn = r.conn.clone();
        local(r, OPTIONS_FAILED, move |chat| {
            chat.catalog_watchers.subscribe(&conn);
            Ok(chat.model_options(include_unconfigured))
        })
    }),
    ("model.save_key", |r| {
        let (slug, key) = (text(&r.params, "slug"), text(&r.params, "api_key"));
        local(r, SAVE_FAILED, move |chat| chat.save_key(&slug, &key))
    }),
    ("model.disconnect", |r| {
        let slug = text(&r.params, "slug");
        local(r, DISCONNECT_FAILED, move |chat| {
            chat.disconnect_provider(&slug)
        })
    }),
    ("reload.env", |r| {
        local(r, RELOAD_FAILED, |chat| {
            Ok(json!({ "updated": chat.reload_env() }))
        })
    }),
    ("config.set", |r| ready(r.chat.config_set(&r.params))),
];

fn text(params: &Map<String, Value>, key: &str) -> String {
    params
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Sets provider entry `name`'s key in `config`, adding the entry if it is missing.
fn set_key(config: &mut GatewayConfig, name: String, key: String) {
    let slot = config.llm_providers.entry(name).or_insert_with(|| {
        serde_json::from_value(json!({})).expect("every provider field has a default")
    });
    slot.api_key = Some(key);
    slot.api_key_env_source = None;
}

/// Drops `route` from `config`'s fallbacks, or the cheap model when `route` is `None`.
fn drop_route(config: &mut GatewayConfig, route: Option<&String>) {
    match route {
        Some(route) => {
            config.fallback_models.retain(|m| m != route);
            config.fallback_model.take_if(|m| m == route);
        }
        None => config.smart_model_routing.cheap_model = None,
    }
}

fn flag(params: &Map<String, Value>, key: &str) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Runs `work` on the blocking pool (it reads and writes files) for a client on this machine;
/// any other is refused. A panic answers `code`.
fn local(
    r: Request,
    code: i64,
    work: impl FnOnce(&Chat) -> Result<Value, RpcError> + Send + 'static,
) -> Reply {
    if r.conn.origin != Origin::Local {
        return ready(Err((
            LOCAL_ONLY,
            "model keys are managed only from this machine".into(),
        )));
    }
    Box::pin(super::profiles::off_thread(r.chat, code, work))
}

impl Chat {
    /// The variables a key is read from: each known provider's, each configured `key_env` and
    /// each `${VAR}` a configured `api_key` still holds.
    fn key_variables(&self) -> Vec<String> {
        let mut vars: Vec<String> = KNOWN_PROVIDERS
            .iter()
            .flat_map(|slug| provider_api_key_env_vars(slug, &canonical_provider_id(slug)))
            .map(|var| (*var).to_string())
            .chain(
                self.config
                    .llm_providers
                    .values()
                    .filter_map(|provider| provider.api_key_env.as_deref())
                    .map(|var| var.trim().to_string())
                    .filter(|var| !var.is_empty()),
            )
            .chain(self.config.llm_providers.values().filter_map(|provider| {
                let literal = provider.api_key.as_deref()?.trim();
                literal_source(literal, None, &[]).map(str::to_string)
            }))
            .collect();
        vars.sort();
        vars.dedup();
        vars
    }

    /// The configuration a turn on `model` runs with: the gateway's, with the key changed since
    /// start-up of the turn's provider and of each other route the agent loop may take (a
    /// `provider:model` fallback, the cheap model); an error when a change removed the key the
    /// turn's provider had. A route whose provider's key was removed is dropped: the agent loop
    /// would send that key from the process environment. So is every route to a provider whose
    /// entry, added here, was taken out again because it would move a model with no provider
    /// part or become the entry the turn's build reads, unless the agent loop can find for it
    /// only the turn's entry or, finding none, sends the process environment's key and that is
    /// the one set here; and a cheap model whose own `api_key_env`, still named, holds here a
    /// value the process environment does not. A route that reads an entry whose key is
    /// already set here, the turn provider's first, leaves that key, and is dropped when its
    /// own key differs; a later route to an entry taken out follows the first route to it. One
    /// turn reads one copy of the keys.
    pub(super) fn turn_config(&self, model: &str) -> Result<Cow<'_, GatewayConfig>, String> {
        let keys = self.keys.snapshot();
        let resolve = |config: &GatewayConfig| {
            hermes_provider_runtime::resolve_provider_and_model(config, model)
        };
        let (provider, _) = resolve(&self.config);
        let runtime = hermes_provider_runtime::normalize_runtime_provider_name(&provider);
        // The entry the turn's build reads.
        let turn_entry = |config: &GatewayConfig| {
            hermes_provider_runtime::active_llm_provider_entry(config, &provider, &runtime)
                .map(|(name, _)| name.clone())
        };
        let mut config = Cow::Borrowed(&self.config);
        // The entries whose key is set here, the turn provider's first. A route that reads one
        // (`minimax-cn` reads `minimax`'s) leaves it: its variables, in another order, may give
        // another region's key, and then the route is dropped.
        let mut taken = vec![self
            .slug_entry(&provider)
            .map_or_else(|| provider.clone(), |(name, _)| name.clone())];
        if let Some((name, key)) = self.changed_key(&keys, &provider)? {
            set_key(config.to_mut(), name, key);
        }
        // A route with no provider part goes to the turn's provider.
        let routes = self
            .config
            .fallback_models
            .iter()
            .chain(&self.config.fallback_model);
        let routes = routes.filter_map(|route| {
            let (named, named_model) = route.split_once(':')?;
            let both = !named.trim().is_empty() && !named_model.trim().is_empty();
            both.then_some((Some(route), named))
        });
        let cheap = self.config.smart_model_routing.cheap_model.as_ref();
        let cheap = cheap
            .and_then(|cheap| cheap.provider.as_deref())
            .map(|p| (None, p));
        // The entries whose routes were dropped: a later route to one has no entry either.
        let mut dropped: Vec<String> = Vec::new();
        // The entries taken out whose routes the turn's entry alone serves, with that entry.
        let mut served: Vec<(String, String)> = Vec::new();
        for (route, route_provider) in routes.chain(cheap) {
            match self.changed_key(&keys, route_provider.trim()) {
                Ok(None) => {}
                // An entry added for a route must not move a model with no provider part, nor
                // become the entry the turn's build reads (`kimi` for `kimi-coding-cn`, whose own
                // entry is named in another case).
                Ok(Some((name, key))) => {
                    if dropped.contains(&name) {
                        drop_route(config.to_mut(), route);
                    } else if !taken.contains(&name) {
                        let added = !config.llm_providers.contains_key(&name);
                        set_key(config.to_mut(), name.clone(), key.clone());
                        let moves = resolve(config.as_ref()).0 != provider;
                        let read = turn_entry(config.as_ref()).as_ref() == Some(&name);
                        if added && (moves || read) {
                            config.to_mut().llm_providers.remove(&name);
                            // The agent loop sends the key of an entry sharing the route's
                            // canonical or profile id, or with none the process environment's
                            // first. Another entry (`kimi-coding` for `kimi`) may hold a key
                            // replaced since start-up; the turn's own (`google` for `gemini`)
                            // holds the key this turn reads.
                            let slug = route_provider.trim();
                            let canonical = canonical_provider_id(slug);
                            let profile = canonical_provider_profile_id(slug);
                            let serving: Vec<&String> = config
                                .llm_providers
                                .keys()
                                .filter(|n| {
                                    canonical_provider_id(n) == canonical
                                        || profile.is_some()
                                            && canonical_provider_profile_id(n) == profile
                                })
                                .collect();
                            let keep = match serving.as_slice() {
                                [] => {
                                    key_vars(slug).into_iter().flatten().find_map(env_value)
                                        == Some(key)
                                }
                                [only] => {
                                    let turns = turn_entry(config.as_ref()).as_ref() == Some(*only);
                                    if turns {
                                        served.push((name.clone(), (*only).clone()));
                                    }
                                    turns
                                }
                                _ => false,
                            };
                            if !keep {
                                drop_route(config.to_mut(), route);
                                dropped.push(name.clone());
                            }
                        }
                        taken.push(name.clone());
                    } else if config
                        .llm_providers
                        .get(&name)
                        .is_some_and(|c| c.api_key.as_deref() != Some(key.as_str()))
                    {
                        // The route's entry holds a key set here first: with another key
                        // (`minimax`'s for a `minimax-cn` route), the route would send that one.
                        // A route whose entry was taken out follows the first route to it.
                        drop_route(config.to_mut(), route);
                    }
                    if route.is_none() {
                        let reads = served.iter().find(|(added, _)| *added == name);
                        let reads = reads.map_or(&name, |(_, entry)| entry);
                        Self::cheap_reads_entry(&keys, &mut config, reads);
                    }
                }
                Err(_) => drop_route(config.to_mut(), route),
            }
        }
        // A cheap model's own `api_key_env`, still named, whose value here is not the process
        // environment's: the agent loop would send the environment's, or a removed key.
        let cheap = config.smart_model_routing.cheap_model.as_ref();
        let stale = cheap
            .and_then(|cheap| cheap.api_key_env.as_deref())
            .map(str::trim)
            .is_some_and(|var| keys.value(var) != env_value(var));
        if stale {
            config.to_mut().smart_model_routing.cheap_model = None;
        }
        Ok(config)
    }

    /// Clears the cheap model's own `api_key_env`, which the agent loop reads from the process
    /// environment before the entry, when it names a variable changed since start-up whose key
    /// the entry `name` it reads now holds.
    fn cheap_reads_entry(keys: &Keys, config: &mut Cow<'_, GatewayConfig>, name: &str) {
        let cheap = config.smart_model_routing.cheap_model.as_ref();
        let var = cheap
            .and_then(|c| c.api_key_env.as_deref())
            .map_or("", str::trim);
        let held = config
            .llm_providers
            .get(name)
            .and_then(|c| c.api_key.as_deref());
        let clear = keys.changed(var)
            && keys
                .value(var)
                .is_some_and(|key| held == Some(key.as_str()));
        if clear {
            if let Some(cheap) = config.to_mut().smart_model_routing.cheap_model.as_mut() {
                cheap.api_key_env = None;
            }
        }
    }

    /// A change since start-up to `provider`'s key: the entry a turn's build reads and the key
    /// now, `None` when no change applies, or an error when the change removed the key it had.
    fn changed_key(&self, keys: &Keys, provider: &str) -> Result<Option<(String, String)>, String> {
        let entry = self.slug_entry(provider);
        let mut vars: Vec<&str> = entry
            .and_then(|(_, c)| c.api_key_env.as_deref())
            .map(str::trim)
            .filter(|var| !var.is_empty())
            .into_iter()
            .chain(key_vars(provider).into_iter().flatten())
            .collect();
        // A key in `config.yaml` that start-up took from a variable follows that variable;
        // one written out comes first, as the provider build reads it. The build reads a whole
        // `${VAR}` at each turn and, with `VAR` unset, the other variables.
        let literal = entry
            .and_then(|(_, c)| c.api_key.as_deref())
            .map(str::trim)
            .unwrap_or("");
        if !literal.is_empty() {
            match literal_source(
                literal,
                entry.and_then(|(name, _)| keys.config_key(name)),
                &vars,
            ) {
                Some(var) if reference(literal).is_some() => vars.insert(0, var),
                Some(var) => vars = vec![var],
                None => return Ok(None),
            }
        }
        if !vars.iter().any(|var| keys.changed(var)) {
            return Ok(None);
        }
        let Some(key) = vars.iter().find_map(|var| keys.value(var)) else {
            if vars.iter().any(|var| std::env::var_os(var).is_some()) {
                return Err(format!(
                    "No API key for provider '{provider}': it was disconnected."
                ));
            }
            return Ok(None);
        };
        let name = entry.map_or_else(|| provider.to_string(), |(name, _)| name.clone());
        Ok(Some((name, key)))
    }

    /// `model.options`: `{providers, model, provider}`.
    fn model_options(&self, include_unconfigured: bool) -> Value {
        // The configured model may carry its provider (`provider:model`); the picker shows them
        // apart, as upstream does.
        let (current, model) = match self.model() {
            Some(model) => hermes_provider_runtime::resolve_provider_and_model(&self.config, model),
            None => (String::new(), String::new()),
        };
        let providers = option_rows(&self.config, &self.keys, &current, include_unconfigured);
        json!({"providers": providers, "model": model, "provider": current})
    }

    /// The `config.yaml` entry a turn on provider `slug` reads, as the provider build picks it,
    /// so a key is saved to, and a turn sends, the variable that turn's build reads.
    fn slug_entry(&self, slug: &str) -> Option<(&String, &LlmProviderConfig)> {
        let slug = slug.trim();
        hermes_provider_runtime::active_llm_provider_entry(
            &self.config,
            slug,
            &hermes_provider_runtime::normalize_runtime_provider_name(slug),
        )
    }

    /// A known provider's key variables, first to last: the variable its configured `api_key`
    /// comes from ([`literal_source`]), the `key_env` it is configured with, then its own;
    /// `None` for a provider this gateway does not know.
    fn slug_key_vars(&self, slug: &str) -> Option<Vec<&str>> {
        let known = key_vars(slug)?;
        let entry = self.slug_entry(slug);
        let mut vars: Vec<&str> = entry
            .and_then(|(_, c)| c.api_key_env.as_deref())
            .map(str::trim)
            .filter(|var| !var.is_empty())
            .into_iter()
            .chain(known)
            .collect();
        // A key that expanded to nothing comes from the provider's own variables, as a turn
        // reads it. An empty `${}` stays, to be refused as no variable name.
        let source = entry.and_then(|(name, c)| {
            let literal = c.api_key.as_deref().map(str::trim);
            let literal = literal.filter(|literal| !literal.is_empty())?;
            literal_source(literal, self.keys.config_key(name), &vars)
        });
        if let Some(var) = source {
            vars.insert(0, var);
        }
        let mut seen = std::collections::HashSet::new();
        vars.retain(|var| seen.insert(*var));
        Some(vars)
    }

    /// Resolves the variable `slug` saves to and verifies `config.yaml` allows writing it.
    fn save_target(&self, slug: &str) -> Result<&str, RpcError> {
        let vars = self
            .slug_key_vars(slug)
            .ok_or((UNKNOWN, format!("unknown provider: {slug}")))?;
        let Some(var) = vars.first().copied() else {
            return Err((NO_KEY_VARIABLE, format!("no env var defined for {slug}")));
        };
        if !env_name_writable(var) {
            return Err((
                NO_KEY_VARIABLE,
                format!(
                    "config.yaml names a key variable for {slug} that is not a variable name or \
                     that steers the next process"
                ),
            ));
        }
        // A pin on any of the provider's variables refuses a save, as it refuses a disconnect.
        self.refuse_overridden(slug, &vars)?;
        Ok(var)
    }

    /// Refuses a change to `slug`'s key variables `vars` when the administrator pinned any of
    /// them in the managed `.env`, which start-up reads last, or when the key is set outside
    /// them: written out in `config.yaml` or taken from another variable.
    fn refuse_overridden(&self, slug: &str, vars: &[&str]) -> Result<(), RpcError> {
        // Missing, it pins nothing. Present but unreadable (no permission, not UTF-8, a folder),
        // what it pins is unknown: refuse rather than risk a change it would override. Likewise a
        // managed `config.yaml` naming a provider that start-up skipped, whose key is back once it
        // is repaired. Each key is compared as the file writes it, so a written-out value equal to
        // a variable's is not read as that variable.
        let managed = hermes_config::managed_scope_dir();
        let (managed_keys, texts) = match &managed {
            Some(dir) => (
                managed_config_keys(dir, self.keys.managed_config_skipped).ok_or((
                    CONFIGURED_IN_FILE,
                    "the administrator's managed config.yaml cannot be loaded or was not loaded \
                     at start-up: keys cannot be changed here"
                        .to_string(),
                ))?,
                config_keys(dir),
            ),
            None => Default::default(),
        };
        // The managed `config.yaml` as it now stands, not as start-up applied it: a key it has
        // gained since takes over at the next restart. Any entry a turn may pick for `slug` counts.
        let trimmed = slug.trim();
        let runtime = hermes_provider_runtime::normalize_runtime_provider_name(trimmed);
        if managed_keys.iter().any(|(name, key, env)| {
            (name.eq_ignore_ascii_case(trimmed) || name.eq_ignore_ascii_case(&runtime))
                && (sets_key(key, texts.get(name).map(String::as_str), vars)
                    || env.as_deref().is_some_and(|env| !vars.contains(&env)))
        }) {
            return Err((
                CONFIGURED_IN_FILE,
                format!(
                    "the administrator's managed config.yaml sets the key for {slug}: it cannot be \
                     changed here"
                ),
            ));
        }
        let pinned = managed
            .map(|dir| {
                env_file_values(&dir).ok_or((
                    CONFIGURED_IN_FILE,
                    "the administrator's managed .env cannot be read: keys cannot be changed here"
                        .to_string(),
                ))
            })
            .transpose()?
            .unwrap_or_default();
        if let Some(var) = vars
            .iter()
            .find(|var| pinned.contains_key(&env_name_key(var)))
        {
            return Err((
                CONFIGURED_IN_FILE,
                format!("the administrator's managed .env sets {var}: it cannot be changed here"),
            ));
        }
        let overridden = self.slug_entry(slug).into_iter().any(|(name, c)| {
            let literal = c.api_key.as_deref().map_or("", str::trim);
            sets_key(literal, self.keys.config_key(name), vars)
        });
        if overridden {
            return Err((
                CONFIGURED_IN_FILE,
                format!(
                    "the key for {slug} is set outside this profile's .env (config.yaml, a \
                     managed file or another environment variable)"
                ),
            ));
        }
        Ok(())
    }

    /// The picker's row of the entry a save wrote to, else of the slug sent, as upstream answers;
    /// one named exactly first.
    fn save_reply_row(&self, slug: &str) -> Value {
        let name = self
            .slug_entry(slug)
            .map_or(slug, |(name, _)| name.as_str());
        let mut rows = option_rows(&self.config, &self.keys, "", false);
        rows.sort_by_key(|row| row["slug"] != name);
        let mut row = rows
            .into_iter()
            .find(|row| {
                row["slug"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(name))
            })
            .unwrap_or_else(|| Value::Object(row(slug, false, Vec::new(), "env")));
        row["authenticated"] = true.into();
        row
    }

    /// `model.save_key {slug, api_key}`: the key goes into this home's `.env` and the next
    /// turns; answers the provider's refreshed row. Refused before anything is written: a key
    /// that a `.env` file would not read back as itself, a key variable from `config.yaml` that
    /// is not a variable name, a provider any of whose key variables the managed `.env` pins,
    /// and a key set outside them (in `config.yaml` or another variable, which would win).
    fn save_key(&self, slug: &str, key: &str) -> Result<Value, RpcError> {
        if slug.is_empty() || key.is_empty() {
            return Err((REQUIRED, "slug and api_key are required".into()));
        }
        let var = self.save_target(slug)?;
        if !env_value_round_trips(var, key) {
            return Err((
                UNKNOWN,
                "api_key cannot be stored: it holds a control character, surrounding quotes \
                 or another assignment"
                    .into(),
            ));
        }
        let _write = env_write();
        set_env_file_value(&self.home.join(".env"), var, Some(key)).map_err(|_| {
            (
                SAVE_FAILED,
                "could not write this profile's .env".to_string(),
            )
        })?;
        self.keys.set(var, Some(key.to_string()));
        self.keys.saw_in_home_file([env_name_key(var)]);
        drop(_write);
        self.catalog_watchers
            .notify(self.replay_epoch(), "key_saved", Some(slug), None);
        Ok(json!({ "provider": self.save_reply_row(slug) }))
    }

    /// `model.disconnect {slug}`: removes every key variable of the provider from this home's
    /// `.env` and from the next turns. Refused before anything is written when the managed
    /// `.env` pins one or `config.yaml` sets the key, which would keep the provider live.
    fn disconnect_provider(&self, slug: &str) -> Result<Value, RpcError> {
        if slug.is_empty() {
            return Err((REQUIRED, "slug is required".into()));
        }
        // A name the writer refuses was never saved.
        let vars: Vec<&str> = self
            .slug_key_vars(slug)
            .unwrap_or_default()
            .into_iter()
            .filter(|var| env_name_writable(var))
            .collect();
        self.refuse_overridden(slug, &vars)?;
        let path = self.home.join(".env");
        let mut cleared = false;
        let _write = env_write();
        for var in vars {
            let in_file = set_env_file_value(&path, var, None).map_err(|_| {
                (
                    DISCONNECT_FAILED,
                    "could not write this profile's .env".to_string(),
                )
            })?;
            let was_set = self.keys.set(var, None);
            cleared |= in_file || was_set;
        }
        if !cleared {
            return Err((NOTHING_SAVED, format!("no credentials found for {slug}")));
        }
        self.catalog_watchers.notify(
            self.replay_epoch(),
            "provider_disconnected",
            Some(slug),
            None,
        );
        Ok(json!({"slug": slug, "name": slug, "disconnected": true}))
    }

    /// `reload.env`: re-reads the key variables as start-up does (`hermes_config`'s order, the
    /// managed `.env` last, names compared as [`env_name_key`]); the number changed. A key this
    /// gateway has seen in the home `.env` and now gone from it and from what a reload reads is
    /// removed, as upstream removes a known key gone from a readable home `.env`, or takes the
    /// value a fresh start would give it from the shell or the project `.env` (upstream drops
    /// it); one only the shell or the project `.env` set stays. Other variables and a value
    /// that would not read back as itself take effect at the next start.
    fn reload_env(&self) -> usize {
        let _write = env_write();
        let home_names = home_env_names(&self.home);
        // After the read that sanitises the project file, as at start-up.
        let values: HashMap<String, String> = dotenv_values_in(&self.home)
            .into_iter()
            .map(|(name, value)| (env_name_key(&name), value))
            .collect();
        let project = env_file_values(Path::new(PROJECT));
        let changed = self
            .key_variables()
            .iter()
            .filter(|var| match values.get(&env_name_key(var)) {
                Some(value) if env_value_round_trips(var, value) => {
                    self.keys.set(var, Some(value.clone()))
                }
                // Gone from the home `.env`, or read only as a value that would not read back
                // as itself: what a fresh start would read.
                _ => {
                    home_names
                        .as_ref()
                        .is_some_and(|names| !names.contains(&env_name_key(var)))
                        && self.keys.came_from_home_file(var)
                        && self.keys.drop_home_value(var, project.as_ref())
                }
            })
            .count();
        self.keys.saw_in_home_file(home_names.unwrap_or_default());
        if changed > 0 {
            self.catalog_watchers
                .notify(self.replay_epoch(), "env_reloaded", None, Some(changed));
        }
        changed
    }

    /// `config.set {session_id, key, value}`: only `model`, for one live session, as upstream
    /// switches a session's model (`methods_config_set.py` `_set_model`).
    fn config_set(&self, params: &Map<String, Value>) -> Result<Value, RpcError> {
        let key = text(params, "key");
        let value = text(params, "value");
        let session_id = text(params, "session_id");
        if key != "model" {
            return Err((UNKNOWN, format!("unknown config key: {key}")));
        }
        let Some(session) = self.lock_sessions().get(&session_id).cloned() else {
            return Err(if session_id.is_empty() {
                (
                    REQUIRED,
                    "config.set model requires a live session; to change the profile default \
                     use Settings -> Models"
                        .into(),
                )
            } else {
                (SESSION_NOT_FOUND, "session not found".into())
            });
        };
        if value.is_empty() {
            return Err((UNKNOWN, "model value required".into()));
        }
        let (model, provider) =
            parse_switch(&value).ok_or((UNKNOWN, format!("unsupported model switch: {value}")))?;
        let chosen = match &provider {
            Some(provider) => format!("{provider}:{model}"),
            None => model.clone(),
        };
        // The session's waiting prompts are recorded to run on it too, so they do after a
        // restart; a choice they cannot record is not made.
        let chosen_for = chosen.clone();
        let recorded = super::blocking(|| {
            session.choose_model(chosen_for, |model| {
                self.admissions
                    .get()
                    .map_or(Ok(None), |store| store.choose(&session_id, Some(model)))
            })
        });
        if let Err(error) = recorded {
            tracing::warn!("a desktop session's model was not recorded: {error}");
            return Err((
                super::STORAGE_UNAVAILABLE,
                "storage_unavailable: the model was not recorded for the waiting prompts".into(),
            ));
        }
        Ok(
            json!({"key": "model", "value": model, "warning": "", "confirm_required": false,
                  "confirm_message": "", "scope": "session"}),
        )
    }
}
