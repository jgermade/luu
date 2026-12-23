const http = require('http');
const url = require('url');
const path = require('path');
const fs = require('fs');
const { DatabaseSync } = require('node:sqlite');

const dbPath = process.env.DB || path.join(__dirname, 'habits.sqlite3');
const db = new DatabaseSync(dbPath);

// Schema creation (idempotent)
db.exec(`
  CREATE TABLE IF NOT EXISTS habits (
    id   INTEGER PRIMARY KEY,
    name TEXT
  );

  CREATE TABLE IF NOT EXISTS marks (
    habit_id  INTEGER NOT NULL,
    day       TEXT    NOT NULL,      -- YYYY‑MM‑DD
    PRIMARY KEY (habit_id, day)
  )
`);

// Drop the old JSON fallback if it exists
try {
  fs.unlinkSync(path.join(__dirname, 'habits.json'));
} catch {}

// Helpers (synchronous, no .finalize)
function escapeHtml(str) {
  return str
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#039;');
}

/* ---------- habits CRUD ------------------------------------------------ */
function getHabits() {
  const stmt = db.prepare('SELECT id, name FROM habits');
  const rows = stmt.all();
  return rows;
}
function addHabit(name) {
  const id = Date.now(); // simple unique id
  const stmt = db.prepare('INSERT INTO habits (id, name) VALUES (?,?)');
  stmt.run(id, name);
  return { id, name };
}
function deleteHabit(id) {
  // cascade: remove all marks for this habit first
  const delMark = db.prepare('DELETE FROM marks WHERE habit_id = ?');
  delMark.run(id);
// finalize removed
  const delHab = db.prepare('DELETE FROM habits WHERE id = ?');
  delHab.run(id);
}

/* ---------- marks CRUD ------------------------------------------------ */
function markToday(habitId) {
  const today = new Date().toISOString().split('T')[0]; // YYYY‑MM‑DD

  // Insert only if there isn't already a mark for today
  const ins = db.prepare(
    'INSERT OR IGNORE INTO marks (habit_id, day) VALUES (?,?)'
  );
  ins.run(habitId, today);
  // No need to finalize – it's a single unique statement
}

/**
   Re‑calculate the streak for a given habit.
   Returns the number of consecutive days ending with today
   (today counts if it is marked).
*/
function computeStreak(habitId, startDay) {
  const today = new Date().toISOString().split('T')[0];
  let streak = 0;
  // If startDay is not provided, check whether today is marked;
  // if not, start the count from yesterday instead.
  if (!startDay) {
    const todayStmt = db.prepare('SELECT 1 FROM marks WHERE habit_id = ? AND day = ?');
    const todayRow = todayStmt.get(habitId, today);
    if (!todayRow) {
      const yesterday = new Date();
      yesterday.setUTCDate(yesterday.getUTCDate() - 1);
      startDay = yesterday.toISOString().split('T')[0];
    } else {
      startDay = today;
    }
  }
  let day = startDay;

  // Go backwards day‑by‑day while a mark exists
  while (true) {
    const s = db.prepare('SELECT 1 FROM marks WHERE habit_id = ? AND day = ?');
    const row = s.get(habitId, day);
    if (!row) break; // gap → stop
    streak++;
    // move to the previous calendar day
    const date = new Date(day);
    date.setUTCDate(date.getUTCDate() - 1);
    day = date.toISOString().split('T')[0];
    // safety‑net to avoid infinite loop (should never happen)
    if (streak > 365) break;
  }
  return streak;
}

/**
   Return an object with id, name, last_marked and streak for a habit.
*/
function getHabitInfo(id) {
  // last_marked = most recent day mark, or null if none
  const stmt = db.prepare('SELECT MAX(day) AS last_day FROM marks WHERE habit_id = ?');
  const row = stmt.get(id);
  let last_marked = row ? row.last_day : null;
  const streak = computeStreak(id);
  // fetch name from habits table
  const hStmt = db.prepare('SELECT name FROM habits WHERE id = ?');
  const hRow = hStmt.get(id);
  const name = hRow ? hRow.name : null;
  return { id, name, last_marked, streak };
}

function getHabitWeek(id) {
  const today = new Date().toISOString().split('T')[0];
  const week = [];
  let day = today;
  for (let i = 0; i < 7; i++) {
    const stmt = db.prepare('SELECT 1 FROM marks WHERE habit_id = ? AND day = ?');
    const row = stmt.get(id, day);
    week.push({ day, done: !!row });
    const date = new Date(day);
    date.setUTCDate(date.getUTCDate() - 1);
    day = date.toISOString().split('T')[0];
  }
  return week;
}
/* ---------- HTTP utilities -------------------------------------------- */
function sendJson(res, obj, statusCode = 200) {
  // res must be an http.ServerResponse; writeHead expects a number statusCode
  const json = JSON.stringify(obj);
  res.writeHead(statusCode, { 'Content-Type': 'application/json' });
  res.end(json);
}

function serveStatic(res, filePath, contentType) {
  fs.readFile(filePath, (err, content) => {
    if (err) {
      sendJson(res, { error: 'Not found' }, 404);
      return;
    }
    res.writeHead(200, { 'Content-Type': contentType });
    res.end(content);
  });
}

