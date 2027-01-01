//! Acompanhamento ao vivo. O fluxo grava eventos no banco e este leitor os transforma em
//! linhas, para `task watch`, para `run` e `task resume` em primeiro plano e para o log de `work`.

use crate::{
    Error, Result,
    ai_host::AiHost,
    checkpoint::{self, LockState},
    models::TaskRecord,
    redact,
    repository::{Repository, StoredEvent},
    state::TaskState,
    view,
};
use chrono::{DateTime, Local, Utc};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, Instant},
};

const PAGE: usize = 500;
const MAX_LINE: usize = 800;
const MIRROR_EVERY: Duration = Duration::from_millis(200);
/// O último evento é gravado logo depois do estado final.
const LAST_EVENTS: Duration = Duration::from_millis(300);
const MAX_FAILURES: u32 = 10;
/// O normal é um sinal a cada 30 s.
const SILENCE: i64 = 120;

pub struct Options {
    /// Desde o início da tarefa, e não só da etapa atual.
    pub all: bool,
    pub verbose: bool,
    pub json: bool,
    pub interval: Duration,
    pub timeout: Option<Duration>,
}

/// Por que o acompanhamento acabou.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Completed,
    /// Outro estado final.
    Failed,
    Question,
    Paused,
    /// O processo da tarefa morreu.
    Dead,
    /// Prazo do acompanhamento, não da tarefa.
    TimedOut,
}

impl End {
    /// Os mesmos códigos de `run`, e 2 para o prazo do acompanhamento.
    pub fn code(self) -> u8 {
        match self {
            Self::Completed => 0,
            Self::Failed | Self::Dead => 1,
            Self::TimedOut => 2,
            Self::Question => 3,
            Self::Paused => 4,
        }
    }
}

fn ended(project: &Path, task: &TaskRecord) -> Option<End> {
    if task.status == TaskState::Completed {
        Some(End::Completed)
    } else if task.status.is_terminal() {
        Some(End::Failed)
    } else if task.status == TaskState::WaitingForUser && !crate::repository::resume_pending(task) {
        Some(End::Question)
    } else if checkpoint::paused(task).is_some() {
        Some(End::Paused)
    } else if checkpoint::is_interrupted(project, task) {
        Some(End::Dead)
    } else {
        None
    }
}

