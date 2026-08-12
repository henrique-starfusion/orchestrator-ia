/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type CreatedAt = string;
export type FinishedAt = string | null;
export type Id = string;
export type SessionId = string | null;
export type StartedAt = string | null;
export type Status = string;
export type TaskIds = string[];
export type WorkspaceId = string;

export interface Run {
  created_at?: CreatedAt;
  finished_at?: FinishedAt;
  id?: Id;
  metadata?: Metadata;
  session_id?: SessionId;
  started_at?: StartedAt;
  status?: Status;
  task_ids?: TaskIds;
  workspace_id: WorkspaceId;
  [k: string]: any;
}
export interface Metadata {
  [k: string]: any;
}
