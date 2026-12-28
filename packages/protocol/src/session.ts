/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type CreatedAt = string;
export type Id = string;
export type Title = string;
export type UpdatedAt = string;
export type WorkspaceId = string;

export interface Session {
  created_at?: CreatedAt;
  id?: Id;
  metadata?: Metadata;
  title?: Title;
  updated_at?: UpdatedAt;
  workspace_id: WorkspaceId;
  [k: string]: any;
}
export interface Metadata {
  [k: string]: any;
}
