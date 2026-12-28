/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Decision = string | null;
export type Id = string;
export type Options = string[];
export type Question = string;
export type Reason = string | null;
export type RequestedAt = string;
export type ResolvedAt = string | null;
export type Status = string;
export type TaskId = string;

export interface Approval {
  decision?: Decision;
  id?: Id;
  options?: Options;
  question: Question;
  reason?: Reason;
  requested_at?: RequestedAt;
  resolved_at?: ResolvedAt;
  status?: Status;
  task_id: TaskId;
  [k: string]: any;
}
