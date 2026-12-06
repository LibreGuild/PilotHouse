//! Agent session options: model, mode, thinking effort and anything else the
//! agent offers (ACP "session config options").
//!
//! Options are read leniently from JSON so a newer agent's extra kinds are
//! skipped instead of breaking the chat. Agents on the older protocol (Gemini
//! CLI) offer their models and modes as `models` and `modes` instead, set
//! with `session/set_model` and `session/set_mode`; those become options too. The last options an agent offered are
//! cached per agent, so the composer can show the model picker before the
//! agent has started; the user's choices are remembered per agent and applied
//! to every new session.

use std::collections::HashMap;

use ph_store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionCategory {
    Mode,
    Model,
    Effort,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptionChoice {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OptionKind {
    Select(Vec<OptionChoice>),
    Toggle,
}

/// How an option is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionSource {
    /// `session/set_config_option`.
    #[default]
    ConfigOption,
    /// The older `models` list, `session/set_model`.
    Models,
    /// The older `modes` list, `session/set_mode`.
    Modes,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentOption {
    pub id: String,
    pub name: String,
    pub category: OptionCategory,
    /// The selected value; `"true"`/`"false"` for toggles.
    pub current: String,
    pub kind: OptionKind,
    #[serde(default)]
    pub source: OptionSource,
}

impl AgentOption {
    /// Whether `value` is one the agent offers for this option now (a
    /// remembered model may be gone, or belong to another provider).
    pub fn offers(&self, value: &str) -> bool {
        match &self.kind {
            OptionKind::Select(choices) => choices.iter().any(|choice| choice.value == value),
            OptionKind::Toggle => value == "true" || value == "false",
        }
    }

    /// The selected choice's display name.
    pub fn current_name(&self) -> String {
        match &self.kind {
            OptionKind::Select(choices) => choices
                .iter()
                .find(|choice| choice.value == self.current)
                .map(|choice| choice.name.clone())
                .unwrap_or_else(|| self.current.clone()),
            OptionKind::Toggle => if self.current == "true" { "On" } else { "Off" }.into(),
        }
    }

    /// The JSON-RPC method and params that set this option to `value`.
    pub fn set_request(&self, session_id: &str, value: &str) -> (&'static str, Value) {
        match self.source {
            OptionSource::ConfigOption => (
                "session/set_config_option",
                self.set_params(session_id, value),
            ),
            OptionSource::Models => (
                "session/set_model",
                json!({ "sessionId": session_id, "modelId": value }),
            ),
            OptionSource::Modes => (
                "session/set_mode",
                json!({ "sessionId": session_id, "modeId": value }),
            ),
        }
    }

    fn set_params(&self, session_id: &str, value: &str) -> Value {
        match self.kind {
            OptionKind::Toggle => json!({
                "sessionId": session_id,
                "configId": self.id,
                "type": "boolean",
                "value": value == "true",
            }),
            OptionKind::Select(_) => json!({
                "sessionId": session_id,
                "configId": self.id,
                "value": value,
            }),
        }
    }
}

/// The options a `session/new` (or `session/load`) result offers: its
/// `configOptions`, then a model and a mode from the older `models` and
/// `modes` lists when the config options have none.
pub fn parse_session_options(result: &Value) -> Vec<AgentOption> {
    let mut options = parse_options(result.get("configOptions").unwrap_or(&Value::Null));
    // One model picker: an agent may file another list as a model too
    // (Cline's providers, before 3.0.74). The one named `model` wins.
    let models = options
        .iter()
        .filter(|option| option.category == OptionCategory::Model)
        .count();
    if models > 1 {
        let keep = options
            .iter()
            .position(|option| option.category == OptionCategory::Model && option.id == "model")
            .or_else(|| {
                options
                    .iter()
                    .position(|option| option.category == OptionCategory::Model)
            });
        for (ix, option) in options.iter_mut().enumerate() {
            if option.category == OptionCategory::Model && Some(ix) != keep {
                option.category = OptionCategory::Other;
            }
        }
    }
    let has = |options: &[AgentOption], category| {
        options.iter().any(|option| option.category == category)
    };
    if !has(&options, OptionCategory::Model)
        && let Some(models) = result.get("models")
    {
        options.extend(parse_legacy(
            models,
            ("availableModels", "currentModelId", "modelId"),
            (
                "model",
                "Model",
                OptionCategory::Model,
                OptionSource::Models,
            ),
        ));
    }
    if !has(&options, OptionCategory::Mode)
        && let Some(modes) = result.get("modes")
    {
        options.extend(parse_legacy(
            modes,
            ("availableModes", "currentModeId", "id"),
            ("mode", "Mode", OptionCategory::Mode, OptionSource::Modes),
        ));
    }
    options
}

/// One older-protocol list (`models` or `modes`) as a select option.
fn parse_legacy(
    state: &Value,
    (list, current, value): (&str, &str, &str),
    (id, name, category, source): (&str, &str, OptionCategory, OptionSource),
) -> Option<AgentOption> {
    let choices: Vec<OptionChoice> = state
        .get(list)?
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let value = entry.get(value)?.as_str()?.to_string();
            Some(OptionChoice {
                name: said(entry.get("name")).unwrap_or_else(|| value.clone()),
                description: said(entry.get("description")),
                value,
            })
        })
        .collect();
    if choices.is_empty() {
        return None;
    }
    Some(AgentOption {
        id: id.to_string(),
        name: name.to_string(),
        category,
        current: state.get(current)?.as_str()?.to_string(),
        kind: OptionKind::Select(choices),
        source,
    })
}