fn human(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

/// Um passo do sinal periódico: o que é, há quanto tempo e o avanço.
fn active(step: &Value) -> Option<String> {
    let what = step["what"].as_str()?;
    let mut text = match step["role"].as_str() {
        Some(role) => format!("{role}: {what}"),
        None => what.to_owned(),
    };
    let seconds = step["seconds"].as_u64().unwrap_or(0);
    text.push_str(&format!(", há {}", human(seconds)));
    if let Some(advance) = step["advance"].as_str().filter(|a| !a.is_empty()) {
        text.push_str(&format!(" ({advance})"));
    }
    Some(text)
}

/// A etapa e a duração dela, para o sinal que chega sem agente nem suíte em andamento. Uma etapa
/// que acabou de começar já tem a própria linha.
fn stage(data: &Value) -> Option<String> {
    let name = data["stage"].as_str().filter(|s| !s.is_empty())?;
    let seconds = data["stage_seconds"].as_u64().filter(|n| *n > 0)?;
    let mut text = format!("etapa {name}");
    if let Some(iteration) = data["iteration"].as_i64().filter(|n| *n > 0) {
        text.push_str(&format!(", volta {iteration}"));
    }
    text.push_str(&format!(", há {}", human(seconds)));
    Some(text)
}

/// O evento em uma linha, ainda sem ocultar segredos. `None` para o que só `--verbose` mostra.
fn describe(event: &StoredEvent, verbose: bool) -> Option<String> {
    if event.kind.starts_with("subtask_") {
        return None;
    }
    let data = &event.data;
    let field = |name: &str| data[name].as_str().filter(|s| !s.is_empty());
    let role = event.role.as_deref().unwrap_or("agente");
    Some(match event.kind.as_str() {
        "state_changed" => {
            let mut text = format!("etapa {}", field("to").unwrap_or_default());
            if let Some(iteration) = data["iteration"].as_i64().filter(|n| *n > 0) {
                text.push_str(&format!(", volta {iteration}"));
            }
            if let Some(error) = field("error") {
                text.push_str(&format!(": {error}"));
            }
            text
        }
        "loop_progress" => {
            let steps: Vec<String> = ["step", "suite_step"]
                .iter()
                .filter_map(|name| active(&data[*name]))
                .collect();
            if !steps.is_empty() {
                format!("continua ativa: {}", steps.join("; "))
            } else if let Some(stage) = stage(data) {
                format!("continua ativa: {stage}")
            } else if verbose {
                "sinal de vida".into()
            } else {
                return None;
            }
        }
        "agent_started" => format!("{role}: usando {}", field("model").unwrap_or_default()),
        "agent_progress" => format!("{role}: {}", view::summary(event)),
        "agent_completed" => match field("error") {
            Some(error) => format!("{role}: falhou: {error}"),
            None => format!("{role}: concluiu"),
        },
        // O resumo das suítes repete o resultado de cada uma.
        "test_completed" if field("command").is_none() => {
            if !verbose {
                return None;
            }
            "suítes concluídas".into()
        }
        "validation_started" => "validação começou".into(),
        "validation_completed" => {
            let result = match field("status") {
                Some("approved") => "aprovada",
                Some("rejected") => "reprovada",
                other => other.unwrap_or("concluída"),
            };
            let mut text = format!("validação: {result}");
            if let Some(score) = data["score"].as_f64() {
                text.push_str(&format!(" (nota {score:.2})"));
            }
            if let Some(count) = data["blocking"].as_u64().filter(|n| *n > 0) {
                text.push_str(&format!(", {count} problema(s)"));
            }
            text
        }
        "agent_repair" => match data["wait_s"].as_f64() {
            Some(wait) => format!("{}; espera de {wait} s", view::summary(event)),
            None => view::summary(event),
        },
        "correction_requested" => "correção pedida".into(),
        "task_created" => "tarefa criada".into(),
        "task_queued" => format!(
            "entrou na fila: posição {}, tarefa da frente {}",
            data["queue_position"],
            field("blocked_by").unwrap_or_default()
        ),
        "routing_decided" => field("summary").unwrap_or("modelos escolhidos").to_owned(),
        "plan_created" => "plano pronto".into(),
        "task_completed" => "tarefa concluída".into(),
        _ => view::summary(event),
    })
}

fn clock(timestamp: &str) -> String {
    DateTime::parse_from_rfc3339(timestamp).map_or_else(
        |_| timestamp.to_owned(),
        |t| t.with_timezone(&Local).format("%H:%M:%S").to_string(),
    )
}

/// Uma linha com o horário de agora e sem segredos.
pub fn stamp(text: &str, host: Option<&AiHost>) -> String {
    let text = redact::line(text, host.map(AiHost::token), MAX_LINE);
    format!("{} {text}", Local::now().format("%H:%M:%S"))
}

struct Reader<'a> {
    id: &'a str,
    cursor: i64,
    verbose: bool,
    json: bool,
    token: Option<&'a str>,
    last_signal: Option<DateTime<Utc>>,
}

