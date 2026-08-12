/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Id = number | null;
export type Strategy = string | null;
export type TaskId = string;

export interface RoutingDecision {
  decision?: Decision;
  id?: Id;
  strategy?: Strategy;
  task_id: TaskId;
  [k: string]: any;
}
export interface Decision {
  [k: string]: any;
}