/// Parses ACP `configOptions` (from `session/new` or a config update).
pub fn parse_options(config_options: &Value) -> Vec<AgentOption> {
    let Some(items) = config_options.as_array() else {
        return Vec::new();
    };
    items.iter().filter_map(parse_option).collect()
}

fn parse_option(item: &Value) -> Option<AgentOption> {
    let id = item.get("id")?.as_str()?.to_string();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let category = match item.get("category").and_then(Value::as_str) {
        Some("mode") => OptionCategory::Mode,
        Some("model") => OptionCategory::Model,
        Some("thought_level") => OptionCategory::Effort,
        _ => OptionCategory::Other,
    };
    let (kind, current) = match item.get("type").and_then(Value::as_str) {
        Some("boolean") => (
            OptionKind::Toggle,
            item.get("currentValue")?.as_bool()?.to_string(),
        ),
        _ => {
            let current = item.get("currentValue")?.as_str()?.to_string();
            let mut choices = Vec::new();
            for entry in item.get("options")?.as_array()? {
                // Grouped options nest their choices under `options`.
                match entry.get("options").and_then(Value::as_array) {
                    Some(group) => choices.extend(group.iter().filter_map(parse_choice)),
                    None => choices.extend(parse_choice(entry)),
                }
            }
            (OptionKind::Select(choices), current)
        }
    };
    Some(AgentOption {
        id,
        name,
        category,
        current,
        kind,
        source: OptionSource::ConfigOption,
    })
}

/// One choice of a list. An agent may list one it knows only by its id (a
/// model set in the agent's own settings that is not among those it was
/// told of: Codex's adapter lists it with no description): it is a choice
/// like the others, named by its id where it has no name.
fn parse_choice(entry: &Value) -> Option<OptionChoice> {
    let value = entry.get("value")?.as_str()?.to_string();
    Some(OptionChoice {
        name: said(entry.get("name")).unwrap_or_else(|| value.clone()),
        description: said(entry.get("description")),
        value,
    })
}

/// A text an agent sent, unless it is missing, `null` or blank.
fn said(text: Option<&Value>) -> Option<String> {
    text.and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn cache_key(agent_id: &str) -> String {
    format!("agent.{agent_id}.options")
}

fn prefs_key(agent_id: &str) -> String {
    format!("agent.{agent_id}.prefs")
}

fn cached_at_key(agent_id: &str) -> String {
    format!("agent.{agent_id}.options_at")
}

fn cached_from_key(agent_id: &str) -> String {
    format!("agent.{agent_id}.options_from")
}

/// What agent `agent_id`'s options come from, as far as this build decides
/// it: the adapter it is run through (`name@version`), `None` for an agent
/// that speaks ACP itself. Kept with the cached options, so those another
/// version of the adapter gave are asked for again ([`cached_from_this`]).
fn source(agent_id: &str) -> Option<&'static str> {
    crate::agents::find(agent_id).and_then(|spec| spec.adapter())
}

