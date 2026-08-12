/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Description = string;
export type Id = number | null;
export type Role = string;
export type Status = string;
export type TaskId = string;

export interface Subtask {
  description: Description;
  id?: Id;
  payload?: Payload;
  role: Role;
  status?: Status;
  task_id: TaskId;
  [k: string]: any;
}
export interface Payload {
  [k: string]: any;
}
