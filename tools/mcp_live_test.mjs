#!/usr/bin/env node
// Live MCP acceptance: drives the real zio-mcp binary over stdio the way
// an external agent would — negotiate, list tools, run a repair loop
// (broken eval → typed error → doc query → fixed eval), exercise a
// multi-capability session, a budgeted runaway, and session teardown.
// Zero dependencies; newline-delimited JSON-RPC 2.0 (zio-mcp's framing).
//
//   node tools/mcp_live_test.mjs            # uses target/debug/zio-mcp
//   ZIO_MCP_BIN=/path node tools/mcp_live_test.mjs
//
// Exit 0 = every probe passed; failures print with evidence.

import { spawn } from 'node:child_process';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const bin = process.env.ZIO_MCP_BIN ?? join(root, 'target/debug/zio-mcp');
const PROTOCOL = '2025-06-18';
const TIMEOUT_MS = 30_000;

const results = [];
let nextId = 1;
const pending = new Map();
let buffer = '';

function record(name, ok, evidence) {
  results.push({ name, ok, evidence });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${evidence ? ` — ${evidence}` : ''}`);
}

function assert(name, cond, evidence) {
  record(name, cond, evidence);
  return cond;
}

const server = spawn(bin, [], { stdio: ['pipe', 'pipe', 'pipe'] });
server.stdout.setEncoding('utf8');
server.stdout.on('data', (chunk) => {
  buffer += chunk;
  let index;
  while ((index = buffer.indexOf('\n')) >= 0) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (!line.trim()) continue;
    let message;
    try {
      message = JSON.parse(line);
    } catch (error) {
      console.error(`non-JSON server line: ${line.slice(0, 200)}`);
      continue;
    }
    const pendingEntry = pending.get(message.id);
    if (pendingEntry) {
      pending.delete(message.id);
      pendingEntry(message);
    }
  }
});
server.stderr.on('data', (chunk) => process.stderr.write(`[server] ${chunk}`));

function request(method, params) {
  const id = nextId++;
  const line = JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n';
  return new Promise((resolve, reject) => {
    const timer = setTimeout(
      () => {
        pending.delete(resolve);
        reject(new Error(`${method} timed out after ${TIMEOUT_MS}ms`));
      },
      TIMEOUT_MS,
    );
    pending.set(id, (message) => {
      clearTimeout(timer);
      resolve(message);
    });
    server.stdin.write(line);
  });
}

function notification(method, params) {
  server.stdin.write(JSON.stringify({ jsonrpc: '2.0', method, params }) + '\n');
}

async function callTool(name, args) {
  const response = await request('tools/call', { name, arguments: args });
  if (response.error) {
    return { isError: true, transport: response.error };
  }
  const result = response.result ?? {};
  const text = result.content?.[0]?.text;
  let payload = null;
  try {
    payload = text ? JSON.parse(text) : null;
  } catch {
    payload = null;
  }
  return { isError: result.isError === true, payload, raw: result };
}

const probes = [];

probes.push(async () => {
  const response = await request('initialize', {
    protocolVersion: PROTOCOL,
    capabilities: {},
    clientInfo: { name: 'zio-live-test', version: '0.5.0' },
  });
  const ok =
    response.result?.protocolVersion === PROTOCOL &&
    response.result?.serverInfo?.name === 'zio-mcp';
  assert(
    'initialize negotiates 2025-06-18 with zio-mcp serverInfo',
    ok,
    JSON.stringify(response.result?.serverInfo),
  );
  notification('notifications/initialized', {});
});

probes.push(async () => {
  const response = await request('tools/list', {});
  const names = (response.result?.tools ?? []).map((t) => t.name).sort();
  const expected = [
    'cancel', 'close_session', 'compile', 'create_session',
    'eval', 'pause', 'resume', 'run',
  ];
  assert('tools/list exposes the 8 execution tools', JSON.stringify(names) === JSON.stringify(expected), names.join(','));
});

// The agent repair loop: a broken eval returns a typed error, a doc
// query explains the surface, the repaired eval returns the value.
let repairSession;
probes.push(async () => {
  const created = await callTool('create_session', { capabilities: {} });
  repairSession = created.payload?.session_id;
  assert('create_session returns a session id', Number.isInteger(repairSession), `session_id=${repairSession}`);
});

probes.push(async () => {
  const broken = await callTool('eval', {
    session_id: repairSession,
    name: 'agent:broken',
    source: '(nth [10 20 30] 7)',
  });
  const kind = broken.payload?.error?.kind;
  const message = broken.payload?.error?.message ?? '';
  assert(
    'broken eval returns a typed error, not a crash',
    broken.isError === false && kind !== undefined && kind !== null,
    `isError=${broken.isError} kind=${kind} msg=${String(message).slice(0, 80)}`,
  );
});

probes.push(async () => {
  const doc = await callTool('eval', {
    session_id: repairSession,
    name: 'agent:doc',
    source: "(doc 'nth)",
  });
  const output = doc.payload?.output ?? [];
  assert(
    '(doc) query streams documentation into the envelope',
    doc.isError === false && output.length > 0,
    `lines=${output.length} first=${String(output[0]).slice(0, 60)}`,
  );
});

probes.push(async () => {
  const fixed = await callTool('eval', {
    session_id: repairSession,
    name: 'agent:fixed',
    source: '(nth [10 20 30] 1)',
  });
  const value = fixed.payload?.value;
  assert(
    'repaired eval returns the value in the same session',
    fixed.isError === false && value?.kind === 'integer' && value?.value === '20',
    `value=${JSON.stringify(value)}`,
  );
});

// Multi-capability session (CapabilitySet::from_bits): FileRead+FileWrite
// granted together. Within ONE run the virtual substrate round-trips;
// across runs it does not persist (each run builds a fresh BufferIoHost —
// known gap, filed as an issue: grants say "file", substrate says
// "single-run scratch"). The gate pins the same-run truth; the cross-run
// gap is reported, not gated, until the issue lands.
let capSession;
probes.push(async () => {
  const created = await callTool('create_session', {
    capabilities: { FileRead: true, FileWrite: true },
  });
  capSession = created.payload?.session_id;
  assert('multi-capability create_session is accepted', Number.isInteger(capSession), `session_id=${capSession}`);
});

probes.push(async () => {
  const roundTrip = await callTool('eval', {
    session_id: capSession,
    name: 'cap:round-trip',
    source: '(do (spit "canary.txt" "hello-mcp") (slurp "canary.txt"))',
  });
  const text = roundTrip.payload?.value?.value;
  assert(
    'FileWrite+FileRead round trip inside one run of a multi-cap session',
    roundTrip.isError === false && text === 'hello-mcp',
    `value=${JSON.stringify(roundTrip.payload?.value ?? roundTrip.payload?.error)}`,
  );
});

probes.push(async () => {
  const crossRun = await callTool('eval', {
    session_id: capSession,
    name: 'cap:cross-run',
    source: '(slurp "canary.txt")',
  });
  const missed = crossRun.payload?.error?.message?.includes('no such file');
  // Observation only: the file written last run is gone because the
  // substrate is rebuilt per run. Not gated — this is the documented gap.
  console.log(
    `OBS  cross-run file persistence absent (known gap, filed) — slurp says ${missed ? '"no such file" as expected' : JSON.stringify(crossRun.payload)}`,
  );
});

// A budgeted runaway must die by budget, not by wall-clock abandonment.
probes.push(async () => {
  const created = await callTool('create_session', {
    capabilities: {},
    budgets: { fuel: 5000 },
  });
  const id = created.payload?.session_id;
  const runaway = await callTool('eval', {
    session_id: id,
    name: 'budget:loop',
    source: '(loop [] (recur))',
  });
  const hasError = runaway.payload?.error !== undefined && runaway.payload?.error !== null;
  assert(
    'budgeted runaway dies with a typed error',
    hasError,
    `kind=${runaway.payload?.error?.kind} msg=${String(runaway.payload?.error?.message ?? '').slice(0, 60)}`,
  );
});

// Teardown: a closed session answers "missing session", not stale results.
probes.push(async () => {
  const closed = await callTool('close_session', { session_id: repairSession });
  assert('close_session accepts the live session', closed.isError === false, `payload=${JSON.stringify(closed.payload)}`);
  const after = await callTool('eval', {
    session_id: repairSession,
    name: 'after:close',
    source: '1',
  });
  const transportError = after.transport?.code === -32000;
  assert(
    'eval on a closed session is a transport error',
    transportError || after.isError === true,
    `transport=${JSON.stringify(after.transport)} payload=${JSON.stringify(after.payload)}`,
  );
});

try {
  for (const probe of probes) {
    await probe();
  }
} catch (error) {
  record('unhandled probe failure', false, String(error));
} finally {
  server.stdin.end();
  server.kill();
}

const failed = results.filter((r) => !r.ok);
console.log(`\n${results.length - failed.length}/${results.length} probes passed`);
process.exit(failed.length === 0 ? 0 : 1);
