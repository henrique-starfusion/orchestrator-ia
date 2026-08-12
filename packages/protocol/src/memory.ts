/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Content = string;
export type CreatedAt = string;
export type Id = number | null;
export type Kind = string;
export type TaskId = string | null;

export interface Memory {
  content: Content;
  created_at?: CreatedAt;
  id?: Id;
  kind: Kind;
  meta?: Meta;
  task_id?: TaskId;
  [k: string]: any;
}
export interface Meta {
  [k: string]: any;
}
