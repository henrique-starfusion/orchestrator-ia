/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Agent = string | null;
export type Role = string | null;
export type TaskId = string;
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
  | 'task_completed'
  | 'task_failed'
  | 'task_incomplete'
  | 'task_cancelled'
  | 'task_queued';

export interface Event {
  agent?: Agent;
  data?: Data;
  role?: Role;
  task_id: TaskId;
  timestamp?: Timestamp;
  type: EventType;
  [k: string]: any;
}
export interface Data {
  [k: string]: any;
}
