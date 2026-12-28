/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Id = number | null;
export type Iteration = number;
export type Score = number | null;
export type Status = string;
export type TaskId = string;

export interface ValidationRound {
  id?: Id;
  iteration?: Iteration;
  payload?: Payload;
  score?: Score;
  status: Status;
  task_id: TaskId;
  [k: string]: any;
}
export interface Payload {
  [k: string]: any;
}
