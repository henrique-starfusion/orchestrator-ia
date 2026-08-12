/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Agent = string;
export type ChangedFiles = string[];
export type Command = string[];
export type Cwd = string | null;
export type ExitCode = number | null;
export type FinishedAt = string | null;
export type Id = number | null;
export type Model = string | null;
export type Role = string;
export type StartedAt = string | null;
export type Status = string;
export type Stderr = string;
export type Stdout = string;
export type TaskId = string;
export type TimedOut = boolean;

export interface AgentRun {
  agent: Agent;
  changed_files?: ChangedFiles;
  command?: Command;
  cwd?: Cwd;
  exit_code?: ExitCode;
  finished_at?: FinishedAt;
  id?: Id;
  model?: Model;
  role: Role;
  started_at?: StartedAt;
  status?: Status;
  stderr?: Stderr;
  stdout?: Stdout;
  task_id: TaskId;
  timed_out?: TimedOut;
  [k: string]: any;
}
