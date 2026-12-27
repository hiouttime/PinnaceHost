//! What a client makes of the agent types it receives: which request a thread waits on and where it is answered, what a
//! form's field accepts, and which settings a thread can run with. Every client goes by these, so they show and allow the
//! same.

use std::collections::HashSet;

use crate::codec::{
    AgentConfigOption, AgentModel, AgentQuestion, AgentRequest, AgentSettingValue, AgentSettings, AgentStatus, AgentThread,
    FieldKind, RequestKind, ThreadState,
};

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl AgentThread {
    /// Waits for an answer that only the desktop app on the host takes, so there is no request to answer here.
    pub fn awaits_elsewhere(&self) -> bool {
        self.status.state == ThreadState::Waiting
            && self.status.elsewhere
            && self.status.requests.is_empty()
            && !self.read_only
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl AgentStatus {
    /// The request the person must answer now: a waiting thread's first, the one its card shows.
    pub fn pending_request(&self) -> Option<AgentRequest> {
        self.pending().cloned()
    }

    /// The pending request the lists answer with buttons; one that needs a form or a link is answered in its thread.
    pub fn quick_request(&self) -> Option<AgentRequest> {
        self.pending().filter(|request| !request.needs_thread()).cloned()
    }
}

impl AgentStatus {
    fn pending(&self) -> Option<&AgentRequest> {
        self.requests.first().filter(|_| self.state == ThreadState::Waiting)
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl AgentRequest {
    /// Answered in the thread: a question's fields, a form, or a link to open. The rest are answered by buttons.
    pub fn needs_thread(&self) -> bool {
        !self.questions.is_empty() || self.kind == RequestKind::Mcp
    }

    /// The address a link request asks the person to visit.
    pub fn link(&self) -> Option<String> {
        if self.kind != RequestKind::Mcp || !self.questions.is_empty() {
            return None;
        }
        self.targets.first().cloned()
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl AgentQuestion {
    /// What the field starts with: its preset, a switch's `false`, or nothing.
    pub fn initial_answer(&self) -> Vec<String> {
        match (&self.preset, self.kind) {
            (Some(preset), _) => vec![preset.clone()],
            (None, FieldKind::Bool) => vec!["false".into()],
            (None, _) => Vec::new(),
        }
    }

    /// Whether `answer` may be submitted for this field.
    pub fn accepts(&self, answer: Vec<String>) -> bool {
        let text = answer.first().map_or("", |first| first.trim());
        match self.kind {
            FieldKind::Bool => true,
            FieldKind::Choice => !self.required || !answer.is_empty(),
            FieldKind::Text => !self.required || !text.is_empty(),
            FieldKind::Number if text.is_empty() => !self.required,
            FieldKind::Number => text.parse::<f64>().is_ok_and(|value| {
                value.is_finite()
                    && self.min.is_none_or(|min| value >= min)
                    && self.max.is_none_or(|max| value <= max)
            }),
        }
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl AgentSettings {
    /// These settings with what `models` and `options` offer: a model or a value that isn't offered gives way to the
    /// default one. `options` are the thread's or provider's own.
    pub fn aligned(&self, models: Vec<AgentModel>, options: Vec<AgentConfigOption>) -> AgentSettings {
        let mut next = self.clone();
        let model = models
            .iter()
            .find(|model| Some(&model.id) == self.model.as_ref())
            .or_else(|| models.iter().find(|model| model.is_default));
        if let Some(model) = model {
            next.model = Some(model.id.clone());
            next.effort =
                next.effort.filter(|effort| model.efforts.contains(effort)).or_else(|| model.default_effort.clone());
        }
        let model_options = model.map(|model| model.options.clone()).unwrap_or_default();
        for option in merged_config_options(model_options, options) {
            let current = next.options.iter().position(|setting| setting.key == option.id);
            if current.is_some_and(|at| option.choices.iter().any(|choice| choice.id == next.options[at].value)) {
                continue;
            }
            match (current, option.default_value) {
                (Some(at), Some(value)) => next.options[at].value = value,
                (Some(at), None) => {
                    next.options.remove(at);
                }
                (None, Some(value)) => next.options.push(AgentSettingValue { key: option.id, value }),
                (None, None) => {}
            }
        }
        next
    }
}

/// The options to offer: the model's, then the thread's or provider's. Where both have one, the model's is offered.
#[cfg_attr(feature = "uniffi", uniffi::export)]
pub fn merged_config_options(model: Vec<AgentConfigOption>, provider: Vec<AgentConfigOption>) -> Vec<AgentConfigOption> {
    let mut seen = HashSet::new();
    model.into_iter().chain(provider).filter(|option| seen.insert(option.id.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{AgentOptionChoice, AgentOptionRole};

    fn request(kind: RequestKind, questions: Vec<AgentQuestion>) -> AgentRequest {
        AgentRequest {
            id: "r1".into(),
            kind,
            item_id: None,
            text: String::new(),
            detail: None,
            targets: vec!["https://example.com".into()],
            rule: None,
            decisions: Vec::new(),
            questions,
            deadline: None,
        }
    }

    fn question(kind: FieldKind, required: bool) -> AgentQuestion {
        AgentQuestion {
            kind,
            header: String::new(),
            text: String::new(),
            options: Vec::new(),
            multiple: false,
            other: false,
            secret: false,
            required,
            preset: None,
            min: None,
            max: None,
            detail: None,
        }
    }

    fn status(state: ThreadState, requests: Vec<AgentRequest>) -> AgentStatus {
        AgentStatus {
            state,
            current: None,
            text: None,
            requests,
            usage: None,
            goal: None,
            elsewhere: false,
            queued: Vec::new(),
        }
    }

    fn option(id: &str, choices: &[&str], default_value: Option<&str>) -> AgentConfigOption {
        AgentConfigOption {
            id: id.into(),
            role: AgentOptionRole::Custom,
            label: None,
            choices: choices
                .iter()
                .map(|choice| AgentOptionChoice { id: (*choice).into(), name: (*choice).into(), detail: None })
                .collect(),
            default_value: default_value.map(Into::into),
        }
    }

    fn model(id: &str, is_default: bool, efforts: &[&str], options: Vec<AgentConfigOption>) -> AgentModel {
        AgentModel {
            id: id.into(),
            name: id.into(),
            detail: None,
            is_default,
            efforts: efforts.iter().map(|effort| (*effort).into()).collect(),
            default_effort: efforts.first().map(|effort| (*effort).into()),
            options,
        }
    }

    fn settings(model: Option<&str>, effort: Option<&str>, options: &[(&str, &str)]) -> AgentSettings {
        AgentSettings {
            model: model.map(Into::into),
            effort: effort.map(Into::into),
            options: options
                .iter()
                .map(|(key, value)| AgentSettingValue { key: (*key).into(), value: (*value).into() })
                .collect(),
        }
    }

    fn accepts(question: &AgentQuestion, answer: &str) -> bool {
        question.accepts(vec![answer.into()])
    }

    #[test]
    fn only_a_waiting_thread_has_a_pending_request() {
        let approval = request(RequestKind::Command, Vec::new());
        let waiting = status(ThreadState::Waiting, vec![approval.clone(), request(RequestKind::Edit, Vec::new())]);
        assert_eq!(waiting.pending_request(), Some(approval.clone()));
        assert_eq!(status(ThreadState::Running, vec![approval]).pending_request(), None);
        assert_eq!(status(ThreadState::Waiting, Vec::new()).pending_request(), None);
    }

    #[test]
    fn lists_answer_only_what_buttons_can() {
        let quick = |request| status(ThreadState::Waiting, vec![request]).quick_request().is_some();
        assert!(quick(request(RequestKind::Command, Vec::new())));
        assert!(!quick(request(RequestKind::Question, vec![question(FieldKind::Text, true)])));
        assert!(!quick(request(RequestKind::Mcp, Vec::new())));
    }

    #[test]
    fn only_an_mcp_request_without_fields_is_a_link() {
        assert_eq!(request(RequestKind::Mcp, Vec::new()).link().as_deref(), Some("https://example.com"));
        assert_eq!(request(RequestKind::Mcp, vec![question(FieldKind::Text, true)]).link(), None);
        assert_eq!(request(RequestKind::Access, Vec::new()).link(), None);
    }

    #[test]
    fn a_thread_waiting_on_the_desktop_app_awaits_elsewhere() {
        let mut thread = AgentThread {
            provider: "codex".into(),
            id: "t1".into(),
            title: String::new(),
            cwd: None,
            updated_at: 0,
            app_path: None,
            read_only: false,
            settings: AgentSettings::default(),
            status: AgentStatus { elsewhere: true, ..status(ThreadState::Waiting, Vec::new()) },
            in_terminal: false,
            capabilities: Vec::new(),
            config_options: Vec::new(),
        };
        assert!(thread.awaits_elsewhere());
        thread.read_only = true;
        assert!(!thread.awaits_elsewhere());
        thread.read_only = false;
        thread.status.requests = vec![request(RequestKind::Command, Vec::new())];
        assert!(!thread.awaits_elsewhere());
    }

    #[test]
    fn a_field_starts_with_its_preset_and_a_switch_with_false() {
        let preset = AgentQuestion { preset: Some("true".into()), ..question(FieldKind::Bool, true) };
        assert_eq!(preset.initial_answer(), ["true"]);
        assert_eq!(question(FieldKind::Bool, true).initial_answer(), ["false"]);
        assert!(question(FieldKind::Text, true).initial_answer().is_empty());
    }

    #[test]
    fn a_required_field_needs_more_than_spaces() {
        assert!(!accepts(&question(FieldKind::Text, true), "  "));
        assert!(accepts(&question(FieldKind::Text, true), " a "));
        assert!(accepts(&question(FieldKind::Text, false), ""));
        assert!(!question(FieldKind::Choice, true).accepts(Vec::new()));
        assert!(question(FieldKind::Choice, false).accepts(Vec::new()));
        assert!(question(FieldKind::Bool, true).accepts(Vec::new()));
    }

    #[test]
    fn a_number_has_to_be_one_and_within_its_range() {
        let number = AgentQuestion { min: Some(1.0), max: Some(5.0), ..question(FieldKind::Number, true) };
        assert!(accepts(&number, " 1 "));
        assert!(accepts(&number, "4.5"));
        assert!(!accepts(&number, "0.9"));
        assert!(!accepts(&number, "6"));
        assert!(!accepts(&number, "four"));
        assert!(!accepts(&number, ""));
        assert!(!accepts(&question(FieldKind::Number, false), "nan"));
        assert!(accepts(&question(FieldKind::Number, false), ""));
    }

    #[test]
    fn the_models_options_come_first_and_win() {
        let merged = merged_config_options(
            vec![option("tier", &["fast"], None)],
            vec![option("approval", &["never"], None), option("tier", &["slow"], None)],
        );
        assert_eq!(merged, [option("tier", &["fast"], None), option("approval", &["never"], None)]);
    }

    #[test]
    fn what_is_still_offered_is_kept() {
        let models = vec![model("a", true, &["low", "high"], Vec::new()), model("b", false, &["low", "high"], Vec::new())];
        let chosen = settings(Some("b"), Some("high"), &[("tier", "fast"), ("unknown", "kept")]);
        assert_eq!(chosen.aligned(models, vec![option("tier", &["slow", "fast"], Some("slow"))]), chosen);
    }

    #[test]
    fn what_is_no_longer_offered_gives_way_to_the_default() {
        let models = vec![model("a", true, &["low"], vec![option("tier", &["slow"], Some("slow"))])];
        let chosen = settings(Some("gone"), Some("high"), &[("tier", "fast"), ("mode", "old")]);
        let options = vec![option("mode", &["new"], None), option("approval", &["never"], Some("never"))];
        let expected = settings(Some("a"), Some("low"), &[("tier", "slow"), ("approval", "never")]);
        assert_eq!(chosen.aligned(models, options), expected);
    }

    #[test]
    fn without_a_default_model_the_settings_keep_theirs() {
        let chosen = settings(Some("gone"), Some("high"), &[]);
        assert_eq!(chosen.aligned(vec![model("a", false, &["low"], Vec::new())], Vec::new()), chosen);
    }
}
