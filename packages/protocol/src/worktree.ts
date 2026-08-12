/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type BaseCommit = string;
export type Path = string;
export type Status = string | null;
export type SubtaskId = string;
export type TaskId = string | null;

export interface Worktree {
  base_commit: BaseCommit;
  path: Path;
  status?: Status;
  subtask_id: SubtaskId;
  task_id?: TaskId;
  [k: string]: any;
}
