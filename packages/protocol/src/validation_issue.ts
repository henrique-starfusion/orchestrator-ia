/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Description = string;
export type Id = number | null;
export type IssueId = string;
export type Resolved = boolean;
export type Severity = string;
export type TaskId = string;

export interface ValidationIssue {
  description: Description;
  id?: Id;
  issue_id: IssueId;
  resolved?: Resolved;
  severity: Severity;
  task_id: TaskId;
  [k: string]: any;
}
