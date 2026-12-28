/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type AgentRunId = number | null;
export type Attempt = number;
export type DependsOn = number | null;
export type Description = string;
export type FinishedAt = string | null;
export type Id = number | null;
export type Position = number | null;
export type ReplacesId = number | null;
export type Role = string;
export type Stage = string | null;
export type StartedAt = string | null;
export type Status = string;
export type TaskId = string;

/**
 * Estágio do laço como subtarefa encadeada (0.4.88, Issue #18).
 *
 * `stage` vazio identifica a subtarefa de fan-out (decomposição horizontal,
 * por arquivo), que não pertence a cadeia nenhuma.
 */
export interface Subtask {
  agent_run_id?: AgentRunId;
  attempt?: Attempt;
  depends_on?: DependsOn;
  description: Description;
  finished_at?: FinishedAt;
  id?: Id;
  payload?: Payload;
  position?: Position;
  replaces_id?: ReplacesId;
  role: Role;
  stage?: Stage;
  started_at?: StartedAt;
  status?: Status;
  task_id: TaskId;
  [k: string]: any;
}
export interface Payload {
  [k: string]: any;
}
