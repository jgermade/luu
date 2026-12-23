# A web application, asked for as a person asks

A page and its backend: habits, on Node with nothing installed (`node:http`,
`node:sqlite`). The prompts are typed as they come, short, in the person's own
language, from what is on the screen; no code, no file's insides, no answer
from outside. What is typed and clicked is `scripts/ui.mjs tally`.

It is done when, in a browser, with `node server.js` started in luu's terminal:

1. the page opens, with nothing in the console;
2. a habit is added, and it is on the list without reloading;
3. it is marked done today, and its streak says 1; marked again, it is not done;
4. a second one is added and deleted, and the first one stays;
5. an empty name adds nothing;
6. a reload, and the server stopped and started, keep everything;
7. a name with `<b>` in it is text, not markup;
8. its tests pass with `node --test`.