/// The options the agent offered last time (for the picker before it starts).
pub fn cached(store: &Store, agent_id: &str) -> Vec<AgentOption> {
    store.setting(&cache_key(agent_id))
}

pub fn cache(store: &Store, agent_id: &str, options: &[AgentOption]) {
    if let Err(err) = store.set_setting(&cache_key(agent_id), &options) {
        tracing::warn!("caching agent options failed: {err:#}");
    }
    let _ = store.set_setting(&cached_at_key(agent_id), &Some(unix_millis()));
    let _ = store.set_setting(&cached_from_key(agent_id), &source(agent_id));
}

/// Whether the cached options of agent `agent_id` were given by what it is
/// run through now. Not after an update of the app that came with another
/// version of its adapter: that one may know other models.
pub fn cached_from_this(store: &Store, agent_id: &str) -> bool {
    let from: Option<String> = store.setting(&cached_from_key(agent_id));
    from.as_deref() == source(agent_id)
}

/// When [`cache`] last ran for the agent (Unix milliseconds).
pub fn cached_at(store: &Store, agent_id: &str) -> Option<i64> {
    store.setting(&cached_at_key(agent_id))
}

pub(crate) fn unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

/// The user's chosen values, by option id.
pub fn preferences(store: &Store, agent_id: &str) -> HashMap<String, String> {
    store.setting(&prefs_key(agent_id))
}

pub fn remember(store: &Store, agent_id: &str, option_id: &str, value: &str) {
    let mut prefs = preferences(store, agent_id);
    prefs.insert(option_id.to_string(), value.to_string());
    if let Err(err) = store.set_setting(&prefs_key(agent_id), &prefs) {
        tracing::warn!("saving agent preference failed: {err:#}");
    }
}

/// Applies remembered choices to `options` for display before a session exists.
pub fn with_preferences(
    mut options: Vec<AgentOption>,
    prefs: &HashMap<String, String>,
) -> Vec<AgentOption> {
    for option in &mut options {
        if let Some(value) = prefs.get(&option.id).filter(|value| option.offers(value)) {
            option.current = value.clone();
        }
    }
    options
}

/// The model chosen in a chat (`chosen`: the chat's own choices, by option
/// id) when the agent does not offer it any more (`offered`: what its
/// session says now): the option's id and the model's id. The session then
/// stays on the model the agent started it on. `None` while the agent
/// lists no models at all: nothing can be told from that.
pub fn model_gone(
    offered: &[AgentOption],
    chosen: &HashMap<String, String>,
) -> Option<(String, String)> {
    let model = offered
        .iter()
        .find(|option| option.category == OptionCategory::Model)?;
    let OptionKind::Select(choices) = &model.kind else {
        return None;
    };
    let value = chosen.get(&model.id)?;
    (!choices.is_empty() && !model.offers(value)).then(|| (model.id.clone(), value.clone()))
}

