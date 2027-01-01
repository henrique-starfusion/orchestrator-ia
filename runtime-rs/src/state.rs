//! Máquina de estados da tarefa (`tasks/state_machine.py`).

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

macro_rules! states {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum TaskState { $(#[serde(rename = $name)] $variant),+ }

        impl TaskState {
            pub const ALL: &'static [TaskState] = &[$(TaskState::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $(TaskState::$variant => $name),+ }
            }
        }

        impl FromStr for TaskState {
            type Err = String;
            fn from_str(s: &str) -> std::result::Result<Self, String> {
                match s {
                    $($name => Ok(TaskState::$variant),)+
                    _ => Err(format!("estado desconhecido: {s:?}")),
                }
            }
        }
    };
}

states! {
    Received => "RECEIVED",
    Queued => "QUEUED",
    Analyzing => "ANALYZING",
    RetrievingMemory => "RETRIEVING_MEMORY",
    Planning => "PLANNING",
    SelectingAgents => "SELECTING_AGENTS",
    Executing => "EXECUTING",
    Testing => "TESTING",
    Validating => "VALIDATING",
    Correcting => "CORRECTING",
    UpdatingDocumentation => "UPDATING_DOCUMENTATION",
    Consolidating => "CONSOLIDATING",
    Completed => "COMPLETED",
    Incomplete => "INCOMPLETE",
    Failed => "FAILED",
    WaitingForUser => "WAITING_FOR_USER",
    Cancelled => "CANCELLED",
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

use TaskState::*;

impl TaskState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Completed | Incomplete | Failed | Cancelled)
    }

    /// Ocupa o workspace: já começou e ainda não terminou.
    pub fn is_active(self) -> bool {
        !self.is_terminal() && !matches!(self, Received | Queued)
    }

    pub fn can_resume(self) -> bool {
        !self.is_terminal()
    }

    /// Meio do pipeline. Task órfã retomada daqui recomeça por ANALYZING
    /// (bug-110): não há contexto de agente vivo para continuar de onde parou.
    pub fn is_mid_pipeline(self) -> bool {
        self.is_active() && !matches!(self, Analyzing | WaitingForUser)
    }

    fn next(self) -> &'static [TaskState] {
        match self {
            // COMPLETED/INCOMPLETE: delegate de papel único finaliza sem workflow.
            Received => &[Queued, Analyzing, Cancelled, Failed, Completed, Incomplete],
            Queued => &[Analyzing, Received, Cancelled, Failed],
            Analyzing => &[RetrievingMemory, Cancelled, Failed],
            RetrievingMemory => &[Planning, Cancelled, Failed],
            Planning => &[SelectingAgents, Cancelled, Failed, WaitingForUser],
            SelectingAgents => &[Executing, Cancelled, Failed, Incomplete],
            // COMPLETED: premissa factual incorreta encerra sem gates artificiais.
            Executing => &[
                Completed,
                Testing,
                Correcting,
                Cancelled,
                Failed,
                Incomplete,
                WaitingForUser,
            ],
            Testing => &[Validating, Correcting, Cancelled, Failed, Incomplete],
            Validating => &[
                Correcting,
                UpdatingDocumentation,
                Cancelled,
                Failed,
                Incomplete,
                WaitingForUser,
            ],
            Correcting => &[Executing, Testing, Cancelled, Failed, Incomplete],
            UpdatingDocumentation => &[Consolidating, Cancelled, Failed, Incomplete],
            Consolidating => &[Completed, Incomplete, Failed],
            WaitingForUser => &[Planning, Executing, Cancelled, Incomplete, Analyzing],
            Completed | Incomplete | Failed | Cancelled => &[],
        }
    }

    /// Transição para o próprio estado é aceita e não faz nada.
    pub fn check_transition(self, to: TaskState) -> Result<()> {
        let allowed =
            self == to || self.next().contains(&to) || (to == Analyzing && self.is_mid_pipeline());
        if allowed {
            Ok(())
        } else {
            Err(Error::InvalidTransition { from: self, to })
        }
    }
}
