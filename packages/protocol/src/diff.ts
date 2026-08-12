/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Path = string;
export type PreviousPath = string | null;
export type Status = string;
export type Files = FileChange[];
export type Patch = string | null;
export type TaskId = string;

export interface Diff {
  files?: Files;
  patch?: Patch;
  task_id: TaskId;
  [k: string]: any;
}
export interface FileChange {
  path: Path;
  previous_path?: PreviousPath;
  status?: Status;
  [k: string]: any;
}