impl Reader<'_> {
    /// Mostra o que foi gravado desde a última leitura.
    fn drain(&mut self, repo: &Repository, out: &mut dyn Write) -> Result<()> {
        loop {
            let page = repo.event_page(self.id, self.cursor, PAGE)?;
            let more = page.len() == PAGE;
            for event in page {
                self.cursor = event.sequence;
                if let Ok(time) = DateTime::parse_from_rfc3339(&event.timestamp) {
                    self.last_signal = Some(time.with_timezone(&Utc));
                }
                let Some(text) = describe(&event, self.verbose) else {
                    continue;
                };
                if self.json {
                    let mut line = serde_json::to_value(&event)?;
                    redact::value(&mut line, self.token);
                    writeln!(out, "{line}")?;
                } else {
                    let text = redact::line(&text, self.token, MAX_LINE);
                    writeln!(out, "{} {text}", clock(&event.timestamp))?;
                }
            }
            if !more {
                return Ok(out.flush()?);
            }
        }
    }

    /// O estado é lido antes dos eventos: assim nenhum evento anterior ao fim se perde.
    fn step(&mut self, repo: &Repository, project: &Path) -> Result<Option<End>> {
        let end = ended(project, &repo.require(self.id)?);
        self.drain(repo, &mut io::stdout())?;
        if end.is_none() {
            return Ok(None);
        }
        sleep(LAST_EVENTS);
        // Uma retomada pode estar pegando a trava neste instante.
        if end == Some(End::Dead) && ended(project, &repo.require(self.id)?) != end {
            return Ok(None);
        }
        self.drain(repo, &mut io::stdout())?;
        Ok(end)
    }
}

/// Acompanha até a tarefa terminar ou parar. Só lê: a tarefa segue igual com ou sem isto.
pub fn follow(repo: &Repository, project: &Path, id: &str, options: &Options) -> Result<End> {
    let task = repo.require(id)?;
    // Só para ocultar o token. Sem configuração não há o que ocultar.
    let host = AiHost::from_env().ok();
    let notice = |text: &str| -> Result<()> {
        let line = stamp(text, host.as_ref());
        if options.json {
            let _ = writeln!(io::stderr(), "{line}");
        } else {
            writeln!(io::stdout(), "{line}")?;
        }
        Ok(())
    };
    let cursor = if options.all {
        0
    } else {
        repo.last_event(id, "state_changed")?
            .map_or(0, |e| e.sequence - 1)
    };
    let mut reader = Reader {
        id,
        cursor,
        verbose: options.verbose,
        json: options.json,
        token: host.as_ref().map(AiHost::token),
        last_signal: None,
    };
    notice(&format!(
        "acompanhando {id}: {}, volta {} de {} (Ctrl+C sai; a tarefa continua)",
        task.status, task.iteration, task.constraints.maximum_iterations
    ))?;
    let started = Instant::now();
    let mut failures = 0;
    let mut warned = false;
    let mut last_place = None;
    let end = loop {
        match reader.step(repo, project) {
            Ok(Some(end)) => break end,
            Ok(None) => match repo.queue_place(id) {
                Ok(place) => {
                    failures = 0;
                    if place != last_place
                        && let Some(place) = &place
                    {
                        notice(&view::queue_message(place))?;
                    }
                    last_place = place;
                }
                Err(Error::Database(_)) if failures < MAX_FAILURES => failures += 1,
                Err(error) => return Err(error),
            },
            // O banco pode estar ocupado: a próxima leitura continua do mesmo ponto.
            Err(Error::Database(_)) if failures < MAX_FAILURES => failures += 1,
            Err(error) => return Err(error),
        }
        // Tarefa do Python não tem trava: não dá para afirmar que o processo morreu.
        let age = reader
            .last_signal
            .map_or(0, |t| Utc::now().signed_duration_since(t).num_seconds());
        if last_place.is_none()
            && failures == 0
            && !warned
            && age > SILENCE
            && checkpoint::lock_state(project, id) == LockState::Absent
        {
            warned = true;
            notice(&format!(
                "sem sinal de vida há {age} s; o processo pode ter caído"
            ))?;
        }
        let mut pause = options.interval;
        if let Some(limit) = options.timeout {
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                break End::TimedOut;
            }
            pause = pause.min(left);
        }
        sleep(pause);
    };
    let task = repo.require(id)?;
    notice(&match end {
        End::Completed | End::Failed => format!("tarefa {id} terminou: {}", task.status),
        End::Question => format!(
            "a tarefa espera uma resposta: veja a pergunta com `task status {id}` e responda com `task resume {id} --message`"
        ),
        End::Paused => checkpoint::paused(&task)
            .unwrap_or_else(|| format!("a tarefa parou; continue com `task resume {id}`")),
        End::Dead if checkpoint::can_recover(project, id, task.iteration) => {
            format!("o processo da tarefa morreu; continue de onde parou com `task resume {id}`")
        }
        End::Dead => format!(
            "o processo da tarefa morreu e não há ponto para `task resume`; encerre-a com `task cancel {id}`"
        ),
        End::TimedOut => format!("parei de acompanhar; a tarefa continua em {}", task.status),
    })?;
    Ok(end)
}