// favicon – tiny SVG fire emoji, avoids 404
function serveFavicon(res) {
  const faviconDataUri =
    'data:image/svg+xml;base64,PHN2ZyB3aWR0aD0iMDAiIGhlaWdodD0iMDAiIHhtbG5zPSJodHRwOi8vd3dvcmljb25uZWN0aW9uLmNvbS9zdmciPjxnIGlkPSJnIiBmaWxsPSIjZmZmIiBmaWxsPSItIiBmb250LXNpemU9IjI1IiBmaWxsPSJzZXJpZiIgc3R5bGU9Im1pbnVjbGVzIiB4PSI1IiB5PSI1IiBmb250LWZhbWlseT0iQXJpYWwsIENvbnRlbnQgT2Zmc2V0IiB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciPjF4Y2Vzc2lvbiAhd2l0aCB0b3RhbCAxPC9nPiA8Zz48L3N2Zz4=';
  res.writeHead(200, { 'Content-Type': 'image/svg+xml' });
  res.end(faviconDataUri);
}

// ---------------------------------------------------------------------
//  Static‑file routing
// ---------------------------------------------------------------------
const routes = {
  '/': 'index.html',
  '/index.html': 'index.html',
  '/style.css': 'style.css',
  '/app.js': 'app.js',
  '/favicon.ico': 'favicon.ico'
};

const server = http.createServer((req, res) => {
  const parsed = url.parse(req.url, true);
  const pathname = parsed.pathname || '/';
  const method = req.method;

  // ----- favicon -------------------------------------------------------
  if (pathname === '/favicon.ico') {
    serveFavicon(res);
    return;
  }

  // ----- static files --------------------------------------------------
  if (pathname in routes) {
    const file = path.join(__dirname, routes[pathname]);
    const ext = path.extname(file);
    const ct = ext === '.css' ? 'text/css' :
               ext === '.js' ? 'application/javascript' :
                              'text/html';
    serveStatic(res, file, ct);
    return;
  }

  // --------------------------------------------------------------
  //  API: GET /api/habits
  // --------------------------------------------------------------
  if (pathname === '/api/habits') {
    if (method === 'GET') {
      // Build the list with name, last_marked and streak
      const list = getHabits(); // [{id, name}, ...]
      const enriched = list.map(h => {
        const info = getHabitInfo(h.id);
        return {
          id: h.id,
          name: h.name,
          last_marked: info.last_marked,
          streak: info.streak,
          week: getHabitWeek(h.id)
        };
      });
      sendJson(res, { habits: enriched });
    } else if (method === 'POST') {
      let body = '';
      req.on('data', chunk => body += chunk);
      req.on('end', () => {
        try {
          const { name } = JSON.parse(body);
          if (!name) return sendJson(res, { error: 'name required' }, 400);
          const newHabit = addHabit(name);
          sendJson(res, { id: newHabit.id, name: newHabit.name });
        } catch (e) {
          sendJson(res, { error: 'invalid json' }, 400);
        }
      });
    } else {
      sendJson(res, { error: 'method not allowed' }, 405);
    }
    return;
  }

  // --------------------------------------------------------------
  //  API: /api/habits/:id   (POST, DELETE)
  // --------------------------------------------------------------
  if (pathname.startsWith('/api/habits/')) {
    const id = parseInt(pathname.slice('/api/habits/'.length), 10);
    if (isNaN(id)) return sendJson(res, { error: 'invalid id' }, 400);

    // ----- DELETE → remove habit and all its marks ---------------
    if (method === 'DELETE') {
      deleteHabit(id);
      sendJson(res, { deleted: true });
      return;
    }

    // ----- POST → decide mark / unmark ---------------------------
    if (method === 'POST') {
      const unmarkPath = `/api/habits/${id}/unmark`;
      if (pathname === unmarkPath) {
        // ---- unmark: delete today's mark only --------------------
        const delToday = db.prepare('DELETE FROM marks WHERE habit_id = ? AND day = ?');
        const today = new Date().toISOString().split('T')[0];
        delToday.run(id, today);
        // recompute streak after the delete, starting from yesterday
        const yesterday = new Date();
        yesterday.setUTCDate(yesterday.getUTCDate() - 1);
        const yesterdayStr = yesterday.toISOString().split('T')[0];
        const newStreak = computeStreak(id, yesterdayStr);
        // get last_marked
        const lastStmt = db.prepare('SELECT MAX(day) AS last_day FROM marks WHERE habit_id = ?');
        const lastRow = lastStmt.get(id);
        const last_marked = lastRow ? lastRow.last_day : null;
        sendJson(res, { habit: { id, streak: newStreak, last_marked } });
        return;
      }

      // ---- otherwise → mark today -------------------------------
      const today = new Date().toISOString().split('T')[0];
      markToday(id);
      const newStreak = computeStreak(id, today);
      // get last_marked
      const lastStmt = db.prepare('SELECT MAX(day) AS last_day FROM marks WHERE habit_id = ?');
      const lastRow = lastStmt.get(id);
      const last_marked = lastRow ? lastRow.last_day : null;
      sendJson(res, { habit: { id, streak: newStreak, last_marked } });
      return;
    }

    sendJson(res, { error: 'method not allowed' }, 405);
    return;
  }

  // --------------------------------------------------------------
  //  404
  // --------------------------------------------------------------
  sendJson(res, { error: 'not found' }, 404);
});

// --------------------------------------------------------------
//  Start server using PORT environment variable
// --------------------------------------------------------------
const PORT = process.env.PORT || 3000;
server.listen(PORT, '127.0.0.1', () => {
  console.log(`Server running at http://127.0.0.1:${PORT}/`);
});