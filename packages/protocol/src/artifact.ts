/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Id = number | null;
export type Kind = string;
export type Path = string;
export type TaskId = string;

export interface Artifact {
  id?: Id;
  kind: Kind;
  meta?: Meta;
  path: Path;
  task_id: TaskId;
  [k: string]: any;
}
export interface Meta {
  [k: string]: any;
}