/// Avisa o leitor mesmo se `work` entrar em pânico: sem isto ele esperaria para sempre.
struct Done<'a>(&'a AtomicBool);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Roda `work` e mostra na saída de erro os eventos da tarefa depois de `since`. Lê em conexão
/// própria, e uma falha ao ler ou mostrar é ignorada.
pub fn mirror<T>(
    database: &Path,
    id: &str,
    since: i64,
    host: &AiHost,
    work: impl FnOnce() -> T,
) -> T {
    let done = AtomicBool::new(false);
    let token = host.token();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut reader = Reader {
                id,
                cursor: since,
                verbose: false,
                json: false,
                token: Some(token),
                last_signal: None,
            };
            let mut repo = None;
            loop {
                let last = done.load(Ordering::SeqCst);
                if repo.is_none() {
                    repo = Repository::open_read_only(database).ok().flatten();
                }
                if let Some(repo) = &repo {
                    let _ = reader.drain(repo, &mut io::stderr());
                }
                if last {
                    return;
                }
                sleep(MIRROR_EVERY);
            }
        });
        let _done = Done(&done);
        work()
    })
}

/// O último evento gravado, para `mirror` começar depois dele.
/// Se a leitura falha, ele mostra desde o início: o acompanhamento nunca impede a tarefa.
pub fn position(repo: &Repository, id: &str) -> i64 {
    repo.last_sequence(id).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Event;
    use serde_json::json;

    #[test]
    fn a_failed_first_read_does_not_stop_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("t.db");
        let mut repo = Repository::open(&database).unwrap();
        let task = TaskRecord::new("x", &dir.path().to_string_lossy());
        repo.create(&task).unwrap();
        repo.add_event(&task.id, &Event::new("loop_progress", json!({})))
            .unwrap();
        assert!(position(&repo, &task.id) > 0);
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch("ALTER TABLE task_events RENAME TO fora")
            .unwrap();
        assert!(repo.last_sequence(&task.id).is_err());
        assert_eq!(position(&repo, &task.id), 0);
    }

    #[test]
    fn a_long_stage_without_steps_is_not_silent() {
        let dir = tempfile::tempdir().unwrap();
        let mut repo = Repository::open(&dir.path().join("t.db")).unwrap();
        let task = TaskRecord::new("x", &dir.path().to_string_lossy());
        repo.create(&task).unwrap();
        for seconds in [30, 60, 90] {
            let data = json!({
                "stage": "VALIDATING", "iteration": 2, "stage_seconds": seconds,
                "step": null, "suite_step": null,
            });
            repo.add_event(&task.id, &Event::new("loop_progress", data))
                .unwrap();
        }
        let mut reader = Reader {
            id: &task.id,
            cursor: 0,
            verbose: false,
            json: false,
            token: None,
            last_signal: None,
        };
        let mut out = Vec::new();
        reader.drain(&repo, &mut out).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert_eq!(shown.lines().count(), 3, "{shown}");
        let last = "continua ativa: etapa VALIDATING, volta 2, há 1 min 30 s";
        assert!(shown.trim_end().ends_with(last), "{shown}");
    }
}
