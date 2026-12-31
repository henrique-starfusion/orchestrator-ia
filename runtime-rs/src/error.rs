use crate::state::TaskState;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Transição inválida: {from} -> {to}")]
    InvalidTransition { from: TaskState, to: TaskState },
    /// A task já terminou (cancelamento concorrente): o laço deve parar, não falhar.
    #[error("task {id} já terminal ({status}); ignorado {ignored} ({reason})")]
    AlreadyTerminal {
        id: String,
        status: TaskState,
        ignored: TaskState,
        reason: String,
    },
    #[error("Tarefa inexistente: {0}")]
    TaskNotFound(String),
    #[error("Critério vago ou curto demais: {0:?}")]
    VagueCriterion(String),
    #[error("{0}")]
    Workspace(String),
    #[error(
        "O banco {0} é de uma versão anterior à 0.4.88. Execute `orchestrator update` na \
         pasta do projeto para aplicar as migrações ao atualizar a versão do workspace. \
         Se a versão do projeto já estiver atualizada, siga o procedimento manual em \
         docs/troubleshooting.md. Essa conversão ainda precisa do Python 3.11 ou superior."
    )]
    OlderSchema(String),
    #[error("Configuração do ai-host: {0}")]
    AiHostConfig(String),
    #[error(transparent)]
    AiHost(#[from] crate::ai_host::CallError),
    #[error(
        "A tarefa {id} está em {status} neste projeto; \
         espere ela terminar{hint}, ou encerre-a com `task cancel {id}`."
    )]
    WorkspaceBusy {
        id: String,
        status: TaskState,
        hint: &'static str,
    },
    #[error(
        "A tarefa {id} foi interrompida em {status} e ainda ocupa este projeto. \
         Retome com `task resume {id}` ou desista com `task cancel {id}`. \
         No MCP, use `orchestrator_resume` ou `orchestrator_cancel`."
    )]
    WorkspaceInterrupted { id: String, status: TaskState },
    #[error(
        "A tarefa {id} parou em {status} e não dá para retomá-la. \
         Use `task cancel {id}` para liberar o projeto. No MCP, use `orchestrator_cancel`."
    )]
    WorkspaceStopped { id: String, status: TaskState },
    #[error(
        "A tarefa {id} já terminou ({status}), mas ainda está liberando o projeto. Tente de novo em instantes."
    )]
    WorkspaceFinishing { id: String, status: TaskState },
    #[error("a tarefa {0} já está sendo executada por outro processo")]
    TaskOwned(String),
    #[error("A tarefa não iniciou em segundo plano: {0}")]
    Background(String),
    #[error("Cancelamento pedido.")]
    CancelRequested,
    #[error("Pedido inválido: {0}")]
    Usage(String),
    #[error("O agente passou de {0} rodadas sem concluir.")]
    TooManyRounds(usize),
    #[error("A resposta final do agente fugiu do formato: {0}")]
    AgentAnswer(String),
    #[error("O agente parou com trabalho pendente: {0}")]
    AgentUnfinished(String),
    #[error("O prazo de {0} s do agente terminou.")]
    AgentDeadline(u64),
    #[error("{detail}")]
    Unanswered {
        reason: &'static str,
        detail: String,
    },
    /// Os recomeços acabaram: a tarefa para e espera um `task resume`.
    #[error("{detail}")]
    AiHostUnavailable {
        role: crate::agent::Role,
        detail: String,
    },
    #[error("Banco de dados: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("E/S: {0}")]
    Io(#[from] std::io::Error),
}

impl Error {
    pub(crate) fn is_busy(&self) -> bool {
        matches!(self, Self::Database(error) if matches!(
            error.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ))
    }
}
