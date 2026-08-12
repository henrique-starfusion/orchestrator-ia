/* eslint-disable */
/*
 * GENERATED FILE. DO NOT EDIT.
 * Source: canonical Pydantic model via committed JSON Schema.
 */

export type Capabilities = string[];
export type CodeFingerprint = string;
export type ProtocolVersion = '1.0.0';
export type RuntimeVersion = string;

export interface Handshake {
  capabilities?: Capabilities;
  code_fingerprint: CodeFingerprint;
  protocol_version?: ProtocolVersion;
  runtime_version: RuntimeVersion;
  [k: string]: any;
}