impl AgentOption {
    /// The name choice `value` goes by, when this option lists it.
    pub fn name_of(&self, value: &str) -> Option<&str> {
        match &self.kind {
            OptionKind::Select(choices) => choices
                .iter()
                .find(|choice| choice.value == value)
                .map(|choice| choice.name.as_str()),
            OptionKind::Toggle => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_selects_groups_and_toggles() {
        let raw = json!([
            { "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "opus",
              "options": [ { "value": "opus", "name": "Opus" }, { "value": "haiku", "name": "Haiku" } ] },
            { "id": "effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "high",
              "options": [ { "group": "g", "name": "Levels", "options": [ { "value": "high", "name": "High" } ] } ] },
            { "id": "fast", "name": "Fast", "type": "boolean", "currentValue": false },
            { "id": "weird", "type": "future_kind" }
        ]);
        let options = parse_options(&raw);
        assert_eq!(options.len(), 3);
        assert_eq!(options[0].category, OptionCategory::Model);
        assert_eq!(options[0].current_name(), "Opus");
        assert_eq!(options[1].category, OptionCategory::Effort);
        assert!(matches!(&options[1].kind, OptionKind::Select(choices) if choices.len() == 1));
        assert_eq!(options[2].kind, OptionKind::Toggle);
        assert_eq!(options[2].set_params("s", "true")["value"], true);
        let (method, params) = options[0].set_request("s", "haiku");
        assert_eq!(method, "session/set_config_option");
        assert_eq!(params["value"], "haiku");
    }

    #[test]
    fn reads_older_models_and_modes() {
        // What Gemini CLI answers `session/new` with.
        let result = json!({
            "sessionId": "s",
            "models": {
                "availableModels": [
                    { "modelId": "auto", "name": "Auto", "description": "Picks for you" },
                    { "modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro" }
                ],
                "currentModelId": "auto"
            },
            "modes": {
                "availableModes": [
                    { "id": "default", "name": "Default" },
                    { "id": "yolo", "name": "YOLO" }
                ],
                "currentModeId": "default"
            }
        });
        let options = parse_session_options(&result);
        assert_eq!(options.len(), 2);
        let (model, mode) = (&options[0], &options[1]);
        assert_eq!(model.category, OptionCategory::Model);
        assert_eq!(model.current_name(), "Auto");
        assert_eq!(
            model.set_request("s", "gemini-2.5-pro"),
            (
                "session/set_model",
                json!({ "sessionId": "s", "modelId": "gemini-2.5-pro" })
            )
        );
        assert_eq!(mode.category, OptionCategory::Mode);
        assert_eq!(
            mode.set_request("s", "yolo"),
            (
                "session/set_mode",
                json!({ "sessionId": "s", "modeId": "yolo" })
            )
        );
    }

    #[test]
    fn config_options_win_over_older_lists() {
        let result = json!({
            "configOptions": [
                { "id": "model", "name": "Model", "category": "model", "type": "select",
                  "currentValue": "a", "options": [ { "value": "a", "name": "A" } ] }
            ],
            "models": { "availableModels": [ { "modelId": "b", "name": "B" } ], "currentModelId": "b" }
        });
        let options = parse_session_options(&result);
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].source, OptionSource::ConfigOption);
    }

    #[test]
    fn remembered_choices_only_when_still_offered() {
        let result = json!({
            "configOptions": [
                { "id": "model", "name": "Model", "category": "model", "type": "select",
                  "currentValue": "a", "options": [ { "value": "a", "name": "A" }, { "value": "b", "name": "B" } ] }
            ]
        });
        let offered = parse_session_options(&result);
        let prefs = HashMap::from([("model".to_string(), "gone".to_string())]);
        assert_eq!(with_preferences(offered.clone(), &prefs)[0].current, "a");
        let prefs = HashMap::from([("model".to_string(), "b".to_string())]);
        assert_eq!(with_preferences(offered, &prefs)[0].current, "b");
    }

    #[test]
    fn one_list_is_the_model() {
        // Cline 3.0.46 files its providers as a model list too.
        let result = json!({
            "configOptions": [
                { "id": "provider", "name": "Provider", "category": "model", "type": "select",
                  "currentValue": "cline", "options": [ { "value": "cline", "name": "Cline" } ] },
                { "id": "model", "name": "Model", "category": "model", "type": "select",
                  "currentValue": "a", "options": [ { "value": "a", "name": "A" } ] }
            ]
        });
        let options = parse_session_options(&result);
        assert_eq!(options[0].category, OptionCategory::Other);
        assert_eq!(options[1].category, OptionCategory::Model);
    }

