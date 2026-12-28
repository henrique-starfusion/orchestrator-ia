/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Category = string;
export type Command = string;
export type DiscoverySource = string | null;
export type DurationS = number | null;
export type ExitCode = number | null;
export type FailureKind = string | null;
export type Id = number | null;
export type Status = string;
export type Stderr = string;
export type Stdout = string;
export type TaskId = string;

export interface TestRun {
  category: Category;
  command: Command;
  discovery_source?: DiscoverySource;
  duration_s?: DurationS;
  exit_code?: ExitCode;
  failure_kind?: FailureKind;
  id?: Id;
  status?: Status;
  stderr?: Stderr;
  stdout?: Stdout;
  task_id: TaskId;
  [k: string]: any;
}
