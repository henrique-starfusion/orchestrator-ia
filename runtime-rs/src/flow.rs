//! O fluxo de uma tarefa: planejar, desenvolver, testar, validar e corrigir, voltando a
//! testar e validar até aprovar ou esgotar os limites (`tasks/service.py`).

use crate::{
    Error, Result,
    agent::{self, Attempt, Job, Role},
    ai_host::AiHost,
    analysis::{self, Analysis},
    checkpoint::{Checkpoint, Owner},
    documentation::{self, Review},
    git_workspace::Baseline,
    integrity,
    models::{TaskConstraints, TaskRecord, now_iso},
    policies::Policies,
    prompts::{self, Evidence, Execution, Report, ReportStatus},
    repository::{AgentRun, Artifact, Event, Repository, TransitionNote},
    state::TaskState,
    testing::{self, TestRun},
    validation::{self, Issue, Judgement, Verdict},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Artefato com o `Summary` de uma execução.
pub const RESULT_ARTIFACT: &str = "task_result";

const STRATEGY: &str = "execute_review_repair";
const MAX_ROUNDS: usize = 120;
const MAX_RESTARTS: u32 = 3;
const AI_HOST_RESTARTS: &str = "ai_host_restarts";
const AI_HOST_INTERRUPTED: &str = "AI-HOST-INTERRUPTED";
/// Menos que isto não dá para um agente concluir nada.
const MIN_AGENT_TIME: Duration = Duration::from_secs(60);
/// O runtime Python usa este sinal para saber que a tarefa tem dono vivo.
const HEARTBEAT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Serialize)]
pub struct Models {
    pub planner: String,
    pub executor: String,
    pub validator: String,
}

impl Models {
    /// O que foi pedido para a tarefa, ou o padrão. `claude` sozinho é `claude/default`.
    pub fn of(limits: &TaskConstraints) -> Self {
        let pick = |choice: &Option<String>, default: &str| {
            let name = choice.as_deref().unwrap_or(default);
            if name.contains('/') {
                name.to_owned()
            } else {
                format!("{name}/default")
            }
        };
        Self {
            planner: pick(&limits.planner, "claude"),
            executor: pick(&limits.executor, "codex"),
            validator: pick(&limits.validator, "claude"),
        }
    }
}

/// `codex/default` -> `codex`.
fn provider(model: &str) -> &str {
    model.split('/').next().unwrap_or(model)
}

