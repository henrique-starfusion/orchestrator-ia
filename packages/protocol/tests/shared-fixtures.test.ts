import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';

import Ajv2020 from 'ajv/dist/2020.js';
import type { AnySchema, ValidateFunction } from 'ajv';

import type { Event, Task } from '../src/index';


const protocolRoot = process.cwd();
const ajv = new Ajv2020({ allErrors: true, strict: false });


function readJson(relativePath: string): unknown {
  return JSON.parse(fs.readFileSync(path.join(protocolRoot, relativePath), 'utf8'));
}


test('shared Event fixture validates against schema and generated type', () => {
  const schema = readJson('schemas/event.json') as AnySchema;
  const validate = ajv.compile(schema) as ValidateFunction<Event>;
  const payload: unknown = readJson('fixtures/event.valid.json');
  if (!validate(payload)) {
    assert.fail(ajv.errorsText(validate.errors));
  }
  const event: Event = payload;
  assert.equal(event.type, 'task_created');
  assert.equal(event.task_id, 'task-fixture-001');
});


test('shared Task fixture validates against schema and generated type', () => {
  const schema = readJson('schemas/task.json') as AnySchema;
  const validate = ajv.compile(schema) as ValidateFunction<Task>;
  const payload: unknown = readJson('fixtures/task.valid.json');
  if (!validate(payload)) {
    assert.fail(ajv.errorsText(validate.errors));
  }
  const task: Task = payload;
  assert.equal(task.status, 'RECEIVED');
  assert.equal(task.id, 'task-fixture-001');
});
