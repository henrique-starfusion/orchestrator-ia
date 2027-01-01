//! O que a tarefa está fazendo agora. Fica em memória até o sinal periódico ou até um
//! passo sem evento de início completar um segundo.

use crate::{models::now_iso, redact};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

/// Tamanho de um comando ou de uma linha de saída no acompanhamento.
pub const MAX_TEXT: usize = 160;

/// A suíte de antes da tarefa roda junto com o planejador: são dois passos ao mesmo tempo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Agent,
    Suite,
}

struct Active {
    what: String,
    role: Option<String>,
    model: Option<String>,
    started_at: String,
    since: Instant,
    advance: Option<String>,
    announced: bool,
}

impl Active {
    fn to_json(&self) -> Value {
        json!({
            "what": self.what, "role": self.role, "model": self.model,
            "started_at": self.started_at, "seconds": self.since.elapsed().as_secs(),
            "advance": self.advance,
        })
    }
}

#[derive(Default)]
struct State {
    stage: String,
    iteration: i64,
    entered: Option<Instant>,
    agent: Option<Active>,
    suite: Option<Active>,
}

impl State {
    fn lane(&mut self, lane: Lane) -> &mut Option<Active> {
        match lane {
            Lane::Agent => &mut self.agent,
            Lane::Suite => &mut self.suite,
        }
    }
}

/// Compartilhado entre o fluxo, a thread das suítes e o sinal periódico.
#[derive(Clone)]
pub struct Tracker {
    state: Arc<Mutex<State>>,
    token: Arc<str>,
}

impl Tracker {
    /// `token`: o do ai-host, para ocultá-lo.
    pub fn new(token: &str) -> Self {
        Self {
            state: Arc::default(),
            token: token.into(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Uma linha curta, sem segredos.
    pub fn safe(&self, text: &str) -> String {
        redact::line(text, Some(&self.token), MAX_TEXT)
    }

    pub fn enter(&self, stage: &str, iteration: i64) {
        let mut state = self.lock();
        state.stage = stage.to_owned();
        state.iteration = iteration;
        state.entered = Some(Instant::now());
    }

    pub fn start(&self, lane: Lane, what: &str, role: Option<&str>, model: Option<&str>) {
        self.start_step(lane, what, role, model, true);
    }

    pub(crate) fn start_unannounced(&self, what: &str, role: Option<&str>, model: Option<&str>) {
        self.start_step(Lane::Agent, what, role, model, false);
    }

    fn start_step(
        &self,
        lane: Lane,
        what: &str,
        role: Option<&str>,
        model: Option<&str>,
        announced: bool,
    ) {
        let active = Active {
            what: self.safe(what),
            role: role.map(str::to_owned),
            model: model.map(|model| self.safe(model)),
            started_at: now_iso(),
            since: Instant::now(),
            advance: None,
            announced,
        };
        *self.lock().lane(lane) = Some(active);
    }

    pub fn advance(&self, lane: Lane, text: &str) {
        let text = self.safe(text);
        if let Some(active) = self.lock().lane(lane) {
            active.advance = Some(text);
        }
    }

    pub fn finish(&self, lane: Lane) {
        *self.lock().lane(lane) = None;
    }

    #[cfg(test)]
    pub fn snapshot(&self) -> Value {
        self.signal_snapshot(true).unwrap()
    }

    pub(crate) fn signal_snapshot(&self, periodic: bool) -> Option<Value> {
        let mut state = self.lock();
        if !periodic
            && !state
                .agent
                .as_ref()
                .is_some_and(|step| !step.announced && step.since.elapsed().as_secs() >= 1)
        {
            return None;
        }
        if let Some(step) = &mut state.agent {
            step.announced = true;
        }
        Some(json!({
            "stage": state.stage, "iteration": state.iteration,
            "stage_seconds": state.entered.map_or(0, |since| since.elapsed().as_secs()),
            "step": state.agent.as_ref().map(Active::to_json),
            "suite_step": state.suite.as_ref().map(Active::to_json),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_both_steps_without_secrets() {
        let tracker = Tracker::new("inventado123");
        tracker.enter("SELECTING_AGENTS", 0);
        tracker.start(
            Lane::Agent,
            "esperando o modelo",
            Some("planner"),
            Some("a/inventado123"),
        );
        tracker.start(Lane::Suite, "npm test", None, None);
        tracker.advance(Lane::Suite, "saída inventado123");
        let now = tracker.snapshot();
        assert_eq!(now["stage"], "SELECTING_AGENTS");
        assert!(now["stage_seconds"].is_u64(), "{now}");
        assert_eq!(now["step"]["role"], "planner");
        assert_eq!(now["step"]["model"], "a/***");
        assert_eq!(now["suite_step"]["advance"], "saída ***");
        tracker.finish(Lane::Agent);
        let now = tracker.snapshot();
        assert!(now["step"].is_null());
        assert_eq!(now["suite_step"]["what"], "npm test");
    }
}
