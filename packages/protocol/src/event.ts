/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Agent = string | null;
export type AgentRunId = string | null;
export type Id = string;
export type Role = string | null;
export type RunId = string | null;
export type Sequence = number | null;
export type SessionId = string | null;
export type TaskId = string | null;
export type Timestamp = string;
export type EventType =
  | 'task_created'
  | 'state_changed'
  | 'plan_created'
  | 'routing_decided'
  | 'agent_started'
  | 'agent_output'
  | 'agent_completed'
  | 'agent_progress'
  | 'loop_progress'
  | 'agent_repair'
  | 'test_started'
  | 'test_completed'
  | 'validation_started'
  | 'validation_completed'
  | 'correction_requested'
  | 'documentation_started'
  | 'documentation_completed'
  | 'memory_updated'
  | 'subtask_created'
  | 'subtask_ready'
  | 'subtask_started'
  | 'subtask_completed'
  | 'subtask_failed'
  | 'subtask_skipped'
  | 'subtask_cancelled'
  | 'task_completed'
  | 'task_failed'
  | 'task_incomplete'
  | 'task_cancelled'
  | 'task_queued';
export type WorkspaceId = string | null;

export interface Event {
  agent?: Agent;
  agent_run_id?: AgentRunId;
  data?: Data;
  id?: Id;
  role?: Role;
  run_id?: RunId;
  sequence?: Sequence;
  session_id?: SessionId;
  task_id?: TaskId;
  timestamp?: Timestamp;
  type: EventType;
  workspace_id?: WorkspaceId;
  [k: string]: any;
}
export interface Data {
  [k: string]: any;
}
