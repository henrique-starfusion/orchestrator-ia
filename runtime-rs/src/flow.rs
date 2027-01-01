//! O fluxo de uma tarefa: planejar, desenvolver, testar, validar e corrigir, voltando a
//! testar e validar até aprovar ou esgotar os limites (`tasks/service.py`).

use crate::{
    Error, Result,
    agent::{self, Activity, Attempt, Job, Role},
    ai_host::{AiHost, FunctionCall},
    analysis::{self, Analysis},
    checkpoint::{self, AI_HOST_PAUSED, Checkpoint, Owner},
    documentation::{self, Review},
    git_workspace::Baseline,
    integrity,
    models::{TaskConstraints, TaskRecord, now_iso},
    policies::Policies,
    progress::{Lane, Tracker},
    prompts::{self, Evidence, Execution, Report, ReportStatus},
    repository::{AgentRun, Artifact, Event, Repository, TransitionNote},
    state::TaskState,
    testing::{self, TestRun},
    tools::Effect,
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
const SPENT_BEFORE_ANSWER: &str = "spent_seconds";
/// Menos que isto não dá para um agente concluir nada.
const MIN_AGENT_TIME: Duration = Duration::from_secs(60);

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
pub(crate) fn provider(model: &str) -> &str {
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
    /// Preenchido quando a tarefa parou à espera do ai-host e `task resume` a continua.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused: Option<String>,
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

type GuidanceSelection = (Vec<String>, Vec<String>, Vec<String>);

/// O que uma execução do fluxo acumula.
struct Run {
    task: TaskRecord,
    analysis: Analysis,
    memories: Vec<String>,
    started: Instant,
    /// Tempo gasto pelas execuções anteriores, em segundos: conta no prazo total.
    spent_before: u64,
    deadline: Instant,
    done: Checkpoint,
    /// Continua de um `Checkpoint`: o plano e os testes de antes já existem.
    resumed: bool,
    tracker: Tracker,
    guidance: std::cell::RefCell<Option<GuidanceSelection>>,
    chain_warnings: std::cell::RefCell<BTreeSet<String>>,
}

impl Run {
    fn left(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    fn spent(&self) -> u64 {
        self.spent_before + self.started.elapsed().as_secs()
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
    pub fn run(&mut self, task: TaskRecord) -> Result<Summary> {
        let mut owner = Owner::claim(self.project, &task.id)?;
        self.run_owned(task, &mut owner)
    }

    /// Executa usando a trava já adquirida pelo chamador, inclusive após esperar na fila.
    pub fn run_owned(&mut self, mut task: TaskRecord, owner: &mut Owner) -> Result<Summary> {
        self.models.check()?;
        let id = task.id.clone();
        // Outro processo pode tê-la levado adiante enquanto esperávamos a trava.
        let current = self.repo.get(&id)?;
        if let Some(current) = &current
            && current.status != task.status
        {
            if task.status == TaskState::Received && current.status == TaskState::Queued {
                task = current.clone();
            } else {
                return Err(Error::Usage(format!(
                    "a tarefa {id} passou a {} enquanto esta execução começava",
                    current.status
                )));
            }
        }
        // Do banco: a parada pode ter sido gravada depois que `task` foi lida.
        if let Some(current) = current
            .as_ref()
            .filter(|t| !checkpoint::pending_scope(t).is_empty())
        {
            task = current.clone();
        }
        let scope_wait = !checkpoint::pending_scope(&task).is_empty();
        let paused = current.filter(|t| checkpoint::paused(t).is_some());
        let after_pause = paused.is_some();
        if let Some(current) = paused {
            task.analysis = current.analysis;
            task.iteration = current.iteration;
        }
        let interrupted = task.status.is_active() && task.status != TaskState::WaitingForUser;
        let saved = if scope_wait {
            Some(Checkpoint::load(self.project, &id)?.ok_or_else(|| {
                Error::Usage(format!(
                    "a tarefa {id} espera uma decisão de escopo, mas não tem ponto de retomada"
                ))
            })?)
        } else if interrupted {
            self.recover(&mut task, after_pause)?
        } else {
            None
        };
        let resumed = saved.is_some();
        let mut done = saved.unwrap_or_default();
        if (interrupted && !after_pause) || task.status == TaskState::WaitingForUser {
            // O último sinal pode ser mais novo que o ponto salvo, ou vir de uma versão antiga.
            done.spent_seconds = done.spent_seconds.max(self.last_spent(&id)?);
        }
        done.spent_seconds = done.spent_seconds.max(
            task.analysis
                .as_ref()
                .and_then(|a| a[SPENT_BEFORE_ANSWER].as_u64())
                .unwrap_or(0),
        );
        let reason = match task.status {
            TaskState::WaitingForUser => "resume after user input",
            _ if after_pause => "resume after ai-host outage",
            _ if interrupted => "resume after interruption",
            _ => "start analysis",
        };
        // Quem retoma uma tarefa parada devolve os recomeços; a queda do processo, não. `admit`
        // grava isto junto do novo estado.
        if (after_pause || task.status == TaskState::WaitingForUser)
            && let Some(Value::Object(analysis)) = &mut task.analysis
        {
            analysis.remove(AI_HOST_PAUSED);
            analysis.remove(AI_HOST_RESTARTS);
        }
        if scope_wait {
            apply_scope_answer(&mut task)?;
        }
        if let Err(error) = self.repo.admit(&mut task, TransitionNote::new(reason)) {
            if interrupted && !matches!(error, Error::AlreadyTerminal { .. }) {
                owner.park();
            }
            return Err(error);
        }
        owner.mark_admitted();
        let tracker = Tracker::new(self.host.token());
        tracker.enter(task.status.as_str(), task.iteration);
        let heartbeat = Heartbeat::start(
            self.database,
            &task.id,
            done.spent_seconds,
            tracker.clone(),
            self.policies.heartbeat,
        );
        let limit = task.constraints.maximum_duration_seconds.max(0) as u64;
        let left = limit.saturating_sub(done.spent_seconds);
        let started = Instant::now();
        let mut run = Run {
            tracker,
            guidance: Default::default(),
            chain_warnings: Default::default(),
            analysis: analysis::analyze(&task.prompt, &root_entries(self.project)),
            task,
            memories: vec![],
            started,
            spent_before: done.spent_seconds,
            deadline: started + Duration::from_secs(left),
            done,
            resumed,
        };
        let mut announcement = Ok(());
        let paused = match self.stages(&mut run) {
            Ok(()) => None,
            Err(Error::AiHostUnavailable { role, detail }) => {
                match self.pause(&mut run, role, &detail) {
                    Ok(message) => {
                        if message.is_some() {
                            owner.park();
                            let data =
                                json!({"summary": message, "error": run.tracker.safe(&detail)});
                            announcement = self.event(&run, "task_paused", Some(role), data);
                            if announcement.is_ok() {
                                (self.report)(&detail);
                            }
                        }
                        message
                    }
                    // Cancelada enquanto parava, ou sem como guardar o ponto de retomada.
                    Err(error) => {
                        self.stop(&mut run, error)?;
                        None
                    }
                }
            }
            Err(error) => {
                self.stop(&mut run, error)?;
                None
            }
        };
        if run.task.status == TaskState::Cancelled
            && let Some(start) = &run.done.start
        {
            let mut changes = start.changes();
            changes.files.retain(|file| !agent::is_runtime_state(file));
            self.filter_recovered(
                &run.task,
                &mut changes.files,
                &run.done.written,
                &mut run.done.neighbors,
                &mut run.done.excluded,
                &mut run.done.warnings,
            );
            run.done.changed.extend(changes.files);
            run.done.warnings.extend(changes.warnings);
        }
        if paused.is_none() && checkpoint::pending_scope(&run.task).is_empty() {
            Checkpoint::remove(self.project, &id);
        }
        run.done.warnings.append(run.chain_warnings.get_mut());
        if run.task.status.is_terminal() {
            let omitted = crate::scope::refused(&run.task);
            if !omitted.is_empty() {
                let paths = omitted
                    .iter()
                    .map(|p| crate::redact::hide(p, Some(self.host.token())))
                    .collect::<Vec<_>>()
                    .join(", ");
                run.done.report += &format!("\n\nFicou de fora por decisão do usuário: {paths}");
            }
        }
        let mut excluded = Vec::new();
        for (neighbor, files) in &run.done.excluded {
            for file in files.difference(&run.done.changed) {
                excluded.push(run.tracker.safe(&format!("{file} (tarefa {neighbor})")));
            }
        }
        if !excluded.is_empty() {
            let extra = excluded.len().saturating_sub(20);
            excluded.truncate(20);
            let suffix = if extra == 0 {
                String::new()
            } else {
                format!(" e mais {extra}")
            };
            run.done.warnings.insert(format!(
                "Arquivos atribuídos a tarefas vizinhas e excluídos deste resultado: {}{suffix}. Um comando desta tarefa também pode tê-los alterado.",
                excluded.join(", "),
            ));
        }
        let mut summary = Summary {
            task: run.task,
            changed_files: run.done.changed,
            tests: run.done.tests,
            validation: run.done.verdict,
            report: run.done.report,
            warnings: run.done.warnings,
            paused,
        };
        // Quem pediu pode não ser quem executa: o resultado precisa estar no banco.
        let publication = announcement.and_then(|()| {
            let mut meta = serde_json::to_value(&summary)?;
            meta["task_status"] = summary.task.status.as_str().into();
            let result = Artifact {
                kind: RESULT_ARTIFACT.into(),
                path: String::new(),
                meta,
            };
            self.repo.add_artifact(&summary.task.id, &result)
        });
        drop(heartbeat);
        if summary.paused.is_some() {
            match self.repo.require(&id) {
                Ok(task) => summary.task = task,
                Err(error) => return publication.and(Err(error)),
            }
            if summary.task.status.is_terminal() {
                // Cancelada enquanto parava: não há o que retomar.
                summary.paused = None;
                Checkpoint::remove(self.project, &id);
                drop(checkpoint::clean_owned_run_for_exit(self.project, &id));
            }
        }
        publication?;
        Ok(summary)
    }

    /// Para sem encerrar: guarda o ponto de retomada e o motivo. Devolve o aviso a quem
    /// pediu.
    fn pause(&mut self, run: &mut Run, role: Role, detail: &str) -> Result<Option<String>> {
        check_cancelled(&self.repo, &run.task.id)?;
        run.done.developed = role == Role::Validator;
        run.done.warnings.insert(detail.to_owned());
        self.checkpoint(run)?;
        let mark = json!({"role": role.name(), "detail": detail});
        self.annotate(run, json!({(AI_HOST_PAUSED): mark}))?;
        Ok(checkpoint::paused(&run.task))
    }

    /// O que a execução interrompida deixou. `None` se ela caiu antes de alterar o projeto.
    /// `paused`: ela parou à espera do ai-host, com tudo registrado.
    fn recover(&mut self, task: &mut TaskRecord, paused: bool) -> Result<Option<Checkpoint>> {
        let Some(mut done) = Checkpoint::load(self.project, &task.id)? else {
            if task.iteration == 0 {
                return Ok(None);
            }
            return Err(Error::Usage(format!(
                "a tarefa {} caiu sem deixar um ponto de retomada. O que ela alterou está no \
                 projeto; encerre-a com `task cancel {0}` e peça de novo",
                task.id
            )));
        };
        if let Some(preparation) = &mut done.preparation {
            if !done.baseline_tests.is_empty()
                && preparation.workspace.as_ref().is_none_or(|workspace| {
                    let mut changes = workspace.changes();
                    changes.files.retain(|file| !agent::is_runtime_state(file));
                    self.filter_recovered(
                        task,
                        &mut changes.files,
                        &done.written,
                        &mut done.neighbors,
                        &mut done.excluded,
                        &mut done.warnings,
                    );
                    !workspace.is_available()
                        || !changes.warnings.is_empty()
                        || !changes.files.is_empty()
                })
            {
                done.baseline_tests.clear();
                preparation.workspace = None;
                done.warnings.insert("Suítes de base descartadas na retomada: o projeto mudou ou não foi possível confirmar que continua igual.".into());
            }
        } else {
            if let Some(start) = &done.start {
                let mut changes = start.changes();
                changes.files.retain(|f| !agent::is_runtime_state(f));
                self.filter_recovered(
                    task,
                    &mut changes.files,
                    &done.written,
                    &mut done.neighbors,
                    &mut done.excluded,
                    &mut done.warnings,
                );
                done.changed.extend(changes.files);
                done.warnings.extend(changes.warnings);
            }
            if !paused && !done.changed.is_empty() {
                // O agente que caiu não chegou a dizer quem respondeu.
                done.authors
                    .insert(provider(&self.models.executor).to_owned());
            }
            done.warnings.insert(
                "A tarefa foi interrompida e retomada: as mudanças no intervalo foram \
                 comparadas com o escopo declarado das tarefas vizinhas."
                    .into(),
            );
        }
        // A volta interrompida recomeça. Um ponto antigo não diz qual é: em CORRECTING a
        // anterior já tinha terminado.
        let finished = done.finished_iterations.unwrap_or_else(|| {
            if task.status != TaskState::Correcting && task.status.is_mid_pipeline() {
                (task.iteration - 1).max(0)
            } else {
                task.iteration
            }
        });
        task.iteration = finished;
        done.finished_iterations = Some(finished);
        // Antes de `admit` mudar o estado: esta retomada também pode cair.
        done.save(self.project, &task.id)?;
        Ok(Some(done))
    }

    fn filter_recovered(
        &self,
        task: &TaskRecord,
        files: &mut BTreeSet<String>,
        written: &BTreeSet<String>,
        neighbors: &mut Vec<crate::scope::Neighbor>,
        excluded: &mut crate::scope::Excluded,
        warnings: &mut BTreeSet<String>,
    ) {
        match self.repo.neighbors(&task.project_path, &task.id) {
            Ok(fresh) => {
                for neighbor in fresh {
                    if let Some(previous) =
                        neighbors.iter_mut().find(|other| other.id == neighbor.id)
                    {
                        *previous = neighbor;
                    } else {
                        neighbors.push(neighbor);
                    }
                }
            }
            Err(_) => {
                warnings.insert(
                    "Não foi possível conferir tarefas vizinhas; usando a última lista conhecida."
                        .into(),
                );
            }
        }
        crate::scope::exclude_neighbors(
            files,
            &task.constraints.scope,
            written,
            neighbors,
            excluded,
        );
    }

    /// Tempo de execução que a tarefa já tinha gasto no último sinal de vida.
    fn last_spent(&self, id: &str) -> Result<u64> {
        let last = self.repo.last_event(id, "loop_progress")?;
        Ok(last.and_then(|e| e.data["spent_s"].as_u64()).unwrap_or(0))
    }

    fn checkpoint(&self, run: &mut Run) -> Result<()> {
        run.done.warnings.append(run.chain_warnings.get_mut());
        run.done.spent_seconds = run.spent();
        run.done.save(self.project, &run.task.id)
    }

    fn stages(&mut self, run: &mut Run) -> Result<()> {
        if run.resumed {
            let role = if run.task.iteration > 0 {
                Role::Corrector
            } else {
                Role::Executor
            };
            self.check_scope(run, role)?;
        }
        self.plan(run)?;
        loop {
            let minimum = if run.done.developed {
                MIN_AGENT_TIME // só falta o validador
            } else {
                2 * MIN_AGENT_TIME // metade é para testar e validar
            };
            if run.left() < minimum {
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
                self.remember(run);
                Ok(())
            }
            error => {
                let message = crate::redact::hide(&error.to_string(), Some(self.host.token()));
                let note = TransitionNote {
                    error: Some(&message),
                    ..TransitionNote::new("unhandled error")
                };
                match self.repo.transition(&mut run.task, TaskState::Failed, note) {
                    Ok(()) => {
                        self.event(run, "task_failed", None, json!({"error": message}))?;
                        self.remember(run);
                        Ok(())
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
            if kept
                || matches!(
                    key.as_str(),
                    "scope" | "requires_input_count" | AI_HOST_RESTARTS | SPENT_BEFORE_ANSWER
                )
            {
                analysis[key] = value.clone();
            }
        }
        run.task.analysis = Some(analysis);
        self.repo.save(&mut run.task)?;

        match self.repo.create_chain(&run.task) {
            Ok(Some(warning)) => {
                run.done.warnings.insert(warning);
            }
            Err(error) => {
                run.done
                    .warnings
                    .insert(format!("Falha ao criar cadeia de subtarefas: {error}"));
            }
            Ok(None) => {}
        }
        self.move_to(run, TaskState::RetrievingMemory, "memory lookup", None)?;
        let memories = self.repo.context_memories(&run.task.prompt, 3)?;
        run.memories = memories
            .into_iter()
            .map(|memory| crate::redact::multiline(&memory, Some(self.host.token())))
            .collect();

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
        let mut shown = models;
        crate::redact::value(&mut shown, Some(self.host.token()));
        self.event(run, "routing_decided", None, shown)?;
        if run.resumed && run.done.preparation.is_none() {
            return Ok(());
        }
        let project = self.project;
        let suites = testing::discover_all(project);
        let pending: Vec<_> = suites
            .iter()
            .filter(|suite| {
                !run.done
                    .baseline_tests
                    .iter()
                    .any(|old| testing::matches_suite(project, suite, old))
            })
            .cloned()
            .collect();
        let prompt = prompts::planner(
            &run.task,
            &run.analysis,
            &suites,
            &run.memories,
            self.host.token(),
        );
        let model = self.models.planner.clone();
        let needs_plan = run.done.plan.is_none();
        let deadline = run.deadline;
        let suite_limit = self.policies.suite_timeout();
        let id = run.task.id.clone();
        let project_path = run.task.project_path.clone();
        let tracker = run.tracker.clone();
        let mut test_repo = Repository::open(self.database)?;
        let stop = AtomicBool::new(false);
        let token = self.host.token();
        let started = run.started;
        let spent_before = run.spent_before;
        let mut saved = std::mem::take(&mut run.done);
        saved.warnings.append(run.chain_warnings.get_mut());
        saved.preparation.get_or_insert_with(Default::default);
        saved.finished_iterations = Some(run.task.iteration);
        saved.developed = false;
        let partial = std::sync::Mutex::new(saved);
        let save = |saved: &mut Checkpoint| {
            saved.spent_seconds = spent_before + started.elapsed().as_secs();
            saved.save(project, &id)
        };
        let (attempt, tests) = std::thread::scope(|scope| {
            let tests = scope.spawn(|| {
                if pending.is_empty() {
                    return Ok(Vec::new());
                }
                let Some(_guard) = wait_for_suite_lock(
                    project,
                    &mut test_repo,
                    &id,
                    "baseline:",
                    &tracker,
                    deadline,
                    &stop,
                )?
                else {
                    return Ok(Vec::new());
                };
                let mut window = None;
                testing::run(
                    project,
                    &pending,
                    &[],
                    testing::SuiteLimits {
                        deadline,
                        per_suite: suite_limit,
                    },
                    &stop,
                    token,
                    &mut |mut progress| {
                        match &mut progress {
                            testing::Progress::Started(_) => {
                                window = Some(SuiteWindow::start(
                                    &test_repo,
                                    project,
                                    &project_path,
                                    &id,
                                )?);
                            }
                            testing::Progress::Finished(result) => {
                                if let Some(window) = window.take() {
                                    result.neighbor_writes =
                                        window.finish(&test_repo, project, &project_path, &id)?;
                                }
                                let mut saved = partial.lock().unwrap();
                                saved.baseline_tests.push((**result).clone());
                                saved.preparation.as_mut().unwrap().workspace =
                                    Some(Baseline::capture(project));
                                save(&mut saved)?;
                            }
                            testing::Progress::Advanced(_) => {}
                        }
                        record_test_progress(
                            &mut test_repo,
                            &id,
                            progress,
                            "baseline:",
                            &tracker,
                            false,
                        )
                    },
                )
            });
            let attempt = (|| {
                if !needs_plan {
                    return Ok(None);
                }
                let attempt = self.agent(run, Role::Planner, &model, &prompt, None)?;
                if let Ok(text) = &attempt.result {
                    let mut saved = partial.lock().unwrap();
                    saved.plan = Some(crate::redact::multiline(text, Some(token)));
                    save(&mut saved)?;
                }
                Ok::<_, Error>(Some(attempt))
            })();
            if attempt.is_err() {
                stop.store(true, Ordering::Relaxed);
            }
            (
                attempt,
                tests
                    .join()
                    .unwrap_or_else(|p| std::panic::resume_unwind(p)),
            )
        });
        let mut saved = partial.into_inner().unwrap();
        saved.warnings.append(&mut run.done.warnings);
        saved.written.append(&mut run.done.written);
        saved.changed.append(&mut run.done.changed);
        run.done = saved;
        let attempt = attempt?;
        tests?;
        let mut saved = std::mem::take(&mut run.done.baseline_tests);
        run.done.baseline_tests = suites
            .iter()
            .filter_map(|suite| {
                let index = saved
                    .iter()
                    .position(|old| testing::matches_suite(project, suite, old))?;
                Some(saved.remove(index))
            })
            .collect();
        for result in &run.done.baseline_tests {
            self.report_test(result, "baseline:", false);
            if result.status == "timeout" {
                run.done.warnings.insert(format!(
                    "Teste antes da tarefa, `{}`: {}",
                    result.label(),
                    result.note
                ));
            }
        }
        // O plano ajuda, mas não é condição: sem ele o executor ainda tem os critérios.
        let refined = if let Some(Err(error)) = attempt.map(|attempt| attempt.result) {
            run.done
                .warnings
                .insert(format!("Sem plano do modelo: {error}"));
            json!({"plan_refined": false, "plan_refine_failure": error.to_string()})
        } else {
            json!({"plan_refined": run.done.plan.is_some(), "plan_text": run.done.plan})
        };
        self.annotate(run, refined)?;
        let mut data = json!({"plan": run.task.plan});
        crate::redact::value(&mut data, Some(self.host.token()));
        self.event(run, "plan_created", None, data)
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
        run.done.preparation = None;
        run.done.finished_iterations = Some(run.task.iteration - 1);
        self.checkpoint(run)?;
        // Quando a tarefa parou no validador, o trabalho desta volta já está no disco.
        let report = if run.done.developed {
            self.check_scope(run, role)?;
            None
        } else {
            let (report, failure) = self.develop(run, role)?;
            run.done.unfinished = failure.map(|e| e.to_string());
            report
        };
        self.checkpoint(run)?;
        if let Some(report) = &report {
            match report.status {
                ReportStatus::PremiseWrong if run.done.changed.is_empty() => {
                    return self.premise_wrong(run, &report.summary);
                }
                ReportStatus::ScopeNeeded => {
                    if let Some(step) = self.scope_needed(run, report, role)? {
                        return Ok(step);
                    }
                }
                ReportStatus::NeedsDecision if run.done.changed.is_empty() => {
                    return self.needs_decision(run, report);
                }
                _ => {}
            }
        }
        if run.done.changed.is_empty()
            && let Some(error) = &run.done.unfinished
        {
            let description = run.tracker.safe(&format!("{}: {error}", role.name()));
            let cause = format!("AGENT-FAILED: {description}");
            if let Some(warning) = self.repo.fail_running_subtasks(&run.task.id, &cause)? {
                run.done.warnings.insert(run.tracker.safe(&warning));
            }
            let issue = Issue::blocking("AGENT-FAILED", description);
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
            .map(|t| json!({"command": run.tracker.safe(&t.label()), "status": t.status}))
            .collect();
        // Só para mostrar: os resultados já estão em `test_runs`.
        let _ = self.event(run, "test_completed", None, json!({"results": results}));

        self.move_to(
            run,
            TaskState::Validating,
            "independent validation",
            Some(Role::Validator),
        )?;
        let usable = self.validate(run)?;
        run.done.developed = false;
        if usable {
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
        let mut continued = false;
        loop {
            let suites = testing::discover(self.project, &run.done.changed);
            let changed_list = if run.done.changed.len() > prompts::MAX_FILES {
                let id = &run.task.id;
                let path = checkpoint::save_changed_list(self.project, id, &run.done.changed)?;
                Some(path)
            } else {
                None
            };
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
                    changed_list: changed_list.as_deref(),
                    interrupted: run.done.interrupted,
                    remaining: run.done.remaining.as_deref(),
                },
                self.host.token(),
            );
            let mut attempt = self.agent(run, role, &model, &prompt, Some(&format))?;
            run.done.written.append(&mut attempt.written);
            run.done.neighbors = std::mem::take(&mut attempt.neighbors);
            for (id, files) in std::mem::take(&mut attempt.excluded) {
                run.done.excluded.entry(id).or_default().extend(files);
            }
            let changed = !attempt.changed_files.is_empty();
            run.done.changed.extend(attempt.changed_files);
            self.check_scope(run, role)?;
            run.done.warnings.extend(attempt.warnings);
            run.done
                .authors
                .extend(attempt.models.iter().map(|m| provider(m).to_owned()));
            if let Err(error) = &attempt.result
                && transient(error)
            {
                // O trabalho pela metade não vai aos testes: a mesma volta continua do disco.
                run.done.interrupted |= changed;
                self.checkpoint(run)?;
                self.restart(run, role, error)?;
                continue;
            }
            run.done.interrupted = false;
            run.done.remaining = None;
            let text = match attempt.result {
                Ok(text) => text,
                Err(error) => return Ok((None, Some(error))),
            };
            let mut report: Report = match serde_json::from_str(&text) {
                Ok(report) => report,
                Err(error) => {
                    run.done.report = text;
                    let error = Error::AgentAnswer(error.to_string());
                    return Ok((None, Some(error)));
                }
            };
            run.done.report = report.summary.clone();
            if !report.unverified.is_empty() {
                let list = report.unverified.join("; ");
                run.done.report += &format!("\n\nNão executado: {list}");
            }
            if report.status == ReportStatus::ScopeNeeded {
                report.scope_paths =
                    crate::scope::missing(&report.scope_paths, &run.task.constraints.scope);
                if !report.scope_paths.is_empty() {
                    return Ok((Some(report), None));
                }
                report.status = ReportStatus::Incomplete;
                report.remaining.push(format!(
                    "Não há caminhos válidos fora do escopo declarado para ampliar. {}",
                    report.summary
                ));
            }
            let incomplete = report.is_incomplete();
            // Continuar não pode consumir o prazo de testar e validar, nem insistir com quem
            // já não altera nada.
            let again = incomplete
                && !(continued && !changed)
                && run.done.continuations < self.policies.max_plan_continuations
                && run.left() >= self.policies.checks() + 2 * MIN_AGENT_TIME;
            if !again {
                let pending = match report.status {
                    ReportStatus::Incomplete if incomplete => Some(report.remaining.join("; ")),
                    // Com arquivos já alterados não dá para pausar sem perder o rastro deles.
                    ReportStatus::NeedsDecision if !run.done.changed.is_empty() => {
                        Some(format!("espera uma decisão: {}", report.question))
                    }
                    _ => None,
                };
                return Ok((Some(report), pending.map(Error::AgentUnfinished)));
            }
            run.done.continuations += 1;
            let summary = format!(
                "plano incompleto, continuando ({}/{})",
                run.done.continuations, self.policies.max_plan_continuations
            );
            let data = json!({"phase": "continued", "ok": true, "summary": summary});
            let _ = self.event(run, "agent_progress", Some(role), data);
            (self.report)(&summary);
            run.done.remaining = Some(report.remaining);
            continued = true;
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
        // Antes do prazo: sem recomeços a tarefa sempre para, e a retomada aplica o limite.
        if used >= u64::from(MAX_RESTARTS) {
            return Err(Error::AiHostUnavailable {
                role,
                detail: format!(
                    "O ai-host não respondeu após {MAX_RESTARTS} recomeços ({}): {error}",
                    role.name()
                ),
            });
        }
        let pause = self.policies.restart_pause.saturating_mul(1 << used);
        if run.left() <= pause.saturating_add(minimum) {
            return Err(deadline_error());
        }
        self.annotate(run, json!({(AI_HOST_RESTARTS): used + 1}))?;
        let summary = format!(
            "{}: recomeço {}/{MAX_RESTARTS} após falha do ai-host ({error})",
            role.name(),
            used + 1
        );
        let shown = run.tracker.safe(&summary);
        let reason = run.tracker.safe(&error.to_string());
        self.event(
            run,
            "agent_repair",
            Some(role),
            json!({
                "summary": shown, "error": reason, "restart": used + 1,
                "limit": MAX_RESTARTS, "wait_s": pause.as_secs_f64(),
            }),
        )?;
        run.tracker.start(
            Lane::Agent,
            &format!("{summary}; espera de {} s", pause.as_secs_f64()),
            Some(role.name()),
            Some(self.model(role)),
        );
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
        if suites.is_empty() {
            return Ok(Vec::new());
        }
        let stop = AtomicBool::new(false);
        let Some(_guard) = wait_for_suite_lock(
            self.project,
            &mut self.repo,
            &run.task.id,
            "",
            &run.tracker,
            run.deadline,
            &stop,
        )?
        else {
            return Err(Error::Unanswered {
                reason: "maximum_duration_seconds",
                detail: "Prazo total esgotado enquanto aguardava a trava das suítes.".into(),
            });
        };
        let workspace = &run.task.project_path;
        let id = &run.task.id;
        let mut window = None;
        let mut results = testing::run(
            self.project,
            &suites,
            &run.done.baseline_tests,
            testing::SuiteLimits {
                deadline: run.deadline,
                per_suite: self.policies.suite_timeout(),
            },
            &stop,
            self.host.token(),
            &mut |mut progress| {
                match &mut progress {
                    testing::Progress::Started(_) => {
                        window = Some(SuiteWindow::start(&self.repo, self.project, workspace, id)?);
                    }
                    testing::Progress::Finished(result) => {
                        if result.status == "failed"
                            && result.is_blocking()
                            && let Some(window) = window.take()
                        {
                            result.neighbor_writes =
                                window.finish(&self.repo, self.project, workspace, id)?;
                        }
                        self.report_test(result, "", false);
                    }
                    testing::Progress::Advanced(_) => {}
                }
                record_test_progress(&mut self.repo, id, progress, "", &run.tracker, false)
            },
        )?;
        // As vizinhas precisam conseguir entrar em TESTING para sair da escrita.
        drop(_guard);
        let suspects: BTreeSet<_> = results
            .iter()
            .flat_map(|result| result.neighbor_writes.iter().cloned())
            .collect();
        if suspects.is_empty() {
            return Ok(results);
        }
        let suite_limit = self.policies.suite_timeout();
        let retry_deadline = run
            .deadline
            .checked_sub(MIN_AGENT_TIME)
            .unwrap_or(run.deadline);
        let wait = retry_deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(suite_limit)
            .min(suite_limit);
        let until = Instant::now() + wait;
        let mut reported = None;
        let wait_started = self.repo.workspace_sequence(workspace)?;
        let mut left_writing = BTreeSet::new();
        let mut cursor = wait_started;
        let still_writing = loop {
            check_cancelled(&self.repo, id)?;
            for event in self.repo.suite_state_changes(workspace, cursor)? {
                cursor = event.sequence;
                if let Some(other) = event.task_id
                    && suspects.contains(&other)
                    && matches!(
                        event.data["from"].as_str(),
                        Some("EXECUTING" | "CORRECTING")
                    )
                    && !matches!(event.data["to"].as_str(), Some("EXECUTING" | "CORRECTING"))
                {
                    left_writing.insert(other);
                }
            }
            let writer = self.repo.neighbors(workspace, id)?.into_iter().find(|n| {
                suspects.contains(&n.id)
                    && !left_writing.contains(&n.id)
                    && neighbor_is_writing(self.project, n)
            });
            let Some(writer) = writer else { break false };
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break true;
            }
            if reported.as_ref() != Some(&writer.id) {
                record_test_wait(
                    &mut self.repo,
                    id,
                    "",
                    &run.tracker,
                    "neighbor_writing",
                    Some(&writer.id),
                )?;
                reported = Some(writer.id);
            }
            std::thread::sleep(remaining.min(Duration::from_millis(200)));
        };
        run.tracker.finish(Lane::Suite);
        let retry: Vec<_> = suites
            .into_iter()
            .filter(|suite| {
                results.iter().any(|result| {
                    !result.neighbor_writes.is_empty()
                        && testing::matches_suite(self.project, suite, result)
                })
            })
            .collect();
        let repeated = if let Some(_retry_guard) = wait_for_suite_lock(
            self.project,
            &mut self.repo,
            id,
            "",
            &run.tracker,
            retry_deadline,
            &stop,
        )? {
            testing::run(
                self.project,
                &retry,
                &run.done.baseline_tests,
                testing::SuiteLimits {
                    deadline: retry_deadline,
                    per_suite: suite_limit,
                },
                &stop,
                self.host.token(),
                &mut |progress| {
                    if let testing::Progress::Finished(result) = &progress {
                        self.report_test(result, "", true);
                    }
                    record_test_progress(&mut self.repo, id, progress, "", &run.tracker, true)
                },
            )?
        } else {
            Vec::new()
        };
        for result in results.iter_mut().filter(|r| !r.neighbor_writes.is_empty()) {
            let neighbors = result.neighbor_writes.join(", ");
            let rerun = repeated.iter().find(|r| {
                r.command == result.command
                    && r.dir == result.dir
                    && r.discovery_source == result.discovery_source
            });
            if let Some(rerun) = rerun.filter(|r| matches!(r.status, "passed" | "failed")) {
                *result = rerun.clone();
                let timing = if still_writing {
                    " após esgotar a espera pela escrita"
                } else {
                    ""
                };
                result.append_note(&format!("Suíte repetida{timing} por possível interferência da(s) tarefa(s) vizinha(s): {neighbors}."));
            } else {
                result.append_note(&format!("Mantida a falha original: repetição sem resultado conclusivo após possível interferência da(s) tarefa(s) vizinha(s): {neighbors}."));
            }
        }
        Ok(results)
    }

    /// `phase` distingue as suítes que rodaram antes da tarefa.
    fn report_test(&mut self, result: &TestRun, phase: &str, repeated: bool) {
        let moment = if repeated {
            "repetição do teste"
        } else if phase.is_empty() {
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

    fn scope_names(&self, paths: &BTreeSet<String>) -> Vec<String> {
        paths
            .iter()
            .take(prompts::MAX_FILES)
            .map(|path| crate::redact::hide(path, Some(self.host.token())))
            .collect()
    }

    fn check_scope(&mut self, run: &mut Run, role: Role) -> Result<()> {
        const PREFIX: &str = "Arquivos alterados durante a tarefa fora do escopo declarado";
        let outside = crate::scope::outside(&run.done.changed, &run.task.constraints.scope);
        if outside == run.done.outside_scope {
            return Ok(());
        }
        let files = self.scope_names(&outside);
        let total = outside.len();
        let summary = if total == 0 {
            "Desvio de escopo resolvido".to_owned()
        } else {
            format!("{PREFIX} ({total}): {}", files.join(", "))
        };
        let scope: Vec<_> = run
            .task
            .constraints
            .scope
            .iter()
            .map(|path| crate::redact::hide(path, Some(self.host.token())))
            .collect();
        self.event(
            run,
            "scope_violation",
            Some(role),
            json!({
                "summary": summary, "files": files, "total": total, "scope": scope,
            }),
        )?;
        run.done
            .warnings
            .retain(|warning| !warning.starts_with(PREFIX));
        if total > 0 {
            run.done.warnings.insert(summary);
        }
        run.done.outside_scope = outside;
        Ok(())
    }

    /// Regras e depois o modelo. `false` quando tudo dependia do modelo e ele não respondeu:
    /// trabalho que ninguém conferiu não pode sair como aprovado (bug-089).
    fn validate(&mut self, run: &mut Run) -> Result<bool> {
        self.event(run, "validation_started", None, json!({}))?;
        let refused = crate::scope::refused(&run.task);
        let mut verdict = validation::check(
            &mut run.task.acceptance_criteria,
            &run.done.changed,
            &run.done.tests,
            self.project,
            &refused,
        );
        if let Some(error) = &run.done.unfinished {
            let text = format!(
                "O agente parou antes de concluir ({error}). Continue do que já está no disco."
            );
            verdict.block(Issue::blocking("AGENT-UNFINISHED", text), 0.2);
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
        let outside = self.scope_names(&run.done.outside_scope);
        let prompt = prompts::validator(
            &run.task,
            &Evidence {
                outside: &outside,
                outside_total: run.done.outside_scope.len(),
                report: &run.done.report,
                changed: &run.done.changed,
                diff: &diff,
                tests: &run.done.tests,
                baseline_tests: &run.done.baseline_tests,
                issues: &verdict.blocking_issues,
                integrity: &findings,
            },
            self.host.token(),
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
        let data = json!({
            "status": verdict.status(), "score": verdict.score,
            "blocking": verdict.blocking_issues.len(),
        });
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
                run.done.finished_iterations = Some(run.task.iteration);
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
        let mut event_data = serde_json::to_value(&docs)?;
        crate::redact::value(&mut event_data, Some(self.host.token()));
        self.event(run, "documentation_completed", None, event_data)?;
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

    fn scope_needed(&mut self, run: &mut Run, report: &Report, role: Role) -> Result<Option<Step>> {
        let analysis = run.task.analysis.as_ref().unwrap_or(&Value::Null);
        let refused = strings(&analysis["user_scope_refused"])
            .map(crate::scope::comparison_key)
            .collect::<BTreeSet<_>>();
        let paths = report
            .scope_paths
            .iter()
            .filter(|path| !refused.contains(&crate::scope::comparison_key(path)))
            .collect::<Vec<_>>();
        let asked = analysis["user_scope_questions"].as_u64().unwrap_or(0);
        if paths.is_empty() && !report.scope_paths.is_empty() && !run.done.changed.is_empty() {
            return Ok(None);
        }
        if paths.is_empty() || asked >= 2 {
            let paths = report
                .scope_paths
                .iter()
                .map(|p| crate::redact::hide(p, Some(self.host.token())))
                .collect::<Vec<_>>()
                .join(", ");
            let reason = if refused.is_empty()
                || asked >= 2
                    && !report
                        .scope_paths
                        .iter()
                        .all(|p| refused.contains(&crate::scope::comparison_key(p)))
            {
                format!("Limite de perguntas de escopo atingido: {paths}")
            } else {
                format!(
                    "O usuário manteve o escopo e os caminhos recusados foram solicitados novamente: {paths}"
                )
            };
            self.finish(run, TaskState::Incomplete, &reason)?;
            return Ok(Some(Step::Finished));
        }
        let shown = paths
            .iter()
            .map(|p| crate::redact::hide(p, Some(self.host.token())))
            .collect::<Vec<_>>()
            .join(", ");
        const MAX_SCOPE_REASON: usize = 2_000;
        let reason =
            crate::redact::line(&report.summary, Some(self.host.token()), MAX_SCOPE_REASON);
        let question = format!("Ampliar o escopo declarado para incluir {shown}? Motivo: {reason}");
        let spent = run.spent();
        let analysis = run.task.analysis.get_or_insert_with(|| json!({}));
        archive_user_answer(analysis);
        analysis["user_question"] = question.into();
        analysis["user_options"] = json!(["Ampliar o escopo", "Manter o escopo"]);
        analysis["user_scope_paths"] = json!(paths);
        analysis["user_scope_questions"] = (asked + 1).into();
        analysis[SPENT_BEFORE_ANSWER] = spent.into();
        run.task.iteration -= 1;
        self.checkpoint(run)?;
        self.move_to(run, TaskState::WaitingForUser, "scope_needed", Some(role))?;
        Ok(Some(Step::Finished))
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
        if let Some(analysis) = run.task.analysis.as_mut() {
            archive_user_answer(analysis);
        }
        self.annotate(
            run,
            json!({
                "requires_input_count": 1, "user_question": question,
                "user_options": report.options, (SPENT_BEFORE_ANSWER): run.spent(),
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
        run: &mut Run,
        role: Role,
        model: &str,
        prompt: &str,
        format: Option<&Value>,
    ) -> Result<Attempt> {
        let timeout = self.time_for(role, run.left());
        let id = run.task.id.as_str();
        let started_at = now_iso();
        (self.report)(&format!("{}: {model}", role.name()));
        let shown_model = run.tracker.safe(model);
        let data = json!({"model": shown_model, "timeout_s": timeout.as_secs()});
        self.event(run, "agent_started", Some(role), data)?;
        let prompt = format!(
            "{prompt}\n\nPrazo: {} min. Sem a resposta final dentro dele, o seu relato se perde.",
            timeout.as_secs().div_ceil(60)
        );
        let root = dunce::canonicalize(self.project).unwrap_or_else(|_| self.project.to_owned());
        let mut known = run.done.changed.clone();
        for text in run
            .task
            .requirements
            .iter()
            .map(String::as_str)
            .chain(run.done.plan.as_deref())
        {
            known.extend(crate::guidance::mentioned_paths(&root, text));
        }
        let guidance = crate::guidance::select(
            self.project,
            &self.policies,
            role,
            &run.task.prompt,
            &run.analysis.languages,
            &known,
        );
        let selection = (guidance.rules, guidance.skills, guidance.ignored);
        if (!guidance.text.is_empty() || !selection.2.is_empty() || run.guidance.borrow().is_some())
            && run.guidance.borrow().as_ref() != Some(&selection)
        {
            let safe = |paths: &[String]| {
                paths
                    .iter()
                    .map(|p| run.tracker.safe(p))
                    .collect::<Vec<_>>()
            };
            let rules = safe(&selection.0);
            let skills = safe(&selection.1);
            let summary = |paths: &[String]| {
                if paths.is_empty() {
                    "nenhuma".into()
                } else {
                    paths.join(", ")
                }
            };
            let ignored = safe(&selection.2);
            let data = json!({
                "summary": format!("Regras selecionadas: {}; skills selecionadas: {}; campos ignorados: {}", summary(&rules), summary(&skills), summary(&ignored)),
                "ignored_fields": ignored,
                "selected_rules": rules,
                "skill_count": skills.len(),
                "selected_skills": skills,
            });
            if self.event(run, "routing_decided", Some(role), data).is_ok() {
                run.guidance.replace(Some(selection));
            }
        }
        let job = Job {
            guidance: Some(&guidance.text),
            role,
            model,
            prompt: &prompt,
            project: self.project,
            scope: &run.task.constraints.scope,
            timeout,
            max_rounds: MAX_ROUNDS,
            format,
        };
        let (run_ids, warning) = self.repo.begin_chain_agent_runs(
            id,
            role.name(),
            provider(model),
            model,
            &self.project.to_string_lossy(),
            &started_at,
        )?;
        if let Some(warning) = warning {
            let warning = run.tracker.safe(&warning);
            (self.report)(&warning);
            run.chain_warnings.borrow_mut().insert(warning);
        }
        let Self { repo, report, .. } = self;
        let database = self.database;
        let project = &run.task.project_path;
        let neighbors = || match Repository::open_read_only(database)? {
            Some(repo) => repo.neighbors(project, id),
            None => Ok(Vec::new()),
        };
        let tracker = &run.tracker;
        let begin = |what: &str| tracker.start(Lane::Agent, what, Some(role.name()), Some(model));
        let progress = |data: Value| Event {
            role: Some(role.name().into()),
            agent: Some(provider(&shown_model).into()),
            ..Event::new("agent_progress", data)
        };
        let mut attempt = agent::attempt_with_neighbors(
            self.host,
            &job,
            &mut |activity| {
                // Daqui em diante o nome só vai para eventos.
                let model = shown_model.as_str();
                match activity {
                    // O que só serve para mostrar não derruba a tarefa se não puder ser gravado.
                    Activity::Waiting { round } => {
                        let what = format!("esperando a resposta do modelo (turno {round})");
                        begin(&what);
                        let _ = repo.add_event(
                            id,
                            &progress(json!({
                                "phase": "started", "tool": "model", "round": round,
                                "model": model, "summary": what,
                            })),
                        );
                    }
                    Activity::RetryWait => {}
                    Activity::Retry(retry) => {
                        let wait = retry.wait.as_secs_f64();
                        let what = format!(
                            "esperando o modelo: {}; tentativa {}/{} após espera de {wait} s",
                            retry.reason, retry.attempt, retry.limit
                        );
                        begin(&what);
                        let _ = repo.add_event(
                            id,
                            &progress(json!({
                                "phase": "retry", "tool": "model", "model": model,
                                "reason": retry.reason, "attempt": retry.attempt,
                                "limit": retry.limit, "wait_s": wait, "summary": what,
                            })),
                        );
                    }
                    Activity::ToolStarted(call) => {
                        if let Some(data) = start_tool(tracker, call, role, model) {
                            let _ = repo.add_event(id, &progress(data));
                        }
                    }
                    Activity::ToolFinished {
                        call,
                        ok,
                        took,
                        effect,
                        files,
                    } => {
                        tracker.finish(Lane::Agent);
                        let tool = tracker.safe(&call.name);
                        let target = tracker.safe(&target(&call.arguments));
                        report(&format!(
                            "  {tool} {target}{}",
                            if ok { "" } else { " (erro)" }
                        ));
                        let mut data = json!({
                            "phase": "finished", "tool": tool, "target": target, "ok": ok,
                            "duration_s": took.as_secs_f64(),
                            "summary": outcome(call, &tool, &target, ok, took, effect),
                        });
                        match effect {
                            Some(Effect::Created) => data["effect"] = "created".into(),
                            Some(Effect::Changed) => data["effect"] = "changed".into(),
                            Some(Effect::Command { code, timed_out }) => {
                                data["effect"] = "command".into();
                                data["exit_code"] = json!(code);
                                data["timed_out"] = timed_out.into();
                                let mut summary = outcome(call, &tool, &target, ok, took, effect);
                                let total = files.len();
                                let entries: Vec<_> = files.into_iter().take(200).enumerate().map(|(index, (path, created))| {
                                let path = crate::redact::hide(&path, Some(self.host.token()));
                                if index < 10 {
                                    let verb = if created { "criou" } else { "alterou" };
                                    summary.push_str(&format!("; {verb} {path}"));
                                }
                                json!({"path": path, "effect": if created { "created" } else { "changed" }})
                            }).collect();
                                if total > 10 {
                                    summary.push_str(&format!("; mais {} arquivo(s)", total - 10));
                                }
                                data["summary"] = summary.into();
                                data["files"] = entries.into();
                            }
                            None => {}
                        }
                        let _ = repo.add_event(id, &progress(data));
                    }
                }
                check_cancelled(repo, id)
            },
            run.done.neighbors.clone(),
            &neighbors,
        )?;
        tracker.finish(Lane::Agent);
        let error = attempt.result.as_ref().err().map(ToString::to_string);
        // Uma rota de reserva do ai-host aparece aqui.
        let answered: Vec<&str> = attempt.models.iter().map(String::as_str).collect();
        let answered = if answered.is_empty() {
            model.to_owned()
        } else {
            answered.join(", ")
        };
        self.repo.finish_chain_agent_runs(
            id,
            &run_ids,
            &AgentRun {
                role: role.name(),
                agent: provider(model),
                model: &answered,
                cwd: &self.project.to_string_lossy(),
                started_at: &started_at,
                text: attempt.result.as_deref().unwrap_or_default(),
                error: error.as_deref(),
                status: match &attempt.result {
                    Ok(_) => "completed",
                    Err(Error::CancelRequested) => "cancelled",
                    Err(_) => "failed",
                },
                timed_out: matches!(attempt.result, Err(Error::AgentDeadline(_))),
                changed_files: &attempt.changed_files,
            },
        )?;
        let data = json!({
            "status": if error.is_none() { "completed" } else { "failed" },
            "model": run.tracker.safe(&answered),
            "rounds": attempt.rounds, "tool_calls": attempt.tool_calls,
            "changed_files": attempt.changed_files.iter()
                .map(|path| crate::redact::hide(path, Some(self.host.token())))
                .collect::<Vec<_>>(),
            "error": attempt.result.as_ref().err().map(|e| match e {
                // A mensagem do servidor pode conter conteúdo do turno; ela fica em agent_runs.
                Error::AiHost(e) => format!("ai-host: {}", e.reason()),
                e => run.tracker.safe(&e.to_string()),
            }),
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
        let cancelled = matches!(&attempt.result, Err(Error::CancelRequested));
        let cancellation = check_cancelled(&self.repo, id);
        if cancelled
            || matches!(
                &cancellation,
                Err(Error::CancelRequested | Error::AlreadyTerminal { .. })
            )
        {
            run.done.written.append(&mut attempt.written);
            run.done.changed.append(&mut attempt.changed_files);
        }
        if ends_task {
            std::mem::replace(&mut attempt.result, Ok(String::new()))?;
        }
        cancellation?;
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
        let agent = role.map(|r| provider(&run.tracker.safe(self.model(r))).to_owned());
        let note = TransitionNote {
            agent: agent.as_deref(),
            ..TransitionNote::new(reason)
        };
        for warning in self
            .repo
            .transition_with_chain_warnings(&mut run.task, to, note)?
        {
            run.done.warnings.insert(run.tracker.safe(&warning));
        }
        run.tracker.enter(to.as_str(), run.task.iteration);
        (self.report)(&format!("[{to}]"));
        Ok(())
    }

    fn finish(&mut self, run: &mut Run, to: TaskState, reason: &str) -> Result<()> {
        let error = (to != TaskState::Completed).then_some(reason);
        let note = TransitionNote {
            error,
            ..TransitionNote::new(reason)
        };
        for warning in self
            .repo
            .transition_with_chain_warnings(&mut run.task, to, note)?
        {
            run.done.warnings.insert(run.tracker.safe(&warning));
        }
        let kind = match to {
            TaskState::Completed => "task_completed",
            _ => "task_incomplete",
        };
        self.event(run, kind, None, json!({"reason": reason}))?;
        self.remember(run);
        Ok(())
    }

    fn remember(&mut self, run: &mut Run) {
        let token = Some(self.host.token());
        let safe = |s: &str| crate::redact::multiline(s, token);
        let line = |s: &str| safe(s).split_whitespace().collect::<Vec<_>>().join(" ");
        let mut episode = run.task.clone();
        episode.prompt = safe(&episode.prompt);
        if let Some(doc) = episode.documentation_review.as_mut() {
            crate::redact::value(doc, token);
        }
        if let Err(error) = self.repo.add_episode(&episode, STRATEGY) {
            run.done.warnings.insert(line(&format!(
                "Não foi possível gravar o episódio: {error}"
            )));
        }
        if !self.policies.context_compaction_enabled {
            return;
        }
        let result = (|| -> Result<()> {
            let roles: std::collections::BTreeMap<_, _> = self
                .repo
                .learning_roles(&run.task.id)?
                .into_iter()
                .map(|(role, model)| (line(&role), line(&model)))
                .collect();
            let mut decisions = Vec::new();
            if !roles.is_empty() {
                decisions.push(format!(
                    "roles={}",
                    roles
                        .iter()
                        .map(|(r, m)| format!("{r}:{m}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            decisions.push(format!("strategy={STRATEGY}"));
            let skills_used: BTreeSet<_> = self
                .repo
                .list_events(&run.task.id)?
                .iter()
                .filter(|event| event.kind == "routing_decided")
                .flat_map(|event| {
                    event.data["selected_skills"]
                        .as_array()
                        .into_iter()
                        .flatten()
                })
                .filter_map(Value::as_str)
                .map(line)
                .collect();
            let tests: Vec<_> = run
                .done
                .tests
                .iter()
                .map(|test| crate::learnings::TestSummary {
                    command: line(&test.label()),
                    status: test.status.to_owned(),
                })
                .collect();
            let mut blockers: Vec<_> = run
                .done
                .verdict
                .iter()
                .flat_map(|v| &v.blocking_issues)
                .filter(|issue| {
                    !["Teste falhou: ", "Falhas novas em ", validation::SUITE_CUT]
                        .iter()
                        .any(|prefix| issue.description.starts_with(prefix))
                        && !run.done.tests.iter().any(|test| {
                            test.failure_kind == Some("not_compared")
                                && issue
                                    .description
                                    .starts_with(&format!("{}: ", test.label()))
                        })
                })
                .map(|issue| {
                    if issue.id == "AGENT-UNFINISHED" {
                        return "AGENT-UNFINISHED: o executor encerrou sem concluir".to_owned();
                    }
                    line(&format!("{}: {}", issue.id, issue.description))
                        .chars()
                        .take(400)
                        .collect()
                })
                .collect();
            blockers.extend(
                run.done
                    .tests
                    .iter()
                    .zip(&tests)
                    .filter(|(test, _)| test.is_blocking())
                    .map(|(_, test)| format!("{}: {}", test.command, test.status)),
            );
            let mut learning = crate::learnings::Learning {
                task_id: run.task.id.clone(),
                objective: episode.prompt,
                status: run.task.status.as_str().into(),
                success: run.task.status == TaskState::Completed,
                score: run.task.last_score,
                task_type: line(&run.task.task_type),
                strategy: Some(STRATEGY.into()),
                roles,
                decisions,
                skills_used: skills_used.into_iter().collect(),
                files_touched: run
                    .done
                    .changed
                    .iter()
                    .filter(|path| !agent::is_runtime_state(path))
                    .map(|path| line(path))
                    .collect(),
                tests,
                blockers,
                recommendations: vec![],
                documentation: episode.documentation_review.unwrap_or_else(|| json!({})),
            };
            learning.recommend();
            let save = self.policies.save_learning_before_compact;
            let digest = learning.digest(self.policies.digest_max_chars);
            run.task = self
                .repo
                .save_learning(&run.task.id, &digest, save.then_some(&learning))?;
            if save {
                learning.export(self.project, &digest)?;
                let _ = self.event(
                    run,
                    "memory_updated",
                    None,
                    json!({"learning_path": crate::learnings::relative_path(&run.task.id)}),
                );
            }
            Ok(())
        })();
        if let Err(error) = result {
            run.done.warnings.insert(line(&format!(
                "Não foi possível gravar o aprendizado: {error}"
            )));
        }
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
            agent: role.map(|r| provider(&run.tracker.safe(self.model(r))).into()),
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

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn archive_user_answer(analysis: &mut Value) {
    if analysis["user_message"].is_string() {
        let pair =
            json!({"question": analysis["user_question"], "answer": analysis["user_message"]});
        if !analysis["user_history"].is_array() {
            analysis["user_history"] = json!([]);
        }
        analysis["user_history"].as_array_mut().unwrap().push(pair);
    }
    analysis["user_message"] = Value::Null;
}

fn apply_scope_answer(task: &mut TaskRecord) -> Result<()> {
    let paths = checkpoint::pending_scope(task);
    let analysis = task.analysis.as_mut().unwrap();
    let answer = analysis["user_message"].as_str().ok_or_else(|| {
        Error::Usage("a tarefa espera uma resposta do usuário sobre o escopo".into())
    })?;
    if answer.trim().eq_ignore_ascii_case("Ampliar o escopo") {
        let mut combined = task.constraints.scope.clone();
        combined.extend(paths);
        task.constraints.scope = crate::scope::declare(&combined).map_err(Error::Usage)?;
    } else {
        let mut refused = strings(&analysis["user_scope_refused"])
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        refused.extend(paths);
        analysis["user_scope_refused"] = json!(refused);
    }
    analysis["user_scope_paths"] = Value::Null;
    Ok(())
}

struct SuiteWindow {
    start: i64,
    writing: BTreeSet<String>,
    files: Option<Baseline>,
}

fn neighbor_is_writing(project: &Path, neighbor: &crate::scope::Neighbor) -> bool {
    matches!(
        neighbor.status,
        TaskState::Executing | TaskState::Correcting
    ) && checkpoint::lock_state(project, &neighbor.id) == checkpoint::LockState::Held
}

impl SuiteWindow {
    fn start(repo: &Repository, project: &Path, workspace: &str, id: &str) -> Result<Self> {
        let start = repo.workspace_sequence(workspace)?;
        let neighbors = repo.neighbors(workspace, id)?;
        let files = neighbors
            .iter()
            .any(|n| !n.status.is_terminal())
            .then(|| Baseline::capture(project));
        let writing = neighbors
            .into_iter()
            .filter(|n| neighbor_is_writing(project, n))
            .map(|n| n.id)
            .collect();
        Ok(Self {
            start,
            writing,
            files,
        })
    }

    fn finish(
        mut self,
        repo: &Repository,
        project: &Path,
        workspace: &str,
        id: &str,
    ) -> Result<Vec<String>> {
        let transitions = repo.suite_state_changes(workspace, self.start)?;
        let changes = self
            .files
            .map(|files| files.changes().files)
            .unwrap_or_default();
        for n in repo.neighbors(workspace, id)? {
            let wrote_in_interval = transitions.iter().any(|event| {
                event.task_id.as_deref() == Some(n.id.as_str())
                    && ["from", "to"].iter().any(|key| {
                        matches!(event.data[*key].as_str(), Some("EXECUTING" | "CORRECTING"))
                    })
            });
            if neighbor_is_writing(project, &n)
                || wrote_in_interval
                || crate::scope::outside(&changes, &n.scope).len() < changes.len()
            {
                self.writing.insert(n.id);
            }
        }
        Ok(self.writing.into_iter().collect())
    }
}

fn wait_for_suite_lock(
    project: &Path,
    repo: &mut Repository,
    id: &str,
    phase: &str,
    tracker: &Tracker,
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<Option<fs::File>> {
    use crate::suite_lock::{Acquisition, try_acquire};

    let mut reported = None;
    loop {
        check_cancelled(repo, id)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if stop.load(Ordering::Relaxed) || left.is_zero() {
            tracker.finish(Lane::Suite);
            return Ok(None);
        }
        match try_acquire(project, id)? {
            Acquisition::Acquired(file) => return Ok(Some(file)),
            Acquisition::Busy(owner) => {
                let owner = owner.filter(|value| value != id);
                if reported.as_ref() != Some(&owner) {
                    record_test_wait(repo, id, phase, tracker, "test_suites", owner.as_deref())?;
                    reported = Some(owner);
                }
            }
        }
        std::thread::sleep(left.min(Duration::from_millis(200)));
    }
}

fn record_test_wait(
    repo: &mut Repository,
    id: &str,
    phase: &str,
    tracker: &Tracker,
    reason: &str,
    owner: Option<&str>,
) -> Result<()> {
    let owner = owner.map(|value| tracker.safe(value));
    let what = if reason == "test_suites" {
        "Aguardando a trava das suítes"
    } else {
        "Aguardando a tarefa vizinha sair da escrita"
    };
    let summary = owner.as_ref().map_or_else(
        || what.to_owned(),
        |owner| format!("{what}: tarefa {owner} ({reason})."),
    );
    tracker.start(Lane::Suite, &summary, None, None);
    repo.add_event(
        id,
        &Event::new(
            "test_waiting",
            json!({
                "wait_reason": reason, "blocked_by": owner, "phase": phase, "summary": summary,
            }),
        ),
    )?;
    Ok(())
}

fn record_test_progress(
    repo: &mut Repository,
    id: &str,
    progress: testing::Progress<'_>,
    phase: &str,
    tracker: &Tracker,
    repeated: bool,
) -> Result<()> {
    let moment = if repeated {
        " (repetição)"
    } else if phase.is_empty() {
        ""
    } else {
        " (antes da tarefa)"
    };
    let event = match progress {
        // Só em memória: o sinal periódico grava o último avanço.
        testing::Progress::Advanced(advance) => {
            tracker.advance(Lane::Suite, &advance.text());
            return Ok(());
        }
        testing::Progress::Started(suite) => {
            check_cancelled(repo, id)?;
            let command = tracker.safe(&suite.command.join(" "));
            let dir = tracker.safe(&suite.dir);
            let place = if dir.is_empty() {
                String::new()
            } else {
                format!(" em {dir}")
            };
            let what = format!("suíte {command}{place}{moment}");
            tracker.start(Lane::Suite, &what, None, None);
            Event::new(
                "test_started",
                json!({
                    "command": command, "dir": dir, "phase": phase, "repeated": repeated,
                    "summary": format!("{what}: começou"),
                }),
            )
        }
        testing::Progress::Finished(result) => {
            tracker.finish(Lane::Suite);
            check_cancelled(repo, id)?;
            repo.add_test_run(id, result, phase)?;
            let code = result
                .exit_code
                .filter(|code| *code != 0)
                .map(|code| format!(", código de saída {code}"))
                .unwrap_or_default();
            let label = tracker.safe(&result.label());
            let summary = format!(
                "suíte {label}{moment}: {} em {:.1} s{code}",
                result.status, result.duration_s
            );
            Event::new(
                "test_completed",
                json!({
                    "command": label, "status": result.status, "phase": phase, "repeated": repeated,
                    "dir": tracker.safe(&result.dir), "duration_s": result.duration_s,
                    "exit_code": result.exit_code, "failure_kind": result.failure_kind,
                    "summary": summary,
                }),
            )
        }
    };
    // O resultado já foi gravado em `add_test_run`. O evento só serve para mostrar.
    let _ = repo.add_event(id, &event);
    Ok(())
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
pub(crate) fn root_entries(project: &Path) -> Vec<String> {
    let entries = fs::read_dir(project).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

fn start_tool(tracker: &Tracker, call: &FunctionCall, role: Role, model: &str) -> Option<Value> {
    let tool = tracker.safe(&call.name);
    let target = tracker.safe(&target(&call.arguments));
    if call.name == "run_command" {
        let what = format!("rodando {target}");
        tracker.start(Lane::Agent, &what, Some(role.name()), Some(model));
        Some(json!({
            "phase": "started", "tool": tool, "target": target,
            "model": model, "summary": what,
        }))
    } else {
        tracker.start_unannounced(&format!("{tool} {target}"), Some(role.name()), Some(model));
        None
    }
}

/// O caminho, o comando ou a busca de uma chamada, inteiro: quem mostra oculta os segredos
/// antes de cortar.
fn target(arguments: &str) -> String {
    let value: Value = serde_json::from_str(arguments).unwrap_or_default();
    ["command", "pattern", "path"]
        .iter()
        .find_map(|name| value[*name].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// O fim de uma chamada em uma linha. `tool` e `target` já vêm sem segredos.
fn outcome(
    call: &FunctionCall,
    tool: &str,
    target: &str,
    ok: bool,
    took: Duration,
    effect: Option<Effect>,
) -> String {
    let seconds = took.as_secs_f64();
    if let Some(Effect::Command { code, timed_out }) = effect {
        let result = match code {
            _ if timed_out => "prazo esgotado".to_owned(),
            Some(0) => "concluído".to_owned(),
            Some(code) => format!("falhou com código de saída {code}"),
            None => "encerrado por sinal".to_owned(),
        };
        return format!("comando {target}: {result} em {seconds:.1} s");
    }
    if !ok {
        return format!("{tool} {target}: falhou em {seconds:.1} s");
    }
    let action = match (effect, call.name.as_str()) {
        (Some(Effect::Created), _) => "criou",
        (Some(Effect::Changed), _) => "alterou",
        (_, "read_file") => "leu",
        (_, "list_files") => "listou",
        (_, "search") => "procurou",
        _ => tool,
    };
    format!("{action} {target}").trim_end().to_owned()
}

#[cfg(test)]
#[test]
fn suite_events_are_stored_without_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("t.db");
    let mut repo = Repository::open(&database).unwrap();
    let task = crate::models::TaskRecord::new("x", &dir.path().to_string_lossy());
    repo.create(&task).unwrap();
    let tracker = Tracker::new("segredo");
    let suite = testing::Suite {
        command: ["npm", "test", "--token", "inventado123", "segredo"]
            .map(str::to_owned)
            .to_vec(),
        source: "package.json".into(),
        dir: "api_key=inventado456".into(),
    };
    let started = testing::Progress::Started(&suite);
    record_test_progress(&mut repo, &task.id, started, "", &tracker, false).unwrap();
    let status = crate::view::status(&repo, dir.path(), &task.id).unwrap();
    assert_eq!(
        status["active_suite"]["command"],
        "npm test --token *** ***"
    );
    assert_eq!(status["active_suite"]["dir"], "api_key=***");

    let mut result = testing::TestRun {
        command: suite.command.join(" "),
        exit_code: Some(0),
        duration_s: 1.0,
        stdout: String::new(),
        stderr: String::new(),
        failure_excerpt: String::new(),
        status: "passed",
        discovery_source: suite.source.clone(),
        dir: suite.dir.clone(),
        failure_kind: None,
        failures: None,
        failures_ambiguous: false,
        unexplained_total: false,
        new_failures: Vec::new(),
        output_digest: None,
        note: String::new(),
        neighbor_writes: Vec::new(),
    };
    let finished = testing::Progress::Finished(&mut result);
    record_test_progress(&mut repo, &task.id, finished, "", &tracker, false).unwrap();
    let events = repo.list_events(&task.id).unwrap();
    assert_eq!(events.len(), 2);
    let stored = serde_json::to_string(&events).unwrap();
    let after = crate::view::status(&repo, dir.path(), &task.id).unwrap();
    for text in [stored, status.to_string(), after.to_string()] {
        assert!(
            !text.contains("inventado") && !text.contains("segredo"),
            "{text}"
        );
    }
    // O resultado, usado na comparação de falhas, guarda o comando como foi executado.
    let command: String = rusqlite::Connection::open(&database)
        .unwrap()
        .query_row("SELECT command FROM test_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(command, result.command);
}

#[cfg(test)]
#[test]
fn signals_are_stored_with_the_stage_and_without_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("t.db");
    let mut repo = Repository::open(&database).unwrap();
    let task = crate::models::TaskRecord::new("x", &dir.path().to_string_lossy());
    repo.create(&task).unwrap();
    let tracker = Tracker::new("segredo");
    tracker.enter("VALIDATING", 1);
    let every = Duration::from_millis(20);
    let heartbeat = Heartbeat::start(&database, &task.id, 0, tracker.clone(), every);
    let wait_for = |ready: &dyn Fn(&[crate::repository::StoredEvent]) -> bool| {
        let started = Instant::now();
        while !ready(&repo.list_events(&task.id).unwrap()) {
            assert!(started.elapsed() < Duration::from_secs(20), "sem sinal");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // Nenhum agente nem suíte: a etapa continua identificada em cada sinal.
    wait_for(&|events| events.len() >= 3);
    let model = Some("codex/segredo");
    tracker.start(Lane::Agent, "esperando", Some("executor"), model);
    wait_for(&|events| events.last().is_some_and(|e| e.data["step"].is_object()));
    drop(heartbeat);

    let events = repo.list_events(&task.id).unwrap();
    for event in &events {
        assert_eq!(event.data["stage"], "VALIDATING");
        assert!(event.data["stage_seconds"].is_u64(), "{}", event.data);
    }
    assert_eq!(events.last().unwrap().data["step"]["model"], "codex/***");
    let stored = serde_json::to_string(&events).unwrap();
    assert!(!stored.contains("segredo"), "{stored}");
}

#[cfg(test)]
#[test]
fn a_slow_read_appears_in_status_before_the_periodic_signal() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("t.db");
    let mut repo = Repository::open(&database).unwrap();
    let task = crate::models::TaskRecord::new("x", &dir.path().to_string_lossy());
    repo.create(&task).unwrap();
    let tracker = Tracker::new("");
    tracker.enter("EXECUTING", 1);
    let heartbeat = Heartbeat::start(
        &database,
        &task.id,
        0,
        tracker.clone(),
        Duration::from_secs(3600),
    );
    let start = Instant::now();
    while repo.list_events(&task.id).unwrap().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "sinal inicial ausente"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let read = |path: &str| FunctionCall {
        call_id: path.into(),
        name: "read_file".into(),
        arguments: json!({"path": path}).to_string(),
    };
    assert!(
        start_tool(
            &tracker,
            &read("rapido.txt"),
            Role::Executor,
            "codex/default"
        )
        .is_none()
    );
    tracker.finish(Lane::Agent);
    assert!(
        start_tool(
            &tracker,
            &read("lento.txt"),
            Role::Executor,
            "codex/default"
        )
        .is_none()
    );
    let start = Instant::now();
    loop {
        let status = crate::view::status(&repo, dir.path(), &task.id).unwrap();
        if status["current_step"]["what"] == "read_file lento.txt" {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "passo lento não anunciado: {status}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(heartbeat);
    let events = repo.list_events(&task.id).unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].data["step"]["what"], "read_file lento.txt");
    let mcp = crate::view::events(&repo, &task.id, 0, 50).unwrap();
    assert_eq!(mcp["current_step"]["what"], "read_file lento.txt");
}

/// Sinal periódico de que o dono da tarefa está vivo e do que ele faz, em conexão própria.
struct Heartbeat {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Heartbeat {
    /// `spent`: segundos gastos pelas execuções anteriores. O total vai em cada sinal, para que
    /// a queda do processo não devolva o prazo.
    fn start(database: &Path, id: &str, spent: u64, tracker: Tracker, every: Duration) -> Self {
        let (stop, stopped) = mpsc::channel();
        let (database, id) = (database.to_owned(), id.to_owned());
        let thread = std::thread::spawn(move || {
            // Perder um sinal não derruba a tarefa.
            let Ok(mut repo) = Repository::open(&database) else {
                return;
            };
            let started = Instant::now();
            let mut next = started;
            loop {
                let now = Instant::now();
                let periodic = now >= next;
                if let Some(mut data) = tracker.signal_snapshot(periodic) {
                    let elapsed = started.elapsed().as_secs();
                    data["pid"] = std::process::id().into();
                    data["elapsed_s"] = elapsed.into();
                    data["spent_s"] = (spent + elapsed).into();
                    let _ = repo.add_signal(&id, &Event::new("loop_progress", data));
                }
                if periodic {
                    next = Instant::now() + every;
                }
                let delay = next
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(200));
                if stopped.recv_timeout(delay) != Err(mpsc::RecvTimeoutError::Timeout) {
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
