/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type CreatedAt = string;
export type Id = string;
export type Name = string | null;
export type Path = string;
export type UpdatedAt = string;

export interface Workspace {
  created_at?: CreatedAt;
  id?: Id;
  metadata?: Metadata;
  name?: Name;
  path: Path;
  updated_at?: UpdatedAt;
  [k: string]: any;
}
export interface Metadata {
  [k: string]: any;
}
