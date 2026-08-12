/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Id = number | null;
export type Iteration1 = number;
export type Score = number | null;
export type Status = string | null;
export type TaskId = string;

export interface Iteration {
  id?: Id;
  iteration: Iteration1;
  notes?: Notes;
  score?: Score;
  status?: Status;
  task_id: TaskId;
  [k: string]: any;
}
export interface Notes {
  [k: string]: any;
}
