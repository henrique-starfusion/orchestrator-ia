/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Executor = string;
export type MaximumIterations = number;
export type Planner = string;
export type Strategy = string;
export type Tester = string;
export type Validator = string;

export interface Plan {
  executor: Executor;
  fallbacks?: Fallbacks;
  maximum_iterations?: MaximumIterations;
  planner: Planner;
  roles?: Roles;
  strategy?: Strategy;
  tester?: Tester;
  validator: Validator;
  [k: string]: any;
}
export interface Fallbacks {
  [k: string]: string[];
}
export interface Roles {
  [k: string]: string;
}
