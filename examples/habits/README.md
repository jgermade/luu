# Habits

A habit tracker written by a model through luu's page: the prompts were typed as
a person would, and these files are as the model left them. How it went is in
[`RECORD/2026-12-22.a-program-through-the-page.WIP.md`](../../RECORD/2026-12-22.a-program-through-the-page.WIP.md).

Plain HTML, CSS and JavaScript, with a Node server and SQLite. Nothing to
install, but Node must have `node:sqlite` (22.13 or later).

```bash
node server.js      # http://127.0.0.1:3000 — PORT and DB change the port and the file
node --test         # uses port 3111 and a database of its own
```

Known and left as they are: the × to delete shows only under a mouse, the
favicon is not a valid image, and a day begins and ends in UTC.
