/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Path = string;
export type PreviousPath = string | null;
export type Status = string;

export interface FileChange {
  path: Path;
  previous_path?: PreviousPath;
  status?: Status;
  [k: string]: any;
}
