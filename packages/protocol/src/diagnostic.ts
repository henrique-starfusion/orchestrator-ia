/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Code = string;
export type Message = string;
export type Severity = string;
export type Source = string | null;

export interface Diagnostic {
  code: Code;
  data?: Data;
  message: Message;
  severity?: Severity;
  source?: Source;
  [k: string]: any;
}
export interface Data {
  [k: string]: any;
}
