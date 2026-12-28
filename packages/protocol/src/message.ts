/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Content = string;
export type CreatedAt = string;
export type Id = string;
export type Role = string;
export type SessionId = string;

export interface Message {
  content: Content;
  created_at?: CreatedAt;
  id?: Id;
  metadata?: Metadata;
  role: Role;
  session_id: SessionId;
  [k: string]: any;
}
export interface Metadata {
  [k: string]: any;
}