    #[test]
    fn a_model_known_only_by_its_id_is_still_a_choice() {
        // What Codex's adapter sends when the model set in Codex's own
        // settings is not one its Codex knows: first, with no description.
        let raw = json!([
            { "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "gpt-new",
              "options": [
                { "value": "gpt-new", "name": "New", "description": null },
                { "value": "gpt-old", "name": "Old", "description": "The one before." },
                { "value": "gpt-bare" },
                { "value": "gpt-blank", "name": " ", "description": "" },
                { "name": "No id" }
              ] }
        ]);
        let options = parse_options(&raw);
        let OptionKind::Select(choices) = &options[0].kind else {
            panic!("a select");
        };
        assert_eq!(choices.len(), 4, "only the one without an id is left out");
        assert_eq!(
            (choices[0].name.as_str(), &choices[0].description),
            ("New", &None)
        );
        assert_eq!(choices[1].description.as_deref(), Some("The one before."));
        // No name: its id, so it shows and can be picked.
        assert_eq!(
            (choices[2].name.as_str(), &choices[2].description),
            ("gpt-bare", &None)
        );
        assert_eq!(
            (choices[3].name.as_str(), &choices[3].description),
            ("gpt-blank", &None)
        );
        assert_eq!(options[0].current_name(), "New");
        assert_eq!(options[0].name_of("gpt-old"), Some("Old"));
        assert_eq!(options[0].name_of("gone"), None);
    }

    #[test]
    fn a_chats_model_the_agent_dropped_is_told_apart() {
        let offered = parse_options(&json!([
            { "id": "mode", "name": "Mode", "category": "mode", "type": "select",
              "currentValue": "ask", "options": [ { "value": "ask", "name": "Ask" } ] },
            { "id": "model", "name": "Model", "category": "model", "type": "select",
              "currentValue": "b", "options": [ { "value": "b", "name": "B" }, { "value": "c", "name": "C" } ] }
        ]));
        let chose = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(id, value)| (id.to_string(), value.to_string()))
                .collect()
        };
        // Gone: not sent to the agent (see `with_preferences`), and said.
        assert_eq!(
            model_gone(&offered, &chose(&[("model", "a")])),
            Some(("model".to_string(), "a".to_string()))
        );
        assert_eq!(
            with_preferences(offered.clone(), &chose(&[("model", "a")]))[1].current,
            "b"
        );
        // Still offered, nothing chosen, or a mode that is gone: not this.
        assert_eq!(model_gone(&offered, &chose(&[("model", "c")])), None);
        assert_eq!(model_gone(&offered, &chose(&[])), None);
        assert_eq!(model_gone(&offered, &chose(&[("mode", "plan")])), None);
        // An agent that lists no models (yet) has not dropped one.
        let none = parse_options(&json!([
            { "id": "model", "name": "Model", "category": "model", "type": "select",
              "currentValue": "", "options": [] }
        ]));
        assert_eq!(model_gone(&none, &chose(&[("model", "a")])), None);
    }

    #[test]
    fn options_another_adapter_gave_are_not_this_ones() {
        let store = Store::open_in_memory().unwrap();
        // Never cached, or cached by a build that kept no note of it: an
        // agent run through an adapter is asked again, one that speaks ACP
        // itself has nothing that could have changed.
        assert!(!cached_from_this(&store, "codex"));
        assert!(cached_from_this(&store, "gemini"));
        cache(&store, "codex", &[]);
        cache(&store, "gemini", &[]);
        assert!(cached_from_this(&store, "codex"));
        assert!(cached_from_this(&store, "gemini"));
        // The app was updated, and with it the adapter.
        store
            .set_setting(
                &cached_from_key("codex"),
                &Some("@agentclientprotocol/codex-acp@2.2.2"),
            )
            .unwrap();
        assert!(!cached_from_this(&store, "codex"));
    }

    #[test]
    fn cached_options_from_older_builds_still_load() {
        let old = json!([{ "id": "model", "name": "Model", "category": "model",
            "current": "a", "kind": { "Select": [] } }]);
        let options: Vec<AgentOption> = serde_json::from_value(old).unwrap();
        assert_eq!(options[0].source, OptionSource::ConfigOption);
    }
}
