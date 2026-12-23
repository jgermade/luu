const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');
const os = require('node:os');

const { test, after, before } = require('node:test');
const assert = require('node:assert');

let serverProc;



async function fetchWithRetry(url, init = {}, maxTries = 10, delay = 200) {
  let lastErr;
  for (let i = 0; i < maxTries; i++) {
    try {
      const res = await fetch(url, init);
      return res;
    } catch (e) {
      lastErr = e;
      await new Promise(r => setTimeout(r, delay));
    }
  }
  throw lastErr;
}

before(() => {
  const tmpDir = os.tmpdir();
  const dbPath = path.join(tmpDir, `habits_test_${process.pid}.sqlite3`);
  process.env.DB = dbPath;
  // remove any leftover file from previous runs
  try { fs.unlinkSync(dbPath); } catch {}
  serverProc = spawn('node', ['server.js'], {
    env: { ...process.env, PORT: '3111' },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  serverProc.stdout.on('data', d => process.stdout.write('[server] ' + d));
  serverProc.stderr.on('data', d => process.stderr.write('[server] ' + d));
  return fetchWithRetry('http://127.0.0.1:3111/api/habits').then(() => {});
});

after(() => {
  serverProc.kill();
  // delete only the temporary DB we created
  const tmpDir = os.tmpdir();
  const dbPath = path.join(tmpDir, `habits_test_${process.pid}.sqlite3`);
  try { fs.unlinkSync(dbPath); } catch {}
});

test('add a habit via POST /api/habits', async () => {
  const name = 'Lectura';
  const addRes = await fetch('http://127.0.0.1:3111/api/habits', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name }),
  });
  assert.strictEqual(addRes.status, 200);
  const addJson = await addRes.json();
  assert.ok(addJson.id, 'id should be present');

  const listRes = await fetch('http://127.0.0.1:3111/api/habits');
  assert.strictEqual(listRes.status, 200);
  const { habits } = await listRes.json();
  const added = habits.find(h => h.id === addJson.id);
  assert.ok(added, 'habit should be in the list');
  assert.strictEqual(added.name, name);
  assert.strictEqual(added.last_marked, null, 'last_marked should be null initially');
  assert.strictEqual(added.streak, 0, 'streak should be 0 initially');
});

test('mark today increments streak to 1', async () => {
  // create habit if not existing
  await fetch('http://127.0.0.1:3111/api/habits', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name: 'Deportes' }),
  });
  const listRes = await fetch('http://127.0.0.1:3111/api/habits');
  const { habits } = await listRes.json();
  const id = habits[0].id;

  const markRes = await fetch(`http://127.0.0.1:3111/api/habits/${id}`, {
    method: 'POST',
  });
  assert.strictEqual(markRes.status, 200);
  const markJson = await markRes.json();
  assert.strictEqual(markJson.habit.streak, 1, 'streak should become 1 after first mark');
  assert.ok(markJson.habit.last_marked, 'last_marked should be set');

  const listResList = await fetch(`http://127.0.0.1:3111/api/habits`);
  const { habits: habitsList } = await listResList.json();
  const habit = habitsList.find(h => h.id === id);
  assert.ok(habit, 'habit should be in the list');
  assert.strictEqual(habit.streak, 1, 'streak should be 1');
  assert.ok(habit.last_marked, 'last_marked should exist');
});

test('unmark (desmarcar) resets streak to 0', async () => {
  const listRes = await fetch('http://127.0.0.1:3111/api/habits');
  const { habits } = await listRes.json();
  const id = habits[0].id;

  const unmarkRes = await fetch(
    `http://127.0.0.1:3111/api/habits/${id}/unmark`,
    { method: 'POST' }
  );
  assert.strictEqual(unmarkRes.status, 200);
  const unmarkJson = await unmarkRes.json();
  assert.strictEqual(unmarkJson.habit.streak, 0, 'streak should be 0 after unmark');
  assert.strictEqual(unmarkJson.habit.last_marked, null, 'last_marked should be null');
});

test('delete habit removes it from the list', async () => {
  await fetch('http://127.0.0.1:3111/api/habits', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ name: 'Borrar' }),
  });
  const listRes = await fetch('http://127.0.0.1:3111/api/habits');
  const { habits } = await listRes.json();
  const id = habits[habits.length - 1].id;

  const delRes = await fetch(`http://127.0.0.1:3111/api/habits/${id}`, {
    method: 'DELETE',
  });
  assert.strictEqual(delRes.status, 200);
  const delJson = await delRes.json();
  assert.strictEqual(delJson.deleted, true);

  const listAfter = await fetch('http://127.0.0.1:3111/api/habits');
  const { habits: after } = await listAfter.json();
  const stillPresent = after.some(h => h.id === id);
  assert.strictEqual(stillPresent, false, 'habit should no longer exist');
});