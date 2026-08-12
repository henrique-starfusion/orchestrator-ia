/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

/**
 * Verificadores tipados — o validator despacha por kind, não por substring.
 */
export type CriterionKind = 'soma_module' | 'tests_pass' | 'docs_example' | 'workspace_changes' | 'evidence' | 'custom';
export type Description = string;
export type Id = string;
/**
 * Verificadores tipados — o validator despacha por kind, não por substring.
 */
export type CriterionKind1 =
  'soma_module' | 'tests_pass' | 'docs_example' | 'workspace_changes' | 'evidence' | 'custom';
export type Required = boolean;
export type Satisfied = boolean | null;
export type Verifiable = boolean;
export type AcceptanceCriteria = AcceptanceCriterion[];
export type Analysis = {
  [k: string]: any;
} | null;
export type CancelRequested = boolean;
export type Complexity = string;
export type DryRun = boolean;
export type Executor = string | null;
export type MaximumCost = number | null;
export type MaximumDurationSeconds = number;
export type MaximumIterations = number;
export type Planner = string | null;
export type Profile = string;
export type Scope = string[];
export type Validator = string | null;
export type CreatedAt = string;
export type DocumentationReview = {
  [k: string]: any;
} | null;
export type Error = string | null;
export type Id1 = string;
export type Iteration = number;
export type Languages = string[];
export type LastScore = number | null;
export type Plan = {
  [k: string]: any;
} | null;
export type ProjectPath = string;
export type Prompt = string;
export type Requirements = string[];
export type Risk = string;
export type TaskState =
  | 'RECEIVED'
  | 'QUEUED'
  | 'ANALYZING'
  | 'RETRIEVING_MEMORY'
  | 'PLANNING'
  | 'SELECTING_AGENTS'
  | 'EXECUTING'
  | 'TESTING'
  | 'VALIDATING'
  | 'CORRECTING'
  | 'UPDATING_DOCUMENTATION'
  | 'CONSOLIDATING'
  | 'COMPLETED'
  | 'INCOMPLETE'
  | 'FAILED'
  | 'WAITING_FOR_USER'
  | 'CANCELLED';
export type TaskType = string;
export type UpdatedAt = string;

export interface Task {
  acceptance_criteria?: AcceptanceCriteria;
  analysis?: Analysis;
  cancel_requested?: CancelRequested;
  complexity?: Complexity;
  constraints?: TaskConstraints;
  created_at?: CreatedAt;
  documentation_review?: DocumentationReview;
  error?: Error;
  id?: Id1;
  iteration?: Iteration;
  languages?: Languages;
  last_score?: LastScore;
  plan?: Plan;
  project_path: ProjectPath;
  prompt: Prompt;
  requirements?: Requirements;
  risk?: Risk;
  status?: TaskState;
  task_type?: TaskType;
  updated_at?: UpdatedAt;
  [k: string]: any;
}
export interface AcceptanceCriterion {
  check?: CriterionCheck | null;
  description: Description;
  id: Id;
  kind?: CriterionKind1;
  required?: Required;
  satisfied?: Satisfied;
  verifiable?: Verifiable;
  [k: string]: any;
}
export interface CriterionCheck {
  kind: CriterionKind;
  params?: Params;
  [k: string]: any;
}
export interface Params {
  [k: string]: any;
}
export interface TaskConstraints {
  dry_run?: DryRun;
  executor?: Executor;
  maximum_cost?: MaximumCost;
  maximum_duration_seconds?: MaximumDurationSeconds;
  maximum_iterations?: MaximumIterations;
  planner?: Planner;
  profile?: Profile;
  scope?: Scope;
  validator?: Validator;
  [k: string]: any;
}