impl Models {
    /// Quem valida não pode ser quem fez.
    pub fn check(&self) -> Result<()> {
        if provider(&self.executor) == provider(&self.validator) {
            return Err(Error::Usage(format!(
                "o validador ({}) precisa ser de um provedor diferente do executor ({})",
                self.validator, self.executor
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct Summary {
    #[serde(skip)]
    pub task: TaskRecord,
    pub changed_files: BTreeSet<String>,
    pub tests: Vec<TestRun>,
    pub validation: Option<Verdict>,
    /// Relato do último executor.
    pub report: String,
    pub warnings: BTreeSet<String>,
}

pub struct Flow<'a> {
    pub repo: Repository,
    pub database: &'a Path,
    pub host: &'a AiHost,
    pub project: &'a Path,
    pub policies: Policies,
    pub models: Models,
    /// Acompanhamento ao vivo, uma linha por acontecimento.
    pub report: &'a mut dyn FnMut(&str),
}

/// O que uma execução do fluxo acumula.
struct Run {
    task: TaskRecord,
    analysis: Analysis,
    memories: Vec<String>,
    deadline: Instant,
    done: Checkpoint,
    /// Continua de um `Checkpoint`: o plano e os testes de antes já existem.
    resumed: bool,
}

impl Run {
    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

/// Como terminou uma volta do ciclo.
enum Step {
    Correct,
    Finished,
}

impl Flow<'_> {
    /// Roda a tarefa até um estado final ou uma pergunta ao usuário. Falha de um agente ou
    /// do ai-host vira o estado da tarefa; `Err` é só para o que impede até de registrá-lo.
    pub fn run(&mut self, mut task: TaskRecord) -> Result<Summary> {
        self.models.check()?;
        let id = task.id.clone();
        let _owner = Owner::claim(self.project, &id)?;
        // Outro processo pode tê-la levado adiante enquanto esperávamos a trava.
        if let Some(current) = self.repo.get(&id)?
            && current.status != task.status
        {
            return Err(Error::Usage(format!(
                "a tarefa {id} passou a {} enquanto esta execução começava",
                current.status
            )));
        }
        let interrupted = task.status.is_active() && task.status != TaskState::WaitingForUser;
        let saved = if interrupted {
            self.recover(&mut task)?
        } else {
            None
        };
        let resumed = saved.is_some();
        let done = saved.unwrap_or_default();
        let reason = match task.status {
            TaskState::WaitingForUser => "resume after user input",
            _ if interrupted => "resume after interruption",
            _ => "start analysis",
        };
        self.repo.admit(&mut task, TransitionNote::new(reason))?;
        let _heartbeat = Heartbeat::start(self.database, &task.id);
        let limit = task.constraints.maximum_duration_seconds.max(0) as u64;
        let mut run = Run {
            analysis: analysis::analyze(&task.prompt, &root_entries(self.project)),
            task,
            memories: vec![],
            deadline: Instant::now() + Duration::from_secs(limit),
            done,
            resumed,
        };
        if let Err(error) = self.stages(&mut run) {
            self.stop(&mut run, error)?;
        }
        Checkpoint::remove(self.project, &id);
        let summary = Summary {
            task: run.task,
            changed_files: run.done.changed,
            tests: run.done.tests,
            validation: run.done.verdict,
            report: run.done.report,
            warnings: run.done.warnings,
        };
        // Quem pediu pode não ser quem executa: o resultado precisa estar no banco.
        let mut meta = serde_json::to_value(&summary)?;
        meta["task_status"] = summary.task.status.as_str().into();
        let result = Artifact {
            kind: RESULT_ARTIFACT.into(),
            path: String::new(),
            meta,
        };
        self.repo.add_artifact(&summary.task.id, &result)?;
        Ok(summary)
    }

    /// O que a execução interrompida deixou. `None` se ela caiu antes de alterar o projeto.
    fn recover(&mut self, task: &mut TaskRecord) -> Result<Option<Checkpoint>> {
        let Some(mut done) = Checkpoint::load(self.project, &task.id)? else {
            if task.iteration == 0 {
                return Ok(None);
            }
            return Err(Error::Usage(format!(
                "a tarefa {} caiu sem deixar um ponto de retomada. O que ela alterou está no \
                 projeto; encerre-a com `cancel {0}` e peça de novo",
                task.id
            )));
        };
        if let Some(start) = &done.start {
            let changes = start.changes();
            let files = changes.files.into_iter();
            done.changed
                .extend(files.filter(|f| !agent::is_runtime_state(f)));
            done.warnings.extend(changes.warnings);
        }
        if !done.changed.is_empty() {
            // O agente que caiu não chegou a dizer quem respondeu.
            done.authors
                .insert(provider(&self.models.executor).to_owned());
        }
        done.warnings.insert(
            "A tarefa foi interrompida e retomada: o que mudou no projeto nesse intervalo \
             conta como alteração dela."
                .into(),
        );
        // A volta interrompida recomeça; em CORRECTING a anterior já tinha terminado.
        if !matches!(task.status, TaskState::Correcting) && task.status.is_mid_pipeline() {
            task.iteration = (task.iteration - 1).max(0);
        }
        Ok(Some(done))
    }

    fn checkpoint(&self, run: &Run) -> Result<()> {
        run.done.save(self.project, &run.task.id)
    }

    fn stages(&mut self, run: &mut Run) -> Result<()> {
        self.plan(run)?;
        loop {
            // Metade é para testar e validar.
            if run.left() < 2 * MIN_AGENT_TIME {
                return self.finish(run, TaskState::Incomplete, "maximum_duration_seconds");
            }
            if run.task.iteration >= run.task.constraints.maximum_iterations {
                return self.finish(run, TaskState::Incomplete, "maximum_iterations");
            }
            run.task.iteration += 1;
            self.repo.save(&mut run.task)?;
            match self.iterate(run) {
                Ok(Step::Correct) => {}
                Ok(Step::Finished) => return Ok(()),
                Err(Error::Unanswered { reason, detail }) => {
                    check_cancelled(&self.repo, &run.task.id)?;
                    run.done.warnings.insert(detail);
                    return self.finish(run, TaskState::Incomplete, reason);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Um cancelamento ou erro no meio do fluxo.
    fn stop(&mut self, run: &mut Run, error: Error) -> Result<()> {
        match error {
            Error::CancelRequested | Error::AlreadyTerminal { .. } => {
                run.task = self.repo.require(&run.task.id)?;
                if run.task.status.is_terminal() {
                    return Ok(()); // quem encerrou já registrou
                }
                run.task = self.repo.cancel(&run.task.id, "cancel requested")?;
                self.repo.add_episode(&run.task, STRATEGY)
            }
            error => {
                let message = error.to_string();
                let note = TransitionNote {
                    error: Some(&message),
                    ..TransitionNote::new("unhandled error")
                };
                match self.repo.transition(&mut run.task, TaskState::Failed, note) {
                    Ok(()) => {
                        self.event(run, "task_failed", None, json!({"error": message}))?;
                        self.repo.add_episode(&run.task, STRATEGY)
                    }
                    // Outro processo encerrou a tarefa neste meio-tempo.
                    Err(Error::AlreadyTerminal { .. }) => {
                        run.task = self.repo.require(&run.task.id)?;
                        Ok(())
                    }
                    Err(_) => Err(error),
                }
            }
        }
    }

    fn plan(&mut self, run: &mut Run) -> Result<()> {
        let found = run.analysis.clone();
        run.task.task_type = found.task_type.clone();
        run.task.languages = found.languages.clone();
        run.task.risk = found.risk.clone();
        run.task.complexity = found.complexity.clone();
        run.task.requirements = found.requirements.clone();
        run.task.acceptance_criteria = found.acceptance_criteria.clone();
        // A pergunta e a resposta do usuário sobrevivem à nova análise.
        let previous = run.task.analysis.take();
        let mut analysis = serde_json::to_value(&found)?;
        for (key, value) in previous
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            let kept = key.starts_with("user_") || key.starts_with("plan_");
            if kept || matches!(key.as_str(), "requires_input_count" | AI_HOST_RESTARTS) {
                analysis[key] = value.clone();
            }
        }
        run.task.analysis = Some(analysis);
        self.repo.save(&mut run.task)?;

        self.move_to(run, TaskState::RetrievingMemory, "memory lookup", None)?;
        run.memories = self.repo.search_memories(&run.task.prompt, 3)?;

        self.move_to(run, TaskState::Planning, "planning", None)?;
        let models = serde_json::to_value(&self.models)?;
        let mut plan = json!({
            "strategy": STRATEGY,
            "models": models,
            "steps": ["plan", "develop", "test", "validate", "correct"],
            "acceptance_criteria": run.task.acceptance_criteria,
            "maximum_iterations": run.task.constraints.maximum_iterations,
        });
        if let Some(script) = analysis::compatible_loop(&run.analysis) {
            plan["loop"] = json!(script.id);
        }
        run.task.plan = Some(plan);
        self.repo.save(&mut run.task)?;
        self.repo.add_routing(&run.task.id, STRATEGY, &models)?;

        self.move_to(run, TaskState::SelectingAgents, "select agents", None)?;
        self.event(run, "routing_decided", None, models)?;
        if run.resumed {
            return Ok(());
        }
        let suites = testing::discover_all(self.project);
        let prompt = prompts::planner(&run.task, &run.analysis, &suites, &run.memories);
        let model = self.models.planner.clone();
        // O que já falha antes da tarefa não é culpa dela (bug-065). As suítes rodam enquanto
        // o planejador, que só lê, trabalha: as duas esperas viram uma.
        let project = self.project;
        let deadline = run.deadline;
        let suite_limit = self.policies.suite_timeout();
        let id = run.task.id.as_str();
        let mut test_repo = Repository::open(self.database)?;
        let stop = AtomicBool::new(false);
        let (attempt, tests) = std::thread::scope(|scope| {
            let tests = scope.spawn(|| {
                testing::run(
                    project,
                    &suites,
                    &[],
                    deadline,
                    suite_limit,
                    &stop,
                    &mut |progress| record_test_progress(&mut test_repo, id, progress, "baseline:"),
                )
            });
            let attempt = self.agent(run, Role::Planner, &model, &prompt, None);
            if attempt.is_err() {
                stop.store(true, Ordering::Relaxed); // a tarefa acabou aqui
            }
            let tests = tests.join();
            (
                attempt,
                tests.unwrap_or_else(|p| std::panic::resume_unwind(p)),
            )
        });
        let attempt = attempt?;
        run.done.baseline_tests = tests?;
        for result in &run.done.baseline_tests {
            self.report_test(result, "baseline:");
            if result.status == "timeout" {
                run.done.warnings.insert(format!(
                    "Teste antes da tarefa, `{}`: {}",
                    result.label(),
                    result.note
                ));
            }
        }
        // O plano ajuda, mas não é condição: sem ele o executor ainda tem os critérios.
        let refined = match attempt.result {
            Ok(text) => {
                run.done.plan = Some(text.clone());
                json!({"plan_refined": true, "plan_text": text})
            }
            Err(error) => {
                run.done
                    .warnings
                    .insert(format!("Sem plano do modelo: {error}"));
                json!({"plan_refined": false, "plan_refine_failure": error.to_string()})
            }
        };
        self.annotate(run, refined)?;
        self.event(run, "plan_created", None, json!({"plan": run.task.plan}))
    }

    /// Desenvolver ou corrigir, testar e validar, uma vez.
    fn iterate(&mut self, run: &mut Run) -> Result<Step> {
        let first = run.done.start.is_none();
        let role = if run.task.iteration > 1 {
            Role::Corrector
        } else {
            Role::Executor
        };
        let reason = format!("{} iter={}", role.name(), run.task.iteration);
        self.move_to(run, TaskState::Executing, &reason, Some(role))?;
        if first {
            // Depois das suítes de antes da tarefa: o que elas geram não é entrega.
            run.done.start = Some(Baseline::capture(self.project));
        }
        self.checkpoint(run)?;
        let (report, failure) = self.develop(run, role)?;
        self.checkpoint(run)?;
        if let Some(report) = &report {
            match report.status {
                ReportStatus::PremiseWrong if run.done.changed.is_empty() => {
                    return self.premise_wrong(run, &report.summary);
                }
                ReportStatus::NeedsDecision if run.done.changed.is_empty() => {
                    return self.needs_decision(run, report);
                }
                _ => {}
            }
        }
        if let Some(error) = failure.as_ref().filter(|_| run.done.changed.is_empty()) {
            let issue = Issue::blocking("AGENT-FAILED", format!("{}: {error}", role.name()));
            run.done.verdict = Some(Verdict::rejected(issue, "o agente falhou sem alterar nada"));
            run.done.tests.clear();
            return self.decide(run);
        }

        self.move_to(run, TaskState::Testing, "deterministic tests", None)?;
        run.done.tests = self.test(run)?;
        let results: Vec<Value> = run
            .done
            .tests
            .iter()
            .map(|t| json!({"command": t.label(), "status": t.status}))
            .collect();
        self.event(run, "test_completed", None, json!({"results": results}))?;

        self.move_to(
            run,
            TaskState::Validating,
            "independent validation",
            Some(Role::Validator),
        )?;
        if self.validate(run, failure.as_ref())? {
            self.decide(run)
        } else {
            self.finish(
                run,
                TaskState::Incomplete,
                "independent_validation_unavailable",
            )?;
            Ok(Step::Finished)
        }
    }

    /// Roda o executor, mandando continuar enquanto ele disser que parou no meio.
    /// Devolve o relatório e, se o agente não chegou ao fim, o erro dele.
    fn develop(&mut self, run: &mut Run, role: Role) -> Result<(Option<Report>, Option<Error>)> {
        let model = self.models.executor.clone();
        let format = prompts::report_format();
        let mut remaining: Option<Vec<String>> = None;
        loop {
            let suites = testing::discover(self.project, &run.done.changed);
            let prompt = prompts::executor(
                &run.task,
                &run.analysis,
                &suites,
                &run.memories,
                &Execution {
                    plan: run.done.plan.as_deref(),
                    issues: run
                        .done
                        .verdict
                        .as_ref()
                        .map_or(&[], |v| &v.blocking_issues),
                    tests: &run.done.tests,
                    changed: &run.done.changed,
                    remaining: remaining.as_deref(),
                },
            );
            let attempt = self.agent(run, role, &model, &prompt, Some(&format))?;
            let changed = !attempt.changed_files.is_empty();
            run.done.changed.extend(attempt.changed_files);
            run.done.warnings.extend(attempt.warnings);
            run.done
                .authors
                .extend(attempt.models.iter().map(|m| provider(m).to_owned()));
            let text = match attempt.result {
                Ok(text) => text,
                Err(error) if !changed && transient(&error) => {
                    self.checkpoint(run)?;
                    self.restart(run, role, &error)?;
                    continue;
                }
                Err(error) => return Ok((None, Some(error))),
            };
            let report: Report = match serde_json::from_str(&text) {
                Ok(report) => report,
                Err(error) => {
                    run.done.report = text;
                    let error = Error::AgentAnswer(error.to_string());
                    return Ok((None, Some(error)));
                }
            };
            run.done.report = report.summary.clone();
            let again = report.status == ReportStatus::Incomplete
                && run.done.continuations < self.policies.max_plan_continuations
                && run.left() >= 2 * MIN_AGENT_TIME;
            if !again {
                let pending = match report.status {
                    ReportStatus::Incomplete => Some(report.remaining.join("; ")),
                    // Com arquivos já alterados não dá para pausar sem perder o rastro deles.
                    ReportStatus::NeedsDecision if !run.done.changed.is_empty() => {
                        Some(format!("espera uma decisão: {}", report.question))
                    }
                    _ => None,
                };
                return Ok((Some(report), pending.map(Error::AgentUnfinished)));
            }
            run.done.continuations += 1;
            (self.report)(&format!(
                "plano incompleto, continuando ({}/{})",
                run.done.continuations, self.policies.max_plan_continuations
            ));
            remaining = Some(report.remaining);
        }
    }

    fn restart(&mut self, run: &mut Run, role: Role, error: &Error) -> Result<()> {
        check_cancelled(&self.repo, &run.task.id)?;
        let used = run
            .task
            .analysis
            .as_ref()
            .and_then(|a| a[AI_HOST_RESTARTS].as_u64())
            .unwrap_or(0);
        // A mensagem do servidor pode conter conteúdo do turno. Registre apenas a causa.
        let error = match error {
            Error::AiHost(crate::ai_host::CallError::Status { status, .. }) => {
                format!("HTTP {status}")
            }
            _ => "erro de transporte".into(),
        };
        if used >= u64::from(MAX_RESTARTS) {
            return Err(Error::Unanswered {
                reason: "ai_host_unavailable",
                detail: format!(
                    "O ai-host não respondeu após {MAX_RESTARTS} recomeços ({}): {error}",
                    role.name()
                ),
            });
        }
        let pause = self.policies.restart_pause.saturating_mul(1 << used);
        let minimum = if role == Role::Validator {
            MIN_AGENT_TIME
        } else {
            2 * MIN_AGENT_TIME
        };
        let deadline_error = || Error::Unanswered {
            reason: "maximum_duration_seconds",
            detail: format!(
                "Sem prazo para chamar {} novamente após falha do ai-host ({error}).",
                role.name()
            ),
        };
        if run.left() <= pause.saturating_add(minimum) {
            return Err(deadline_error());
        }
        self.annotate(run, json!({(AI_HOST_RESTARTS): used + 1}))?;
        let summary = format!(
            "{}: recomeço {}/{MAX_RESTARTS} após falha do ai-host ({error})",
            role.name(),
            used + 1
        );
        self.event(
            run,
            "agent_repair",
            Some(role),
            json!({
                "summary": summary, "error": error, "restart": used + 1,
                "limit": MAX_RESTARTS, "wait_s": pause.as_secs_f64(),
            }),
        )?;
        (self.report)(&summary);
        let until = Instant::now() + pause;
        loop {
            check_cancelled(&self.repo, &run.task.id)?;
            if run.left() <= minimum {
                return Err(deadline_error());
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(
                left.min(Duration::from_millis(200))
                    .min(run.left().saturating_sub(minimum)),
            );
        }
    }

    fn test(&mut self, run: &Run) -> Result<Vec<TestRun>> {
        let suites = testing::discover(self.project, &run.done.changed);
        testing::run(
            self.project,
            &suites,
            &run.done.baseline_tests,
            run.deadline,
            self.policies.suite_timeout(),
            &AtomicBool::new(false),
            &mut |progress| {
                record_test_progress(&mut self.repo, &run.task.id, progress, "")?;
                if let testing::Progress::Finished(result) = progress {
                    self.report_test(result, "");
                }
                Ok(())
            },
        )
    }

    /// `phase` distingue as suítes que rodaram antes da tarefa.
    fn report_test(&mut self, result: &TestRun, phase: &str) {
        let moment = if phase.is_empty() {
            "teste"
        } else {
            "teste antes da tarefa"
        };
        // Antes da tarefa nada foi "introduzido" por ela.
        let kind = result
            .failure_kind
            .filter(|_| phase.is_empty())
            .map(|k| format!(" ({k})"))
            .unwrap_or_default();
        let label = result.label();
        (self.report)(&format!("{moment}: {label} -> {}{kind}", result.status));
    }

    /// Regras e depois o modelo. `false` quando tudo dependia do modelo e ele não respondeu:
    /// trabalho que ninguém conferiu não pode sair como aprovado (bug-089).
    fn validate(&mut self, run: &mut Run, failure: Option<&Error>) -> Result<bool> {
        self.event(run, "validation_started", None, json!({}))?;
        let mut verdict = validation::check(
            &mut run.task.acceptance_criteria,
            &run.done.changed,
            &run.done.tests,
            self.project,
        );
        let mut interrupted = None;
        if let Some(error) = failure {
            let text = format!(
                "O agente parou antes de concluir ({error}). Continue do que já está no disco."
            );
            if transient(error) {
                interrupted = Some(Issue::blocking(AI_HOST_INTERRUPTED, text));
            } else {
                verdict.block(Issue::blocking("AGENT-UNFINISHED", text), 0.2);
            }
        }
        let docs = documentation::review(self.project, &run.done.changed);
        if docs.validation != "passed" {
            verdict.block(Issue::blocking("DOC-LINKS", docs.reason.as_str()), 0.8);
        }
        let diff = run
            .done
            .start
            .as_ref()
            .map_or(String::new(), |b| b.diff(&run.done.changed));
        let findings = integrity::analyze(&diff);
        for (i, finding) in findings.iter().enumerate() {
            let text = format!("{}: {}", finding.path, finding.detail);
            verdict
                .non_blocking_issues
                .push(Issue::note(&format!("TEST-INTEGRITY-{:02}", i + 1), text));
        }
        let mut issues = verdict.blocking_issues.clone();
        issues.extend(interrupted.iter().cloned());
        let prompt = prompts::validator(
            &run.task,
            &Evidence {
                report: &run.done.report,
                changed: &run.done.changed,
                diff: &diff,
                tests: &run.done.tests,
                baseline_tests: &run.done.baseline_tests,
                issues: &issues,
                integrity: &findings,
            },
        );
        let judgement = match self.judge(run, &prompt) {
            Err(error @ Error::Unanswered { .. }) => {
                if verdict.approved {
                    run.task.last_score = None;
                    self.repo.save(&mut run.task)?;
                    run.done.verdict = None;
                } else {
                    self.record_validation(run, verdict)?;
                }
                return Err(error);
            }
            result => result?,
        };
        if let Some(issue) = interrupted {
            verdict.block(issue, 0.2);
        }
        let judged = match judgement {
            Ok(judgement) => {
                verdict.judge(judgement, self.policies.minimum_validation_score);
                true
            }
            Err(reason) => {
                verdict.summary = format!("Sem validação independente: {reason}");
                run.done.warnings.insert(verdict.summary.clone());
                false
            }
        };
        let usable = judged || !verdict.approved;
        if !usable {
            let issue = Issue::blocking("VALIDATOR-UNAVAILABLE", verdict.summary.as_str());
            verdict.block(issue, 0.5);
        }
        self.record_validation(run, verdict)?;
        Ok(usable)
    }

    fn record_validation(&mut self, run: &mut Run, verdict: Verdict) -> Result<()> {
        run.task.last_score = Some(verdict.score);
        self.repo.save(&mut run.task)?;
        self.repo
            .add_validation(&run.task.id, run.task.iteration, &verdict)?;
        let data = json!({"status": verdict.status(), "score": verdict.score});
        self.event(run, "validation_completed", Some(Role::Validator), data)?;
        run.done.verdict = Some(verdict);
        Ok(())
    }

    /// O erro de dentro é o motivo de não haver julgamento.
    fn judge(
        &mut self,
        run: &mut Run,
        prompt: &str,
    ) -> Result<std::result::Result<Judgement, String>> {
        if run.left() < MIN_AGENT_TIME {
            return Ok(Err("o prazo da tarefa acabou".into()));
        }
        let model = self.models.validator.clone();
        let format = validation::judgement_format();
        let attempt = loop {
            let attempt = self.agent(run, Role::Validator, &model, prompt, Some(&format))?;
            match &attempt.result {
                Err(error) if transient(error) => self.restart(run, Role::Validator, error)?,
                _ => break attempt,
            }
        };
        let same = attempt
            .models
            .iter()
            .any(|m| run.done.authors.contains(provider(m)));
        if same {
            return Ok(Err(
                "o ai-host respondeu com o mesmo provedor que escreveu o código".into(),
            ));
        }
        Ok(attempt
            .result
            .and_then(|text| {
                serde_json::from_str(&text).map_err(|e| Error::AgentAnswer(e.to_string()))
            })
            .map_err(|e| e.to_string()))
    }

    /// Conclui, manda corrigir ou desiste, conforme o último veredito.
    fn decide(&mut self, run: &mut Run) -> Result<Step> {
        let Some(verdict) = run.done.verdict.clone() else {
            return Ok(Step::Correct);
        };
        let mut seen = BTreeSet::new();
        for issue in &verdict.blocking_issues {
            if issue.id == AI_HOST_INTERRUPTED {
                continue;
            }
            // O número da issue é só a posição dela na rodada; o texto é que identifica (bug-052).
            let text = issue.description.to_lowercase();
            let key: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let key: String = key.chars().take(160).collect();
            // Duas vezes na mesma rodada não é insistência.
            if seen.insert(key.clone()) {
                *run.done.repeated.entry(key).or_default() += 1;
            }
        }
        let repeated = run
            .done
            .repeated
            .values()
            .any(|n| *n >= self.policies.same_issue_repeat_limit);
        let (action, reason) = if verdict.approved {
            ("approve", "validation approved")
        } else if repeated {
            ("stop_incomplete", "same_issue_repeat_limit")
        } else if run.task.iteration >= run.task.constraints.maximum_iterations {
            ("stop_incomplete", "maximum_iterations")
        } else {
            ("correct", "blocking issues present")
        };
        let issues: Vec<&str> = verdict
            .blocking_issues
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        let notes = json!({"reason": reason, "issues": issues});
        self.repo
            .add_iteration(&run.task, verdict.score, action, &notes)?;
        (self.report)(&format!(
            "validação: {} (nota {:.2})",
            if verdict.approved {
                "aprovada"
            } else {
                "reprovada"
            },
            verdict.score
        ));
        for issue in &verdict.blocking_issues {
            (self.report)(&format!("  {}: {}", issue.id, issue.description));
        }
        match action {
            "approve" => {
                self.conclude(run)?;
                Ok(Step::Finished)
            }
            "correct" => {
                // Antes da transição: em CORRECTING vale que o veredito já está salvo.
                self.checkpoint(run)?;
                self.event(run, "correction_requested", None, notes)?;
                self.move_to(run, TaskState::Correcting, reason, Some(Role::Corrector))?;
                Ok(Step::Correct)
            }
            _ => {
                self.finish(run, TaskState::Incomplete, reason)?;
                Ok(Step::Finished)
            }
        }
    }

    fn conclude(&mut self, run: &mut Run) -> Result<()> {
        self.move_to(
            run,
            TaskState::UpdatingDocumentation,
            "documentation gate",
            None,
        )?;
        let docs: Review = documentation::review(self.project, &run.done.changed);
        run.task.documentation_review = Some(serde_json::to_value(&docs)?);
        self.repo.save(&mut run.task)?;
        self.repo.add_documentation(&run.task.id, &docs)?;
        self.event(
            run,
            "documentation_completed",
            None,
            serde_json::to_value(&docs)?,
        )?;
        self.move_to(run, TaskState::Consolidating, "completion gate", None)?;
        self.finish(run, TaskState::Completed, "all gates passed")
    }

    /// O pedido partia de algo falso. É um resultado legítimo, mas ninguém o validou:
    /// fica sem nota, e não vale depois de uma reprovação (bug-107).
    fn premise_wrong(&mut self, run: &mut Run, explanation: &str) -> Result<Step> {
        run.task.last_score = None;
        self.annotate(
            run,
            json!({"premise_mismatch": explanation, "premise_verified": false}),
        )?;
        run.done.warnings.insert(
            "O executor diz que o pedido parte de algo falso; ninguém validou isso.".into(),
        );
        if self.repo.was_rejected(&run.task.id)? {
            self.finish(
                run,
                TaskState::Incomplete,
                "premise_mismatch_after_rejection",
            )?;
        } else {
            self.finish(run, TaskState::Completed, "premise_mismatch")?;
        }
        Ok(Step::Finished)
    }

    fn needs_decision(&mut self, run: &mut Run, report: &Report) -> Result<Step> {
        let question = if report.question.trim().is_empty() {
            &report.summary
        } else {
            &report.question
        };
        let asked = run
            .task
            .analysis
            .as_ref()
            .and_then(|a| a["requires_input_count"].as_i64())
            .unwrap_or(0);
        if asked > 0 {
            let text = format!("O executor voltou a perguntar em vez de executar: {question}");
            let issue = Issue::blocking("AGENT-REQUIRES-INPUT", text);
            run.done.verdict = Some(Verdict::rejected(issue, "pergunta repetida"));
            return self.decide(run);
        }
        // Perguntar não gasta uma volta do ciclo.
        run.task.iteration -= 1;
        self.annotate(
            run,
            json!({
                "requires_input_count": 1, "user_question": question,
                "user_options": report.options,
            }),
        )?;
        self.move_to(
            run,
            TaskState::WaitingForUser,
            "executor requires_input",
            Some(Role::Executor),
        )?;
        Ok(Step::Finished)
    }

    /// Quem escreve deixa tempo para testar e validar: sem isso a volta não serve para nada.
    /// Quando falta prazo para tudo, fica com metade.
    fn time_for(&self, role: Role, left: Duration) -> Duration {
        let left = match role {
            Role::Executor | Role::Corrector => {
                let checks = self.policies.checks().min(left / 2);
                left - checks
            }
            Role::Planner | Role::Validator => left,
        };
        self.policies.timeout(role).min(left)
    }

    fn agent(
        &mut self,
        run: &Run,
        role: Role,
        model: &str,
        prompt: &str,
        format: Option<&Value>,
    ) -> Result<Attempt> {
        let timeout = self.time_for(role, run.left());
        let id = run.task.id.as_str();
        let started_at = now_iso();
        (self.report)(&format!("{}: {model}", role.name()));
        let data = json!({"model": model, "timeout_s": timeout.as_secs()});
        self.event(run, "agent_started", Some(role), data)?;
        let prompt = format!(
            "{prompt}\n\nPrazo: {} min. Sem a resposta final dentro dele, o seu relato se perde.",
            timeout.as_secs().div_ceil(60)
        );
        let job = Job {
            role,
            model,
            prompt: &prompt,
            project: self.project,
            timeout,
            max_rounds: MAX_ROUNDS,
            format,
        };
        let Self { repo, report, .. } = self;
        let mut attempt = agent::attempt(self.host, &job, &mut |call, ok| {
            let target = target(&call.arguments);
            report(&format!(
                "  {} {target}{}",
                call.name,
                if ok { "" } else { " (erro)" }
            ));
            let data = json!({"tool": call.name, "target": target, "ok": ok});
            let event = Event {
                role: Some(role.name().into()),
                agent: Some(provider(model).into()),
                ..Event::new("agent_progress", data)
            };
            repo.add_event(id, &event)?;
            check_cancelled(repo, id)
        })?;
        let error = attempt.result.as_ref().err().map(ToString::to_string);
        // Uma rota de reserva do ai-host aparece aqui.
        let answered: Vec<&str> = attempt.models.iter().map(String::as_str).collect();
        let answered = if answered.is_empty() {
            model.to_owned()
        } else {
            answered.join(", ")
        };
        self.repo.add_agent_run(
            id,
            &AgentRun {
                role: role.name(),
                agent: provider(model),
                model: &answered,
                cwd: &self.project.to_string_lossy(),
                started_at: &started_at,
                text: attempt.result.as_deref().unwrap_or_default(),
                error: error.as_deref(),
                timed_out: matches!(attempt.result, Err(Error::AgentDeadline(_))),
                changed_files: &attempt.changed_files,
            },
        )?;
        let data = json!({
            "status": if error.is_none() { "completed" } else { "failed" },
            "model": answered, "rounds": attempt.rounds, "tool_calls": attempt.tool_calls,
            "changed_files": attempt.changed_files, "error": error,
        });
        self.event(run, "agent_completed", Some(role), data)?;
        if let Some(error) = &error {
            (self.report)(&format!("  {} falhou: {error}", role.name()));
        }
        // Estes não são falha do agente: encerram a tarefa.
        let ends_task = match &attempt.result {
            Err(Error::AiHost(e)) => e.is_permanent(),
            Err(Error::CancelRequested | Error::Database(_) | Error::TaskNotFound(_)) => true,
            _ => false,
        };
        if ends_task {
            std::mem::replace(&mut attempt.result, Ok(String::new()))?;
        }
        check_cancelled(&self.repo, id)?;
        Ok(attempt)
    }

    fn move_to(
        &mut self,
        run: &mut Run,
        to: TaskState,
        reason: &str,
        role: Option<Role>,
    ) -> Result<()> {
        check_cancelled(&self.repo, &run.task.id)?;
        let agent = role.map(|r| provider(self.model(r)).to_owned());
        let note = TransitionNote {
            agent: agent.as_deref(),
            ..TransitionNote::new(reason)
        };
        self.repo.transition(&mut run.task, to, note)?;
        (self.report)(&format!("[{to}]"));
        Ok(())
    }

    fn finish(&mut self, run: &mut Run, to: TaskState, reason: &str) -> Result<()> {
        let error = (to != TaskState::Completed).then_some(reason);
        let note = TransitionNote {
            error,
            ..TransitionNote::new(reason)
        };
        self.repo.transition(&mut run.task, to, note)?;
        let kind = match to {
            TaskState::Completed => "task_completed",
            _ => "task_incomplete",
        };
        self.event(run, kind, None, json!({"reason": reason}))?;
        self.repo.add_episode(&run.task, STRATEGY)
    }

    fn model(&self, role: Role) -> &str {
        match role {
            Role::Planner => &self.models.planner,
            Role::Executor | Role::Corrector => &self.models.executor,
            Role::Validator => &self.models.validator,
        }
    }

    fn event(&mut self, run: &Run, kind: &str, role: Option<Role>, data: Value) -> Result<()> {
        let event = Event {
            role: role.map(|r| r.name().into()),
            agent: role.map(|r| provider(self.model(r)).into()),
            ..Event::new(kind, data)
        };
        self.repo.add_event(&run.task.id, &event)
    }

    /// Acrescenta campos à análise gravada na tarefa.
    fn annotate(&mut self, run: &mut Run, fields: Value) -> Result<()> {
        let analysis = run.task.analysis.get_or_insert_with(|| json!({}));
        for (key, value) in fields.as_object().into_iter().flatten() {
            analysis[key] = value.clone();
        }
        self.repo.save(&mut run.task)
    }
}

fn record_test_progress(
    repo: &mut Repository,
    id: &str,
    progress: testing::Progress<'_>,
    phase: &str,
) -> Result<()> {
    check_cancelled(repo, id)?;
    let event = match progress {
        testing::Progress::Started(suite) => Event::new(
            "test_started",
            json!({"command": suite.command.join(" "), "dir": suite.dir, "phase": phase}),
        ),
        testing::Progress::Finished(result) => {
            repo.add_test_run(id, result, phase)?;
            Event::new(
                "test_completed",
                json!({"command": result.label(), "status": result.status, "phase": phase}),
            )
        }
    };
    repo.add_event(id, &event)
}

fn transient(error: &Error) -> bool {
    matches!(error, Error::AiHost(error) if error.is_transient())
}

fn check_cancelled(repo: &Repository, id: &str) -> Result<()> {
    let task = repo.require(id)?;
    if task.cancel_requested || task.status.is_terminal() {
        return Err(Error::CancelRequested);
    }
    Ok(())
}

/// Nomes na raiz do projeto, para reconhecer tecnologia e caminhos citados no pedido.
fn root_entries(project: &Path) -> Vec<String> {
    let entries = fs::read_dir(project).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// O caminho, o comando ou a busca de uma chamada, para acompanhamento.
fn target(arguments: &str) -> String {
    let value: Value = serde_json::from_str(arguments).unwrap_or_default();
    let text = ["command", "pattern", "path"]
        .iter()
        .find_map(|name| value[*name].as_str())
        .unwrap_or_default();
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect()
}

/// Sinal periódico de que o dono da tarefa está vivo, em conexão própria.
struct Heartbeat {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    fn start(database: &Path, id: &str) -> Self {
        let (stop, stopped) = mpsc::channel();
        let (database, id) = (database.to_owned(), id.to_owned());
        let thread = std::thread::spawn(move || {
            // Perder um sinal não derruba a tarefa.
            let Ok(mut repo) = Repository::open(&database) else {
                return;
            };
            let started = Instant::now();
            loop {
                let data = json!({
                    "pid": std::process::id(), "elapsed_s": started.elapsed().as_secs(),
                });
                let _ = repo.add_event(&id, &Event::new("loop_progress", data));
                if stopped.recv_timeout(HEARTBEAT) != Err(mpsc::RecvTimeoutError::Timeout) {
                    return;
                }
            }
        });
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
