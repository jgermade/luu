# luu

Local-first AI agent written in Rust that orchestrates calls to models: optimized for local inference (limited context, tight token budget), and free to reach a remote model when the user names one — never as a fallback. See [`RECORD/2026-09-01.local-first.completed.md`](RECORD/2026-09-01.local-first.completed.md) for what "local-first" obligates and what it costs.

This file is the design as it stands now, and is rewritten as decisions change. The dated
reasoning behind them — including the answers that were wrong first — lives in [`RECORD/`](RECORD/),
which is append-only. What is *planned and not yet true* lives in [`ROADMAP/`](ROADMAP/), one
directory per revision; nothing there is an answer to what this file answers. See [AGENTS.md](AGENTS.md).

## Goals

- **Optimize the context window** for local models (7B–32B, 8K–32K context) — the key differentiator vs. existing solutions that don't do this well.
- **Constrain resource access**: configurable folders and commands the agent can reach, checked in our own code *and* held by the kernel (Landlock + seccomp) for anything that runs as a subprocess.
- **Container mode**: option to run inside a container to isolate system access.
- **CLI mode**: direct terminal usage — `luu code` to talk, `luu chat` for one prompt or a script.
- **No editor integration in the MVP** (since 2026-10-30): the VS Code extension and
  `luu stdio`, its only consumer, are retired. One that comes back talks to `luu serve`
  over its WebSocket, as the page does. See [`RECORD/2026-10-30.no-editor-in-the-mvp.completed.md`](RECORD/2026-10-30.no-editor-in-the-mvp.completed.md).

## Jobs (and Model Tasks)

A session is an **alternation of jobs** (historically called tasks), not a mode the agent is in. To avoid confusion with model checklist items, what was previously called a task is now a **job** (the bounded operational container: objective, gated approval, sandbox boundary, and compaction fold), while **tasks** designates the checklist items / steps emitted by models inside a plan (`plan.tasks`). A session:

```
job 1  draft   objective: what the user asked, as they asked it
               turns: exploring, on the floor — the policy file, reads only
               approve → close and fold, and open job 2

job 2  plan    objective: the approved plan
               turns: the work, under the plan's own sandbox
               close → fold; the next turn opens the next draft
```

**Every turn belongs to a job, from the session's first turn.** A turn landing
where nothing is open **opens a draft** to land in, so `Turn::job` is total and
the turns that used to belong to nothing have somewhere to fold to. A **draft is
a job whose objective is known and whose plan is not** — `Job::plan` is the
`Option`, and it is the one that matters: the empty plan is not *no restriction*
but the strictest plan there is, so a draft carrying `Plan::default()` through
`Plan::narrow` would be refused its first `read_file`. Nothing narrows a sandbox
from a draft; a draft is a job for the window and is not a job for the gate.
What holds a draft's turns is therefore not a plan but **the floor**, which is
the session's own sandbox minus the write bit — see below.

**Approving *is* closing.** It is not a transition inside a job — it ends one and
opens the next, whose objective is the approved plan. So the draft folds at the
approval and its summary becomes the plan's context, in the order a reader wants
it: *this is what we looked at, this is what we decided, this is what we are now
doing.* The negative decisions — `decline`, `more changes`, and a prompt sent
instead of an answer — are the same answer, **not yet**: they end nothing and
keep you in the job you are in. At most one job is open, everything behind it is
a fold, and the window in steady state is *N small summaries plus the open job's
turns*.

**A job opens when a turn lands in it, and the current job is derived** — the
last job not closed — rather than stored, because a stored field would disagree
with the jobs the first time a resume rebuilt one and not the other. Two things
fall out of that one rule: a draft nobody asked anything in is never opened, so
it cannot fold to an empty summary; and a reopen is unambiguous exactly when
nothing has been asked since the close, which is the only case it is allowed in.

**The gate has two doors and neither is automatic.** The model suggests a plan
when a drafting turn's answer carries a plan block, or a person asks for one with
`request_plan` — and what that planning call reads is **the draft**, because *the
plan is what the draft compacts to*. It used to read a held prompt, before
anything had been looked at, which is a small model's worst case. No prompt is
held any more: a prompt runs, in the draft, always. The open job is named in the
chat's head, in a menu right against the session's name — the name as wide as it
is, not the bar — named *draft* or *plan*, which half it is, with its number in
the title. Its items are its doors, each with a line under it on what it does:
*Plan this* for a draft, *Close & fold* for either (a row over the composer
until 2026-10-27).

**And the page reads the alternation, on both surfaces.** A fold says which
half it was — *draft 3* or *job 4*, from the same rule the open job's menu
uses: no plan **and** nobody approved it, since a recording written before
2026-08-30 approved jobs with no plan on the line
([`RECORD/2026-11-09.an-approval-without-a-plan-is-not-a-draft.completed.md`](RECORD/2026-11-09.an-approval-without-a-plan-is-not-a-draft.completed.md))
— and why it ended, which is now three rungs and not two:
`ClosedBy::Approval` beside `User` and `ExitCode`, because under the alternation
most drafts end by having a plan approved out of them and a recording that
called that *a person folded it* could not count either. `protocol::VERSION` 8
and `record::FORMAT` 17 carry it, the first bump of each taken for a **value**
rather than a line. The transcript keeps both halves rather than merging a
draft's fold into the job it became: a draft's turns happened, they are what the
plan was written from, and hiding them would be shortest exactly where somebody
is auditing what was approved.

Two things the page was getting wrong fell out of writing that. **A draft's
turns were loose**: `draft_opened` carries the turn it was opened to hold —
deliberately, because a turn that opens a draft is in a job that did not exist
when it started — and the page dropped it, so live, a draft's turns belonged to
nothing and its fold never appeared, while the same session reloaded got them
back from the store with their job on them. **And `reopen` was offered
everywhere**: `Context::reopen_job` takes the last job and no other, and item 22
shrank that window to *before your next prompt*, since every prompt opens a
draft. The page now offers it only where the server would take it, and the
refusal — which said *job N is not closed* about a job the person had just
watched fold — says which of the two reasons it is. See
[`RECORD/2026-09-21.the-alternation-on-the-page.completed.md`](RECORD/2026-09-21.the-alternation-on-the-page.completed.md).

**A proposal is not a job and has no id**, because an id is what approval hands
out — so a plan that is declined never acquires one, and `JobState` is `Open` and
`Closed` with nothing else in it. Where `Proposed` and `Rejected` went is
`Context::rounds`: every plan put up and what answered it, which is the number
the refused state existed to produce — *how many rounds a plan takes before one
is approved*. See
[`RECORD/2026-09-20.every-turn-belongs-to-a-job.completed.md`](RECORD/2026-09-20.every-turn-belongs-to-a-job.completed.md)
and [`RECORD/2026-09-18.the-window-rules-are-a-session-fact.completed.md`](RECORD/2026-09-18.the-window-rules-are-a-session-fact.completed.md) §7th–8th.

**A drafting turn runs on the floor: the policy file with every grant it made
downgraded to a read.** For one day it ran on the policy file itself — on this
repository `.` at `read-write` plus `cargo`, `rustc` and `git` — so an
exploratory turn could edit the tree and run the build with nobody having
approved anything, where before item 22 the first prompt of a session waited
behind the gate. The floor closes that: **exploration is exploration, and the
gate is what unlocks the write bit.** A draft still reads everything the policy
grants and still runs `rg` and `ls`, because what a command may *do* is decided
by the paths it may touch; `cargo test` in a draft now fails when it writes
`target/`, which is the intended answer and not a gap.

Mechanically it is one function, `serve::turn_sandbox`, which both the
selector and the tools read: the live job's narrowed sandbox when a plan is
open, **the floor** when a draft is or nothing is, and **nothing** (an empty
plan's narrowing, under `Plan(n)`) for an approved job with no narrowing of its
own — a plan that stopped resolving does not drop its job to the floor. See
`RECORD/2026-11-09.one-site-chooses-what-holds-a-turn.completed.md`. The floor is
`Sandbox::read_only`, which downgrades the *explicit* roots in place — the
implicit ones (`SYSTEM_ROOTS` and `/dev/null`) exist so a subprocess can start
and have no write bit to take — and stamps `Authority::Draft`, so a refusal says
the floor refused rather than sending someone to edit `luu.toml`. `chat` keeps
the policy file: a floor is the gate's shadow, and `chat` has no gate.

**Since 2026-10-23 the floor writes to its scratch** and nowhere else: `.tmp` at
the top of the working directory — made when it is missing, with a `.gitignore`
that ignores it whole — and the system's temporary folder, or in a container the
container's own `/tmp` (an in-image path beside the image's toolchain, since the
host's is not inside it). *El modo draft solo debe poder leer, y escribir en
carpetas temporales.* The floor is `session::draft_floor`: `read_only`, then the
scratch at read-write, the narrower rule winning under the read-only tree. **A
person's yes keeps it** (since 2026-12-22): a command allowed in a draft runs
with the session's lists *and* that scratch (`Agency::answered`), so an answer
only ever adds.

**The refusal names the draft, one turn in.** `Authority::Draft` carries an
`Option<JobId>`: `None` on the first prompt of a session, where the sandbox is
chosen before `open_draft` runs and there is genuinely nothing to name, and the
draft's id on every prompt after it — stamped by `serve` from the context it is
already reading, and only where the live job really is a draft. So a denial
reads *the floor for draft 3, which writes only to scratch*, the way one inside an
approved job has always read *the approved plan for job 7*, and a reader stops
having to join the refusal's turn to the line that opened its job.

**And the gate shows it.** The panel had always shown what a plan *asks for* —
reads, writes, commands, network, egress, enforcement — and never what the turn
in front of it may already do, which made approving read as a yes to a list
rather than a decision about what to **add**. `/api/settings` carries the
session's floor beside its posture (`reads`, `commands`, `network`, resolved in
Rust and never re-derived in the page, because a second resolution of a policy
is a second sandbox), and the gate prints it under the asks: *unapproved, a turn
reads `.` · runs `rg`, `ls` — and writes only to .tmp · /tmp; anything else is
asked of you first*. `writes` is on the wire since the floor has some, and it is
the scratch and nothing more. See
[`RECORD/2026-09-21.what-an-unapproved-turn-may-reach.completed.md`](RECORD/2026-09-21.what-an-unapproved-turn-may-reach.completed.md).

**And so does the head, with no gate up.** Most drafting turns happen with
nothing proposed, so the job menu beside the session's name opens on *What it
may do*: the same floor in one line for a draft, the approved plan's reads,
writes and commands for a job, and a click opens Permissions on its policies.
The trigger's title carries the line too. Nothing new is resolved in the page:
the floor is `settings.floor` and the plan is the job's own. See
[`RECORD/2026-11-09.what-a-draft-may-reach-without-a-gate.completed.md`](RECORD/2026-11-09.what-a-draft-may-reach-without-a-gate.completed.md).

**A write the floor refuses is asked about, once, where the policy file would
allow it.** Refused and nothing else, a draft asked to create a file ended with a
7B inventing workarounds and nobody asked anything: the person's door to the gate
is a button nobody presses after a refusal scrolls by, and the model's needs a
```` ```plan ```` format only `request_plan` ever teaches it. So `run_agent_turn`
takes an `Ask` — a person (`Asker`) and the policy file's sandbox stamped
`Authority::Person` — and when the turn's sandbox refuses a `write_file` or
`edit_file` that the policy would allow (`tools::writes_one_path`), it holds the
call and asks: `call_held` out, `answer_call` back. *Allow once* runs the same
call again under the policy file, which is sound because the file tools check
before they touch; *deny* tells the model a person refused, not the floor, so a
small model reads *no* rather than *try another door*. `tool_result.asked`
records the answer, and that field — not the verdict, whose allow rule names no
authority — is what says a person let it through. Only in a draft (inside a job,
the plan is what was approved), never for `run_command` (the floor refuses its
writes at a syscall, with no call left to pause), never past the policy file, and
not where `[approvals] required` — an unsigned click would be the one widening
that skips the signature. The question travels on the turn's own event channel,
behind the `tool_call` it is about: published directly, it overtook it and the
page had no call to hang it on. `protocol::VERSION` 9 and `record::FORMAT` 20
carry it, and the gate's floor sentence said *writes nothing without asking you,
one call at a time* where `floor.asks` is true. See
[`RECORD/2026-10-02.a-refused-write-asks.completed.md`](RECORD/2026-10-02.a-refused-write-asks.completed.md).

**Since 2026-10-23 an answer may last the session, and a command may be asked about.** The
`Ask` carries a `Ceiling` rather than a sandbox: it decides per refused call whether nobody is
asked, a person is, or a person already answered for the session — a yes runs it, a no refuses
it (`crate::grants`). **Two zones**: a `run_command` whose program the floor does not run is
asked unless the shell list denies it — the allowlist refuses before the program starts, so it
can be paused as a write can — and a yes runs it **with everything it implies**, the folder
writable and the session's network (to be looked at again). A write is asked inside the working
directory and under no files `deny`; outside the folder nothing is asked. The question is
*Allow* or *Deny*, with an *Apply to session* box: ticked, a yes is a `granted` line on the
stream and a no a `forbidden` one, each listed over the composer with a × that sends
`revoke_grant`. Taken back is a `revoked` line, and the session's list keeps the answer, marked
(`api::SessionAnswer`); a resume puts back what was not taken back, and a new session starts
with nothing. Still only in a draft, never for what `deny` names, and not where approvals must
be signed. At the gate, a plan on a session built from lists may get whatever they do not deny
(`Agency::gate_sandbox`) — its commands, the folder to write, any host where none is denied —
since approving it is that person's yes, for the job; a policy file stays the outer bound. `protocol::VERSION`
11, `record::FORMAT` 23. See
[`RECORD/2026-10-22.policies-not-postures.WIP.md`](RECORD/2026-10-22.policies-not-postures.WIP.md).
**And since 2026-11-09 a yes may be for the project**: a third button, *Always in this
project*, writes the grant to luu's own `config.toml` as `[project."<folder>"] commands = […]`
or `writes = […]`, keyed by the session folder's absolute path — never in the project's tree,
so a repository grants itself nothing, and allowing `npm` in one folder allows it in no other.
Every draft of every session in that folder runs it without asking; the ceiling reads the
table when a turn begins and asks it after the session's own answers, so a session's no still
refuses what the project allows, and a list's `deny` is never asked so never reaches it. A step
reports `grant: "project"` (*allowed in this project*), and Settings → Policies lists every
folder's grants under *Always, by project*, each with a × (`POST /api/grants/project/remove`).
A yes only: a lasting no is the session's. `protocol::VERSION` 14, `record::FORMAT` 29. See
[`RECORD/2026-11-09.always-in-this-project.completed.md`](RECORD/2026-11-09.always-in-this-project.completed.md).
**A person's yes runs what the kernel here cannot hold** (since 2026-10-27): off Linux there is
no Landlock and no seccomp, and under `enforcement = "kernel"` every command a draft makes was
refused — after the yes as before it. The ceiling now gives the yes `best-effort` where the
kernel cannot hold the command, so it runs held by its resource limits only, and asks about a
listed command the kernel refused too; `call_held` carries `unheld` — what will not hold it —
and the card says so before the click, and the verdict names the gap after. What nobody
answered is refused as before: the default still denies rather than run a child unheld. See
[`RECORD/2026-10-27.a-yes-runs-what-the-kernel-cannot-hold.completed.md`](RECORD/2026-10-27.a-yes-runs-what-the-kernel-cannot-hold.completed.md).
**And it runs the file the program is** (since 2026-12-23): one outside the system roots, as in
a Homebrew under the home, was asked about and then refused. The yes grants execute on that one
file, looked up on luu's `PATH`; the question says the folder a command names, and one that no
yes would let it read is not asked about. On this machine only, not in a container. See
[`RECORD/2026-12-23.a-yes-runs-the-program-it-names.completed.md`](RECORD/2026-12-23.a-yes-runs-the-program-it-names.completed.md).

**What was granted and refused is read in one place, so the lists can start lax and be
narrowed.** *Permissions*, a dialog from the shield in the chat's head. **Activity** is every
call of the session in one of four words — *granted* (a list, the floor or a yes for the
session), *granted once*, *denied* (a no for this call), *forbidden* (a list, the floor or a no
for the session) — and each word leads to what decided it: the answer on **Granted** or
**Forbidden**, which list every answer for the session, taken back included, with *Revoke* or
*Lift*; or the rule on **Policies** — the program's entry in the shell list, or the files rule
with the longest path that covers it, or a note that a program in neither zone is asked — which
shows the three lists zone by zone and what a draft does without asking. It reads `/api/settings`' `lists` (`policies::ListsView`: the
environment's lists as written, or a policy file's grants as `allow`) and the calls and answers
the page already holds; it edits nothing — that is Settings'.
**A call a list refused carries the way to change it** (since 2026-12-22): *Add to the policy*,
or *Lift it in the policy* for a program the list denies, on the call's card and on the followed
row in Permissions. It opens Settings → Policies with the change in its draft, unsaved, on the
list the session copied — a new list where there is none. Only where a list is the reason: not on
a person's no, a program the plan left out, a write inside the folder or a kernel that cannot hold
the child (`web/helpers/policy-fix.js`). The next session gets it; this one keeps its copy. See
[`RECORD/2026-12-22.add-to-the-policy.completed.md`](RECORD/2026-12-22.add-to-the-policy.completed.md).

It is only as strong as `enforcement`: under `best-effort` there is no Landlock,
so a subprocess started by a draft turn can write anyway — true of every path
grant here, and worth saying because the floor is the first one whose entire
content is a subtraction. The same change found that **a session resumed inside
an approved job was coming back held by the policy file rather than by the plan
it was approved with** — a silent widening, item 9's shape one field along,
which the resume route now re-narrows. See
[`RECORD/2026-09-21.the-drafts-floor.completed.md`](RECORD/2026-09-21.the-drafts-floor.completed.md).

**The floor and the plan narrow what a turn may *do*; `[authority]` is what a
session may tell it about that, in words this machine chooses.** Built,
off by default, and reachable only from `config.toml` and the page — never
from a flag, and never from `chat`: `Authority::Draft` has no floor to narrow
there, since every job a script opens is pre-approved by the script itself,
so there is no draft state a note would ever attach to. Two tables,
`[authority.draft]` and `[authority.plan]`, each an optional `text` and a
`position` (`system`, the default, or `prompt`) — two and not one, because a
draft and a plan grant different things and the sentence that fits one does
not fit the other; asked and rejected as a single note while this was being
argued. `system` appends the words to the cached prefix once, so they ride it
for as long as the authority holds and cost nothing per turn; `prompt`
prepends them to the turn's own text instead, repeated every time, which is
the one worth having if the question is whether proximity to the turn a model
is about to make changes anything on its own. `Authority::Policy` gets no
table: it is the ordinary grant, and there is nothing about it worth saying
that the tools already in front of a model would not show. **Simpler than
`[resend]`'s session-fact story in one way that matters**: a note is
recomputed from nothing on every `select`, so there is no window of eviction
or pruning state a mid-session move could leave stranded, and `PUT
/api/authority` applies whatever it is asked outright rather than deciding
what is safe to move a live session onto. The wire says what a turn was told
the same way it says which of the three window rules rendered it
(`record::FORMAT` 18, `authority_draft`/`authority_plan` on the header,
`None` on every stream written before this field existed and not *no note
set*). It exists so that the words and the position can be edited by hand
between runs and compared, which is the run
[roadmap row 27](ROADMAP/2026-09-21/README.md)'s claim (c) was blocked on, and
that run has been made once: one seed, one one-line bug, `position = "system"`,
`qwen3.8-27b`. Without a note, a drafting model tried two denied writes before
stating the fix in prose, 2 824 completion tokens; told that writes wait for a
plan, it read once and proposed one, 517. Neither plan was approved, so what the
note does to the work itself is unmeasured. See
[`RECORD/2026-09-22.an-authority-a-model-is-told.completed.md`](RECORD/2026-09-22.an-authority-a-model-is-told.completed.md).

Approval is per piece of work, so there is no autonomy setting to remember and no
mode that can be left open. `plan`/`run`/`auto` used to live here; they were
global where approval is per piece of work, and — the reason they went — a mode
cannot tell the context manager what to compact. See
[`RECORD/2026-08-27.tasks-instead-of-modes.completed.md`](RECORD/2026-08-27.tasks-instead-of-modes.completed.md)
and [`RECORD/2026-09-04.from-tasks-to-jobs.completed.md`](RECORD/2026-09-04.from-tasks-to-jobs.completed.md).

One boundary does three jobs, which is the argument for it:

- **Compaction gets a cut point the work chose** rather than one the counter fell
  on. A closed task is the only rewrite in an otherwise write-once session: plan,
  turns and summary are each written once and never edited.
- **Permission gets its scope**: the approved plan named the files and commands, so
  it *is* the `SandboxPolicy` for that task. One informed approval beats a prompt
  per tool call, which is what trains people to click yes without reading. The
  one exception is a draft's dead end — a write the floor refuses and the policy
  file allows, or since 2026-10-23 a command the shell list leaves to a person —
  which is asked about rather than refused, once or for the session; see the
  floor above.
- **The transcript gets its grouping**: a closed task collapses to its summary in the
  UI — the view collapses exactly what the context collapses.

A task can still overflow the window on its own, so the boundary is the *preferred*
cut point and the token threshold remains the fallback.

**What exists**: the type, the lifecycle and the fold. A turn carries the task it
was asked inside; closing one is an *event* — its turns stay in the history and
stop being rendered, replaced by a deterministic summary of the approved plan,
what the tool results reported, and the fragments the task's turns were shown —
quoted from the file's own bytes, newest first, under a per-summary token cap,
with no model prose in it. The quote is there because the grounded probe measured
its absence losing answers: see
[`RECORD/2026-08-30.the-fold-probe-run.completed.md`](RECORD/2026-08-30.the-fold-probe-run.completed.md)
for the measurement and
[`RECORD/2026-08-30.what-a-summary-should-carry.completed.md`](RECORD/2026-08-30.what-a-summary-should-carry.completed.md)
for why verbatim rather than a digest. Reopening is therefore
not an undo: the fold stops applying. Eviction runs over items rather than turns,
so a folded task is kept or dropped whole and the two ways history gives way
compose. The budget gained a `summaries` bucket, because a fold nobody can see in
the panel is a claim rather than a measurement.

**How a task is approved**, in the two places there is something to approve:

- **In `luu serve`**, by a person. A prompt arriving with no task open buys one
  planning call — the agent is asked what it is about to do, and answers with a
  fenced ```` ```plan ```` block, parsed the same way a tool call is. The prompt is
  then **held on the server, unrun**, until someone approves or refuses it: no
  turn, no tool, no model call happens behind the gate. A model that answers in
  prose instead does not cost the gate — the proposal becomes the ask itself,
  declaring nothing, and the panel says so.
- **In a script**, which is where a repeatable run comes from. `## task:` names
  the objective, `## step:` / `## file:` / `## command:` give the plan, `## close`
  closes it. The written plan *is* the approval.

Either way approving runs a real check: every file the plan names must be
reachable in the sandbox and every command allowed by it. **And the approved plan
then becomes the sandbox for its task**: every turn inside it is checked against
what the plan named, not against everything `luu.toml` grants, so the task
boundary is the scope permission is granted at rather than a sentence saying it
is. The policy file is the outer bound and the plan the inner one — a plan
cannot grant what the file does not, and a plan that names nothing grants
nothing. A denial says which of the two refused.

Narrowing cuts the level as well as the extent. A plan has two path lists:
`files` is what the task may **read** and `writes` what it may also **change**,
so a file declared only as read is read-only inside the task even where the
policy grants both — and a plan that says it will change a file under a
read-only root is refused *at the gate* rather than four turns in, which is the
one case the check exists for and used to miss. A write to a path that does not
exist yet grants the directory that will hold it, because creating a file is a
write to its directory and at the kernel rung a grant is a directory anyway.
Approving carries an amendment — the reads, writes and commands the person adds
at the gate, checked against the policy file exactly as the model's plan was —
which is what stops an under-specified plan from being a dead run. It carries one
more thing the plan never had: `closes_on`, below, checked against the plan as it
will *be* rather than against the amendment alone, since the command it names is
usually one the model already declared. **And it carries the three that say what
the job may reach**: `network`, `egress` and `enforcement`, each bounded the same
way. Those had been on the protocol since 2026-09-06 and reachable only from a
script or a client the person did not have — the debug UI's approve button sent
four fields and the panel displayed three, so a plan declaring `"network": true`
was signed off by somebody who was never shown it had asked. The gate panel now
shows what a plan asks to reach (and says when the session's own policy denies
it, because what a plan asks for is not what `Plan::narrow` will give it) and
sends all six. **The refusal that comes back survives the turn it describes**:
`not_granted` is the one refusal that does not stop anything — the approval went
through without what the policy would not carry — and the turn it approved
starts in the same breath, which used to erase it within a frame. It is the only
place a person learns the policy file has a floor, so it now stays until the next
gate opens. See
[`RECORD/2026-09-17.the-gate-panel-narrows.completed.md`](RECORD/2026-09-17.the-gate-panel-narrows.completed.md).

**A plan also decides how hard the kernel is asked to hold its children, and it
is the one field that narrows backwards.** `enforcement` (`## enforcement:` in a
script, `enforcement` on `approve_job`, `None` by default and meaning *the
session's*) may be **tightened** by a plan and never loosened: everything else a
plan declares is a grant, where less is narrower and a plan that names nothing
gets nothing, while this is a strictness whose permissive value is
`best-effort` — the value a person types to get `run_command` at all where
Landlock is missing. So a plan asking for `kernel` needs no permission and a plan
asking for `best-effort` inside a `kernel` session is refused at the gate, like
any other thing the policy file does not grant. `Plan::narrow` takes the
strictest of the two, and the denial that follows names *which* authority is
holding the child, because "grant it anyway with enforcement = best-effort" sends
a person to edit a file that already says that. See
[`RECORD/2026-09-06.enforcement-per-job.completed.md`](RECORD/2026-09-06.enforcement-per-job.completed.md).
See [`RECORD/2026-08-30.the-gate.completed.md`](RECORD/2026-08-30.the-gate.completed.md) and
[`RECORD/2026-08-30.narrowing.completed.md`](RECORD/2026-08-30.narrowing.completed.md).

A refusal is kept, not erased: a declined plan stays in `Context::rounds` beside
the one that was eventually approved. Nothing in a session is deleted — a closed
job is folded, a reopened one unfolded, a refused plan recorded. The lifecycle is
a state machine and the messages that drive it come off a socket, so every
transition is guarded: only an open job closes, only a closed one reopens, and
**only the last one** — a reopen behind the front would give the session two open
jobs and the next prompt a choice of two plans to run under. Closing the draft a
plan is offered inside is refused for the reason closing a proposal used to be:
it would take the gate off the screen with the question still up.

**A proposal says who wrote it.** `plan_proposed` carries `source` — `model` when
a drafting turn's answer carried a parseable plan block or the planning call
emitted one, `prose` when it answered without one, `written` for a script's
directives. The gate's headline number is
how often a small model plans at all, and emptiness cannot answer it: a model
that ignored the format and one that declared empty lists arrive as the same
empty plan, and the two want different fixes (a grammar, or a sentence). The read
side keeps the plan as proposed beside the plan as approved, because the
difference between them is what a person had to add — the cost of the gate. How
to measure it is [`RECORD/2026-08-31.the-gate-probe.completed.md`](RECORD/2026-08-31.the-gate-probe.completed.md).

**And the server says no out loud.** A `refused` message carries the request it
answers, a reason (`busy`, `pending`, `job`, `not_granted`, `attached`…) and a sentence for
a person. Before it, a client could not tell a refusal from a message that never
arrived, and the debug UI had to guess by disabling its own composer — which is
not a permission model and not an interface either.

**Who declares a task done** is a ladder, not a single answer: deterministic checks
(exit codes, tests) first, then a judge, then the user's final question, which is the
only authority. The judge is the same model given a short context of **evidence, not
narrative** — the objective as typed, the diff, the commands and their exit codes —
because a judge fed the model's own account of its work inherits its hallucinations.
It runs in shadow mode until measured: every task the user closes is a label, so the
accuracy figure arrives for free and gates nothing until it exists.

**The exit-code rung exists.** A plan carries `closes_on`, one command line, and
the task folds itself the moment a `run_command` step of its own runs exactly
that line and comes back `exit_code: 0` — matched whole, so `cargo test` is not
`cargo test --no-run`, and on the code rather than on the absence of an error, so
a child killed by `SIGXCPU` is the limit reporting an unfinished command rather
than a success. A plan without one closes only when a person says so, which is
every plan a model writes.

**The model is never asked for `closes_on`; the person at the gate types it.**
`PLANNING` keeps its five keys, so the cached prefix does not move and every run
recorded before it stays comparable. The reason is not economy: *what would
convince me this is finished* is the judgement the gate exists for, and a 7B
asked for its own success criterion restates the plan it was about to run. It is
the first thing the gate can add that the model was never asked to propose.

**Every close says which authority folded it.** `task_closed` carries `by` —
`user` or `exit_code` — because a ladder is only worth climbing if each rung can
be counted: how often the exit code closed a task a person would have left open,
and how often a person closed one it missed. Absent means `user`, which is what
every close before the field existed was. See
[`RECORD/2026-09-02.closing-on-an-exit-code.completed.md`](RECORD/2026-09-02.closing-on-an-exit-code.completed.md) —
including the finding that the rung is **unreachable wherever the kernel cannot
hold a child**, macOS included, because it sits on top of `run_command`. The
container is what makes it real.

## Overall architecture

```
┌─────────────┐                          ┌─────────────────┐
│  CLI (bin)  │                          │  Web debug UI   │
└──────┬──────┘                          └────────┬────────┘
       │ in-process                               │ WebSocket
       └───────────────────┬──────────────────────┘
                            │   one JSON message schema
                  ┌─────────▼──────────┐
                  │   agent-core (lib) │  ← all the brains here
                  │  tasks, context,   │
                  │  tools, sandbox    │
                  └─────────┬──────────┘
                            │
                  ┌─────────▼──────────┐
                  │  inference backend  │ (llama.cpp / Ollama)
                  └─────────────────────┘
```

The core knows nothing about the CLI or the browser — it exposes an internal API (Rust) plus a local server speaking a single JSON message schema. A second transport, stdin/stdout for an editor, existed until 2026-10-30 and is retired with the editor ([`RECORD/2026-10-30.no-editor-in-the-mvp.completed.md`](RECORD/2026-10-30.no-editor-in-the-mvp.completed.md)). This is also what makes container isolation a packaging question: the container wraps tool execution, not the whole core — see [Container mode](#container-mode) and [`RECORD/2026-09-01.the-container-decided.completed.md`](RECORD/2026-09-01.the-container-decided.completed.md).

## Context management (the differentiating piece)

### The shape of the prompt: one rule

`system`, then strict `user`/`assistant` alternation. Anything that is not a turn —
selected code, a rolling summary — is **fused into the nearest turn's user message**,
never sent as a message of its own. Storage keeps them separate, so pruning can reach
them later without parsing back what was already written.

```
[system]      system text + tool definitions   ← never changes: the cached prefix
[user]        (fused summary) + oldest retained turn
[assistant]   …
[user] …      recent turns, verbatim           ← appended to, never rewritten
[user]        selected code + the new prompt   ← fused, as late as possible
```

What changes most often goes last. Bucket order in the rendered prompt is a cache
decision, not a readability one, and retrieved code never goes in the system block:
it changes every turn, and putting it there invalidates the whole prefix without
anything failing.

### Decide, then render

`Context::select` chooses what fits against the budget and *then* renders; the
rendering is a pure function of the selection, so every token sent is attributable
to a bucket. Rendering everything and trimming the string is the alternative, and it
forecloses the point: a rendered prompt no longer knows where each span came from,
and the cut lands wherever the limit happens to fall — sooner or later inside the
stable prefix.

- **Explicit token budget**: real tokenization with the loaded model's tokenizer
  (HuggingFace `tokenizers` crate, `--tokenizer`), split across system/tools, code
  context, history, and a reserve held back for the answer before any history is
  considered. Without a tokenizer file the count degrades to `chars/4` and is
  **labelled approximate everywhere it appears** — it is not a measurement.
- **Every count carries its counter.** A stored turn records which counter produced
  its tokens, and a budget names the counter that produced it. Two runs measured
  differently are not comparable, and nothing else would say so.
- **Prefix reuse is measured, not assumed.** Every turn after the first carries the
  longest common prefix between its prompt and the previous one, in bytes and in
  tokens. A cache stops at the first difference, so a prefix is the whole quantity —
  matching text after the divergence is reuse the cache never gets. It is measured
  against our own rendering rather than the templated string, which is a proxy and
  labelled as one; it holds because a chat template renders message by message, so an
  identical message prefix is an identical templated prefix. This is the number a
  context strategy is judged by, and it is measurable against the mock backend
  because it is decided before the call.
- **The turn is the unit.** Eviction drops whole turns, oldest first, so the retained
  window can only ever start on a user message. Half a turn leaves an answer to a
  question nobody asked; a window starting on an assistant message makes several chat
  templates continue instead of answering.
- **Order blocks by how often they are rewritten — growing at the end is not being
  rewritten.** A prefix cache reuses the longest common prefix, so a large block that
  changes rarely belongs *above* an append-only history, not below it.
- **Eviction cuts in blocks, not one turn at a time** (`--evict block`, default
  `turn`). Dropping the minimum rewrites the history from its front on every call
  once the window is full, and the reusable prefix collapses to the system block —
  measured at 3–4% from the first eviction onwards, and it never recovers. Cutting
  down to a low-water mark (`--low-water`, 0.5) instead pays for that once every
  four or five turns and holds still in between: mean reuse over the same 20 turns
  goes from 33% to 67%. It costs 21% of the history, which is not free and is not
  yet known to be harmless. Numbers in
  [`RECORD/2026-08-27.prefix-reuse-and-block-eviction.completed.md`](RECORD/2026-08-27.prefix-reuse-and-block-eviction.completed.md).
- **What leaves the window stays out.** Eviction is monotone: `Context` keeps a floor
  that only moves forward. Recomputing the retained window from scratch each turn
  lets a dropped turn return the moment a shorter prompt leaves room, which moves the
  front of the history and is the one thing a prefix cache cannot survive — and it
  makes block eviction impossible, because the next fill walks straight back past the
  cut.
- **And it says so: a cut is a message.** The selection that moves the floor emits
  `evicted` — the turn that cut, the turns that left, what they were worth, the
  counter that counted them and which policy did it. Without it a recording shows the
  history bucket shrinking and cannot say whether that was the policy or the
  arithmetic, which is how a set of degenerate fixtures survived a whole commit. The
  turns are named rather than counted, because a reader months later cannot recover
  *which* without re-implementing the floor. See
  [`RECORD/2026-08-31.eviction-tombstones.completed.md`](RECORD/2026-08-31.eviction-tombstones.completed.md).
- **An unknown window is not an unlimited one**: `--context-limit 0` means unknown, so
  nothing is budgeted and nothing is evicted, and the panel says so rather than
  drawing a bar against nothing.
- **Stable prompt cache / prefix**: keep the fixed part (system + tool definitions)
  byte-identical across calls to take advantage of llama.cpp's prompt caching / KV
  cache reuse.

### The overhead we cannot see

Talking to Ollama's `/api/chat` — or to any OpenAI-compatible `/chat/completions`
— means the chat template is applied on its side: the `<|im_start|>` markers and
per-message separators are tokens we never count. Owning that number would mean
owning the prompt string (`/api/generate` with `raw: true`, or the completions
endpoint rather than the chat one), which is deliberately not where this sits
today.

So the gap is **accepted and reported**: the trace carries our count per bucket,
measured before the call, and the backend's own `usage.prompt_tokens` afterwards, and
the panel shows the difference as its own labelled quantity. A stable difference is
template overhead; a moving one means the template changed, which is worth more than
the precision given up.

For the difference to mean that, the two sides have to count the same calls. A
turn that uses a tool is several model calls — the first ends in a tool block,
the next reads the result — and `usage.prompt_tokens` is summed over all of them.
So the agent loop announces every call it makes before making it, and the trace
measures the ones after the first into the same chain as the turns. Measure only
the first and a 2-token template gap reads as 1 962, with nothing failing and
nothing saying so; see [`RECORD/2026-08-27.the-m4-pro-run.completed.md`](RECORD/2026-08-27.the-m4-pro-run.completed.md).

### Still ahead

- **Hierarchical compaction**: built, and measured once. A closed task is replaced by its deterministic summary — the approved plan plus the evidence: paths, commands and exit codes — and full text is kept only for the live one. The token threshold stays as the fallback for a task that overflows alone. Against the recorded baseline (twenty prompts, 1024-token window, mock backend): mean prefix reuse 69.9% under per-turn eviction and 89.9% under block eviction becomes **91.3%** with four task boundaries, and the prompts sent shrink from 16 715 to **13 417 tokens** — with eviction never firing at all, because the folded history never grew enough to need it. What the fold *loses* is the conversation itself — the turns' own prose — and, until it quoted them, the files the turns were shown: that second loss was measured against a real model (two of three closed-task questions came back wrong, one of them a refusal) and closed by quoting the fragments verbatim into the summary. On the mock pair that quote costs 16 927 → 24 356 tokens over the twenty prompts, against 30 682 unfolded, and leaves reuse where it was (89.6% → 89.3%). On the real model (`qwen2.5-coder:7b`, sampling pinned) both closed-task questions that broke before the fix now answer correctly, matching the unfolded run almost word for word, and the fold still wins on tokens but by less than estimated: 29 135 tokens against 36 288 unfolded, a 19.7% win rather than the ~50% win before the fix paid for the quote — see [`RECORD/2026-08-30.the-fold-fix-verified.completed.md`](RECORD/2026-08-30.the-fold-fix-verified.completed.md). Model prose in the summary stays rejected — it would enter the write-once region every later turn is built on, which is exactly why the quote is the file's bytes and not a digest of them.
- **Grounding a turn with a real file**: built. `--fragment PATH[:START-END]`, and `## fragment:` in a script, read a file **through the sandbox** and fuse it into one turn's user message — the `code` bucket, which existed from the start and until now was always zero. A path the sandbox would refuse to `read_file` is refused here too, and a denial is an error rather than a warning: a run that quietly dropped its grounding answers out of the model's training and looks like it worked, which is exactly what a real 7B did to twenty ungrounded turns. It is attached to one turn and then gone, because which turns a file belongs in is the next item's question and attaching it to all of them answers it wrongly, at every turn's expense. `scripts/tasks/grounded{,-tasks}.txt` are the pair this makes possible: the same twenty prompts, one grouped into tasks, with a last group that attaches nothing and asks the first fifteen again — the first corpus in which *does the fold lose what the task needed* is a question with an answer. The protocol for asking it is [`RECORD/2026-08-27.grounded-fold-probe.completed.md`](RECORD/2026-08-27.grounded-fold-probe.completed.md). `scripts/tasks/edit-reread.txt` is the one that **edits** what it grounds — the same directive over a committed scratch tree rather than over this repository, because every prompt that changes a file changes it for the rest of the session — and it is what makes *is this file's content in this prompt twice* a question with a number instead of an argument. `scripts/tasks/mixed-session.txt` is the one whose answers live in **tool output of every kind** — a failing test run, a module cut at 8 KiB, a log read in pages, a grep, a count — over a committed Python project rather than this repository, and it overflows 8K for an agent making the fewest calls that answer it, not only for one that wanders. Its turn 10 asks for something only a command's output from eight turns back carries, so `cited_reads` and `cited` differ on it by construction; on the mock, 98304 and `cited_reads` hold that output at turn 10 and plain 8192 and `cited` do not. See [`RECORD/2026-11-08.a-corpus-that-overflows-with-mixed-output.completed.md`](RECORD/2026-11-08.a-corpus-that-overflows-with-mixed-output.completed.md).
- **The repository map**: built, and ranked **behind a flag that is off**. Every `.rs` file's definitions with their signatures, bodies elided, from `tree-sitter`'s own `TAGS_QUERY`, in the cached prefix under the tool definitions — where blocks are ordered by how often they are rewritten, and the map changes only when the repository does. `--map-tokens N`, off by default so that every recording made before it stays comparable, and `luu map` prints the exact bytes. Files are outlined in path order until one does not fit; the map then says how many it left out. **`--map-rank` orders them by what the rest of the tree depends on instead** — a reference graph over the same query's `@reference.*` captures, PageRank with a *uniform* teleport, which is what keeps the map a prefix: Aider seeds its ranking with the files in the conversation, and that is the half that would rewrite the block every turn. It is off because it was measured and lost, twice, on two differently-built corpora: at 1024 tokens path order holds five files and the ranking holds two, because rank order puts the big central files first and the fill rule stops at the first file that does not fit — and on a corpus of 38 questions chosen one per file before either order was checked (so the loss cannot be the corpus favouring path order's own holdings), path order named the right file for **100%** of the questions it covered against rank order's **12.5%**, and rank order's denser, more self-referential files pushed a 7B into paragraphs of fabricated Rust that evicted the session's own history 24 times in 38 turns, where path order evicted nothing. `luu map --explain` prints the ranking under either order — each file's score and who references it — so the order the map did not take can be read beside the one it did. To address the oversized file trap and leaf-sink penalty, **`--map-in-degree`** weights inbound references by caller diversity rather than random-walk damping, and **`--map-non-greedy`** skips over files that exceed the remaining token budget to continue packing smaller ones (packing 5 files and 1026/1024 tokens at 1024 tokens, vs 2 files and 664 tokens under greedy fill). This repository is still the argument for doing this properly: its whole outline is **6 327 tokens, 77% of an 8K window**, so at any affordable budget most of it is missing and the alphabet chose which part. What it costs on the grounded script: 870 tokens a turn at `--map-tokens 1024`, +56% on the run's total prompt tokens — and a prefix-reuse number that rises from 93.9% to 96.3% for purely arithmetic reasons, which is why a map-on run is not comparable on reuse to a map-off one. See [`RECORD/2026-08-31.the-repo-map.completed.md`](RECORD/2026-08-31.the-repo-map.completed.md), [`RECORD/2026-09-02.ranking-the-map.completed.md`](RECORD/2026-09-02.ranking-the-map.completed.md), [`RECORD/2026-09-03.the-map-order-probe.completed.md`](RECORD/2026-09-03.the-map-order-probe.completed.md) and [`RECORD/2026-09-04.in-degree-and-fill.completed.md`](RECORD/2026-09-04.in-degree-and-fill.completed.md).
- **Relevance over recency**: built, measured, and **on this repository's own corpus it is the largest single win the context manager has**. `--select-tokens N` fills the `code` bucket with the definitions *this turn's text points at*, chosen by `agent_core::select` and read through the sandbox by the same loader `--fragment` uses — so a selected fragment enters a turn by the door that already existed, and is gone when the turn is. **The mechanism is `tree-sitter` tags plus what the file says it is for, and the reference graph is off**: on the 38-question corpus, at 1024 tokens, a path-ordered map holds the answer to **3** of the questions and a selection holds **33**, with the right file first 19 times and in the top three 31. The graph hop — one step from a file that matched, which is what this module was expected to be *about* — was implemented, measured, and **lost a third time**: it moves the right file out of first place five times in 38, holds no more targets, and costs 13% more tokens, because on a tree this connected a neighbour is most of the tree. It ships off, switchable, exactly as `--map-rank` did. The doc signal is doing much of the work and the corpus was written from module docs, so the ablation is the honest row: tags and path alone hold **19** of 38 at 1024, still six times the map. What is *not* measured is precision — whether a model uses what it was handed — and that needs a box. Off by default, because it changes every number in every recording made before it, and unlike the map it is **not** cached: a run with selection on is not comparable on prefix reuse to one without. Decided against Aider's implementation and against embeddings; see [`RECORD/2026-08-27.aider-repo-map.completed.md`](RECORD/2026-08-27.aider-repo-map.completed.md) and [`RECORD/2026-09-05.choosing-fragments.completed.md`](RECORD/2026-09-05.choosing-fragments.completed.md). **Precision is now measured too, and the selector is used**: the same 38 questions against `qwen2.5-coder:7b`, one flag apart, answer **33** correctly with selection on and **0** with it off — handed nothing the model does not know the tree is Rust and answers `main.py`. Precision on the 33 targets it held is **91%**, there is no stuck default, and *position inside the bucket does not matter*: held-but-not-first scores 13/14 against first place's 17/19, which retires "it moves the right file out of first place" as a reason to reject anything. The price is now known and it is not the per-turn prompt: a fragment is fused into the turn's user message and **stays in history**, so a 38-turn run evicted 31 times, prefix reuse fell from 93.3% to **17.7%**, and the run took **11.6×** the wall clock of the ungrounded one. Dropping the quoted code from a turn once it is answered is untried and is the same problem as active pruning below. See [`RECORD/2026-09-06.does-the-model-read-it.completed.md`](RECORD/2026-09-06.does-the-model-read-it.completed.md), whose answers are on disk in [`RECORD/runs/2026-09-06.precision/`](RECORD/runs/2026-09-06.precision/). **It is in every surface, not only `chat`**: `serve` takes the same flag, the tree is walked at startup beside the map and **re-stamped before every turn** — `rewalk_sources` re-parses only the files whose mtime or length moved — and a turn selects under the lock that hands out its number. The re-stamp is not an optimisation of the walk, it is a correctness fix: a walk kept from startup does not stop offering a file the session edited, it offers it at the line numbers it had before the edit, and the fragment loader reads the *current* file at them — wrong lines under a right path. It refreshes through the **agency's** sandbox rather than the live job's, because the walk is the session's cache and a narrow plan must not shrink it for every turn after; the narrowing stays at the read. The map is deliberately not rebuilt: it is the cached prefix, and a stale line number a reader follows by hand is not the same failure as a stale range delivered as the definition. There the selection is read through the **live job's** sandbox rather than the policy file — an approved plan narrows what may be *chosen* exactly as it narrows what may be opened, which is what makes a selector admissible behind a gate at all. The consequence is that a plan a 7B wrote bounds the selector's reach: on the end-to-end run the planning call selected over the whole tree at 2 678 prompt tokens, the model's plan granted one file, and the approved turn selected at 797. A person who knows better adds files at the gate, which is what `approve_job` already carries. See [`RECORD/2026-09-06.selection-at-the-gate.completed.md`](RECORD/2026-09-06.selection-at-the-gate.completed.md).
- **What leaves the history**: **built, three rules, one of them on by default, and each one a session's to choose** — `POST /api/sessions` takes them beside the provider and the posture, so what the paragraph below calls a default is what a session starts on and no longer what a process is stuck with. **Rule A is on and B and C are off**, which is not the three ranked by what they save: ranked that way the winner is C, the only one of the three that has never been put in front of a model. The criterion is *fewest tokens without affecting the result*, and it selects the one rule whose saving has been shown to cost nothing — n=1, and said so where it is decided. A `cat` capped at 8 KiB and a selected fragment are the same object to the window — a block of file bytes that earned its place in *one* turn and is charged to every turn after it — and by turn 20 of the precision run ~90% of the `history` block is quoted code. Three rules over one window, and they are not the same size: two of them reach quoted code and the third reaches the block the first two were named after and could not touch. **Rule A, *do not re-inject*, is built and on by default since 2026-09-19** (`--repeat-once`, `--no-repeat-once`, `Budget::repeat`): a span is rendered by the **oldest** turn of the window that carries it and skipped by every turn after it, the turn being asked included. Oldest and not newest is the whole reason it is cheap — the block above the newest message stays byte-identical, so the only thing that moves is the message that moves anyway — and it is also what stops eviction orphaning a span, because ownership is only ever handed *forward*, to a turn that will outlive the one giving it up. The owner is chosen inside the window being rendered and never over the session: an owner already below the floor is [`the-fold-fix-verified`](RECORD/2026-08-30.the-fold-fix-verified.completed.md)'s failure with a different mechanism, and the precision corpus offers it 22 chances. A fragment's identity is its **path and its bytes**, so the same span after an edit is a different span — which is the right rule for *has this exact block already been rendered* and the wrong one for *is this file's content in this prompt twice*. **So the promise needs a second half, and since 2026-09-20 it has one: the span that is rendered once is the *newest* one.** `code_context` is written when a turn closes and never refreshed, while every turn re-reads its own spans, so a file edited mid-session used to go out as two blocks under one `// path` header with nothing saying which was true — and rule A could not collapse them, because by its own identity rule they are different spans. **Now the newest body of a path wins and the older ones go out as the line that cites them** (`// path — N tokens, superseded`), where *newest* means the body carried by the newest turn that read it, the turn being asked ahead of all of them. **Derived and not stored, which is what makes it a ratchet**: it is computed over every turn the session holds, the evicted ones included, so the newest reader of a path only ever moves forward and a body the session watched go stale cannot come back by anything *leaving* the window — the floor and the prune line each needed a field for that property and this one gets it from the derivation, on `SessionView::counts()`'s argument one structure along. A file edited **back** to what it was is the case that decides the shape: a ratchet over bodies ever found stale would go on citing bytes that are on disk, and a ratchet over readers does not. The citation is **unguarded**, which is the one place it parts company with rule B's: a pruned span's citation is a *saving* and is not taken where it costs more than the span, and this one is a *correction* — what it replaces is not expensive, it is untrue, and being cheap to send is not a reason to send bytes the session knows are stale. It is **rule A's repair and not a fourth rule**: nothing is superseded under `Repeat::Always`, where a prompt carrying one path twice is the documented behaviour and the blocks read as per-turn snapshots, so there is no `--no-supersede` — the way back is `--no-repeat-once`, and a run made without rule A is byte-identical to what it was. The detector stays exactly as it is, unchanged and still computed over what was sent: `Selection::diverged` and the `diverged` **trace** line report every path a render sent under more than one body, and the only evidence the fix works is that they now find nothing. Beside them, `Selection::superseded` and a `superseded` trace line say what the render did instead (`record::FORMAT` 15; `protocol::VERSION` unchanged at 6) — trace for the same reason `pruned` is one, since every turn is still asked, answered and in the transcript and what changed is the prompt. **That bump makes an older line mean something new, which none of the others did**: a stream at 12 to 14 carries `diverged` because the defect was reported and not repaired, and a stream at 15 carries `superseded` where those would have been, so `diverged` empty is *nothing went stale* on an old stream and *everything stale was replaced* on a new one, and the format number is what tells them apart. The measurement that decided it, on [`scripts/tasks/edit-reread.txt`](scripts/tasks/edit-reread.txt) — thirteen turns over a committed scratch tree that reads four files, edits three and asks about two of those again, with a control that must stay quiet and both blind spots in it — is **two edits leaving 8 of 13 prompts carrying two bodies for one path**, six of the eight attaching nothing of that file, so a divergence is a state the window enters rather than an event at the turn that causes it. Against the parent commit, same corpus and same flags: **8 of 13 renders repaired, 10 spans, 898 tokens of stale bytes replaced**, session prefix reuse 93.95% → 87.14% with **every point of that in the two turns that re-read the edited file** — the break is one per *edit* and not one per render, because the citation standing in the old block's place is itself stable — and the history bucket **falling** 7 200 → 6 432 tokens, since a citation is cheaper than the bytes it replaces. The repair is not paid for out of the window; it pays the window back. What it does **not** do is settle whether a model notices: the edits are scripted, so the number is a fact about the corpus, and what a *model* does is the run the corpus exists for. Two blind spots are unchanged and inherited exactly, because the fix reads the same identity the detector does: a file edited after its only read has nothing to contradict it, and two *overlapping* specs of one file (`1-6` and `1-16`) are two paths. See [`RECORD/2026-09-19.one-path-two-bodies.completed.md`](RECORD/2026-09-19.one-path-two-bodies.completed.md), [`RECORD/2026-09-19.a-corpus-that-edits.completed.md`](RECORD/2026-09-19.a-corpus-that-edits.completed.md) and [`RECORD/2026-09-20.the-newest-body-wins.completed.md`](RECORD/2026-09-20.the-newest-body-wins.completed.md), with the run in [`RECORD/runs/2026-09-20.the-newest-body-wins/`](RECORD/runs/2026-09-20.the-newest-body-wins/). On twenty grounded turns at `--select-tokens 1024`, one flag apart: the `code` bucket falls **19.5%** (20 274 → 16 318 tokens), the history does not grow to absorb it, the window fills slowly enough to need **8 cuts instead of 12**, and mean prefix reuse goes from 34.0% to **52.0%** — that last one predicted by nothing and a consequence rather than a claim. The accounting had to follow or the budget would lie: a turn costs its stored count *less what this render drops*, and `Evicted.tokens` is now the difference of two windows rather than the sum of the items below the floor, which was an over-report the moment a span could outlive the turn that owned it. **And since `record::FORMAT` 14 the rule says what it did**: a `repeated` trace line names the turns that gave up spans, how many, and what they would have cost — trace for the reason `pruned` and `diverged` are. Until it, rule A was the only one of the three that reported nothing at all: the number was computed in `split_shown`, subtracted from the `history` bucket and dropped, so a run that collapsed forty spans and one that collapsed none left the same evidence, which is the complaint format 11 was bumped to fix one field along. It is **the sum of the spans a render did not resend** and deliberately not what `Pruned.tokens` is — that one is the difference of two windows precisely because a span its turn owned passes to a younger turn instead of leaving, and this is the other side of the same passing-down, so it is not what the window would have been under `Repeat::Always`. On the edit-and-re-read corpus it is 7 renders and 854 tokens with fragments typed by hand, and **11 renders, 43 spans and 2 466 tokens with a selector on**, which is where the rule's own justification comes from showing up as an arm rather than as a figure. See [`RECORD/2026-09-19.one-counting-surface.completed.md`](RECORD/2026-09-19.one-counting-surface.completed.md) and [`RECORD/runs/2026-09-19.one-counting-surface/`](RECORD/runs/2026-09-19.one-counting-surface/). **Rule B, *prune behind*, is built and off by default** (`--prune-behind`, `Budget::prune`): under pressure the oldest turns of the window give up their spans and keep their exchange — the code becomes the line that cites it (`// path:1-15 — 312 tokens, pruned`), and a turn is evicted whole only when pruning the whole window is still not enough. The prune line is a **second ratchet beside the floor**: it only moves forward, so between two moves the pruned turn's render is byte-identical, and it moves to the **eviction policy's own target**, so depth against frequency stays one trade with one knob rather than a second invented constant. A citation that would cost more than the span it replaces is not taken. It is not monotone under rule A — pruning the turn that *owns* a shared span hands the whole span to a younger turn and adds a citation where it stood, which is bigger — so the line moves to the shallowest position that fits and otherwise to the one that leaves the window smallest, which means **rule B declines where rule A has already taken the saving**. What it buys is not tokens: on the same twenty grounded turns the prompt moves −0.3% and **nothing is evicted at all** — 0 turns dropped against 13, with 13 732 tokens of quoted code out of the window and the whole conversation still in it. Under `--evict block` the line moves **4 times instead of 13** and mean prefix reuse is 69.8% against the 66.5% of the arm that was dropping turns, which is the policy's character being inherited rather than re-invented. A run under the flag says so on the wire: a `pruned` **trace** line names the turns that gave up spans and what the window saved — trace and not protocol, because a pruned turn is still asked, still answered and still in the transcript, so what changed is the prompt and not the conversation (`record::FORMAT` 8, `protocol::VERSION` unchanged at 5). That line says when the rule **fired**, which is not the same fact as which arm the run was: a `--prune-behind` run that pruned nothing was indistinguishable from a run without the flag until the header carried all three rules itself (`record::FORMAT` 11). A resumed session **used to** have nothing to prune, because `Context::from_view` rebuilt turns without their fragments. Since 2026-09-19 it rebuilds them **by reference** — a `grounded` protocol line carries each turn's specs and `from_view` reads them again through the sandbox the resume is under — so a resumed session has spans to prune like any other, and the one it cannot read comes back as this same citation with the reason in it. See [`RECORD/2026-09-19.fragments-by-reference.completed.md`](RECORD/2026-09-19.fragments-by-reference.completed.md). **Rule C, *a result is bytes too*, is built, off by default, and cuts by tool** (`--prune-results`, `Budget::results`): the 8 KiB cap means one `cat` is ~2 000 tokens at the approximate counter — twice what a whole turn selects at `--select-tokens 1024` — charged to every turn after the one that made the call, and until it landed the only thing that ever took it out of the prompt was evicting that turn with its question and its answer. It has no line of its own: rule B already decides which turns are old enough to give something up, and this decides whether tool output is one of the things they give, which is why it is **inert without `--prune-behind`** and why it is a third flag rather than a widening of the second — there is a run on disk under `--prune-behind`, and a flag that quietly starts meaning something else turns a recorded arm into an unrecorded one. What is replaced is the result *whole*, its `[name] ok` head included, so the citation reports the cost of exactly what is no longer there (`[run_command] output — 1 987 tokens, pruned`); the assistant message that asked for it is never rewritten, because it is the model's own words and it is what says which call the line answers. The same guard as a span's citation: one that is not cheaper than what it replaces is not taken. It reaches a case rule B cannot — a turn that ran a tool and selected nothing has no spans to give. It was also the only thing that reached a *resumed* turn at all, while fragments did not survive a resume; now that they do, that is one case narrower and the rule is unchanged. The fold is unaffected either way: `summary_text` builds its evidence from the stored steps, not from what was rendered. What it does **not** have is a number: no run has been made one flag apart, on this or on any corpus. The 8 KiB cap stays what it always was. **And it is three values rather than two**, because tool output is not one kind of thing: `cited_reads` gives up what could be asked for again — a file's bytes, a directory listing, the same object as a selected span by this project's own account — and keeps what a command found, which is a *record of something that happened* rather than a view of something still there. That is where the measured saving actually came from: every one of the 20 turns that freed 32 752 tokens called `read_file` on a 136 KB file against the 8 KiB cap, and **no corpus here has ever pruned a command's output**, so `cited_reads` ships the whole number and makes none of the claim item 5 is open about. `cited` still takes both and is unchanged — there is a run on disk under it, and a value that quietly starts meaning something narrower turns a recorded arm into an unrecorded one, which is the sentence rule C's own flag exists because of. `--prune-results` still means `cited` for that reason; `cited_reads` is reachable from `[resend]` and from the page and not from the flag. An **unknown tool's output is evidence**: a sixth tool arriving as cheap-to-lose would be the same failure one level down, so the registry's size is asserted in a test and a new tool has to say which it is. The render and the accounting go through **one** function, because under two values each site could carry its own `match` and stay honest, and under three a second copy would be a window whose reported cost and actual cost differ by exactly one tool's output. See [`RECORD/2026-09-07.a-span-is-rendered-once.completed.md`](RECORD/2026-09-07.a-span-is-rendered-once.completed.md), [`RECORD/2026-09-08.prune-behind.completed.md`](RECORD/2026-09-08.prune-behind.completed.md) and [`RECORD/2026-09-09.what-a-result-costs.completed.md`](RECORD/2026-09-09.what-a-result-costs.completed.md), with the runs in [`RECORD/runs/2026-09-07.repeat-once/`](RECORD/runs/2026-09-07.repeat-once/) and [`RECORD/runs/2026-09-08.prune-behind/`](RECORD/runs/2026-09-08.prune-behind/); the proposal the first two rules come from is [`RECORD/2026-09-06.what-leaves-the-history.completed.md`](RECORD/2026-09-06.what-leaves-the-history.completed.md).
- **A fourth rung, *fold behind*, between rule C and eviction: built, off by default, not yet measured** (`--fold-behind`, `[resend] fold = "behind"`, `Budget::fold`). Where pruning has not made the window fit, the open job's oldest turns become **one summary of their evidence** — the body a closed job's fold already writes, from the turns' own steps and fragments and never by a model — sent as the person's own prompts, as typed, and that summary. A third ratchet beside the floor and the prune line, moved as little as fits (or to the smallest window where none does), so the summary is byte-identical between moves; eviction still runs after it, for a window the summary does not save, and a closed job's fold is left alone. **It is what makes a full window visible**: a `compacted` protocol line (`protocol::VERSION` 13, `record::FORMAT` 28) names the turns and what they cost against the summary, the chat says *turns 1–6 compacted to keep the window: 4 800 → 310 tokens* at the turn that folded, and marks the folded turns *in the prompt as a summary since turn N*. Turning it off mid-session waits for the next session, prune's rule. Its cost is the one the 2026-08-30 fold probe measured — a summary of evidence keeps what was done and loses what the model concluded in prose — and how much that costs an answer is an arm of roadmap row 38's run. See [`RECORD/2026-11-09.fold-behind.completed.md`](RECORD/2026-11-09.fold-behind.completed.md).

## Tool calling: how actions actually get executed

The model never executes anything directly — it only emits a structured request that the program interprets and executes.

- **Agent loop**, built:
  1. Prompt + history + tools → model
  2. If the reply carries a tool call: parse → validate against the `Sandbox` →
     execute (real Rust code) → append the call *and its result* to the turn →
     back to 1. A reply can carry more than one call — a native server streams a
     *list*, and the loop runs the whole list, each keyed `(step, index)`; two
     calls in one reply is one exchange, not two.
     See `RECORD/2026-10-25.more-than-one-call-in-a-reply.completed.md`.
  3. If plain text: end of turn

  Capped at `--max-tool-steps` (8), which counts **executed calls** — a reply
  that carries three spends three of them — and exhausting it ends the turn with
  `EndReason::ToolLimit` rather than presenting an investigation cut short as a
  conclusion. **In `serve` the cap is a question, not an end** (protocol 12,
  `record::FORMAT` 25): when the model's reply asks for a call past it, the turn
  waits on a person — `limit_reached`, answered by `extend_limit` with *more*
  (another budget's worth), *no limit for the session* (kept through a resume)
  or *stop*, which is the `tool_limit` every turn had. It is asked only when a
  call past the budget is asked for, never because the budget ran out at a reply
  the model may yet answer. **Auto answers *more* itself**, so a turn in Auto has
  no limit and Manual asks again. **The number is the model's `max-tool-steps`,
  then its provider's, then the file's own (Settings → General), then 8**; read
  at each turn, so Settings reaches the next one; `--max-tool-steps` holds over
  all three. `luu chat` has nobody to ask, and ends on it as before. See
  [`RECORD/2026-10-27.a-turn-asks-before-its-tool-limit-ends-it.completed.md`](RECORD/2026-10-27.a-turn-asks-before-its-tool-limit-ends-it.completed.md).
- **The steps are messages, and they alternate**: a turn renders as `user(prompt)`,
  then `assistant(call) · user(result)` per step, then `assistant(answer)` — where
  a step that carried more than one call is its reply once and one result after
  it, so the alternation is per reply and not per call. The fusion rule applied
  to a new kind of content — and it means a turn with tool calls is still *one*
  turn, evicted whole, so the model never sees a result whose call has gone.
- **How the model expresses a call is a transport detail.** `ToolCall` is the type
  and the parser is one function. It reads a fenced ```` ```tool ```` block
  out of plain text, which works against any backend including a 7B that has
  never seen a tool API — and two shapes a model reaches for without being
  asked: a ```` ```json ```` block, and `<tool_call>…</tool_call>`, Qwen's own
  template tag, which arrives as content when the server did not parse it. A
  reply that mixes them is read in **text order**, earliest call first, so a
  fence later in the reply cannot shadow the blocks before it; a block whose
  body does not parse is text and is not a call. In a ```` ```json ```` block or
  bare in the text, an object with no `arguments` is data, not a call:
  `{"name": "Exercise"}` is what a web program's API answers. **A call written while thinking is not a call**: the
  reasoning is masked out before the reader looks (`tools::mask_thinking`),
  because that is where a model tries a call out and drops it, and the text
  itself — stored, resent, inspected — is left as the model wrote it. See
  [`RECORD/2026-10-21.a-call-written-while-thinking.completed.md`](RECORD/2026-10-21.a-call-written-while-thinking.completed.md). **Native function calling is built, per destination,
  and off by default** (`tool-calls = "native"` on a profile, `--tool-calls
  native` for a run, recorded in the header as `record::FORMAT` 19). The tools
  travel in the request's own `tools` field, so the server's chat template
  renders them with **the tool prompt the model was trained on**, and our
  fenced block leaves the system text. The `tools` bucket counts the specs'
  JSON, which is what is sent, and the trace's `prompt` line carries that JSON
  beside the text as `tool_specs`, so the page's context view shows what the
  bucket counted rather than only the count. Nothing above the backend changed:
  `backend::native` converts the history on the way out (an assistant message
  holding a call, followed by the user message that is its `[name]` result,
  becomes `tool_calls` plus a `tool` message, found from the alternation this
  design already guarantees), and a call the server parsed comes back up as
  the canonical fenced text. The measured gain is the prompt, not the parser.
  `qwen2.5-coder:7b` on `llama-server` called on **15 of 15** probe prompts
  under native against **7 of 15** fenced, one flag apart. It never wrote the
  template's tags: every call arrived as a ```` ```json ```` block in the
  content, which `parse_call` and the page now read as a call. It also called
  a tool nobody asked for, an `edit_file` in `luu chat` where the policy file
  granted writes, which is why the default did not move. See
  [`RECORD/2026-09-30.native-tool-calls.completed.md`](RECORD/2026-09-30.native-tool-calls.completed.md).
  **Constrained decoding is built, off by default, and is two different bets, not
  one.** `--constrain grammar` compiles a GBNF that keeps the "just answer"
  branch reachable and forces the one correct fenced shape to complete exactly
  once it is started — measured against a real `llama-server` (`agent_core::grammar`,
  [`the-alternation-that-was-not-one`](RECORD/2026-09-14.the-alternation-that-was-not-one.completed.md),
  [`what-constrain-does`](RECORD/2026-09-14.what-constrain-does.completed.md)):
  7/15 clean calls against 3/15 unconstrained on the tool-call probe, and the
  fence-continuation failure eliminated outright. **And a fence under a tool's own
  name (`` ```read_file ``) is never completed** under the grammar: every
  `` ```<tool> `` is avoided in the same automaton as the trigger
  (Aho-Corasick, of which the one-trigger case is the KMP it was), its last
  character not offered — forbidden, not forced toward a call, since the
  drifted body lacks the name. Built, not yet measured on a server
  ([`a-tool-s-own-fence-is-never-typed`](RECORD/2026-11-09.a-tool-s-own-fence-is-never-typed.completed.md)). `--constrain schema` sends
  `response_format`, forcing *every* reply into a call with no "just answer"
  branch at all — measured to exhaust `--max-tool-steps` on **15 of 15** probe
  prompts, because a model given a result from its own call and still not
  allowed to answer just calls again. Built instead as the retry
  `Tools::call_schema`'s own doc names: `SchemaRetry` sends `schema` only
  once, after an unconstrained first attempt scores `Drifted` — fenced under
  a tool's own name, not a decision not to call — and never on a clean
  decline. Measured against `qwen2.5-coder:7b`: 7/15 unconstrained drifted
  replies recover to 13/15 executed calls
  ([`a-grammar-for-tool-calls`](RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md)).
  A retry the backend refuses outright — a schema or grammar it will not
  compile — falls back to the pre-retry drifted answer instead of failing the
  turn, and reports the refusal once, loudly, on stderr rather than the wire:
  `TurnEvent::ConstraintRefused` is debug data, like `ModelCall`, and never
  becomes a protocol message. `--constrain` reaches `chat` and `serve`
  alike, one flag built once per session rather than compiled per
  turn. `llama-server` honours a bare `grammar` field as an undocumented
  extension; Ollama's own `/v1` and native `/api/chat` do not, and say so once
  per run rather than silently sending nothing (`Backend::constrain_caveat`).
- **The definitions are the second half of the cached prefix**, so their rendering
  is a wire format: tools sorted by name, schemas serialized through
  `serde_json`'s sorted maps, nothing interpolated. `luu tools` prints the exact
  bytes. The budget has a `tools` bucket beside `system` for the same reason —
  "the system block grew" is not an answer to why the window is full.
- **File editing via diff/patch** (not full rewrites): `edit_file(path, old_string, new_string)`
  replaces an exact, *unique* occurrence and refuses an ambiguous one. Saves output
  tokens (the slow part of local generation) and reduces errors; the uniqueness rule
  is the safety half, because a replacement that matched twice would edit the one
  the model was not looking at.
- **Streaming**: the preceding reasoning text streams, but an unclosed block is a
  call still being generated, and half a call is not a call.

The set: `read_file`, `list_dir`, `edit_file`, `write_file`, `run_command`.
Output is capped at 8 KiB with a `truncated` flag, and the cap is the part that
is not a strategy: it is what stops one `cat` blowing the window open at the
moment it arrives, in the turn that needs the bytes. The later change it was
waiting for is built and off by default — `--prune-results`, below: behind the
prune line the output becomes the line that cites it, and the call that asked
for it stays as the model wrote it.

**The outcome is structured and the rendering is not.** A `run_command` outcome
carries `exit_code`, `signal`, `stdout`, `stderr` and `duration_ms` as *fields*,
on the protocol and in the record; `ToolOutcome::render` still produces the same
short plain text it always did, because a 7B pays for every token of a wrapper it
does not read. The distinction is load-bearing rather than tidy: the exit code
used to live for one moment inside the string `"{program} exited with {code}"`,
and **a task cannot be closed on an exit code that was never a field** — the
ladder above the user (exit codes and tests, then a judge in shadow mode) was
blocked on this and on nothing else. The two streams are separate for the same
reason: a judge that has to re-split one blob on `--- stdout` is parsing a
rendering. `signal` is how a run says *which* limit stopped a child — `SIGXCPU`
and `SIGXFSZ` are `[sandbox.limits]` arriving, and nothing else in the outcome
could tell them from a crash. Absent for every in-process tool, where there is no
exit code and a zero would be a lie; additive on the wire, so the record format
did not move. See
[`RECORD/2026-09-01.what-the-audit-left.completed.md`](RECORD/2026-09-01.what-the-audit-left.completed.md).

## Sandbox / security

Three rungs, and the middle one is what makes the first worth having. Built: 1
and 2, and 3 in its development posture. See
[`RECORD/2026-08-27.tools-and-sandbox.completed.md`](RECORD/2026-08-27.tools-and-sandbox.completed.md).

1. **In-process checks, and then the kernel again at the open.** Canonicalize
   (`std::fs::canonicalize`) before comparing, or a symlink walks straight out.
   That check answers *may this be opened*; between it and the `open` the path is
   a string, and a string is not a file — so the tools that open one do it with
   **`openat2(RESOLVE_BENEATH|RESOLVE_NO_MAGICLINKS)` relative to the root that
   granted it**, which makes the kernel refuse an escape *during* resolution
   instead of us refusing it beforehand. Who can exploit the window is not
   hypothetical: `write_file` is granted inside the tree by design, so the model
   can make the symlink itself. The verdict is written before the open and
   **upgraded after it** — `Applied::Kernel { how: "openat2(…)" }` where the
   syscall ran, `Applied::Process` where it is missing (pre-5.6, a seccomp
   profile that blocks it, macOS) and the old two-step is what happened. `..`,
   absolute paths and links out are refused; a link that stays inside the tree is
   ordinary and still works, which is why `RESOLVE_NO_SYMLINKS` was rejected.
   **A root asked for by its own name resolves as its own last component,
   beneath the directory holding it** — the ordinary case at the gate, where a
   plan grants a *file* and the file therefore is the job's root: `.` beneath a
   regular file is `ENOTDIR`, and for three days that meant an approved plan
   could not read the one path it had been approved for. A root is canonical, so
   that component is not a symlink and one non-`..` step cannot leave the
   directory it resolves in. See
   [`RECORD/2026-09-08.the-surfaces-first.completed.md`](RECORD/2026-09-08.the-surfaces-first.completed.md).
   `list_dir` is still the old two-step, because a directory cannot be read from
   a descriptor through any stable API — it leaks names rather than contents, and
   it is named rather than quietly excepted. See
   [`RECORD/2026-09-05.beneath-the-root.completed.md`](RECORD/2026-09-05.beneath-the-root.completed.md).
   A subprocess gets none of this: it makes its own syscalls, which is what
   level 2 is for.
2. **The kernel, same process tree, no image and no daemon.** Landlock for the
   filesystem and seccomp for sockets, applied to the child between `fork` and
   `exec`. `run_command("cargo", …)` otherwise hands a build script the same
   authority the agent has, and checking the string `cargo` against an allowlist
   and calling that a sandbox is the part that would be a lie. **From Landlock
   ABI 6 signals are scoped too**: a held child signals its own children and
   nothing outside its domain — not `serve`, not another session's command —
   and the verdict says `(signals scoped)` where the kernel held it. Before
   2026-11-04 one user's command could signal `serve` in the image.
   **A command may be given ports without the network** (`localhost = true`, or
   `localhost` in a network list): it runs in a network namespace of its own
   with nothing in it but loopback. A server and its tests, in one command, work;
   the internet, this machine's services and luu's own port — which asks nobody
   on loopback — are not there. One command does not see another's ports. Where
   the kernel gives no namespace, a container with no route out serves the same;
   otherwise it gets no sockets and the verdict says why. Off Linux nothing
   holds a command's sockets, so this says nothing there.
3. **A container.** Below, and *on top of* level 2 rather than instead of it:
   Landlock survives `exec` and cannot be dropped. On a Mac it is not a
   duplicate boundary, it is **the only one there is** — which is why it comes
   before the measurements that need it rather than after them.

**Declarative config (TOML)** per project — `luu.toml`, and `luu tools` prints the
resolved result:

```toml
[sandbox]
enforcement = "kernel"          # or "best-effort"
network = false
localhost = false               # ports of its own, with nobody else on them
commands = ["cargo", "git"]     # program names, never a shell string

[sandbox.limits]                # what a child may spend, not what it may reach
cpu-seconds = 300               # RLIMIT_CPU, per process
file-size-mb = 1024             # RLIMIT_FSIZE, per file
# memory-mb = 4096              # RLIMIT_AS — off by default, see below
# processes = 512               # RLIMIT_NPROC — off by default, see below

[[sandbox.paths]]
path = "."
access = "read-write"           # read | execute | read-write

[sandbox.env]                   # what a child is told over what it inherits
TMPDIR = "./.tmp"               # `./` is under the session's folder, resolved there
```

- **Longest match wins**, so a narrower rule under a broader one grants more.
  **Two rules for one path are one**, granting the more of the two, however
  the path was written and in whichever order: a file's `.` at read and
  `--allow-write .`, or a plan's file in both `files` and `writes`. The kernel
  was always given the union; the in-process check now answers the same
  ([`RECORD/2026-11-09.one-rule-per-path.completed.md`](RECORD/2026-11-09.one-rule-per-path.completed.md)).
- **`[sandbox.env]` says where a child's scratch and its tools' homes go.** A
  value that is `.` or starts with `./` is resolved against the session's
  folder; anything else is passed as written. Set last, over what `serve`
  inherited, carried through a plan's narrowing (a plan has no words for it),
  and listed by `luu tools`. The image's policy sends `TMPDIR` and `CARGO_HOME`
  to the session's own `.tmp`: without `TMPDIR` a compiler finds `/tmp` refused
  and nothing links, and a `CARGO_HOME` outside the session is a folder every
  session can write and run from. See
  [`RECORD/2026-11-04.the-isolation-run-in-the-image.completed.md`](RECORD/2026-11-04.the-isolation-run-in-the-image.completed.md).
- **There is no deny list**, deliberately, though an earlier version of this file
  had one. Landlock is allow-only: a subtraction could be honoured in-process and
  could not be honoured in a subprocess, so `denied = ["./.env"]` would stop
  `read_file` and would not stop `cat .env`, with nothing in the config saying so.
  The way to deny is to not grant.
- **The commands allowlist is a program name.** `run_command` takes one `argv`
  array, program first, and never a shell string, which would make the
  allowlist meaningless — `sh -c "cargo test; curl …"` passes any check that
  looks at the first word. (Until 2026-09-15 this was a `command` string
  beside an `args` list — the same information, but shaped like a call in its
  own right, which is why a model sometimes emitted it unwrapped instead of
  inside `arguments`; see `RECORD/2026-09-06.a-grammar-for-tool-calls.completed.md`.)
- **Allowing any command implies read+execute on the system roots** (`/usr`, `/bin`,
  `/sbin`, `/lib`, `/lib64`, `/etc`, `/opt`), because a program cannot run without
  reading its own interpreter. **For the child only** — an in-process tool sees
  only what was written down, or `commands = ["ls"]` would quietly grant the agent
  `/etc`.
- **Permission validation lives in the program's code**, not in the model behaving well.
- **The paths say what a child may reach and `limits` says what it may spend.**
  Nothing said the second thing until the limits existed, and the gap was not
  academic: a fork bomb, a disk bomb and a memory bomb all ran to completion
  inside `run_command`'s 30-second clock, whose only other companion was an 8 KiB
  cap on what got *reported* about them. `setrlimit` is POSIX rather than Linux,
  so the limits sit **above** the `linux.rs`/`fallback.rs` split and are the
  first rung that holds a child on macOS at all — where `how` reads `rlimits (…)`
  with the same `missing` as before, instead of "in-process check only".
  `cpu-seconds` and `file-size-mb` are on by default; `memory-mb` (`RLIMIT_AS`)
  is off because a Rust toolchain reserves address space far above what it
  commits, and `processes` (`RLIMIT_NPROC`) is off because the kernel counts it
  **per real uid, not per process tree** — a default there would deny `fork`
  over processes this agent never started, and the right mechanism for it is a
  pids cgroup with the container. A limit is applied soft and hard together — a
  child that can raise its own soft limit back is not limited — with one
  measured exception: `RLIMIT_CPU` is two-stage by design (soft sends `SIGXCPU`,
  hard sends `SIGKILL`), so equal limits collapse into a bare signal 9 that
  cannot be told from a crash. It gets one second of hard grace, which buys the
  signal that names the limit. See
  [`RECORD/2026-09-01.what-the-audit-left.completed.md`](RECORD/2026-09-01.what-the-audit-left.completed.md).

### Who enforced it is reported, never assumed

Level 2 is Linux-only, so `enforcement` decides what happens where it is not
available — the one place in this design where a security property is a setting:

- `"kernel"` (default) — a subprocess runs only if the kernel took the ruleset and
  the filter. On macOS, or a kernel without Landlock, `run_command` is **denied**,
  and the denial names what is missing and the flag that lowers the bar.
- `"best-effort"` — apply what this kernel has and report the gap.

Either way every verdict carries `Applied` — `Process`, `Kernel { how }`, or
`Partial { how, missing }` — and `how` names every mechanism holding the child,
the rlimits and their numbers included, *and its version*,
because Landlock's older ABIs mediate less. Nothing here may say "sandboxed"
without saying by what: a run whose subprocesses the kernel held and a run whose
subprocesses nothing held are not the same run, and afterwards the recording is
the only thing that could tell them apart.

The same rule now runs one step earlier, at the gate rather than at the call: a
job records **who approved it** — `operator` for a person at the surface,
`key { name }` for a signature that verified — beside who enforced it. An
approval nobody can prove the authorship of was, until signatures existed, the
one authority in the system taken on trust because it arrived on the right
socket.

What level 2 does *not* claim: without `localhost` it is not a network namespace (blocking the
internet address families stops a program opening a connection, not one that
inherited a socket). Canonicalize-then-open **no longer** leaves a TOCTOU window
for the in-process tools: they open with `openat2(RESOLVE_BENEATH)` relative to
the granting root, so the kernel refuses an escape during resolution and the
verdict reads `Applied::Kernel`. Where the syscall is missing — pre-5.6, a seccomp
profile that blocks it, macOS — the old two-step is what happens and the verdict
says so.

**`git` runs on the host, and the container never has the credentials.** Offered
where the session's shell list says `git = true`. Its reads are commands like any
other; a commit, a branch, a fetch and a push are done on this side. What a
container left in `.git` must not become a program run here, so anything that
reads the work tree or uses a credential runs in a repository of luu's own that
borrows the project's objects and not its configuration, the project's `.git` is
touched only for refs and the index with hooks off, and the files of a commit are
read following no symlink. A fetch and a push are asked every time, in a job too,
naming the address and the commits. In every container, with the tool
or without, `.git` is mounted read-only, and no file tool writes inside a `.git` in any session. See
[`RECORD/2026-12-22.git-from-the-host.WIP.md`](RECORD/2026-12-22.git-from-the-host.WIP.md).

## Container mode

Level 3. **The development posture is built**: `luu-worker` in a long-lived
container, wide open, with the narrowing kept as a separate item whose trigger is
a fact rather than a date. Level 2 stays applied inside it — inside a Linux
container Landlock works, is free, and is the one part of the sandbox the whole
exercise exists to reach, so the loosening widens `commands` and `network` and
leaves `enforcement` alone. See
[`RECORD/2026-09-01.the-container-decided.completed.md`](RECORD/2026-09-01.the-container-decided.completed.md)
for the decision and
[`RECORD/2026-09-02.the-worker-and-the-seam.completed.md`](RECORD/2026-09-02.the-worker-and-the-seam.completed.md)
for where it cuts in the code.

**The seam is one function.** The tool loop touches the tool set in exactly one
place, so the container arrives as an `Executor` behind it: `Tools` runs a call
here, `Worker` writes it down a pipe. The tool *definitions* stay on the host,
because they are the second half of the cached prefix and a prefix assembled
inside the image is one that moves every time the image is rebuilt. If adding
the container had had to touch the loop, the loop was wrong.

**The container's PID 1 is the worker.** `<runtime> run --rm -i --name … luu
worker`, spoken to over its stdin and stdout. So the container's lifetime *is* the worker's: no
`docker rm` to forget, and no way to leave one running after the session that
owned it died. One per session, not one per command, because a container per
command is a start — on some runtimes a VM boot — per command. **The name is a
label, not a handle**: one per worker start (`luu-worker-<pid>-<n>`), so the
page's terminal can `exec` a shell into it, and `--rm` still removes it, name
and all. Tool calls never `exec`. The terminal is a person outside the gate,
and it opens **where the session's commands run**: in its container, held by
the container and nothing else, or on this machine for a `host` or `direct`
session — which is the whole account, so `[terminal] host` in `config.toml`
decides who gets one (`loopback`, the default, offers it only to a browser on
this machine; `always`; `never`). Because a runtime does not end what an
`exec` started when its client goes, each container shell is tagged
`LUU_TERMINAL=<id>` and ended from inside. See
[`RECORD/2026-10-01.a-terminal-in-the-container.completed.md`](RECORD/2026-10-01.a-terminal-in-the-container.completed.md)
and [`RECORD/2026-10-01.the-terminal-follows-the-session.completed.md`](RECORD/2026-10-01.the-terminal-follows-the-session.completed.md).

**What crosses the pipe is the policy, not the sandbox.** A resolved `Sandbox` is
canonical paths on a filesystem the worker does not have; a `SandboxPolicy` is
portable, and the far side runs the same `Sandbox::new` the host would.
`Sandbox::to_policy` is the inverse, and a test asserts the round trip grants
what the original granted. The task's `Authority` crosses too, so a denial from
inside still says *the approved plan for task 7* rather than *the sandbox
policy*.

**The base is mounted at its own absolute path**, not `/workspace`. Paths appear
in verdicts, prompts, tool results and the record; translating them would make a
contained run and a host run of the same script differ in their bytes, and "one
flag apart" is what every probe in `scripts/tasks/` depends on. `[[worker.paths]]`
is for the other direction — trees that exist only inside the image, added to the
policy the worker resolves and never resolved on the host, because a granted path
that is not there is a load error and `/usr/local/cargo` is not a directory on a
Mac. **`HOME` is the host's too** (`-e HOME=…` at `run`), so `~` names one directory on
both sides and the terminal's prompt reads the base as `~/…` rather than as a second spelling — see
[`RECORD/2026-10-01.a-terminal-in-the-container.completed.md`](RECORD/2026-10-01.a-terminal-in-the-container.completed.md), 2026-10-02.

```toml
[worker]
runtime = "docker"          # host | direct | docker | podman | nerdctl | container
image = "luu-worker:dev"
timeout-ms = 30000          # the seam's patience for a call with no clock of its own

[[worker.paths]]            # the image's toolchain, resolved only on its side
path = "/usr/local/cargo"
access = "execute"
```

- **A runtime is a name, not an integration.** This layer builds an argv, which
  is the same shape `commands` already has, so Docker, Podman, `nerdctl` and
  Apple's `container` substitute for each other and the dependency becomes a
  choice. Where the flags are *not* uniform it says so rather than assuming:
  `--user uid:gid` against `--uid`/`--gid`, and Apple's runtime having no
  `--network none` at all — under which the container stays attached, the
  per-command seccomp filter is doing all the denying, and the verdict reports
  it.
- **`kubernetes` is a pod per session**, through `kubectl` — still an argv:
  `kubectl run --rm -i --restart=Never --overrides=<the pod>` is `docker run
  --rm -i` in another spelling, and the worker speaks over the same pipe. The
  pod is luu's to write whole: the work claim mounted at the session's base by
  `subPath`, so **only that folder is in the pod**; an `emptyDir` home and
  `/tmp` of its own, which makes the cargo home per session; luu's uid, a
  read-only root, every capability dropped, `RuntimeDefault` seccomp and no
  service account token (Pod Security `restricted`); luu's pod as its
  controlling owner; and, the claim being `ReadWriteOnce` by default, a required
  `podAffinity` to luu's node. A session that may not reach the network makes a
  pod labelled `luu.dev/network: none`, which the chart's NetworkPolicy seals —
  held only by a CNI that enforces NetworkPolicy, which `Runtime::cannot` says.
  **The container waits for one line on stdin before it becomes the worker**,
  and luu writes it as soon as `kubectl` is spawned: `kubectl run -i` attaches
  only once the pod runs, and a hello written before the attach is not
  replayed. Configured by `LUU_KUBE_*`, which the chart writes from the
  Downward API (`runtime: kubernetes`, with a ServiceAccount whose Role makes,
  attaches to, execs into and deletes pods). It builds and installs nothing:
  `install` has no root to run as there, and it is not offered in Settings →
  Runtimes, because a cluster is the deployment's choice rather than a
  machine's install. **The image is not given nested containers** —
  Docker-in-Docker is `--privileged`, the host's socket is root on the host —
  so inside `ghcr.io/jgermade/luu` sessions run on `host`, one trust domain held
  by Landlock — each session's commands to its own folder, signals scoped, and
  its scratch and cargo home in its own `.tmp` (`[sandbox.env]`), which a run of
  the image with two users proved on 2026-11-04
  ([`the-isolation-run-in-the-image`](RECORD/2026-11-04.the-isolation-run-in-the-image.completed.md)). See
  [`RECORD/2026-11-03.a-pod-per-session.WIP.md`](RECORD/2026-11-03.a-pod-per-session.WIP.md).
- **`runtime = "host"` is the default** and is every run this repository has
  measured. `direct` runs the worker as a plain child with no container: it
  isolates nothing, says so in every line that reports it, and exists so the seam
  is testable where no runtime is installed and so a failure can be attributed to
  the IPC or to the container in one flag.
- **The image is declared, not generated** — `Containerfile` in the tree, and
  `luu.container.toml` is the wide-open posture, a separate file so that in three
  weeks nobody has to tell a default from a leftover. `scratch`/distroless is
  wrong here: the container's whole job is running `cargo`, `rustc`, `git`, `rg`
  and `ls`, and a minimal image has none of them. **Two files declare it, and one
  image comes out of either**: `Containerfile` compiles the checkout inside the
  image (minutes, and only where the base is luu's checkout), and
  `Containerfile.release` takes this version's Linux binary from its GitHub
  release, checked against its `SHA256SUMS` (seconds, and from anywhere — the
  binary carries the file and builds it from `<state dir>/worker-image/`). A test
  holds their final stages to each other, and Settings builds from the release
  unless asked for *from source*. Not the host's own binary: a Mach-O on macOS,
  and on Linux linked against a glibc that may be newer than the image's. A
  release whose worker protocol differs is refused at the handshake. See
  [`RECORD/2026-10-27.runtimes-without-the-wait.completed.md`](RECORD/2026-10-27.runtimes-without-the-wait.completed.md).
- **An image knows which luu it carries, and is held to it.** `PROTOCOL` says
  whether the two sides can parse each other; `agent_core::worker::BUILD` says
  whether they are the same code — a hash `crates/agent-core/build.rs` takes over
  agent-core's sources and the workspace's `Cargo.toml` and `Cargo.lock`, content
  and not a commit, so two uncommitted states differ and a build from source
  (which has no `.git`) computes it over the same files its `COPY` brought in.
  The hello carries it (`build`, optional: no protocol bump), and
  `Hello::differs` is the one rule — same version, same build — that `luu tools`
  (a `stale` line), Settings (`built`, or `out of date` with the reason, asked by
  starting the image's worker with nothing to do) and the session start all ask.
  luu labels what it builds `luu.from=release|source`; at a session start an
  image labelled `release` whose version is not this one is **rebuilt from this
  version's release** and the worker started again (seconds), the protocol
  refusal included, and everything else is said and kept: a source image is
  minutes per agent-core edit, and a release of this same version would bring
  the same release back. See
  [`RECORD/2026-10-27.an-image-that-knows-its-luu.completed.md`](RECORD/2026-10-27.an-image-that-knows-its-luu.completed.md).
- **Nothing a session installs outlives its container.** `--rm` and a worker as
  PID 1 mean a posture move, a replaced worker and the end of a session each
  start again from the image; the worker is the person's uid, so `apt-get` has
  no root to install with anyway, and only the bind-mounted base persists. A
  per-session snapshot is not a feature: it would make the image generated. A
  project that needs more tools declares them, `FROM luu-worker:dev`, under a
  policy file of its own.
- **A runtime that is down is started when a session needs it.** When the worker
  will not start and the runtime does not answer its probe, the lines Settings'
  *start it* runs are run (`podman machine start`, `colima start`,
  `open -a Docker`, `container system start`), the probe is asked until it
  answers (two minutes at most), and the worker once more. Asked only after a
  failure, so a healthy session pays nothing; never stopped afterwards, because a
  machine or a VM is shared with whatever else the person runs in it.
- **`commands = [...]` is the image's manifest.** The worker is the only process
  standing on the image's `PATH`, so its handshake answers which allowed commands
  the image actually has, and `luu tools` prints the gap under `absent` —
  "granted by the policy, absent from the image", a third failure mode distinct
  from *denied by the policy* and *the kernel will not hold it*. The handshake
  also carries the protocol number and the worker's own `luu` version, because an
  image is the easiest thing in this design to leave stale.
- **The container isolates tool execution only**; the context manager and the
  model client stay on the host. The GPU is the obvious reason and not the strong
  one: the topology does not justify `network = false`, it is what makes it
  *affordable*. A model call born inside the container could not be made with the
  container's network off, and the build-script protection would be lost at the
  moment isolation was raised. Under local-first this weighs more, not less.
- **The network is decided once, at creation, and never changed.** `--network
  none` when the session's policy denies it, attached when it allows it. Nothing
  toggles a running container's network: the filter is built at every spawn, so a
  *task's* grant is scoped to exactly the task that declared it, with no startup
  cost and no window that outlives it. Connecting and disconnecting by hand would
  move what the kernel already decides per call.
- **Egress through a host-side proxy (`EgressProxy`)** filters outbound destinations when
  `network: true`. A plan carries `egress: ["crates.io", "*.github.com"]` (or script directive
  `## egress: ...`), and an in-process HTTP CONNECT proxy inspects target hostnames, tunneling
  matching traffic via `copy_bidirectional` and returning 403 Forbidden for unapproved destinations.
  Standard proxy environment variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and lowercase)
  are injected into `run_command` subprocesses. See
  [`RECORD/2026-09-04.egress-through-the-host.completed.md`](RECORD/2026-09-04.egress-through-the-host.completed.md).
- **The loop holds one clock over every tool call, because a clock inside the
  thing being timed cannot time it.** `run_command`'s own timeout covers its child and nothing else — not
  a wedged tool, not the worker's loop, not the runtime between them — so a
  worker that was *alive and stuck* used to hang the turn, the job and the
  session with nothing anywhere saying why. The host's deadline for a call is
  **the call's own clock plus `[worker] timeout-ms`** (default 30 000, the same
  number `run_command` defaults to), where every tool without a timeout of its
  own contributes zero: so the seam can never fire before the tool's own clock
  has had its chance, which is what makes it safe to have on by default. When it
  fires the loop drops the call and tells the executor to deal with what is left
  (`Executor::abandon`): the worker is **killed** rather than merely abandoned —
  a late answer on a reused pipe would pair the previous call's outcome with the
  next call's request, two well-formed lines and nothing to say they were swapped
  — and the next call starts a new one, which is sound only because a worker
  holds no state between calls. The same replacement now covers a worker that
  exited, which previously took the rest of the session's tools with it, and
  `luu tools` prints how many workers a session has had to replace. **The clock
  is the loop's and not the seam's** because `runtime = "host"` is the default
  and has no seam: the loop is the only thing above both places a tool can run.
  For that deadline to be real the in-process tools had to stop blocking inside
  their own future — `std::fs` inline in an `async` block never yields, so the
  timer beside it is never polled and the timeout never fires — so every
  filesystem syscall now runs on a blocking thread it can be dropped from. The
  thread itself is not cancellable, which is why `bin/luu.rs` bounds runtime
  shutdown: otherwise a wedged read the turn survived comes back as a process
  that will not exit. See
  [`RECORD/2026-09-05.a-clock-where-there-is-no-seam.completed.md`](RECORD/2026-09-05.a-clock-where-there-is-no-seam.completed.md). And `timeout_ms` is
  itself capped at ten minutes, because it is the *model's* number: everything
  else in a call is checked against the sandbox, and this one was checked against
  nothing. See
  [`RECORD/2026-09-05.a-clock-at-the-seam.completed.md`](RECORD/2026-09-05.a-clock-at-the-seam.completed.md).
- **It runs on Linux, in CI, on every push.** `scripts/container-check.sh` builds
  the image and walks it — the handshake, the policy's commands against the
  image's manifest, a read inside the tree, the same read on the host with both
  recordings compared field by field, a denial, and a `run_command` — and the
  `container` job runs it on `ubuntu-latest`. Landlock **ABI v7** + seccomp +
  rlimits hold the child inside stock Docker, with no `--privileged` and the
  default seccomp profile. Until 2026-09-08 every contained run in this
  repository was Docker Desktop on macOS, by hand, once. See
  [`RECORD/2026-09-08.the-container-on-a-runner.completed.md`](RECORD/2026-09-08.the-container-on-a-runner.completed.md).
- **A session is a runtime, an image and three lists it copied, and the
  container's lifetime is the session's.** The permissions are the instance's:
  `[shell.<name>]`, `[network.<name>]` and `[files.<name>]` in the state
  directory's `config.toml`, each in two zones, `allow` and `deny` — what
  neither names is asked (the loader refuses an `ask` zone). A session takes
  the ones a person chose, **whole**, into its own header
  (`record::Copied`, beside each list's name and SHA-256), and nothing names a
  combination: `[posture.*]` and `[environment.*]` are unknown tables since
  2026-11-10, and a `config.toml` that still has one does not load. **`serve`
  reads no policy file** — not `./luu.toml`, and `--sandbox` is refused there —
  so its first session, and one asked for with nothing, is this machine with
  three empty lists: it reads its folder, writes to scratch and asks the rest.
  The `--allow-*` flags still add to every session of the `serve` they were
  typed on, and are in its header. See
  [`RECORD/2026-11-10.a-session-is-a-runtime-and-three-lists.completed.md`](RECORD/2026-11-10.a-session-is-a-runtime-and-three-lists.completed.md),
  and for how it got here
  [`RECORD/2026-10-22.policies-not-postures.WIP.md`](RECORD/2026-10-22.policies-not-postures.WIP.md)
  and
  [`RECORD/2026-10-30.a-session-carries-its-policies.completed.md`](RECORD/2026-10-30.a-session-carries-its-policies.completed.md).

  `POST /api/sessions {provider, model, runtime, image, lists}` is
  `Policies::compose`, from the file as it is now, **before** anything is
  reset, so a runtime that is not installed refuses the new session rather
  than ending the one that is running; the worker the previous one started is
  then ended rather than dropped, because `kill_on_drop` gets to a container
  "eventually". It is named by its lists (`tools · registries · empty`, or
  `empty`) and recorded with `record::Composed`, the runtime and image it was
  asked with. A body that names a `posture` is refused, saying what a session
  is made from. The browser never types an image, for the reason it never
  types a URL: what may be chosen is bounded by what somebody wrote on this
  machine.

  **A resume makes it again from its copy** (`Policies::recompose`), on the
  runtime and image it ran on unless the body names others — so a list edited,
  renamed or deleted since changes nothing about a session that started on
  it. What it may do does not move: a destination is where a session sends,
  its lists are what its jobs were approved against, and a resume that names
  other lists is compared on the three facts and the hashes, and refused. A
  session whose stream names lists and has no copy of them — one recorded
  under a policy file — is read and exported, and not resumed (409).

  **The live session moves by runtime alone**: `PUT /api/session/runtime
  {runtime, image}` makes it again from its copy on the new place, so its
  lists, grants and forbiddens go with it; it waits for a turn and the gate,
  and **not** for an approved job, since the policy does not move with the
  place; it swaps the agency, ends the old worker and writes a header line, so
  the fold's *last header wins* says from where on the session ran somewhere
  else. What can change is what holds the lists, and the picker says it before
  the move — a place's `gap` is this machine's kernel gap on the host
  (`sandbox::host_gap`). There is no move by name.
  **What a container gained goes with a move only when asked**: the sixth tool, `install`
  (`{packages}`, apt only), runs in a container as its root from the host
  (`<runtime> exec --user 0`), outside the worker's Landlock, held to the shell list as the
  program `apt-get` — so a list that does not name it leaves it to a person. On this machine
  it fails and asks nobody. The worker remembers what it installed for as long as its
  container lives, `/api/terminal` says it, and the Runtime dialog's *Move and reinstall*
  (`reinstall: true`) asks the next container for it before the move is answered — at once,
  then one package at a time, the session staying where it moved and naming what is missing.
  It costs every prompt ~280 bytes of tool block.
  **Settings → Policies edits the lists**: each by name, its entries by zone (a files list in
  `allow` only, since a files `deny` is refused until it can be held), new, renamed and
  deleted — nothing else in the file names a list, and a session has its copy — sent whole
  to `PUT /api/policies` and checked by the loader that reads the file back. The next session
  sees what was written; the live one keeps its copy.
  **The new session's dialog** offers where it runs — this machine, or an image this machine
  names, on any container runtime it has (`/api/postures`' `runtimes`; the route kept its
  name) — and one list of each axis, an unchosen one the empty list, what the last session
  used offered first. **An image is a table of its own**, `[image.<name>]` — its `ref` and
  the in-image paths the host must not resolve — written from Settings → Runtimes
  (`PUT /api/images`, a browser on this machine only); and beside them the one `serve` was
  started on (`--worker-image`), which the flag moves every offered place onto, and which
  the chart's `--worker kubernetes` makes the only one
  ([`RECORD/2026-11-08.the-image-serve-was-started-on.completed.md`](RECORD/2026-11-08.the-image-serve-was-started-on.completed.md)).
  The runtime is drawn with what choosing it means
  beside it, as tall as the field's box: this machine as the person, its terminal the whole
  account; or the folder and the image's tools, no network a list does not allow (see
  [`RECORD/2026-10-27.a-runtime-says-what-it-means.completed.md`](RECORD/2026-10-27.a-runtime-says-what-it-means.completed.md));
  and where it sends, in the chat dropup's two
  columns (`provider-models.html`, one component for both; in Settings → Models
  the head's mark and name are the button that edits the provider, a pencil
  right after the name).
  **`luu chat`, `tools`, `map` and `select` still take a policy file** —
  `--sandbox FILE`, or `./luu.toml` where it is — and `[worker]` out of it: a
  one-shot is not a session a person composes, and every measured run here was
  made under one. That is the part of this still planned to change
  ([`ROADMAP/`](ROADMAP/), row 50).
  **And one container runtime may be the default**: `[runtimes] default`,
  written from its card (`PUT /api/runtimes/default`; `host`, written as no
  table, is this machine again), is where sessions start — the first one of
  `luu serve`, made through the same route as the dialog's from that runtime,
  the first image `config.toml` declares and the empty lists, and
  the new session's *Runtime* before anything else is chosen. **Absent is this
  machine**, and no card says *default*: a session in a container nobody chose
  was a label promising what the server did not do. Where the default cannot
  run, the first session stays on this machine and `serve`'s output says why
  ([`RECORD/2026-10-27.a-session-starts-on-the-default-runtime.completed.md`](RECORD/2026-10-27.a-session-starts-on-the-default-runtime.completed.md)). A card's actions
  are icons, as an engine's: install, start, stop, make default
  ([`RECORD/2026-10-27.runtimes-are-acted-on-and-one-is-the-default.completed.md`](RECORD/2026-10-27.runtimes-are-acted-on-and-one-is-the-default.completed.md)).
  The check says both things at once: green while the runtime answers, and
  doubled on the default. A runtime stops where it starts from the page —
  the app, the machine, `colima stop`, `container system stop` — and never the
  one the live session runs on
  ([`RECORD/2026-10-27.a-runtime-stops-from-its-card.completed.md`](RECORD/2026-10-27.a-runtime-stops-from-its-card.completed.md)).
  `/api/runtimes` answers **without a probe** — installed or not is `which` — and the
  page asks each installed runtime through `/api/runtimes/{runtime}`, filling its
  card when it answers, so a runtime that takes its five seconds to say nothing
  holds up only itself
  ([`RECORD/2026-10-27.runtimes-without-the-wait.completed.md`](RECORD/2026-10-27.runtimes-without-the-wait.completed.md)). See
  [`RECORD/2026-10-01.the-terminal-follows-the-session.completed.md`](RECORD/2026-10-01.the-terminal-follows-the-session.completed.md). `luu chat` is unaffected:
  there the process is the run, and its policy file is a flag. See
  [`RECORD/2026-09-08.a-session-picks-its-executor.completed.md`](RECORD/2026-09-08.a-session-picks-its-executor.completed.md).
  Starting the worker with the session was chosen before anyone had a number.
  The number is ~100 ms over a host session, on machine 1 with the image already
  built — warm, and small enough that nobody would reverse the choice on cost.
  See [`RECORD/2026-09-15.what-a-container-start-costs.completed.md`](RECORD/2026-09-15.what-a-container-start-costs.completed.md).

  **What that rule compares, since 2026-09-17.** The fold keeps the posture its
  stream's last header names, and a resume refuses — 409, naming both sides —
  when the server is not in the same place: the **three facts**, never the name,
  because what is behind a name can be edited tomorrow. Since 2026-10-30 the
  session is made again from the lists it copied, on the runtime and image it
  ran on, which the page reads off the session and says back; a body that
  names other lists is admitted only when they resolve to those same facts and
  hashes. A stored
  posture of `None` is **unknown** — a recording from before format 10 — and is
  let through rather than guessed at; the retarget header, which is now written
  when the posture moves and not only when the destination does, is then the one
  thing that says where the rest of those turns ran. Before this the endpoint
  refused a *named* posture and inherited a different one silently. See
  [`RECORD/2026-09-17.what-an-approval-was-granted-under.completed.md`](RECORD/2026-09-17.what-an-approval-was-granted-under.completed.md).
- Still ahead: `--cap-drop=ALL` and a pids cgroup in place of `RLIMIT_NPROC`.
  **Concurrent sessions are built** (since 2026-10-30): each live session has its
  own agency, worker and container, so several containers run at once — see
  *Resuming and sessions side by side* below.

## Editor integration — not in the MVP

Retired on 2026-10-30. The VS Code extension in `editors/vscode` spawned `luu stdio` and spoke
the protocol over its stdin and stdout; it had stopped at protocol 7 while luu reached 12, so it
was refused at the handshake, and it was `luu stdio`'s only consumer. Both are gone. An editor
surface that comes back talks to `luu serve` over `/ws`, which needs no `Origin` and takes the
token as a bearer header — or embeds the page in a webview. Its open questions are the server's:
which live session it speaks for (`/ws?session=<id>`, since 2026-10-30), and which folder
`serve` works in. See
[`RECORD/2026-10-30.no-editor-in-the-mvp.completed.md`](RECORD/2026-10-30.no-editor-in-the-mvp.completed.md), and for how it was, [`RECORD/2026-09-04.protocol-over-stdio.completed.md`](RECORD/2026-09-04.protocol-over-stdio.completed.md)
and [`RECORD/2026-09-04.vscode-extension.completed.md`](RECORD/2026-09-04.vscode-extension.completed.md).

## `luu code`: the conversation in a terminal

A second client of `luu serve`, in `crates/luu/src/code/`: a prompt, the lines a turn makes, and the
three questions it asks (a held call, a plan, the step limit). It prints to the terminal's own
scrollback and redraws only the last rows. The agent, the gate and the sessions are the server's, so
a session begun here is in the page's history.

`/new`, `/resume` and `/model` go through the API the page uses, always `beside` the current session;
the last two bring a list that typing narrows. A session picked up is printed from its view, its last
ten turns, and what it was waiting on is asked again.

It uses the `luu serve` on `127.0.0.1:7878` (or `--url`) when that one's root holds the current
folder, starting its session `beside` the current one so an open page does not move; otherwise it
starts its own, a child on a free loopback port that ends when its stdin does. A second server beside
a running one would load a local model twice. A bearer token (`--auth-token-file`) goes only to a
server named with `--url`; one with users is not supported.

A reply's Markdown is drawn line by line as it comes (`markdown.rs`), code coloured by the page's own
highlighter. A held write is shown as a diff against the file (`diff.rs`) and only then asked about.
`@path` or `@path:10-40` in a prompt attaches the file: it goes as `Prompt.files`, the server reads it
under the turn's sandbox and says it back in `grounded` as `attached`; one that cannot be read refuses
the prompt (`attached`). The files offered come from `GET /api/workspace/files`, git's ignored ones
aside, and the prompts of earlier runs from `GET /api/prompts?folder=`, which reads them out of the
stored sessions. The page's prompt has the same `@` (`web/lib/mentions.js`), its clip attaches the
open file, and a prompt the server refuses goes back to where it was typed.

It matches on every `ServerMessage` with no wildcard: a message nobody drew does not compile. A key
answers a question only 400 ms after it appeared and after the last key, and what a model or a file
wrote is printed with its control characters shown and not obeyed. See
[`RECORD/2026-12-22.luu-code.WIP.md`](RECORD/2026-12-22.luu-code.WIP.md).

## Debug web client (agent protocol)

A local web UI (chat, session browser, context inspector) is the fastest way to see what the
context manager is actually doing — the CLI can't show a token budget or a prompt diff.

**Three columns, and each has a head, a body and a foot.** Inspector, content, chat — above
1260px; below it, the inspector and *one* of the other two, with a toggle in that column's own
head. Which of the two is a person's choice rather than the viewport's, and a click that opens
something in the content column switches to it, because the click already said which column
they want. `Appearance → Layout` pins the two-column mode at any width, and the **chat's head
narrows to two columns for now** without touching that setting — the last button there, and in
the content's head too while it is on; the swap and that switch are one control in both heads.
**A phone is three slides** (below 760px wide, or a touch screen whose short side is under 760px,
so a phone held sideways stays a phone): the chat, the inspector and the content, a screen wide
each, swiped between with CSS scroll snap and the chat first; asking for a column (a file opened,
the logo) moves to it. The orientation itself is not locked, because a page cannot lock it. See
[`RECORD/2026-11-08.a-phone-held-sideways.completed.md`](RECORD/2026-11-08.a-phone-held-sideways.completed.md),
[`RECORD/2026-10-02.the-chat-follows-its-end.completed.md`](RECORD/2026-10-02.the-chat-follows-its-end.completed.md)
and [`RECORD/2026-10-02.a-phone-is-three-slides.completed.md`](RECORD/2026-10-02.a-phone-is-three-slides.completed.md). The heads and feet are all
40px, one token (`--chrome-h`), with one exception: the chat's foot is two rows, because what
you are sending and what you are sending it *under* — manual or automatic confirmation, which
provider and model — are two different questions, and the second was not on the page at all at
the moment somebody typed a prompt.

**The inspector's and the chat's widths are dragged**, from the edge each shares with the content
column (`resize.js`), and the content column takes what is left. 20rem and 30rem are the defaults;
what was dragged is kept in `localStorage` with the rest of the screen's facts, and the stylesheet
clamps it against the window (180px–35vw, 280px–50vw), so a width kept on a wide screen gives way
on a narrow one without being forgotten. A drag writes a CSS property and nothing reactive until
the pointer is let go. Double click is back to the default, and the arrow keys move a focused edge.
In two columns only the inspector's edge is there. See
[`RECORD/2026-10-01.columns-that-are-dragged.completed.md`](RECORD/2026-10-01.columns-that-are-dragged.completed.md).
**The terminal's top edge is dragged the same way**, up for taller: `--terminal-h` on `.app`
beside the widths, kept as `luu.height.terminal`, clamped so the file above keeps 200px and the
window keeps the rest, double click to forget it, the arrow keys to nudge it. Every edge, under
the pointer and while it is held, is a 4px line in the theme's accent. See
[`RECORD/2026-10-27.the-terminal-has-a-height.completed.md`](RECORD/2026-10-27.the-terminal-has-a-height.completed.md).

There is **no page-wide header**. There was, and every control on it belonged to a column: the
two destination tags and the status word are the chat's session, the fixtures picker is its
replay, the hamburger opened preferences about the browser. A strip of other columns' controls
cost every column 3rem of height to say so, and it was the one thing on the page with a fixed
height, so the grid was `calc(100vh - 3rem)` — a magic number that was wrong the moment it
wrapped. What each 40px carries now: the inspector's head is the `luu` logo (which is a control
— it means *back to the conversation*) and the panel tabs, its foot the chosen folder, the
status word and **settings**; the content column's head is one tab per open thing — each with
its file's icon (the tree's, with the language as its title on the tab on screen). A file git
counts as changed has a **strip under the head** — each side's lines added and taken out, `working
tree +1 −1` — in the flow, so the file starts under it; the strip is the button that opens the diff
modal, which leaves the file on screen. See
[`RECORD/2026-10-02.the-tree-folds-single-folders-and-a-strip-says-what-changed.completed.md`](RECORD/2026-10-02.the-tree-folds-single-folders-and-a-strip-says-what-changed.completed.md).
The column has **one foot**, at its bottom: what a status bar says about the
open thing (`cut at 512 KB`, a diff's two sides) and at the far right **the terminal**'s
toggle, lit while it is up. The terminal is a panel, dark whatever the page is, *above* that
foot, and while it is up the foot carries its controls too (*Runtime*: a button naming where the
session runs, with its runtime's mark, that opens **a dialog that moves the session** — every
place by where it runs, `host`, `docker · luu-worker:dev`, with its mark, a runtime this
machine lacks offered off, an image on every container runtime since they share the image and
the argv, this machine once — the same list the session starter offers; a move waits on a box that says what stays behind, what the model
installed where the session runs now, and a container it leaves goes with everything in it. The
dialog is mounted at the page's root, so it takes the page's tone and not the foot's: [`RECORD/2026-10-27.the-runtime-is-moved-in-a-dialog.completed.md`](RECORD/2026-10-27.the-runtime-is-moved-in-a-dialog.completed.md).
A session is named by where it runs — `host`, `podman · luu-worker:dev` — in the foot and in
the dialog; and a new session whose
commands run elsewhere — a container of its own, or this machine instead of one — ends the open
shell and opens it again there (`followSession`): [`RECORD/2026-10-27.the-new-session-s-runtime-in-the-foot.completed.md`](RECORD/2026-10-27.the-new-session-s-runtime-in-the-foot.completed.md).
A new session is offered where the last one started or was moved to: [`RECORD/2026-10-02.where-a-session-runs-is-remembered.completed.md`](RECORD/2026-10-02.where-a-session-runs-is-remembered.completed.md)),
holding a shell where the session runs, which hiding does not end and `exit`
does — there is no button for it
([`RECORD/2026-10-01.the-foot-names-its-file.completed.md`](RECORD/2026-10-01.the-foot-names-its-file.completed.md)) — and, the way VS Code does it, a single click opens a **preview** tab, in
italics, that the next single click replaces in place, while a double click (on the row, or on
the tab) keeps it; the chat's head is the session's name, editable in place, beside
new-session and history. Settings sits in the inspector rather than in the chat's head because
the chat's head is the one head that disappears: below 1260px the second column is a choice, and
with the content showing there was no settings button on the page at all.

The inspector switches between the workspace's file tree, its git changes, and the
context-manager panel that used to be the whole right column. A folder whose only content is a
folder is **one row, `parent/nested`** — the listing carries the chain as `only` — whose name opens
the nested folder and whose caret opens the parent. The content column holds **one tab
per open thing** — a file, a diff, or a block of debug text such as a prompt at the width it was
written for — so looking at a diff no longer loses the file on screen. A tab holds its identity
and not its bytes: activating one re-fetches, because the server answers the largest file in
this repository in 20 ms and what a file costs is building the rows — which a cache would not
save. Those rows are **built in plain JS by `rows.js`, not by a template**: a `:each` inside a
`:each` charges a scope and two effects per coloured span, over spans that arrive whole,
already coloured, and never change. Dropping the renderer from that one subtree halves the time
to the whole file and takes the tab's JS heap from hundreds of megabytes to about twelve. See
[`RECORD/2026-09-16.the-viewer-in-plain-js.completed.md`](RECORD/2026-09-16.the-viewer-in-plain-js.completed.md). The file tree and the git panel are a window onto the workspace, **with one exception: a
person renames a file or a folder from the tree**. Every other write — a model's, a tool's —
still goes through the job gate. A tree row is an `<li>` holding three controls rather than one
big `<button>` — the button that opens the thing, git's letter, and an **edit pencil that
appears only under the pointer** (and under keyboard focus, because an action that exists only
on hover is one a keyboard cannot find). Its slot is reserved rather than conjured, so revealing
it does not reflow the name being pointed at. See
[`RECORD/2026-09-16.the-tree-makes-room-for-an-icon.completed.md`](RECORD/2026-09-16.the-tree-makes-room-for-an-icon.completed.md).
**The pencil renames** (so does F2 on a row): the name becomes a field, Enter or leaving it
renames, ESC puts it back, and a refusal is said under the row with the field still open. It is
`POST /api/workspace/rename` with a new *name*, never a path, so a rename cannot become a move;
a name already taken is a 409, not an overwrite; both ends are held to the session's *folder*
and not to its files list — **what a list grants is what a tool may do, and a rename or a new
folder in the page is the person's**, as its terminal on this machine is, since 2026-11-11
([`RECORD/2026-11-10.a-session-is-a-runtime-and-three-lists.completed.md`](RECORD/2026-11-10.a-session-is-a-runtime-and-three-lists.completed.md));
and only a page on this machine may ask,
by the bound address and by `Host`, as for Settings' writes. An open tab and the expanded
folders follow what was renamed. See
[`RECORD/2026-10-21.the-tree-renames.completed.md`](RECORD/2026-10-21.the-tree-renames.completed.md).

The columns' contents and every dialog are separate jq79 components
(`inspector-{files,git,debug}.html`, `views/editor/editor.html`, `settings-{modal,general,models}.html`,
`session-starter.html`, `project.html`); `app.html` keeps the shell — the grid, the three
columns' chrome, and the chat. Two things inside `views/editor/editor.html` are attached to plain
elements by id rather than drawn by the renderer, for the same reason and now with a number
behind it: the optional Monaco editor, and the own viewer's rows.

**Every component's styles are `<style scoped>`, and what more than one needs is in `app.css`.**
jq79 rewrites a scoped selector to also match `[data-jq79="…"]`, which only the elements that
file's own template built carry, so `.name` in the chat and `.name` in the git panel are two
different rules and both are right. `app.css` holds what that isolation would duplicate: the
palette and the tokens, the controls (`input`, `button`, `button.link`, `pre`), `.ic` and the
`.hl-*` captures, the modal chrome, and the three words that carry a volume — `.dim`, `.warn`,
`.error`. Each rule there carries a comment saying why it is not in a component, because *global*
is the exception on this page and has to argue for itself. Two consequences are load-bearing and
easy to rediscover the hard way: a scoped rule is one specificity level above the plain class it
was written as, so a shared rule that has to win anyway is written to outrank it
(`button[disabled][disabled]`, not `button:disabled`); and a class that *cannot* be scoped — the
viewer's `.code-rows`, built by `rows.js` rather than by the compiler — is named as though the
whole page could reach for it, because it can. See
[`RECORD/2026-09-16.styles-that-stay-in-their-component.completed.md`](RECORD/2026-09-16.styles-that-stay-in-their-component.completed.md).

Preferences live in `prefs.js` and in `localStorage`: theme
(auto/light/dark, chosen in Settings → Appearance → Interface, where auto is
`prefers-color-scheme` resolved live in JS rather than a second copy of the light palette), which
editor draws a file, the layout, and who answers the gate. None of it is in `config.toml`, which
says where a run *sends* — a fact about the run, not about the screen somebody reads from.
**Light is the default** for a browser with nothing remembered: the page went light on
2026-10-02 and was light only until 2026-10-23, so every screenshot and record since was taken
against it. Dark re-points the page's own grounds and the chat's inks too (`luu.css`, on the
root only, so a dark island on a light page keeps the light page around it).

**The chat has a name, not a tab strip.** One session is on screen, so a strip was spending a row
to answer a question the head answers in words; the strip lives on as the **History** tab of
the **Sessions** dialog, a dark-headed `TabModal` whose other tab is **New session** — the `+` opens
it on New session and the clock on History, one dialog of one height
([`RECORD/2026-10-21.the-design-system-applied.completed.md`](RECORD/2026-10-21.the-design-system-applied.completed.md)).
History is a search over the names and ids, and the list in the order sessions were last
**written** to, so opening one does not move it and a turn in it does (`written_at`, a store
column since schema 4, which the live row carries from its own last turn), with the sessions
nothing was sent in left out. **A third tab, Archived**, holds what was put away without being
deleted: a History row archives or deletes, an Archived row restores or deletes, and a delete is
confirmed in a sheet over the dialog that offers archiving instead. Archiving is `archived_at`, a
store column since schema 5 that no save touches, set by `PATCH /api/sessions/{id}` with
`archived`; the session on screen is neither archived nor deleted. **A session names itself**: when its first turn ends and nobody
named it, the server asks the same model for a two-to-six-word title from the first prompt, with
the turn's own window, and drops the stream at the first line of answer or at sixty seconds —
never over a name somebody gave, never on the mock, and not at all under `[sessions] auto-name =
false`. See [`RECORD/2026-10-21.sessions-that-name-themselves.completed.md`](RECORD/2026-10-21.sessions-that-name-themselves.completed.md). The
name is editable in place — `PATCH /api/sessions/{id}`, the only thing the page may change about
a stored session other than deleting it. It refuses an empty title, and it patches the two places
a title lives (the listing's column and the fold's blob) rather than going through `save`, which
replaces a whole row and would drop the `provider` the session picker starts from. Deleting is
still the × that arms on the first click and deletes on the second, and it is not drawn on the
live session or the active one, which the server refuses to delete either way.

**Which folder, chosen under the one `serve` was started in.** On a first visit the page asks,
over the whole window and with no way out but choosing — there is nothing behind it yet — and
remembers the answer in `localStorage`, keyed by the base. What is chosen is a *subdirectory* of
where `luu serve` started: nothing widens, because `/api/workspace/*` already resolves every path
through `Sandbox::check_path` against that base and the root is a prefix the page narrows what it
*lists* by. A picker that could climb above the base would be a browser control that moves the
sandbox. Paths stay base-relative everywhere they are sent, and the root is applied to what is
shown — a second spelling for the same file is a second chance to get the prefix wrong.
**The base is the working directory**: where `luu` was started, or what `--workdir`
(`LUU_WORKDIR`) names, the process moving there before anything reads it. In production that is
the project, `luu` being a binary on the `PATH`; in this repository it is luu's own source, so
`make up` reads the checkout's `.env` for `LUU_WORKDIR` (`.env.example`). luu itself never reads a
`.env`: a project's own would decide what luu may reach. See
[`RECORD/2026-10-22.policies-not-postures.WIP.md`](RECORD/2026-10-22.policies-not-postures.WIP.md).

**What is not there is said where it is missing.** No providers at all: the chat column's body is
a placeholder with the one button that fixes it, opening Settings on Models — rather than a modal
that opens itself over the folder question. A model the provider answered a list without: the
composer is disabled and the foot says which, because that is certain and costs a whole turn at
the far end to discover. A provider that did not answer at all: the foot says so and the composer
stays enabled, because a provider that is starting up is an ordinary state and locking the
composer over one would be wrong more often than right.

**Every modal is a `<dialog>` opened with `showModal()`**, and every one is the same component,
`components/modal.html` — so ESC, the focus trap, everything behind it inert and the `::backdrop`
are the platform's, and the box, its head, its close button and the way in and out are written
once. What the platform does not own is *whether* a modal is on screen, which is the page's state:
the owner mounts `<Modal>` behind its own flag, and every way out — the close button, the
backdrop, ESC, `:open` going false from a script that saved — plays the same exit and then emits
`close`, which the owner answers by clearing the flag. `locked` refuses all of them and hides the
close button: the folder picker on a first visit, which has nothing behind it to go back to.
**A modal opened inside another is its child** — the provider and engine forms over Settings: no
parent-level head, a sheet that comes down out of the parent's head with its own `.child-head`
(title, accent bullet and close button), and an overlay (`.veil`, fitted to the parent's body
with `backdrop-filter: blur(4px)`) over the parent's body only, so the parent's head stays
lit and says whose form it is — and **live**: the child is opened with `show()`, not `showModal()`,
so the parent stays the modal and its close button closes both; the rest of the parent is made
`inert`, the overlay is an element of its own, and ESC is caught first and spent on the child.
Opening plays a slide-down sheet animation (`sheet-in`) from under the parent head, and exit plays
`sheet-out` sliding back up. **No modal has an id.** The component finds its own `<dialog>` with `$self`, so the store's close
functions only clear state and nothing outside a modal names it. **ESC walks a ladder** — a modal
cancels itself and the page does nothing else on that keypress, then the history popover, a rename
in progress, an armed delete, and finally, with nothing left to cancel, **the chat**: a chat on
screen takes the focus, and only from the composer, with two columns on screen, does ESC swap
content and chat. Every way to the chat — the logo, the column's switch, ESC — ends with the
composer focused. ESC inside the terminal or Monaco is theirs and never reaches the ladder. A
running turn is deliberately not on it: it is the one cancellable thing whose undo costs work. See
[`RECORD/2026-09-16.the-modals-are-dialogs.completed.md`](RECORD/2026-09-16.the-modals-are-dialogs.completed.md),
[`RECORD/2026-10-01.one-modal.completed.md`](RECORD/2026-10-01.one-modal.completed.md),
[`RECORD/2026-10-02.a-modal-inside-a-modal.completed.md`](RECORD/2026-10-02.a-modal-inside-a-modal.completed.md),
[`RECORD/2026-10-08.settings-design-system-and-folio.completed.md`](RECORD/2026-10-08.settings-design-system-and-folio.completed.md),
and [`RECORD/2026-10-09.modal-folio-alias-and-scrollable.completed.md`](RECORD/2026-10-09.modal-folio-alias-and-scrollable.completed.md).
Every modal uses the 3D folio perspective swing (`folio-down` pivoting at `50% 22%`), while nested child
modals use the slide-down sheet (`sheet-in`). Paths under the state directory are rendered as `luu:/…`
via `<PathText>` with the full host directory in hover title, and settings forms share a uniform
`--dt-width: 9rem` label column.

**Settings is sections down the side**, not one scroll, because the sections are not steps.
**On a phone it is a sheet, as every dialog is** (by `lib/phone.js`'s rule, held sideways
included; the page's `Modal` and the theme's `Modal` and `TabModal` each decide it themselves):
the whole width, held by the bottom edge and as tall as what it holds (Settings, a folio, as tall
as the window allows), closed by pulling its head down (past a quarter of its height, or a flick;
less springs back, and a locked or undismissible one always does). A child sheet still comes out
of its parent's head. Settings' sections are a row at its foot that scrolls sideways
(`<Rail horizontal>`). There, every `dl.settings` puts its label over its value, and *Models* puts
the providers above their models (a container query on its box, so the same component keeps its
two columns wherever it is wide). See
[`RECORD/2026-11-08.settings-as-a-sheet-on-a-phone.completed.md`](RECORD/2026-11-08.settings-as-a-sheet-on-a-phone.completed.md)
and [`RECORD/2026-11-08.every-dialog-a-sheet-on-a-phone.completed.md`](RECORD/2026-11-08.every-dialog-a-sheet-on-a-phone.completed.md).
Settings uses the `folio` variant of `<Modal>`: pinned to maximum viewport height (`calc(100dvh - 4.5rem)`),
and laid out with the Design System's visual heroes, preview cards, workflow diagrams, and status pills. *General* (the folder `serve` was started in, and luu's own — the folder chosen under the first is the inspector foot's, which names it and changes it), *Models*
(the providers file the next run reads, laid out as the new session's dialog: the providers the
pickers offer — none whose engine is switched off in *Engines* — in one column and the models of
the one in focus in the other, under a head with that provider's edit; a click on a model makes
it and its provider the default — a provider has no *make default* of its own, since a default is
always some model — and so does one typed under them, for a server that lists none (a 404 on its
`/v1/models` is read as none, and the column says so). A model on this machine is its bare name
and a badge of where it comes from, the server's to say: `luu · ollama` for one luu's own copy of
ollama lists, `system · huggingface` for a file in the machine's cache, `luu` for luu's own models
folder, and the format where it is not GGUF — see
[`RECORD/2026-10-26.where-a-model-comes-from.completed.md`](RECORD/2026-10-26.where-a-model-comes-from.completed.md).
Right of the row, how the model's tools travel: an icon, its word beside it while the row is under
the pointer, and — in Settings, on loopback — a toggle that writes the model's own `tool-calls`
where it differs from the provider's and takes it away where it does not. The head over the
models says where the provider is, never a model: a provider has no default of its own. *+ provider* is in the pane's pinned foot, as
*+ engine* is in Engines', and the built-in mock is a row of its own under the columns, chosen
when the file names no default, because a server that fell back to it used to show a table with
nothing chosen; the providers are **read-only**, and each is added, edited, renamed or — in its
form's *Danger zone* — removed in its own form in a modal, which writes that one profile and
nothing else, at once; the default alone is set from the list; see
[`RECORD/2026-10-02.providers-in-a-form.completed.md`](RECORD/2026-10-02.providers-in-a-form.completed.md),
[`RECORD/2026-10-26.models-laid-out-as-a-new-session.completed.md`](RECORD/2026-10-26.models-laid-out-as-a-new-session.completed.md)
and [`RECORD/2026-10-26.models-a-click-is-the-default.completed.md`](RECORD/2026-10-26.models-a-click-is-the-default.completed.md)), *Engines* (the model servers luu starts — see [A model server luu
starts](#a-model-server-luu-starts)) and *Resend* (the three
rules that decide how much of the history a turn pays for again). *Resend* is beside *Models* and
not inside *General* on the same rule that keeps `config.toml` and `localStorage` apart: General
holds facts about the **screen** somebody is reading from, and one server answers two people on
two machines, while these three change the bytes the model receives. A preference that changes
the prompt is not a preference. It shows what the live session is rendering under, the machine's
`[resend]` table below it, and says where the two disagree — a session started under a rule
nobody wrote down is the ordinary case. It also carries what each rule *bought*, including that
two of the three have no accuracy measurement at all, because this panel is where somebody
decides whether to turn one on — and rule C's row says which half of its number is measured,
since `cited_reads` is the whole of it and `cited` is that plus an unchecked claim. A save that the running session was only partly moved onto says
which rules it kept and why, in the server's own words rather than a rule re-derived in the
browser. The *Files* row is there
for a reason worth keeping: nothing on the page named `[ui] icon-theme` at all, and the first
person to meet an unconfigured tree read a working fallback as a broken panel. The `editor` setting offers Monaco where somebody installed
it — an **npm dependency of `web/`**, gitignored, excluded from the `rust_embed` folder
and served from disk by one route, so a release binary does not carry several megabytes of an
editor that is off by default. That does not reopen
[`RECORD/2026-09-16.what-the-debug-ui-does-not-need.completed.md`](RECORD/2026-09-16.what-the-debug-ui-does-not-need.completed.md),
which measured Monaco and kept this page's viewer as the default; it adds the things this viewer
cannot do — folding, jumping to a symbol — as an opt-in that costs nothing when it is off. A
checkout that ran `cargo build` and nothing else says so and stays on the viewer, the same shape
`[ui] icon-theme` has.

**The chrome is drawn, not typed.** `app.html` also carries one `<svg>` sprite — a caret, a
refresh, a menu, a close, a plus, the file/folder pair, and the chat head's and settings rail's
own seven (clock, cog, sliders, server, repeat, clip, speech bubble) — and every symbol on the page is a
`<use>` of it, stroked in `currentColor` so it takes the colour of the control it sits in and
needs no second set for the light theme. These were text glyphs (`↻`, `▾`/`▸`, `▪`/`▫`, `≡`),
and a text glyph's size, weight and baseline belong to whichever font on the machine carries
that codepoint, so none of them lined up with the 16px box a theme's file icons occupy. The
exception is prose: the `→` in `move it →` is a word, not a control, and stays a character.

The panels are fed by four plain `GET`s — `/api/workspace/{tree,file,git-status,git-diff}` —
plus a stream that says when to ask again. `git-status` answers `{ repository, files }`, and a
base outside any repository is `repository: false` with a 200 — an answer the Git panel says in a
sentence, not a failure: see
[`RECORD/2026-10-07.not-a-repository-is-an-answer.completed.md`](RECORD/2026-10-07.not-a-repository-is-an-answer.completed.md).
All of them are **not** behind the job gate on purpose: a person clicking a directory is not a model
proposing a tool call, and routing it through approval would mean either rubber-stamping a job
nobody asked for or building a second, unaudited read path. Every path still resolves through
`Sandbox::check_path`, so the panels reach exactly what the session's policy grants and nothing
above it. Ignored entries come from the difference between what `ignore`'s walker yields and
what `read_dir` does, which gets nested `.gitignore` files and negations right for free. The
diff is parsed into hunks server-side rather than shipped as text — the same call this document
makes for prompt diffs below, answered by parsing git's own output rather than adding a second
diff implementation.

**The panels follow the disk.** `GET /api/workspace/events` is a server-sent event stream of
what changed under the base, from the platform's own file events (`notify`: FSEvents, inotify,
ReadDirectoryChangesW). The events are debounced: a batch closes after 300 ms with none, or at
2 s old while they keep coming, so a save is one answer and a build is one every couple of seconds
rather than thousands. The page handles one batch at a time and folds whatever arrives meanwhile
into the next. Each batch is either the paths that changed, `git: true`
when only the index, `HEAD` or a ref moved, or `all` past a thousand paths. The page re-reads only
what is on screen: the open directories each path sits under (a directory's row carries the
loudest git letter beneath it), git at most once a second, and the active tab, quietly, without a
`loading` blank, so the scroll stays where it was. Another tab re-reads when it is activated, as
it always did. **Server-sent events, not the socket**: `/ws` is the protocol, and a file
tree is the page's alone. **Read with `fetch`, not `EventSource`**, so the bearer
token travels as a header and `?token=` stays the `/ws` exception. A path is named only when its
directory is one the panels may list, and a listing already names everything in it. One watcher per
stream, dropped with it. See
[`RECORD/2026-10-01.the-tree-follows-the-disk.completed.md`](RECORD/2026-10-01.the-tree-follows-the-disk.completed.md).

**The viewer opens in two blocks.** A file arrives whole and already coloured, and what costs
is the DOM: about 50 µs per row, measured, **with or without colour** — so a 3807-line file is
~20 ms of server and ~300 ms of browser. The page renders a screenful first and everything
after it one frame later, as **two `:each` groups over two arrays** rather than one array that
grows: jq79 rebuilds an `:each` when its array changes, so a growing array would rebuild the
rows somebody is already reading, losing their selection and costing the work again. Two
groups in one `<ol>`, so the CSS counter numbers the second block without being told where it
starts, and a spacer the height of the rows still to come, so the scrollbar is the length of
the file from the first frame and never jumps. Something readable arrives in a third of the
time; finishing costs 8–28% more, which is the right way round for a panel somebody is
looking at. This is also the answer to "colour it in the browser with WebAssembly,
progressively": the colouring is the cheap half, and moving it into the page would add work to
the thread that is already the bottleneck. The grammars' queries are compiled once at startup
rather than per request, which is what took a small Rust file from 15 ms to 0.6.

**Icons and highlighting follow the same two rules.** File icons come from a VSCode icon theme
this machine already has, named by `[ui] icon-theme` in `config.toml` — an extension directory
or a theme JSON — and nothing is vendored: the page draws its own file and folder until
somebody names one, the same way the sandbox waits to be told where `~/.cargo` is. The theme is
read into an id → path table and `/api/icons/{id}` serves only ids in it, so no client-supplied path ever
reaches the filesystem. **Settings → Appearance → Icons pack chooses it** — the tree's own shapes, then the themes
imported into `<state dir>/icon-themes/`, then VS Code, VSCodium, Cursor and Windsurf extensions —
**looked for behind the answer, never in it**: `GET /api/icon-theme` lists the editors' themes as
last found, kept in `<state dir>/icon-themes.detected.json` so a restart starts with them, and a
thread of its own looks again (at most once a minute) while the page asks until `looking` is false —
each drawn beside the list (`GET /api/icon-theme/previews`, one request for all of them), and *Add a
theme* imports a folder, a zip (opened in the page) or a theme JSON with its icons, picked or
dropped on the frame; one that draws nothing is refused. With none chosen the tree draws its own
shapes: a folder, open or shut, and a sheet per kind of file, coloured by token. A choice is written to
`config.toml` only if it loads, and is swapped in live. The manifest's `revision`, in every icon
URL, keeps the browser's cache honest. A versioned extension path that an update removed resolves
to the newest version beside it. See
[`RECORD/2026-09-28.an-icon-theme-from-settings.completed.md`](RECORD/2026-09-28.an-icon-theme-from-settings.completed.md).
**Brand marks are the one exception to *nothing is vendored***: a mark is its owner's and there is
one per brand, so there is no taste to tie the page to. Twenty-four come with the page
(`web/brands/`: Simple Icons' under CC0, named by lobehub's slugs, and llama.cpp's, mlx-serve's
and Ollama's own, which an engine's card and the installer's kinds wear too; Gemma's, which a
Gemma model wears in place of Google's; and Docker's,
Podman's and containerd's — nerdctl's — with Colima's llama (its favicon, as a mask) and Apple
`container`'s switches (traced from its app icon), which a runtime wears in Settings → Runtimes, its loading
placeholders included, and at the start of the new session's *Runtime*; a box for a runtime
with none, and this machine for `host`), drawn as a mask over
`currentColor` beside each provider (by backend and URL host) and model (by family, after the
catalog's prefix) in the two columns the pickers share; nothing known is no mark. `[ui]
brand-icons` names a pack instead — a folder of `<slug>.svg`, or one with `icons/` in it — offered
by Settings → Appearance → Brand marks from `<state dir>/brand-icons/` (imported like a theme) and
from `web/node_modules/@lobehub/icons-static-svg` (installed with npm, like Monaco), read into a
slug → file table that `/api/brands/icon/{slug}` serves as SVG and nothing else; a slug the pack
lacks is the page's own. See
[`RECORD/2026-10-26.brand-icons.completed.md`](RECORD/2026-10-26.brand-icons.completed.md) and
[`RECORD/2026-10-27.a-runtime-says-what-it-means.completed.md`](RECORD/2026-10-27.a-runtime-says-what-it-means.completed.md). Syntax highlighting is `tree-sitter-highlight` on the server, sixteen
grammar crates — `Makefile`, `Containerfile` and `Dockerfile` found by name, having no extension
to be found by — sent as **pre-sliced chunks rather than offsets** — a byte offset from Rust read as a
UTF-16 index in JavaScript agrees until the first non-ASCII character and then silently does
not. Injections are on, so a fenced block in Markdown is highlighted as its language and HTML's
`<script>` and `<style>` as JavaScript and CSS. TypeScript's query is its own followed by
JavaScript's, which it inherits. **Where two patterns capture the same node, the later one
wins** in this version of `tree_sitter_highlight` — measured on make's query, whose Neovim-era
names (`@conditional`, `@include`) this page does not colour, so the patterns that rename them go
*after* it. Markdown is highlighted in **two passes**: the block grammar,
then the inline grammar over each `inline` node, laid on top. The inline grammar highlights
nothing when `tree_sitter_highlight` runs it as an injection. The capture names map to this
page's own palette, so by default the viewer follows the light/dark toggle. The one exception is
opt-in: the `code` preference can choose **Monokai** (Sublime Text 3's), which brings its own
dark ground and covers Monaco too. The payload reads head-first — `path`,
`language`, `truncated`, `total_lines`, then `lines` — because `serde` writes fields in
declaration order and the facts about a file have no business sitting behind 681 KB of it.
`total_lines` is counted before the 512 KB cut, so a truncated file says *6255 of 20001 lines*
rather than only that it was cut. See
[`RECORD/2026-09-15.a-three-pane-inspector.completed.md`](RECORD/2026-09-15.a-three-pane-inspector.completed.md)
and
[`RECORD/2026-09-16.three-columns-that-each-have-a-footer.completed.md`](RECORD/2026-09-16.three-columns-that-each-have-a-footer.completed.md).

**v1 of the message enums is frozen.** `ClientMessage` is `prompt`, `cancel`,
`approve_task`, `reject_task`, `close_task`, `reopen_task`; `ServerMessage` is
the eleven the server emits, the task lifecycle included. It was frozen only once
every one of them had been watched being sent and answered rather than imagined
— the record format moved to 3 with it, and a change an older reader could not
make sense of bumps both from here.

### Transport: HTTP + WebSocket, not REST-only and not gRPC

**Decision: one JSON message schema, over a WebSocket, served over plain HTTP.** (Stdio was a
second transport until 2026-10-30, retired with the editor surface that used it.)

- **Not gRPC.** Browsers can't speak gRPC natively — it needs grpc-web plus a proxy (Envoy) or
  Connect. `tonic` also forces a protobuf IDL maintained in parallel with the `serde` types, with
  codegen in `build.rs`, and binary frames that are unreadable in devtools. gRPC pays off for
  cross-language, multi-service, high-throughput systems; this is one local process talking to one
  browser. The cost is all setup and the benefit is nil.
- **Not REST-only.** No streaming of tokens or tool events; polling makes a debug UI useless. Adding
  SSE on top gets you halfway to a WebSocket with more moving parts.
- **Reuse what stdio already needed.** The VSCode bridge, while it existed, required a JSON-lines protocol.
  Define the messages once as `serde` enums (`#[serde(tag = "type")]`), put the transport behind a
  trait, and the web client and the extension speak the same protocol — one schema to version, two
  clients debugged at once.

### Server shape

`luu serve --bind 127.0.0.1:7878` — loopback by default and unauthenticated; **any other address
requires a bearer token, and without one the bind is refused rather than warned about.** The check
runs before the listener exists, so an unauthenticated non-loopback server is not a state the
program can be in. The token comes from `--auth-token-file <PATH>`, whose mode is checked (a flag
is greppable in `ps`, an env var is inherited by every child `run_command` spawns). It gates `/ws`,
which carries task approval, and `/api/*`, which carries this session's prompts and source; it does
not gate the embedded page, which is the same bytes in every copy of a public binary and which a
browser cannot request with a header. `Authorization: Bearer <token>` everywhere, plus `?token=` on
`/ws` alone, because the browser's `WebSocket` constructor cannot set a header. See
[`RECORD/2026-09-01.what-the-audit-left.completed.md`](RECORD/2026-09-01.what-the-audit-left.completed.md).

**How a server is reached is written down, too**: `[server]` in `config.toml` —
`exposure` (`loopback`, `private` or `public`), `bind`, `token-file`, `origin` — under
`--exposure`, `--bind`, `--auth-token-file`, `--origin` and their `LUU_*`
variables, because a container is configured by its files and its environment.
Absent, the address decides as above. Present, `exposure` is a promise the address
and the token keep, and a run that breaks it (`loopback` on `0.0.0.0`, `private`
with no token) is refused. `luu token <PATH>` makes a token in a file created
`0600`. `origin` is what a browser types when a proxy stands in front, accepted as
an `Origin` beside the request's `Host`. `deploy/` is that server in a container
(`deploy/Containerfile`, whose tools run in the container itself, as user `luu`)
and behind Caddy (`deploy/compose.yaml`); the first start
writes `[server]` into the state volume: `luu config server --origin` where
`LUU_ORIGIN` names the server (the chart's ingress, compose's domain), else
`private` and the token. The image carries xterm.js under `LUU_UI_DIR`, so the
terminal panel draws there. See
[`RECORD/2026-10-07.a-public-luu.completed.md`](RECORD/2026-10-07.a-public-luu.completed.md).

**`public` is users.** Who may log in is data, not configuration: `auth.db` in
the state directory, created `0600` and refused when it is anything looser,
holds the users (a random 12-hex id, an email, a role — `user`, `admin` or
`owner` — and whether they are suspended), the one-time codes they log in with
and the logins those became, each secret stored as its `sha256`. There is no
sign-up: `luu user add` on the machine is how a person becomes a user, and
`luu user code` prints the six-digit code they log in with — ten minutes, one
use, five wrong tries burn it — until a server can send it by email. The last
owner cannot be demoted, suspended or removed, and `remove` refuses while the
user has sessions. `POST /api/auth/login` exchanges a code for an `HttpOnly;
SameSite=Strict` cookie (`Secure` behind an `https` origin) that lasts
`[auth] session-hours`, a week by default; every failure gets one answer, so
the endpoint says nothing about who is here. `public` needs `origin` and
refuses a token, and **`Origin` has to be that origin on every write and every
socket upgrade**, the login included. `GET /api/auth/me` (and `.json`, which
`luu export` writes as `{"users": false}`) is the one question the page asks
before it mounts: with users and no login it mounts a login view instead of
the app, and Settings → General shows the account and *Sign out*.

**A user has their own sessions and their own folder, and nobody else's.** The
login middleware puts the user in scope for the request, so *the current
session* is per user — a user with none gets one at their first request, made
in `<root>/<user id>` and sending where the server's own session sends — and a
socket follows its own user's current session and nobody else's. Sessions
carry their owner (`sessions.owner`, schema 6; rows from before it are the
owners'); another user's session, by path, by `?session=` or on a socket, is a
`404`, not a `403`, an owner included. `max-live` counts per user. The folder
picker browses only the user's folder, and **a user's agency is refused where
its lists grant a path that holds the root or reaches another user's
folder** — a check on the policy, not a policy, so no list an admin writes
can widen it. Writable paths outside the root are shared by every user, and
`serve` names them when it starts. (Until 2026-11-10 a deployment shipped a
policy file, `deploy/luu.toml`, for the first session; a session reads none
now, and with it went the `[sandbox.env]` that gave each session its own
cargo home — a list has no `env` yet.) A host shell is an owner's only.

**Settings are written by role**, read per request beside the loopback flag
(`may_write(state, Role)`):

| Level | Who | What |
| --- | --- | --- |
| shared inside luu | admin, owner | providers and their probe, the tool limit, policy lists, resend rules, authority notes |
| the machine | owner | engines, runtimes (install, start, images, the host shell rule), the icon theme, brand marks |

A user writes none of it, and a refusal says the role, not the address. For a
login the `Host` check against DNS rebinding is skipped: the cookie is
`SameSite=Strict` and `Origin` was checked. Peers stay off on
a server with users. **Any logged-in user may point a session at any provider
in `config.toml`**, wherever it sends, because an admin or an owner wrote it
there; a `private` server keeps prompts on the machine unless a person at it
chooses. Renaming in the workspace is any user's, in their own session's
sandbox.

**Settings → Users** is an admin's or an owner's (`/api/users`): add, change
the role, suspend, resume, remove, restore. An admin manages users and admins
and cannot touch or make an owner; nobody suspends or removes themselves from
the page; the last owner stays. **Removing ends a user's logins at once and
deletes their data a week later** — live and stored sessions, their folder,
their keys and passkeys, the row — **unless they log in first**, which keeps
everything; *Restore* and `luu user restore` cancel it too, and their SSH keys
let nothing in meanwhile. `serve` sweeps when it starts and hourly; to keep
someone out, suspend them as well. **General → Account** lists the user's own
logins (`/api/account/logins`), this browser's marked, and ends another or
every other, and their passkeys.

**Passkeys** (`webauthn-rs` 0.6, RustCrypto, no OpenSSL): the login page
offers *Log in with a passkey* first, with no email — a discoverable
credential, its user handle the user id padded and checked against the row
its credential id finds — and the code under it, which stays the way back in.
After a code the page offers to keep a passkey on this device; Account adds,
renames and removes them. The relying party is `origin`; ceremony state is in
memory for five minutes; a passkey is a row in `auth.db` (schema 4) with its
counter moved on at every login. See
[`RECORD/2026-11-05.an-owner-writes-settings.completed.md`](RECORD/2026-11-05.an-owner-writes-settings.completed.md),
[`RECORD/2026-11-05.roles-in-the-page.completed.md`](RECORD/2026-11-05.roles-in-the-page.completed.md),
[`RECORD/2026-11-05.removing-a-user-and-a-week-to-come-back.completed.md`](RECORD/2026-11-05.removing-a-user-and-a-week-to-come-back.completed.md)
and [`RECORD/2026-11-05.passkeys.completed.md`](RECORD/2026-11-05.passkeys.completed.md).
See [`RECORD/2026-11-03.a-user-a-code-and-a-folder.completed.md`](RECORD/2026-11-03.a-user-a-code-and-a-folder.completed.md).
The login asks for the email alone; *Log in* asks for a code by email where
the server has mail and then shows the boxes, saying the same whether or not
the address is a user. The code is typed into six boxes (`web/components/otp-input.html`), which submit
once the sixth digit arrives, shake red on a refusal and draw a green ring before the
page reloads.

**Local or online, and `luu config` for the online steps in all three ways in.**

1. **`luu config server [--origin] [--bind]`** writes `[server]`:
   `exposure = "public"`, the origin, the bind (`127.0.0.1:7878` on a machine,
   `0.0.0.0:7878` in a container) and no `token-file`. It carries the rest of
   `config.toml`, as a Settings write does. `serve` reads `[server]` when it
   starts, so it says to restart it.
2. **`luu config owner`** sets the mail and the first owner in one step,
   proved by one code. `[auth.smtp]` holds a URL, a from address and a user;
   the password goes in `smtp.password`, `0600`, which the table names. The
   code goes to the owner's email **under the settings as typed, unsaved**,
   and they are saved, and the owner made, only when the code comes back. So
   the code tests the mail, the mailbox and whose it is at once.
   - A failed send saves nothing and forgets the code.
   - `smtp://` without `tls=required` is refused except to this machine:
     with no `tls`, and with `tls=opportunistic`, which falls back to the
     clear when the server offers no STARTTLS.
   - Certificates under Mozilla's roots (`webpki-roots`) are trusted, not
     the system's store — **and those in `ca-file`, beside them**, since
     2026-11-11: a PEM `[auth.smtp]` names (`--smtp-ca-file`), for a relay on
     a private CA. For the mail server alone, read on every send; the name is
     still checked against the URL's host, and a file that does not load
     refuses the send rather than falling back. The setup page has no field
     for it. See
     [`RECORD/2026-11-11.a-ca-file-for-the-mail-server.completed.md`](RECORD/2026-11-11.a-ca-file-for-the-mail-server.completed.md).
   - A password inside the URL is refused.
   - **A password mounted for luu stays where it is**:
     `--smtp-password-ref file:/run/secrets/luu/smtp-password` saves
     `password-ref`, read on every send, so a rotated Kubernetes or Docker
     secret is the next email's. Its mode is not checked (a Secret is
     mounted `0644`), and a stale `smtp.password` is removed. The chart
     mounts one with `mail.passwordSecret`. **Never `env:`**: a session's
     commands inherit luu's environment. **Any password file under a root
     every command can read (`/etc`, `/usr`, `/opt`, …) is refused**: the
     commands run as luu's user, so no mode keeps them out.
3. **`luu config mail`** proves other settings the same way, to an owner.
4. **`luu config setup-url`** prints a one-time link (`?setup=<key>`): 32
   random bytes, stored as their sha256, valid for an hour, and spent by the
   owner it makes. On a terminal, or with `--qr`, it also draws the link as a
   QR code for a phone, in black-on-white half blocks whatever the terminal's
   colours. The link opens step 2 in the page. **`serve` issues one of
   these keys itself when it starts with no owner** and prints it, with its
   link, on stderr — the machine's (`kubectl logs`, `docker logs`), never the
   log file. A page with no owner always shows the form, and asks for the key
   where the URL does not carry it; without the key it does not open, or
   whoever arrived first would own the server.

`luu config` with no step does 1 and 2 on a terminal. After that, a user logs
in by asking for a code by email (`POST /api/auth/code`). The server answers
the same `202` whoever asks and sends after answering. It sends one code per
address a minute, and sixty an hour at most. See
[`RECORD/2026-11-03.an-owner-proved-by-email.WIP.md`](RECORD/2026-11-03.an-owner-proved-by-email.WIP.md).

`setup.sh` asks after an install: **local** is the binary in `~/.local/bin`, no
root. **online** is Linux with systemd, each root step through `sudo`:

- the binary in `/usr/local/bin`;
- a system user `luu` whose home `/var/lib/luu` is the state directory, with
  `work/` as `serve`'s root;
- `luu config server` as `luu`, for the origin;
- a `luu.service` held by `ProtectSystem=strict`, `ProtectHome`, `PrivateTmp`
  and `NoNewPrivileges`, writable only in `/var/lib/luu`.

An online install is known afterwards by its unit: `reinstall` restarts it, and
`uninstall --purge` removes the unit, the binary, `/var/lib/luu` and
the user. It ends by printing the setup link (and `luu config` as the
terminal's way). In Docker and the chart the online steps are `luu config`
through `exec`, and a restart. **In the chart TLS is the Ingress's**: a Secret
cert-manager writes (`ingress.tls.secretName`, from an issuer annotation), or
Traefik's own ACME (`ingress.tls.certResolver`, two router annotations and a
TLS entry naming no Secret). Its values have a schema, so a key the chart does
not have is refused rather than ignored
([`a-certificate-from-traefik`](RECORD/2026-11-04.a-certificate-from-traefik.completed.md)). See
[`RECORD/2026-11-03.local-or-online.completed.md`](RECORD/2026-11-03.local-or-online.completed.md).

The page lives in `web/` at the root of the repository, beside the crates rather than inside `luu`, and
is embedded in the binary with `rust-embed`, so there is one command, one URL, and no node
process in the loop.

**Inside `web/`, a file lives by what it is**, not by which column uses it:

| folder | what goes there | the test |
|---|---|---|
| `views/` | the components the page is composed of, one folder per view (`views/inspector/tree/tree.html`), with the parts only that view uses beside it | it is a place on the screen |
| `components/` | components any view may use (`segmented`, `rail`, `save-button`, `dropup`, `modal`, `text-input`, `select-input`, `checkbox`, `toggle`, `textarea-input`, `form-field`) | it imports nothing from the page |
| `lib/` | shared modules that keep state or reach outside themselves: the stores, the API, the DOM, `localStorage` | it remembers, or it asks |
| `helpers/` | pure functions (`segments`, `timing`, `prompt-parts`) | it keeps nothing and imports only other helpers |

The shell (`index.html`, `app.html`, `app.css`) and `vendor/` stay at the top. A view's file is
named after its folder, so a tab or a search result says which view it is. See
[`RECORD/2026-10-01.a-file-lives-by-what-it-is.completed.md`](RECORD/2026-10-01.a-file-lives-by-what-it-is.completed.md).

**`@web/` is that folder, from anywhere in it.** An import that leaves its own folder is written
`@web/lib/store.js`, never `../../../lib/store.js`; one that stays beside the file
(`./general/general.html`) stays relative. It is an import map in
`index.html`, so it is the browser's and not a build step's. See
[`RECORD/2026-10-01.one-modal.completed.md`](RECORD/2026-10-01.one-modal.completed.md).

Live channel — `WS /ws`:

| Direction | Messages |
| --- | --- |
| client → server | `hello`, `prompt`, `approve_plan`, `decline_plan`, `request_plan`, `close_job`, `reopen_job`, `cancel` (with `approve_job`/`reject_job`/`*_task` aliases) |
| server → client | `hello`, `turn_started`, `token`, `tool_call`, `tool_result`, `ended`, `failed`, `draft_opened`, `plan_proposed`, `plan_declined`, `job_approved`, `job_closed`, `job_reopened`, `refused`, `evicted`, `grounded` — all built, protocol v7 (record format 19); `job_proposed` and `job_rejected` still parse and are never written, so an older recording replays; `context_snapshot` is still ahead |

**Both numbers live in two languages, and a test reads both.** `store.js`
declares `PROTOCOL` and `FORMAT` beside `agent_core::protocol::VERSION` and
`agent_core::record::FORMAT`; `crates/luu/tests/ui_versions.rs` asserts each
pair, because when `FORMAT` went to 8 and the page still said 7 the host refused
every `hello` the page sent and the UI could not open a session at all. A
version refusal now also stops the page's reconnect loop, which had been turning
it into the word "closed" and nothing else. See
[`RECORD/2026-09-08.a-test-that-clicks-approve.completed.md`](RECORD/2026-09-08.a-test-that-clicks-approve.completed.md).

**The wire says what it speaks, in both directions.** The server's `hello` has always
carried `protocol`; the client's now answers with its own, and with the record format it
can read. A mismatch in *either* direction is a `refused` with reason `version` and then a
close — a newer client is the case the host cannot parse and an older one is the case the
client cannot, and neither side guesses. It is **required as the first message on a port
that asks for a bearer token** (which is every port off loopback, since binding one
without a token is refused) and optional on loopback, where the peer is
this machine's own browser. The server's `hello` also
carries the `session` id, because an approval is signed against it.

**An approval can be signed.** `approve_plan` carries an optional
`signature: { by, sig }` — Ed25519 over a canonical rendering of *the grant* (session, job,
`files`, `writes`, `commands`, `closes_on`, `network`, `egress`), so a relay that widens
the grant between the person and the gate invalidates what it is relaying. The
`job` in that grant is **the id the approval is about to hand out**, not one that
exists — it is the one thing the gate still names, and only because a signature
bound to no job could be replayed against any of them. The server refuses a
signature that names an id other than the one it is about to open, and an
unsigned approval names nothing at all. The verifying
keys are named in **luu's own `config.toml`** — since 2026-10-30; a policy file's
`[approvals]` is read only where `config.toml` has none, with a warning, because who
may approve is the operator's to say and never a project's
([`RECORD/2026-10-30.a-session-carries-its-policies.completed.md`](RECORD/2026-10-30.a-session-carries-its-policies.completed.md),
step 4):

```toml
[approvals]
required = true          # an *unsigned* approval is refused; a *wrong* one always is

[[approvals.key]]
name = "jgermade"
public = "ed25519:…"     # luu key new --out ~/.luu/approval.key
```

`luu key new` makes a key (private half written `0600`) and `luu key sign` signs an
`approve_plan` read on stdin, so the signing half lives where a remote operator's `luu` can
call it rather than inside one surface. `job_approved` then carries `approved_by`:
`operator` for the local unsigned case, `key { name }` for a verified signature — beside
`closed_by` and for the same reason. Three failures are one `refused` with reason
`signature` and a `detail` that says which: unsigned where a signature is required, a name
no key answers to, and bytes that do not verify. A bearer token answers *who may reach the
port*; this is the first thing that answers *who approved*. See
[`RECORD/2026-09-04.signed-approvals.completed.md`](RECORD/2026-09-04.signed-approvals.completed.md).

Closing a job is an event, not a mutation: reopening one is folding the log
differently, never undoing a deletion. Freezing v1 of these enums waits on the job
lifecycle for that reason — it is the last cheap moment to add it.

Read side — plain GETs, browsable and curl-able. Every path answers for the live
session, under `live` or under its own stored id, **and for any session the store
has** — so a second `serve` pointed at the same database can be asked what the
first one did:

- `GET /api/sessions` · `GET /api/sessions/:id` · `POST /api/sessions` · `DELETE /api/sessions/:id`
- `GET /api/sessions/:id/turns?from=&limit=`
- `GET /api/sessions/:id/turns/:n/prompt` — the exact string sent to the model
- `GET /api/sessions/:id/context` — current token budget breakdown
- `GET /events?session=` — SSE mirror of the WS stream, so a session can be followed with `curl -N`
  without a browser

Server stack: `axum` + `tokio`.

### UI stack

**[jq79](https://github.com/jgermade/jq79) — single-file, no compiler, zero dependencies.** Vendored at
`web/vendor/jq79.js`, version 0.7.11, with its source map beside it, which binds attributes one
at a time (`:title="x"`); `:attrs` went in 0.7. See
[`RECORD/2026-10-01.jq79-0.7.2.completed.md`](RECORD/2026-10-01.jq79-0.7.2.completed.md).
**0.7.4 keeps a keyed `:each` row that is handed a new object**, re-running its bindings rather
than rebuilding it, and has an unmount hook (`$destroyed`) that luu's components now end their
listeners and observers with. luu's lists also keep the objects of rows that did not change
(`helpers/rows.js`), so a token or an opened folder leaves every other row alone. See
[`RECORD/2026-10-02.jq79-0.7.4-and-rows-that-stay.completed.md`](RECORD/2026-10-02.jq79-0.7.4-and-rows-that-stay.completed.md).
**0.7.5 resolves a bare `.html` specifier through the import map** (`@web/components/modal.html`),
with `import.meta.resolve`, the way a `.js` one already was; `fetch` never reads one. That was a
line luu patched into the vendored file, and the vendored copy is now jq79's own, byte for byte.
See [`RECORD/2026-10-21.jq79-0.7.5.completed.md`](RECORD/2026-10-21.jq79-0.7.5.completed.md).
**0.7.6 downloads a component's source once** and builds every instance from that text, and its
`$mounted()` waits for the nested components that have not painted yet. Neither changed what the
suites see. See [`RECORD/2026-10-27.jq79-0.7.6.completed.md`](RECORD/2026-10-27.jq79-0.7.6.completed.md).
**0.7.9 has `C79.importAll([...])`**, one `await` for several components and modules, and every
setup script that imported more than one file asks for them that way: at once, rather than one
round trip per `await`. Its relative specifiers resolve against the page, so every entry is an
`@web/` one. Until `#app` holds an element, `index.html` shows the logo drawing itself. See
[`RECORD/2026-11-05.jq79-0.7.9-and-importall.completed.md`](RECORD/2026-11-05.jq79-0.7.9-and-importall.completed.md).
**0.7.11 preloads**: before a component's scripts first run, every literal specifier their top
level is sure to import is asked for at once — a component into jq79's cache, a module as a
`modulepreload` — and each component that arrives is read the same way, down the tree. So a
top-level import is a promise to download that file's whole tree on every first load, drawn or
not, and what the page draws only when asked is not imported there (below). 0.7.10's
`$importAll` — `importAll` relative to the component's own file — is not used: luu's are already
written in `@web/`. See
[`RECORD/2026-11-05.jq79-0.7.11.completed.md`](RECORD/2026-11-05.jq79-0.7.11.completed.md).

The constraint that decides this is the build pipeline, not the framework's ergonomics. A bundled
frontend (Vite + React or otherwise) forces one of two bad options: `npm` inside `build.rs`, so
`cargo build` requires node, or a committed `dist/` with the noise that brings. jq79 has no compiler
step — components are `.html` files loaded at runtime — so `rust-embed` ships one `jq79.js` plus a
handful of `.html` files and the build stays pure Cargo.

The rest follows from that:

- **Dev loop**: `jq79 dev` hot-reloads components with no bundler. Serve the directory from disk in
  debug builds (`#[cfg(debug_assertions)]`) and from `rust-embed` in release — the dev server applies
  no transforms, so both paths serve the same bytes. No Vite proxy to configure.
- **Caching**: each file goes out with its sha256 as `ETag` and `no-cache`, so a reload is a
  bodyless 304 for what did not change and never a stale page after an upgrade; and the page
  keeps each component's text for the visit (`lib/components-once.js`, before jq79), since
  jq79 fetches a component every time a setup imports it. See
  [`RECORD/2026-10-27.the-page-asks-for-a-file-once.completed.md`](RECORD/2026-10-27.the-page-asks-for-a-file-once.completed.md).
- **The first load is what the first paint draws.** A setup's top-level imports are the
  components it draws on arrival; a dialog, the folder picker, the terminal panel, the model
  menu's list, a diff's hunks and each section of Settings are asked for with `later()`
  (`lib/later.js`) inside a `$:` the first time they are drawn, and their tag draws nothing
  until they land. Once the page (or Settings) has painted and the browser is idle it asks for
  those files anyway, so a first open waits on the dialog's imports and not on the dialog.
  `index.html` preloads `api/auth/me.json` beside jq79, and **`luu serve` names the rest of the
  first load when it serves `index.html`**: it reads the import graph of the embedded files once
  (the same top-level imports jq79 0.7.11 preloads, never a `later()`), and names the whole tree
  of the page this visitor gets — the app, or the login or setup where there are users and no
  session — for jq79's own `fetch` and `import()` to take: the components in a `Link` header,
  the modules as `modulepreload` tags it writes into the page after the import map. **Never a
  module in the header**: it can arrive before the import map that resolves its `@web/` imports,
  and the failure is kept for the visit.
  Every file of the first paint is asked for in the first round trip, where it was three levels
  deep. It pays where the link multiplexes — HTTP/2 or 3, as behind Caddy: at 100 ms a round trip
  the logo paints at 381 ms where it was 576. Over `luu serve`'s own HTTP/1.1 Chrome queues the
  requests on six connections and it comes out even. `index.html` is `no-store` for it, since the
  header depends on the cookie. See
  [`RECORD/2026-11-05.what-the-first-load-waits-on.completed.md`](RECORD/2026-11-05.what-the-first-load-waits-on.completed.md)
  and [`RECORD/2026-11-05.brotli-and-a-page-that-names-its-tree.completed.md`](RECORD/2026-11-05.brotli-and-a-page-that-names-its-tree.completed.md).
- **A part drawn only inside one component, and always with it, is declared in that file** with
  `<template name="X">` rather than fetched after it: `ContextView` in `context-modal.html`,
  `SettingsResend` and `SettingsAuthority` in `sessions.html`. A part that opens on a click (an
  engine's form, a provider's) keeps its file: jq79 starts its download when the parent renders,
  so a merge would only make the parent larger.
- **Gzipped where the browser takes it**: the page's text from 1 KB up, compressed once per file
  content — all of it in the background when `serve` starts, a fifth of a second of CPU — and
  kept, under an `ETag` of its own (`"<sha256>-gz"`) and `Vary: Accept-Encoding`. **Not brotli**:
  at a quality cheap enough for every start (5) it is 3–5% under gzip, and a dependency more; at
  11 it is 15% under and costs 1.5 s of CPU per start. See
  [`RECORD/2026-11-05.brotli-and-a-page-that-names-its-tree.completed.md`](RECORD/2026-11-05.brotli-and-a-page-that-names-its-tree.completed.md).
  A first load against `luu serve` is 306 KB where it was 946 (the page before 0.7.11); at 40 ms
  and 10 Mbit/s the logo paints at 589 ms where it was 940, and Settings opens in 75 ms where it
  took 224. See
  [`RECORD/2026-11-05.settings-on-demand-and-compressed.completed.md`](RECORD/2026-11-05.settings-on-demand-and-compressed.completed.md).
- **Rendering**: proxy-based fine-grained reactivity with no virtual DOM, and `:each` with `:key`
  keeps existing DOM when the transcript is appended to.
- **Tool calls in the transcript**: an assistant reply is drawn as prose and tool calls, not as
  the ```` ```tool ```` blocks the model typed. `segments.js` splits the turn's text at render
  time, using the same forms `parse_call` accepts (a fence, or a bare `{"name": …}` at the start of
  a line). It pairs each block, in order, with the turn's `tool_call`/`tool_result`, and
  `tool-call.html` draws each one as a card: the name, what the call is about, how it went, and
  the arguments and output behind a click. A `read_file` that may not have read the whole file
  names its lines beside the path (`lines 120–159`, from `start_line` and the lines that came
  back), and shows nothing of the file under its head: what came back is what the model read,
  not what the call did. Calls in a row with nothing said between them are one box
  (`tool-group.html`, grouped by `segments.js`'s `runs`), every card in it on show and opened
  by its own click. A block still being written is a placeholder, and a
  tail that could be the start of one is held back for the frame or two it takes to tell. While a
  live answer ends on a call that has run, a line under it says the model is reading what the
  call returned, until the next token. What the model wrote while reasoning — `<think>…</think>`,
  or everything before a `</think>` the template opened in the prompt — is its own part, folded
  under *thinking…* while it streams and *thought* after. Nothing
  on the wire or in the store changed. The text is the concatenated tokens live and after a
  reload alike, and the raw text is still what the inspector shows. See
  [`RECORD/2026-09-29.a-switch-that-does-not-wait.completed.md`](RECORD/2026-09-29.a-switch-that-does-not-wait.completed.md).
- **A turn's meta line is its flow and the way into it.** Under each answer, one line:
  `speed · → sent ← received · 🕑 first token → last token`, with how the turn ended only
  when it did not simply stop. It is at 0.6 opacity until hovered, when it is whole and its
  symbols take their colours. The speed is
  completion tokens over first-token-to-end (`timing.js`): the wait before the first token is its
  own number because it holds a model loading, and a model switched to should not look slow for
  it. A turn that ran tools spent part of that span running them, so its speed is a floor and
  reads `≥`. No count from the backend means no speed, never zero. The times are the page's clock
  live and `TurnView`'s `at_ms` after a reload. `first_token_at_ms` is folded from the `token`
  lines' own stamps, so every recording has it and no format moved. A click opens
  `context-modal.html` about that turn — **the modal the context indicator opens** about the
  newest one, not a second one with fewer facts: the window's use, the answer's reserve, what the
  server counted, how the tools travelled, and, once the turn has ended, how it ended, what it
  wrote, its speed and its times; the copy; and the grouped context with the answer last, as
  the turn went. **The context is grouped by what each piece is**
  (`ContextView`, declared in `context-modal.html`): system, tools, map, summaries, history, code, prompt, in the legend's
  order and colours, each a card under its bucket's count, with an earlier exchange keeping
  who said it. The boundaries are read back from what the renderer always writes (`# Tools`,
  `# Repository map`, a fold's `[job closed]`, a `// path` fragment, the question at the end),
  in `prompt-parts.js`, because the wire carries counts and not spans. **No block scrolls unless
  asked to**: one too large to read at a glance is clipped with a fade and offers *show all*
  (inline) or *scroll* — the same box made scrollable, so the lines being read stay where they
  were — in its head and again at the fade. Nothing is fetched: it is the turn `state.history`
  already holds.
- **The composer: attach on the left, the context on the right.** The clip that names the open
  file in the prompt sits left of the input. The right end of the options row is the context
  indicator: the newest turn's buckets as a small bar in the legend's colours and the tokens sent
  over the window, `1.5k / 8k`, the count amber from 80% of it and red from 95%. Where the window
  is unknown it reads `1.5k / —` and says why. The modal carries the same partial over total.
  The indicator reads the newest turn whether it happened live or came back from the server, so
  a reload does not leave it empty. A click opens `context-modal.html` with no turn: the same
  modal as a meta line's, about the newest turn as it stands — which may still be running, so it
  reads the live fields rather than `state.history` — and the answer to it last, marked as not
  sent yet — **as the turn went**, where it used tools:
  each reply up to its call, what that call gave back as the model got it, and what the next call
  sent, cut where each call's step ended (`ToolCallView.at`, kept by the page and the server's
  fold alike). A card in the chat is its head line until it is clicked — what it did is its
  status, and what it returned is behind the click (until 2026-10-27 its first three lines
  showed under it, and a run of calls read as a wall of listings). See
  [`RECORD/2026-09-30.the-foot-and-the-turn.completed.md`](RECORD/2026-09-30.the-foot-and-the-turn.completed.md).
- **The transcript follows its end while it is at its end** (`Scrollable`'s `autoscroll`): any
  scroll up leaves it at once, and only scrolling back to the end picks it up again. The chat's
  head copies the conversation as text. An HTML snippet opens as a page in a sandboxed frame,
  under a policy that keeps it off `http:` and off `fetch`. See
  [`RECORD/2026-10-02.the-chat-follows-its-end.completed.md`](RECORD/2026-10-02.the-chat-follows-its-end.completed.md).
  **What is sent is on screen at once**, dimmed, until the server's first answer to it
  (`turn_started`, a refusal, a plan at the gate) draws the real thing. It does not wait for
  `turn_started`, because a slow server made that look like a lost message. See
  [`RECORD/2026-10-01.a-slow-disk-is-one-slow-request.completed.md`](RECORD/2026-10-01.a-slow-disk-is-one-slow-request.completed.md).
- **A reply's prose is drawn from its Markdown** (`helpers/markdown.js`): headings, lists, quotes,
  tables, rules, emphasis, code spans and `http:`/`https:`/`mailto:` links, the text escaped
  first and a line break kept as one; a fenced block is a snippet before it gets there. What it
  makes is only what jq79's `:html` sanitiser keeps, so a table, a rule and a task's box are
  `div`s and `span`s with an `md-` class that `app.css` draws, and the transcript opens a link
  in a new tab itself. The answer is a step smaller than the prompt (`.93em`), and a prompt is
  marked by a `| ` before it in `--luu-black` (#333a3e, `luu.css`), drawn rather than written.
  See [`RECORD/2026-10-22.replies-drawn-as-markdown.completed.md`](RECORD/2026-10-22.replies-drawn-as-markdown.completed.md).
- **Components**: `web/components/` holds the components the theme does not have yet, which
  import nothing from the page. Everything arrives as props or slots, everything leaves as
  `:model` or `$emit`, and styles are scoped. `Modal` (the `<dialog>` every modal is, with the
  folio and the child sheet), `Dropup`, `PathText`, and three that each take an idea
  from rare-ui with none of its code: `Rail` (a bar beside the chosen section that springs to it;
  it was a dot until 2026-09-30), `SaveButton` (a count of unsaved changes, and a tick once a
  save lands) and `OtpInput` (a one-time code in boxes: digits roll in, one caret slides to the
  box that waits, a refusal shakes the row red and a login rings each box green; its state is a
  `data-status` attribute, because `.error` is the page's own class). See
  [`RECORD/2026-09-28.components-of-our-own.completed.md`](RECORD/2026-09-28.components-of-our-own.completed.md).
- **The page draws with a theme, and a theme is a folder**: `web/theme/default/` holds
  `tokens.css` (colour by role, type, space, radii, control heights, shadows, motion, all
  `--luu-*`, durations `0ms` under reduced motion), `luu.css` (luu's own surfaces: the bars'
  ground, dividers, the tree's and the chat's grounds and inks, the context buckets, Monokai, the
  terminal's ANSI colours; the file icons' colours, for `files.svg`), twenty-seven components that
  draw with those tokens and no fallbacks — among them `Scrollable` (something that scrolls on a
  ground that does not, so a bounce shows the content's ground; the theme's modal bodies, menus
  and typeahead scroll through it, the only components that import another), `InputContainer` (a control, its name and its description in one box — the `<input>` or `<select>` fills the box and the name is drawn over it, so all of it is the control), `Typeahead`
  (a text field with a list that narrows as it is typed into), `TypeaheadContainer` (a `Typeahead` in an `InputContainer`'s box), `Section` and `AnchorNav` (parts
  of a page that can be linked to, and an index that marks the one being read, its items under group headings when it is given them), `TabModal` (a
  modal whose head is its tabs, with a `bar` above its body for a search) and `SubModal` (a sheet
  out of a modal's head over its body, with or without tabs) — and
  a demo of the components at `/theme/default/` — on Pages too, at the same path, with
  `/styleguide/` redirecting to it — its sections in groups (Foundations, Display, Forms, Navigation · Overlays) — a folder path serves its `index.html`, and
  without the slash redirects to it. Each of the demo's sections says how it is used:
  *Integrate* beside its title opens a modal of its own, a tab per component when it has
  several, each snippet the file of a parent component that uses it (`usage.js`), coloured by
  `/api/highlight` where there is a server to ask. **`app.css` declares no colour of its own**: `index.html`
  loads both theme files first, and every rule reads `--luu-*`. Light is `:root` and dark is a
  dark root **or any `[data-tone="dark"]` element**, so which surfaces are dark — the heads, the
  feet, a modal's head, the terminal, and the editor and snippets by their tone preference — is
  said in the markup, and what dark *is* is the theme's. The chat column re-points the `--luu-*`
  inks for its grey. The page's form controls are the theme's: `TextInput`, `Select`,
  `Textarea`, `Checkbox`, `ChoiceSegmented`. `app.css`'s rules for bare `input`, `select`, `textarea`,
  `button` and `pre` are `:where()`, so they weigh nothing against a component's scoped style. A
  bare boolean attribute (`<Button disabled>`) is on; a large modal (40rem and up, as drawn) has a dark head — a `data-tone="dark"` island — and a small one a head that is part of its body, in the theme's `Modal` and `TabModal` and the page's own `Modal`, and the theme's two take a head in a tone as well — `head="accent"`, `ok`, `warn` or `bad`, the same bar in the tone's strong colour with a solid badge's ink, whatever the size;
  every pressable component has a pressed state
  (`--luu-active` and its accent and danger twins); no class a component uses on its own elements is
  one of `app.css`'s; a value is never a prop named `value` or
  `checked`, which jq79 keeps for the element's own; slot content is styled by whoever writes it.
  See
  [`RECORD/2026-10-21.a-design-system-of-components.completed.md`](RECORD/2026-10-21.a-design-system-of-components.completed.md)
  and
  [`RECORD/2026-10-21.the-design-system-applied.completed.md`](RECORD/2026-10-21.the-design-system-applied.completed.md).
- **Virtualization**: no library, and none needed — bind `:each` to a computed window plus two spacer
  elements. `GET /api/sessions/:id/turns?from=&limit=` already puts pagination on the server.

Two consequences worth designing around rather than discovering:

- **Compute the prompt diff in Rust** (`similar`), and send resolved spans over the protocol. Pulling
  in CodeMirror or Monaco for it would reintroduce the bundler this choice just removed, and the
  server holds both prompt strings anyway — it is the right place for the work. Should the editable
  plan later need a real editor, `await $mounted()` + `$self(...)` mounts an imperative widget
  cleanly, so the option stays open without being paid for now.
- **No compile-time check of the protocol types**, which a TypeScript build would have given. Recover
  most of it by splitting the UI: the transport and store layer as a `// @ts-check`ed `.js` module
  validated against the `ts-rs`-generated `.d.ts`, templates untyped. `tsc --noEmit` stays an
  optional check task, never a build step.

### What this needs from jq79

Two gaps, neither expressible from userland, both general enough to belong upstream rather than in a
patched copy. Listed in the order luu hits them:

1. **A teardown hook** (`$onDestroy`, or a cleanup function returned from `$effect`). Effects, stores
   and injected styles are disposed with the component, but a resource the component itself owns has
   nowhere to be released. The first component written here — the one holding the WebSocket — needs
   it, as does any `requestAnimationFrame` loop or mounted imperative widget.
2. **Effect batching** (`batch(fn)`, microtask-coalesced flush). There is no scheduler; writes
   propagate synchronously, so a token stream costs one DOM write per token. Until it exists, buffer
   `token` messages and flush on `requestAnimationFrame` — worth doing under any framework.

**Promotion rule**, to keep a library whose value is "one file, no dependencies" from bending toward
its first consumer: a gap moves upstream only when it cannot be expressed in userland, or when the
same workaround has appeared twice. The two above pass the first test. List virtualization fails
both — it is ordinary component code, so it stays here until something else asks for it.

What flows back is a workload no tutorial or benchmark produces: long-lived sessions, sustained
high-frequency updates, thousand-row lists that grow at the end, and components owning external
resources.

### Debug panels that earn their place

Chat and session list are table stakes. The ones that justify building this at all
— and one thing true of every one that is built: **the panel is per turn, and any
turn can be selected**. `state.history` holds one entry per turn —
`{turn, job, budget, prefix, tools, extraCalls, prompt, dropped, cited, usage, reason}` —
filled from `GET /api/sessions/:id` when a session is opened or resumed and
appended to as each live turn ends, and the live turn is that same shape read out
of the fields the socket fills rather than a special case with its own bindings.
Selecting a turn does not follow the conversation: a person reading turn 3 while
turn 9 runs keeps reading turn 3. See
[`RECORD/2026-09-08.the-panel-keeps-the-turn.completed.md`](RECORD/2026-09-08.the-panel-keeps-the-turn.completed.md).

1. **Token budget per turn** — stacked bar of system/tools · code context · history · reserve, with
   the underlying text of each block on hover.
2. **Prefix reuse against the previous turn** — how much of the stable prefix survived,
   i.e. the prompt-cache / KV-reuse hit rate, as a share of the prompt. Built, and
   measured over *every* call rather than the first of each turn: a turn's tool
   round trips are in the same chain, so the panel says how many calls the turn
   made and what they sent instead of adding them to the template gap. The
   span-level diff of the two prompt strings is not built, and is a separate thing:
   the number says how much was reused, a diff would say what changed. `similar` is
   still right for the second and was the wrong tool for the first, which is a
   prefix.
3. **Tool call timeline** — arguments, sandbox verdict (allowed/denied and *which*
   rule matched), **who enforced it**, duration, and result size. Built. A call is
   listed when it is made and filled in when it returns, so one that is running or
   was denied reads as itself rather than as nothing happening. Result size
   *before/after pruning* waits on pruning existing.
4. **Compaction log** — when a rolling summary was generated, what it replaced, tokens saved.
   Built, and the third of those was the work: `job::Summary` carries a
   `replaced: Option<Replaced>` — which turns stopped being sent and what they
   were worth in the prompt they left — counted **at the close**, with the
   counter that counted the summary, because the window moves and the number is
   only true then. `None` is *not recorded* rather than zero, which is what a
   recording written before format 9 gets. See
   [`RECORD/2026-09-08.what-a-fold-writes-down.completed.md`](RECORD/2026-09-08.what-a-fold-writes-down.completed.md).

All four are readable for **any turn of the session**, not only the running one,
and the ones a recording carries replay the same way.

On the page they are **cards that fold** — the turn, the budget, the prefix, the
calls, the folds and the prompt — each saying in one phrase what it holds while
it is folded (`6% used`, `94% reused`, `1 call`), and which ones are folded is
kept in `localStorage` like the rest of what the page remembers about a screen.
The budget is drawn **as a share of the window**: `N% used · sent / limit`, the
bar with what nothing claimed left undrawn, and one row per bucket with its count
and its share, then `free`, then what the turn sent that is counted and not
budgeted (its round trips, the chat template) with no share at all. Under those,
a **row that opens** for every bucket that is a list — the tools, the map's files,
the folded jobs, the messages, this turn's fragments — counted in items, and
opened into the items with `≈` what each costs: its share of the bucket's
measured count, by characters, read out of the sent prompt the way the chat's
Context dialog groups it. See
[`RECORD/2026-10-14.the-debug-panel-in-cards.completed.md`](RECORD/2026-10-14.the-debug-panel-in-cards.completed.md).

### One surface that counts, for the whole session rather than the turn

Every panel above is per turn, which is the rule they were built under and is
right for all four. It leaves a question none of them can answer: *how often did
this fire.* A reader with a recording can see that turn 6's prompt contradicted
itself and not whether that happened once or in eight of thirteen prompts — and
that second number is the one item 19's fix waits on.

`SessionView::counts()` is the answer, and the thing to know about it is that it
is **derived and never emitted**. Every figure is arithmetic over lines the
session already put on the wire, which is what keeps it from drifting from what
it counts — `luu export`'s own founding argument, one structure along: a counter
incremented at each site is a second implementation of the finding, printed
beside the finding, and believed over it the day the two disagree. It reaches
three surfaces, because every read-side thing here reaches the same three:
`luu count <record.jsonl>`, `GET /api/sessions/:id/counts` (and `counts.json`),
and `sessions/<id>/counts.json` in an export.

It counts the three window rules, the divergence, the tool calls by the rule
that decided them, the refusals by reason and the jobs with the paths their
plans granted. Two things about that list are decisions rather than coverage:

- **`renders`, not turns**, everywhere a rate appears. A prompt that
  contradicts itself about three paths went out once, and the corpus that first
  needed this number would have been read wrong by a tally that said *2
  divergences* — it is 8 of 13 prompts, of which 2 were the turn that caused
  one. See [`RECORD/2026-09-19.a-corpus-that-edits.completed.md`](RECORD/2026-09-19.a-corpus-that-edits.completed.md).
- **A total in tokens names every counter that produced part of it.** A session
  resumed onto another model keeps its turns and changes its counter, so a sum
  over it mixes two measurements; one entry is the ordinary case and two means
  the reader is told rather than left to assume.

**Grants are counted as path strings and not as files.** Which of `src/` and
`src/lib.rs` is a directory is a question about a disk; the sandbox answers it
with `is_dir()` when it resolves a root at approval, and a fold running
elsewhere six weeks later has no business asking. So item 12 of
`ROADMAP/2026-09-23` is taken this far and no further, and closing it needs a
field written where the answer is known.

There is **no panel** for any of it yet, deliberately: a number on a page is a
layout question and this is an arithmetic one, and the four above each earned
their place on their own. See
[`RECORD/2026-09-19.one-counting-surface.completed.md`](RECORD/2026-09-19.one-counting-surface.completed.md).

### The configuration modal

**Two sections, and they are not the same kind of thing.** The first is *what
this server resolved* — the provider and its URL, whether it left the machine,
the model, the window and which of the three said so (a flag, a profile's
`context-limit`, or nothing), the counter and its warning, the map and selection
budgets, the sandbox, the store. None of it is new: all of it was decided before
the listener existed and printed once to stderr, where nobody working in a
browser was standing. That includes **the window caveat**, which is the sentence
explaining why the count in the budget panel can disagree with the server's.

The second section edits `config.toml`. **On loopback only** — a bearer token
answers who may reach the port and never who may decide where this machine
sends, and a `default` provider outlives the session and the gate, which makes
it a larger authority than approving one job. Off loopback the section renders
disabled and says why.

**The browser never decides whether a URL is off the machine.** The loader — the same one
every run reads the file with — **holds** a default that leaves the machine without `remote =
true`, and `GET /api/providers` names the profile and the host (`held`); `GET
/api/providers/where` answers the same question for a profile before anything is written.
**Consent is asked when a provider becomes the default**: a click on a model of a provider off
this machine that has not said `remote = true` opens a confirmation naming the host — *every run
that names no provider sends its prompts there* — and *Make it the default* writes the default
and `remote = true` in one write, while *Cancel* writes nothing. A held default — written by hand,
or chosen before this asked — has a *Confirm…* that opens the same modal. **The default and the
consent are two facts**, given by one person at one moment, and a provider is never consented to
before somebody wants it as the default. It used to be the host typed back, over the columns,
after the default had been written. See
[`RECORD/2026-10-26.a-default-is-chosen-and-held.completed.md`](RECORD/2026-10-26.a-default-is-chosen-and-held.completed.md)
and [`RECORD/2026-10-27.consent-when-it-becomes-the-default.completed.md`](RECORD/2026-10-27.consent-when-it-becomes-the-default.completed.md). A key typed into the form is written to a
file before `config.toml` is, and the file holds a path, for the reason the
provider section gives.

**The form connects before it writes.** It is a sheet over Settings — the
theme's `SubModal` — with two tabs: **Connection**, *where it is* — name,
backend, URL, and for `openai` and `anthropic` an optional key, which luu writes
to a file of its own and the form never names — and **Models**, *what it
serves*, shut until **Connect** has spoken to it. Connect sits in the sheet's
foot, a step back from *Add provider*, and sends the candidate as typed to
`POST /api/providers/probe`, which answers with the list, what the server says
of each model (`Backend::facts`), or the server's own refusal — a `401` lands
on the key field — and **writes nothing**: a provider being added is not in the
file, and one being edited is in it with the values being replaced. An answer
opens the Models tab, with the count of what it lists, and the connection stays
as it was typed; changing what it was asked with shuts the tab again. The models
are grouped by what the server said of their tools — *tools*, *not said*, *no
tools*, because a server that says nothing has not said *no*. Each has a window,
prefilled and capped by what the server reports: on Ollama a choice under the
training maximum (`/api/show`), on llama-server or vLLM the server's own
`n_ctx`, which a smaller number only budgets under. **There is no default among
them**: luu has one default, a provider and a model, chosen in the columns, and a
radio here made every provider look as if it had its own. The profile's `model` —
what `-p <name>` with no `-m` starts on, and luu's default model when the profile is
the default — is carried as the file has it. What the server says of that model,
or of the first listed, fills the Anthropic keys' placeholders: the thinking and
effort it takes, and the cap a reply gets when nothing is typed, which a model
that takes less than the profile's cap is written as an exception of its own. Models outside *tools*
get a transport select, fenced or native, and the models without tools can be
left out of the pickers. Saving without connecting stays, for a server that is
off. **The form does not make a provider the default** — the list does, with a
click on one of its models, and never opens the form for it. **A provider whose engine luu starts has no Connect**:
its Models tab is what its pickers offer — for llama.cpp or mlx the models on
this machine the engine loads, for ollama what that ollama lists — and a
catalog says nothing of tools, so each of a llama.cpp or mlx engine's models
has its own fenced or native, written under its reference in
`[provider.<name>.models."<reference>"]`: the name a session on it resolves. An edit
asks the saved provider the same, through
`GET /api/providers/{name}/models?facts=1` — the picker's route, which without
`facts` pays no per-model request and lists only what is switched on. Behind
the loopback door, because it spends the key. See
[`RECORD/2026-10-20.probing-a-destination.completed.md`](RECORD/2026-10-20.probing-a-destination.completed.md)
and [`RECORD/2026-10-21.connecting-a-provider.completed.md`](RECORD/2026-10-21.connecting-a-provider.completed.md).

**Nothing in the modal changes the session that is running.** What a session
sends to is fixed for its lifetime, and the file the modal writes is what the
*next* one resolves from. Which is now a session rather than a process — see
below. The mid-session switch stays rejected: every per-turn number is
backend-specific, and one label over two backends is a comparison nobody can
make. See
[`RECORD/2026-09-07.configuring-from-the-browser.completed.md`](RECORD/2026-09-07.configuring-from-the-browser.completed.md).

### The first run, and the session that picks a destination

**A server with nowhere to send says so, and the page opens there.** With no
`config.toml` and no flag, a run falls back to the mock — a destination that is
nowhere, and one that answers in sentences. `provider::DestinationFrom` is the
difference between the mock somebody *typed* (`--backend mock` is a choice) and
the mock a run *fell into*, `GET /api/settings` carries it as `unconfigured`,
and the browser opens the providers editor on it instead of a chat box that
would answer from a fixture without saying so. **The page never works this out
for itself** — a browser deciding it from `backend == "mock"` is the same class
of mistake as a second `is_this_machine` in JavaScript.

**A provider lists what it serves.** `Backend::models` reads Ollama's
`/api/tags`, an OpenAI-compatible `/models` and an Anthropic-compatible
`/v1/models`, so a model is chosen from what
is actually pulled rather than typed from memory. A provider that is not running
is not an error here: the list comes back empty with the reason beside it, and
the field stays typable, because a model that has not been pulled yet is a
legitimate thing to write down.

**The destination belongs to the session, not to the process.** `POST
/api/sessions` takes `{ provider, model }` — a profile name out of the file,
never a URL — and the backend, the model, the budget and the counter are
swapped together before the new session's header is written, because a backend
swapped without its budget budgets the new destination against the old one's
window. The model offered defaults to the last one used with that profile, read
from the store's `provider` column, then the profile's own, then the first the
provider listed. **Off loopback the choice is bounded to profiles that stay on
this machine**: the write route is loopback-only because a `default` outlives
the session and the gate, and what a bearer token must still not buy is this
machine's prompts leaving it to a destination whoever holds the token picked.
See
[`RECORD/2026-09-07.the-first-run-has-no-provider.completed.md`](RECORD/2026-09-07.the-first-run-has-no-provider.completed.md).

**Nothing here needs a restart.** A destination **nobody chose** — the file's
`default`, or the mock where there is none, with no `-p` and no flag —
*follows the file* (`Resolved::named`, `/api/settings`' `follows_default`): a
new session that names no provider reads `config.toml` again rather than
inheriting, and saving a new `default` moves the live session at once **while
it has no turns**. One with turns stays where it is and the page says why,
because moving a conversation to another model is a choice with a header of its
own, not a side effect of saving a file. A destination somebody chose is kept,
flags included. **And it is chosen from the chat**: the composer's destination
— one button, `profile · model`, with the same face as the mode's dropup beside
it, so the foot reads as one row of choices — opens a dropup in two columns — the providers, and the models of the one in
focus, which *it* says it serves — and picking one starts a session there when
there are no turns, or moves this one with its history (the starter's
*Continue here*) when there are. Who answers the gate (*Manual* / *Auto*) sits
beside it as a dropup too (`components/dropup.html`), each answer with the line
that says what it means, because a status bar has room for one word and not for
the explanation. **The columns' feet** are a step lighter than the bars
(`--luu-foot`) — the editor's and the chat's first, for their dropups, and the
inspector's with them so the three read as one band — and a dropup's menu
lighter again (`--luu-menu`), with its face bordered in the strong line, so the
buttons read on the foot and the menu on the page. The model menu's columns are
laid as Settings → Models lays them: the providers, the head and the foot a step
darker (`--luu-menu-side`) than the models, and the provider in focus on the
models' own ground.

**And so do the three resend rules.** `POST /api/sessions` takes `repeat`,
`prune` and `results` beside the three above — `always`/`once`, `never`/`behind`,
`kept`/`cited`, the header's own words, so the request that started a session and
the recording of it say the arm the same way — each absent meaning *whatever is
in place*, and a value outside the enum refused for the reason a profile is a
name and never a URL. Until this they arrived once at `serve`, as parameters
beside `context_limit` and `evict`, and every session the process ran shared
them: the only way to change one was to restart the binary, which is what made
the project's own differentiator unreachable from the surface anybody uses.
A session that names none **keeps what is in place** rather than resetting to the
flags, which is the destination's rule and not the posture's — a posture is
re-resolved every session because nothing may inherit a container, and these
grant nothing. For the same reason **a resume may move them**, where it may not
move a posture. `/api/settings` reports all three and the fold carries them, so
what a session chose is readable from the page and comparable on a resume:
`retarget_header` gains them as a **fourth term**, because a resume that moved
only the rules and wrote no line would leave the rest of the stream reading as
though it had stayed under the old ones — the posture's own 2026-09-17 bug, one
field along. `None` in the fold is a recording from before format 11, which
cannot be *the same as* the defaults and so gets the line. See
[`RECORD/2026-09-18.the-window-rules-are-a-session-fact.completed.md`](RECORD/2026-09-18.the-window-rules-are-a-session-fact.completed.md).

**And the machine's own default is `[resend]` in `config.toml`.**

```toml
[resend]
repeat  = "once"     # always | once — `once` is also the code's default
prune   = "never"    # never | behind
results = "kept"     # kept | cited_reads | cited
```

In that file rather than in `localStorage` because it changes the bytes a run
sends, which is a fact about the run and not about the screen somebody reads
from. Every key is optional, and an unnamed one means *this machine states no
position* rather than *this machine chose off* — the same distinction the header
draws between a file that says `always` and one written before the field
existed. `luu chat` reads it too: it sits beside this machine's
default destination and is the same kind of fact. **A flag beats it, one way
only** — a `bool` flag can only turn a rule on, so `--repeat-once` overrides a
file that says `always` and a file that says `once` cannot be turned off from
the command line. **Rule A is the exception, because its default flipped**: it
has `--no-repeat-once`, so for that one rule a flag beats the file in both
directions and the file is asked only where neither flag was typed. Without it
the flip would have made `always` — the arm every recording before 2026-09-19
was made under — unreachable from any command line.

A session resolves its rules in three levels: **what it asked for**, else **what
the file says**, else **what is already running**. The file is re-read at every
session start, as the lists are — a
table the page itself writes has to reach the next session, or saving it does
nothing.

`GET`/`PUT /api/resend` is that table from the browser, under the providers
route's two guards: **403 off loopback**, because a resend rule outlives the
session and a bearer token says who may reach the port rather than what this
machine sends; and **rebuilt from the file on disk**, because the page writes one
table and must not delete the others. The view keeps `file` and `running` apart,
since a session started under a rule nobody wrote down is the ordinary case.

**What the write applies live is narrower than what it writes**, and that is the
two ratchets. Rule A stores nothing, so it moves both ways. Rule B *off* does not
move a running session — the policy gates the decision and the prune line gates
the render, so turning it off would return nothing already behind the line. Rule
C *off* is worse than a no-op: handing tool output back makes the prompt bigger,
and what absorbs bigger is the floor, which drops whole turns and does not come
back. So B and C are applied live only when turned **on**; either turned off is
written to the file and waits for the next session, and the response says which
and why rather than leaving it to be discovered. Where a rule does move, the
stream gains a **second header** through `retarget_header`, so a session reads as
one arm up to a point and another after it.

**A session can be picked back up somewhere else, and the stream says where.**
`POST /api/sessions/{id}/resume` takes the same `{ provider, model }` body, and
the history comes with it — which is the difference between it and starting a
new one. Where the destination differs from what the session's stream already
names, the stream gains a **second `Header` line**: no new variant and no format
bump, because a header is already *the terms these lines were produced under*,
and both readers that fold a stream apply one by overwriting backend and model.
It carries **the session's own `started_at`**, never the moment of the resume,
since every `at_ms` in a stream is relative to **the header above it** — which
within one session's stream is the same number as the first one, and across a
`--record` file holding several sessions is not. The context is
re-folded with the new destination's counter, so a history counted with one
tokenizer is not budgeted with another. The line is checkpointed where it is
written rather than at the next turn, so a session moved and then left alone
keeps the fact. This also closes a hole that predates the choice: a plain resume
inheriting a destination the session never ran on now records that too, instead
of running under a header that names another. See
[`RECORD/2026-09-07.a-second-header.completed.md`](RECORD/2026-09-07.a-second-header.completed.md).

### Record and replay

`luu serve --record <file>` dumps the JSON-lines stream to disk, and the UI can load such a file
instead of a live socket. **The file carries one header per session, not one per process.** Until
2026-09-19 it carried one, written at startup, so a run where somebody pressed *New* — or resumed
onto another posture — produced a file whose first line named the first session's backend, model,
window, counter, eviction, posture and resend rules for turns it did not describe. `create_session`
and the resume route now write the header they were already building for the store's stream into
the recorder as well, and **re-base it**: a header declares what the lines under it are counted
from, so writing one without moving the base leaves the timestamps counted from a moment the file
no longer names. A resume re-bases to the resumed session's *own* start, so the base can move
backwards, and the wall-clock time of any line stays `that header's started_at + at_ms`. See
[`RECORD/2026-09-19.a-header-per-session.completed.md`](RECORD/2026-09-19.a-header-per-session.completed.md). Sessions become replayable offline — useful for bug reports and for
comparing context strategies across runs without re-running inference. What the run *forgot* is in
there too: the recorded fixtures make the two policies visible as what they are — ten small cuts
under `turn` against two deep ones under `block`, over the same twenty prompts, and none at all in
the tasks run, where the fold kept the history under the limit and eviction never fired.

`luu chat --script <file>` runs a file of prompts, one per line, against one shared history. That
is what makes a multi-turn run repeatable: a baseline typed into a browser cannot be re-run, and
two recordings are only comparable when the same task list produced both. The record's header
carries the model, the window, the counter, the eviction policy and the three resend rules for
exactly that reason (`record::FORMAT` 11; the format is 14 since, and `luu count <file>` adds one
up): `repeat`, `prune` and `results`, beside `eviction` and
with the same `None` semantics — a stream written before format 11 does not say, and every one of
those ran under the defaults without recording that it did.
`--system-file PATH` sends a file's text in place of luu's one-line system text, for a run that
compares one sentence with none; `--describe-tool NAME=PATH` does the same for a tool's description,
and `--remind-repeats` adds a line to the result of a call that repeats the one before it and got the
same result. The header carries what a run changed, texts whole (`arm`, `record::FORMAT` 30), and its
absence means a plain run. `chat` only, all off by default, none of them measured yet; the candidates
are in `scripts/tasks/system/` and `scripts/tasks/tools/`. See
[`RECORD/2026-12-13.leaked-prompts-as-a-reference.WIP.md`](RECORD/2026-12-13.leaked-prompts-as-a-reference.WIP.md).
`scripts/tasks/steady-state.txt` is twenty turns of uniform size, long enough to show what a
policy does *after* the first eviction, which is where they stop agreeing. Note that the **mock backend
cannot validate a context strategy** — it does not read the context, so every strategy "wins"
against it; baselines need a real model.

## Inference backend

**Three are built, behind one trait**: `ollama` (`POST /api/chat`, NDJSON),
`openai` (`POST /chat/completions`, SSE), and `anthropic` (`POST /v1/messages`,
SSE — [below](#the-anthropic-compatible-backend-and-the-thinking-it-keeps)). The second is not a hosted-API feature,
it is how `llama-server`, vLLM and LM Studio are reached, which is five of the six
machines in [`ROADMAP/2026-09-01/machines.md`](ROADMAP/2026-09-01/machines.md) plus
two hosted endpoints. Binding `llama-cpp-rs` directly, for KV-cache control across
calls without an HTTP server in the way, is still the eventual answer and still
deferred until there is something to measure.

**The window is sent to one of them and cannot be sent to the other**, and the
difference is worth stating where someone will read it before running a
comparison. Ollama takes `options.num_ctx` and truncates silently without it —
the rule AGENTS.md prints in bold. The OpenAI chat-completions API has **no field
for the window at all**: `max_tokens` caps the output, and on `llama-server`,
vLLM and LM Studio the window is what the server was *started* with. So
`--context-limit` is budgeted against and not sent, the CLI says so once before
the run, and the check moves to the response — `usage.prompt_tokens` is already
compared against our own count per turn, and a server serving a smaller window
than we budgeted shows up there.

Which is why **`Chunk::Done` carries `Option<Usage>`**: these servers report no
usage at all unless `stream_options.include_usage` is on the request, and some
report none even then. `None` is *not reported*; zero would claim the server saw
an empty prompt, in exactly the number the budget panel plots against ours. See
[`RECORD/2026-09-01.an-openai-compatible-backend.completed.md`](RECORD/2026-09-01.an-openai-compatible-backend.completed.md).

**Reasoning in a field of its own streams up as `<think>…</think>`** on the
`openai` backend too — `delta.reasoning_content` (DeepSeek, Alibaba Cloud's
compatible mode, vLLM) or `delta.reasoning` (OpenRouter, llama-server) — so it is
masked and folded like every other model's. And **a reply's thinking goes back
only to the destination that wrote it**: the backend remembers the replies with
thinking it streamed (a hash of the model and the text, 4096 of them, per backend,
so per destination), sends those back as they came — interleaved thinking on every
step of a tool loop, and `<think>` inline in `content` as MiniMax's API returns it —
and cuts the thinking out of any other: another provider's before a switch, or a
reply luu edited. One left empty is dropped and the prompts around it joined, so the
roles still alternate. See
[`RECORD/2026-11-09.thinking-on-an-openai-compatible-server.completed.md`](RECORD/2026-11-09.thinking-on-an-openai-compatible-server.completed.md).

### The Anthropic-compatible backend, and the thinking it keeps

**A third is built**: `anthropic` (`POST /v1/messages`, SSE), for Anthropic's own
API and the ones that copied its shape — MiniMax, DeepSeek, Moonshot, Z.ai, and the
`/v1/messages` of `llama-server` and Ollama. The URL is what their docs give as
`ANTHROPIC_BASE_URL` (`https://api.minimax.io/anthropic`), and `/v1/messages` is
appended, as the SDKs do; the key is `x-api-key`, never a bearer; the version is
`2023-06-01`, which every compatible server was written against and which still
takes a pinned `temperature` — Claude 4.7 and later refuse one, the others decide.
`--seed` has no field on this API and the run says so before it measures.

**What it shares with `openai`**: there is no field for the window, so
`--context-limit` is budgeted against, not sent, and said. **What it does not**:
`max_tokens` is required, so it is the backend's own — 16 384 unless a profile says
`max-tokens` — and never `--reserve`, which is a budget and would end every thinking
block at 512 tokens. And the prompt is three numbers: `input_tokens` leaves out what
the cache served, so `prompt_tokens` is `input + cache_creation + cache_read`, or a
cached prompt would read as a short one.

**A thinking block streams up as `<think>…</think>`** — the reasoning everything
above the backend already masks before it looks for a call and the page folds — and
**goes back signed, or not at all.** The backend keeps each reply that carried
thinking, as the blocks the server sent, under the hash of the model, the tools,
every message before it and its own text. A request sends a held reply back as those
blocks — signature and `tool_use` id included — exactly when that prefix comes back
byte for byte; any other reply goes back as its text with the thinking cut out,
because reasoning sent as text teaches a model to write `<think>` into its answers.
That is the server's own check computed on this side: a signature binds the
conversation before it, and a change before one reply is a change before every reply
after it, so what stops being replayed is always the leading run the check allows.
Inside a turn it always holds — the loop appends to a copy and never re-selects — so
**interleaved thinking works on every step of a tool loop**; across turns it holds
until luu evicts, folds or prunes. No beta header, nothing per host. The memory is
the process's: a resumed session replays nothing from before, and the store keeps
text, never a signature.

**The rest of what the API offers, taken where it fits the design**: native
`tool_use` / `tool_result` blocks by default on this backend (thinking between calls
only exists between `tool_use` blocks, and no recording predates the backend), one
call per reply (`disable_parallel_tool_use`, since a replayed `tool_use` without its
result is refused), `cache_control` on the system block and on the last block of the
history — the stable prefix is byte-identical by design, and on Claude it is cached
only if marked — `output_config.format` for `Constraint::Schema`, and nothing for a
grammar, which is said. A profile, or one model, may say:

```toml
[provider.claude]
backend = "anthropic"
url = "https://api.anthropic.com"
key-file = "~/.luu/claude.key"
model = "claude-opus-5-5"
thinking = "adaptive"     # {type: adaptive, display: summarized}; "off"; or a budget: 4096
effort = "high"           # output_config.effort: low … max
max-tokens = 32000        # the cap on one reply, thinking included
```

Absent sends nothing — the server's default — except `max-tokens`. The three are
refused on any other backend's profile, and a budget that does not fit under the cap
is refused where the file is rather than at a first turn. `GET /v1/models` answers
Connect: Claude's listing carries `max_input_tokens`, a ceiling luu budgets under
(`WindowIs::Limit`), and its capability tree, read as *a Claude model*, all of which
take tools; a `404` is a server that does not list. See
[`RECORD/2026-10-22.an-anthropic-compatible-backend.completed.md`](RECORD/2026-10-22.an-anthropic-compatible-backend.completed.md).

### Where a model lives

**A provider is a named destination**, kept in `config.toml` in the state
directory: which backend, at which URL, with which model, which key file and
which window the server was started with. `luu chat -p workstation`, and the
flags override it field by field — `-m` moves the model and nothing else, so a
model flag over a local profile asks *that server*, and the answer is its own
404 rather than a redirect.

```toml
default = "local"

[provider.local]
backend = "ollama"
url = "http://127.0.0.1:11434"
model = "qwen2.5-coder:7b"

[provider.workstation]
backend = "openai"
url = "http://192.168.1.40:8080/v1"
model = "qwen2.5-coder-14b"
context-limit = 16384
```

**Not in `luu.toml`, for the reason the session store is not**: the policy file
describes *this project* and is committed with it, while a LAN address, a path
to a key and a model somebody pulled are facts about one machine. `context-limit`
is in the profile because on the OpenAI API the window is a fact about the
*server* — there is no field on a request to send it in — so the number belongs
beside the URL rather than in a flag that gets retyped.

**A remote default has to say `remote = true`, and a local one may not.**
Local-first promises that nothing leaves the machine without the destination
having been typed, and a profile is a destination typed once, weeks ago —
except that `-p workstation` *is* typing it, at the moment of use. The default
is the only shape where nothing was typed, so it is the only one that must have
been written down. A `config.toml` whose default points off the machine without
saying so **loads with that default held**: nothing is sent there, a run with no
`-p` refuses at the moment it would have sent, `serve` starts on the mock, and
the page asks for it to be confirmed, in a modal naming the host. It used to fail to load, which took every other
table down with it — the page that could have fixed it included. A `remote =
true` on a default that is this machine is dropped by the loader and left out
of the next write: no consent is given or taken by it, so that one migrates by
itself. **A box on the LAN counts as off the
machine** — the commitment says *the machine*, not *the building* — and a host
that cannot be parsed counts as off it too. Every run that has somewhere to send
prints where, before it sends: `provider: workstation → openai@192.168.1.40:8080
(remote)`.

**The key is a path, never a value, and its mode is checked.** A key in a config
file is a key in every backup and every `cat` in a bug report; an environment
variable is inherited by every child `run_command` spawns, which is the one place
this repository deliberately runs code it did not write. A file is the only one
of the three whose exposure the program can check, so both secrets — the API key
and `/ws`'s bearer token — are read and checked in the same place. See
[`RECORD/2026-09-07.naming-a-provider.completed.md`](RECORD/2026-09-07.naming-a-provider.completed.md).

**That is where the key rests, not how it arrives.** The provider form takes the
key itself as well as a path: the server writes it `0600` — a new file created
with the mode, one it replaces narrowed to it — and `config.toml` gets the
path, byte-for-byte what the shell commands would have produced. **It is never
read back.** The page is told `sk-…cdef` (nothing at all under twelve
characters) and whether the file is missing, empty or readable by others,
derived from the file on every load rather than stored, so it cannot report a
key that was replaced by hand. See
[`RECORD/2026-10-20.a-key-typed-into-the-form.completed.md`](RECORD/2026-10-20.a-key-typed-into-the-form.completed.md).

**A model's exceptions live under its profile, never a catalogue of them.**
`[provider.local.models."qwen2.5-coder:32b"]` holds what differs for that one
model — `context-limit`, `tool-calls`, `enabled = false` to leave it out of the
pickers — and a model with no table takes the profile's, so one pulled tomorrow
needs no edit. A run resolves a flag, then the model's entry, then the
profile, with no request to anyone: the form asked the server, and the file
remembers its answer. `-m` still reaches a model left out — naming one is
choosing it. **The Models row shows the effective one** — the default model's
entry, else the profile, else the backend's default — and marks a provider
whose entries disagree, because the row used to read the profile's key alone
and could say `native` while the model a run used travelled `fenced`. The
picker's model rows carry the same answer as an icon — a plug for `native`,
braces for `fenced` — and the Context modal's `tools` row answers the other
half: what that turn actually sent. See
[`RECORD/2026-10-25.the-transport-a-run-resolves.completed.md`](RECORD/2026-10-25.the-transport-a-run-resolves.completed.md).

**A profile is written and chosen from the browser as well as by hand**: the
configuration modal edits this file on loopback, and a new session names one of
these profiles and a model it serves — see [The first run, and the session that
picks a destination](#the-first-run-and-the-session-that-picks-a-destination).

### A model server luu starts

**An engine is a server luu is allowed to start**: `[engine.<name>]` beside the providers, and a
profile that names it has it started when a session points there, and waited for before anything
is sent to it.

```toml
[engine.gemma]
kind = "llama"          # llama | mlx | ollama
binary = "managed"      # luu's own copy; a path; or absent: found on PATH
# enabled = false       # kept, and disabled: luu does not start it
# port = 8080           # absent: placed on the first free one from the kind's own
args = ["-c", "8192"]
# model = "ollama:qwen2.5-coder:7b" # read, never asked: the session's model is the one loaded

[provider.gemma]
backend = "openai"
engine = "gemma"        # sends wherever gemma listens; a `url` keeps only its path
```

**The port is the engine's, and only the engine's.** A profile that names an engine sends to
the port that engine listens on — the one its table names, or, with none, the one this process
**places** it on: the first free port from the kind's own, past every port a table names and
every other placement, chosen the first time anything needs the engine's address and kept for
the life of the process (`engines::place`), so every backend built for it dials the same one.
The profile's own URL keeps its path and loses its port. It used to be the other way round — *the
profile keeps its URL, so the destination a run prints is still one line of the file* — and the
copy of the port in the profile went stale the first time the engine moved, which is a
`connection refused` on a port nothing was going to answer. What the line was for still holds:
a run prints where it sends before it sends, with the port it placed. A port somebody needs to
know in advance is written in the table, and is kept exactly as before. An automatic port that
something else has taken by the time the engine starts is placed again, never "used as it is":
luu's own port is not somebody else's server. See
[`RECORD/2026-10-26.ports-luu-places.completed.md`](RECORD/2026-10-26.ports-luu-places.completed.md).
**And the session follows it there**: `ensure` answers with the port the engine answers on,
and `engines::Started` builds the session's backend again for it, so an automatic port is
never the person's to deal with — there is no *start a new session* any more. The resolved
engine of a profile keeps no `port`, so whatever asks where it listens asks the placement
([`RECORD/2026-10-27.an-automatic-port-moves-under-the-session.completed.md`](RECORD/2026-10-27.an-automatic-port-moves-under-the-session.completed.md)).
**It is a child of `luu serve`** and dies with it: stopped on SIGINT and SIGTERM, and
`kill_on_drop` for every other way the handle goes. **luu's own copy is an official release by
tag** — `b11236` for llama.cpp, `v0.34.4` for ollama, moved by `version` — downloaded into
`<state dir>/engines/`, checked against the sha256 GitHub publishes for the asset before it is
unpacked, and refused when there is none. **Starting a process is a larger authority than
writing a provider**, so every engine route is loopback-bound, loopback by `Host` as well (a
page that rebinds its DNS to 127.0.0.1 is otherwise same-origin), JSON-only, and from the page an
engine's binary is luu's own copy or a file named `llama-server` or `ollama` — any other path is
written in the file by hand. llama.cpp is the recommended one: 12 MB, no daemon, no model store.
**`mlx` is mlx-serve**, a native binary with a GitHub release and a digest like the other two,
chosen over `mlx_lm.server` by measurement on this machine: 90–92 against 79–81 tok/s decode and
a first token in ~32 ms against ~125 ms, same MLX weights. It also loads GGUF through an embedded
llama.cpp — an ollama blob is handed to it as a `.gguf` link, because it tells the two apart by
extension.
**`strata` is Strata's `strata serve`** — large mixture-of-experts models on one consumer GPU,
spoken to as `openai` — and it differs from the other three in where its models come from.
**luu's own copy** is the release's *Terminal* (the CLI and its own Python, ~100 MB, `v0.2.12`):
the archive `install-manifest.txt` names for this platform, checked against GitHub's sha256
*and* the manifest's, which must agree, then the release's signed feed checked by the binary
just verified (`strata update --check --no-engine`), as Strata's own installer does — a copy
that fails it is removed. **It runs in the foreground**, `strata serve --profile <run config>
--host 127.0.0.1 --port <placed>`, ready when `/health` answers (Strata loads before it binds),
and is **stopped with a SIGTERM**, killed only if it has not drained in 10 s. **Its models are
its own**: the run configs `strata launch` installed, by id, read from `strata models list
--installed --output json` — never the catalog's files, which `runs_on` says for every one of
them. A model's id is what a session and the sheet name; a run config's path may be written in
the file, never from the page. A model missing a file is listed greyed with Strata's reason,
and installing one — the GPU engine and tens to hundreds of GB — stays `strata launch`, which
the page names: luu does not download a model. Its reasoning arrives in `reasoning_content`
and its window at `/props`, both already read. See
[`RECORD/2026-11-08.strata-as-an-engine.WIP.md`](RECORD/2026-11-08.strata-as-an-engine.WIP.md).

**It is all automatic.** luu's own copy is downloaded the first time a session needs it; the
engine starts then; a session that picks another model restarts a llama.cpp engine on it (it
holds one); and an engine no session sends to is stopped, so a model does not stay in memory
until `serve` exits. `luu chat` starts it for the length of the run.

**A switch does not wait for the load; the first call does.** Choosing another model answers
as soon as the session points there, and the engine loads behind the answer
(`Supervisor::warm`). **A default is not a use**: a session that follows the file's default —
the one `serve` starts on, or one a click on a model moves while it has no turns — warms nothing,
and its engine starts at its first turn; its window is asked once something has started the
engine on that model, never by starting it. The session's backend is wrapped (`engines::Started`) so every call runs
`ensure` first: a turn sent while the model loads waits for it on the server, and an engine that
cannot start reaches the turn as a transport error. `ensure` is one at a time per engine, so the
warm-up and the first turn cannot restart it under each other. **An `ensure` says which phase it
is in** — `stopping` (with `from`, the model the engine was running), `downloading`, `starting`,
then `ready` or `failed` — on one clock for the whole switch, and the page reads it from
`GET /api/engine`. Beside the picker: `starting qwen2.5-coder:14b 3s · qwen2.5-coder:7b stopped`,
then `ready in 4s` for a few seconds, or `could not start` with the reason as its tooltip; a
click on it opens the engine's sheet in Settings → Engines on *Output*. What is
happening and for how long comes first, because a chat column is narrow and the end is what gets
cut. When the switch moved to *another* engine, the old one was stopped before the answer came
back and the server has no `from` for it; the page remembers what it left. **A turn that waits
says so where its answer will go** (`waiting for qwen2.5-coder:14b — loading · 3s`), from the same
poll, which every turn start triggers: once per turn (`watchTurnEngine`), not once per change to
the page's state, which during a streamed answer is once per token.
Until 2026-09-29 the switch request waited for the whole load, and with a 14B that was tens of
seconds of a page that looked frozen. See
[`RECORD/2026-09-29.a-switch-that-does-not-wait.completed.md`](RECORD/2026-09-29.a-switch-that-does-not-wait.completed.md).

**The models are the ones already on the machine** (`crate::models`, `GET /api/models`):
ollama's store, llama.cpp's cache, Hugging Face's hub cache and `<state dir>/models`, each
where its tool's own variable says (`OLLAMA_MODELS`, `LLAMA_CACHE`, `HF_HUB_CACHE`). Nothing is
copied. A model is named by a **reference** — `ollama:qwen2.5-coder:7b`,
`huggingface:<org>/<repo>/<file>.gguf`, `huggingface:mlx-community/Qwen3-4B-4bit` — rather than a
path, because a path into ollama's store is a content hash nobody can read; it is shown as
`qwen2.5-coder:7b (ollama)`. **Which engine loads which is one rule**
(`LocalModel::runs_on`): llama.cpp loads GGUF; mlx-serve loads MLX, safetensors and GGUF; ollama
serves its own store. **ollama's MLX models run on ollama only** — they are NVFP4 in
compressed-tensors, which `mlx_lm` refused and mlx-serve loaded and then failed on at the first
matmul. A provider whose engine is llama.cpp or mlx lists every model it can load in the chat's
picker, and the ones it cannot **greyed out, with a warning and the reason as a tooltip**, so a
model on the disk never looks missing.
See [`RECORD/2026-09-28.a-model-server-luu-starts.completed.md`](RECORD/2026-09-28.a-model-server-luu-starts.completed.md).

**Settings → Engines lists what the machine has, not only what the file says.** Every binary
`engines::discover` finds that no table runs is a card of its own, *disabled* (`discovered` on
`GET /api/engines`, compared after `canonicalize`). Each card says where its binary comes from —
`luu:` for luu's own copy, `system` for one the machine had, `path` for one the file names that is
neither (`origin`, the server's answer) — and nothing is removed from the page: a card is
**used or not**. Used, a found binary becomes `[engine.<kind>]` with that `binary` and the
provider that starts it; not used, a table keeps everything and gains `enabled = false`, which
luu **does not start** (`ensure` and the start route refuse, naming the switch) and whose
providers **leave the pickers** (`idle` on `GET /api/providers`), Settings → Models among
them: the switch is where such a provider comes back. A version or variant the page sends is a name or it is refused — it is joined into a
path under the state directory. The actions are icons (start, stop, output, install, uninstall,
edit), and the output is a `SubModal` with each line coloured by what it says. See
[`RECORD/2026-10-26.engines-found-used-and-owned.completed.md`](RECORD/2026-10-26.engines-found-used-and-owned.completed.md).

**The engine's model is the session's.** Nothing in the pane or the form asks for one: a session
chooses its model and `for_run` starts the engine on it; an old table's `model` still loads and
an edit keeps it. **An engine has a sheet of its own**, opened by play on *Start* and by the
output icon on *Output*. *Start* lists the models it can load (the catalog; ollama's store for
ollama), with *Start engine* — `POST /api/engines/{name}/start` with `{ model }`, a catalog
reference, restarting an engine luu runs on another — and *New session*, on the engine's
provider and that model. *Chat* talks to the engine on that model in the sheet, **outside any
session**: `POST /api/engines/{name}/chat` runs `ensure` and streams the reply as NDJSON, with no
system prompt, no tools, no budget and nothing recorded, to the engine's own `127.0.0.1` URL and
never a provider's. *Output* is what it printed, a line's colour saying what it is. The switch on
a card reads *Enabled*. **luu picks the port**, by default every time it starts: the form's
*Auto* — ticked for a new engine, and *use* never asks — leaves `port` out. Unticked, `GET
/api/engines/port` is the first from the kind's own upward that no table names, no automatic
engine was placed on, and a bind on `127.0.0.1` finds free, within a hundred and under the
ephemeral range, and the form writes it; when something else answers on a fixed port anyway, the
sheet offers *move to port N*, which rewrites the table and every provider whose URL still says
the old one. **An ollama engine nothing has started lists ollama's store on this disk**, by
ollama's own names, instead of asking a port nothing answers on. **Uninstall
asks, then removes the engine** (`POST /api/engines/{name}/uninstall`, luu's own copy only):
stopped, its copy deleted unless another table runs it, and `[engine.<name>]` taken out of the
file with the providers that start it. **An engine is renamed from its form** — the one way out
of a name for an engine on a binary the machine had, which is never removed: `POST
/api/engines/{name}/rename` with `{ to }` writes `[engine.<to>]` and repoints every profile's
`engine` in one write (the loader refuses a file where a profile names a missing table,
whichever of two writes went first), and the providers keep their own names. What luu runs
moves with it and does not restart — `Supervisor::rename` carries the slot, its readiness, its
`ensure` gate and the placed port — and the old name keeps reaching it for the live session,
which resolved its engine by that name, until a table has that name again; refused while it
starts. See
[`RECORD/2026-10-27.an-engine-is-renamed.completed.md`](RECORD/2026-10-27.an-engine-is-renamed.completed.md).
**The form is an installer** in a wide `SubModal` of
`InputContainer`s: the kind as cards (with whether this machine has a release of it,
`cannot_install`), where the binary comes from, the name and port filled in, *Advanced* for the
arguments; *Install* downloads luu's copy there and closes when it is on disk — unpacked without
an archive's single top folder, so `luu:/engines/llama/b11236/llama-server`. While it downloads
the button reads *Installing…*, and *View details* beside it puts a terminal over the form: the
install's own log (`log` on each of `installs`), a line per step — the release asked for, the
asset and its sha256, the download in tenths, the check, the unpack, where the copy landed or
why not. Open when the copy lands, the sheet stays, with *Close*. See
[`RECORD/2026-10-26.engines-installed-and-started.completed.md`](RECORD/2026-10-26.engines-installed-and-started.completed.md).

### Settings

Four sections down a rail: **General, Engines, Models, Sessions**. Engines
come before Models because a provider can name an engine. Sessions is the
resend rules and the authority notes together, each still its own form with its
own save: what a session is rendered under, beyond what was asked. A change of
section is a transition whose end is known before it starts. The chosen section
is mounted invisible and loads, and once its height has settled (unchanged for
90ms, 700ms at the most) the pane goes from the old height to that one in a single
motion while the two sections cross-fade. Sections are mounted per visit, so none
is stale and nothing hidden polls. None of it moves under `prefers-reduced-motion`.

**Every modal opens and closes animated.** It rises a few pixels to full size as
the backdrop darkens, and leaves the same way. The leaving is `modal.js`'s
`closing(id, done)`: every modal's close function goes through it, and ESC is
routed there rather than letting the browser close the dialog at once, so a close
button, the backdrop and ESC all leave alike.
See `RECORD/2026-09-28.components-of-our-own.completed.md`, 2026-09-30.

### The window, when nobody said

A run's window comes from, in order: `--context-limit`, the profile's
`context-limit`, and **the server, when it says** (`WindowFrom::Server`).
`Backend::window` asks `llama-server`'s `/props` (`n_ctx`) and then vLLM's
listing (`max_model_len`). Ollama answers nothing on purpose: there the window
is what luu sends as `num_ctx`, and taking the model's trained length would
ask for a KV cache nobody chose. `serve` asks in the background once a session
points somewhere (an engine waits until it is up). If the session is still
there when the answer comes, the destination takes the window and the stream
gains a header carrying it. `chat` asks once before the first turn
and print `window: 32768, from the server`. See
[`RECORD/2026-09-30.the-window-the-server-says.completed.md`](RECORD/2026-09-30.the-window-the-server-says.completed.md).

### A log for `serve`

`serve` keeps a log in the state directory, `logs/serve.YYYY-MM-DD.log`,
rotated daily, seven kept, filtered by `LUU_LOG` (a `tracing` filter; `info`
for luu's own crates and `warn` for the rest by default), and off with
`--no-log`. It holds every HTTP request as a start and an end with its status
and duration (the path only, never the query, where `?token=` travels), the
sockets opening and closing, each client message by kind, every protocol event
but `token` by type and a fixed set of fields, where a session sends after a
switch, and each engine phase once, when it changes. Never a prompt, a token or a tool's output:
those belong to the session stream. **The writer never blocks**. Lines cross
to `tracing-appender`'s own thread and are dropped rather than waited for,
because a log added to find a freeze must not be able to cause one. **A
watchdog on an OS thread of its own** names every request in flight for more
than five seconds, every five seconds. It also says when a tick that a tokio
task bumps every second stops moving, which tells a lock (the watchdog names
the stuck request) from a blocked runtime (the tick stops). See
[`RECORD/2026-09-30.a-log-for-serve.completed.md`](RECORD/2026-09-30.a-log-for-serve.completed.md).
**A handler's unavoidable filesystem work runs on the blocking pool**
(`blocking`), not on a runtime worker. That includes every read and write of
`config.toml` (`load_config`, `config_path`, `write_config`), the icon-theme
routes, and what `/api/engines` asks the disk. On 2026-09-30 a read of a
`package.json` per installed extension took 147 s, and nothing else was
served while it ran. On the pool the same wait is one slow request — and
that read is no longer a request at all: the editors' themes are looked for
on a thread of their own and kept (`icons::Detected`). The
session store's SQLite writes are the exception still on the runtime. See
[`RECORD/2026-10-01.a-slow-disk-is-one-slow-request.completed.md`](RECORD/2026-10-01.a-slow-disk-is-one-slow-request.completed.md).

## Persistence

The state directory holds two things: `sessions.db`, and the `config.toml` the
providers above are named in.

**Sessions are stored**, as SQLite (`rusqlite`, with SQLite compiled in so the
store does not depend on the host's system packages). `luu serve` caches its fold
into `sessions.db` in **the state directory** by default — `--store <path>` names
another, `--no-store` keeps the session in memory the way every run did before.
The store is deliberately not beside `luu.toml`: the policy file describes *this
project* and is committed with it, and a session store that travelled with a
checkout would put one project's conversation into every clone of it.

**Where the state directory is, the user decides — once.** `~/.luu` is what a
dotfile-shaped tool does and `~/.config/luu` is what the XDG basedir spec asks
for; which one is right is a fact about somebody's home directory and not about
us, so the first run asks and every run after it finds what that answer created.
Resolved in order: `LUU_HOME` if set, then `~/.luu` if it exists, then
`$XDG_CONFIG_HOME/luu` (default `~/.config/luu`) if it exists, then the question.
**The directory's own existence is the record of the choice** — a setting saying
where the settings live would have to live somewhere, and that somewhere is the
question. Off a terminal it does not ask: it takes the XDG path, says so, and
names `LUU_HOME`, because a prompt nobody can answer is a hang and a hang in
a process another one spawned is a parent waiting on a pipe. See
[`RECORD/2026-09-04.the-name-and-the-config-dir.completed.md`](RECORD/2026-09-04.the-name-and-the-config-dir.completed.md).

**A row is the fold, whole, and nothing else.** `SessionView` serialised into one
column, with the listing columns derived from `SessionView::summary()` beside it
so a listing does not parse every blob. The normalised alternative — a table per
turn, task and tool call — is a *second definition of the fold*, and the first
time DDL and `api.rs` are changed apart the store and the live server start
disagreeing about a session. `GET /api/sessions` lists the live session and the
stored ones; every read path answers for a stored id as well as for `live`.

**And the stream is beside it**, one row per `RecordLine`, appended at the same
checkpoints in the same transaction (schema 2). That is not the normalised
schema above wearing a hat: those rows would be a second *definition* of a turn,
competing with `api.rs`, while a record line is the account itself and SQL never
looks inside one. It is there because the fold is a cache and until this the
thing it was a cache **of** existed only if somebody had passed `--record` — so
the parity rule could only be checked against files somebody remembered to write,
and a stored session could not be replayed at all. A session stored before schema
2 has none, and that is reported rather than repaired: folding a view back into a
stream would invent line orders and timings the session never had.

**Resuming, and sessions side by side.** `SessionStore::resume`
reconstructs the write-side `AgentContext` and turn counter from stored turns and
jobs, validated in `store_parity.rs`. **Since 2026-10-30 several sessions are live at
once** ([`RECORD/2026-10-30.sessions-side-by-side.completed.md`](RECORD/2026-10-30.sessions-side-by-side.completed.md)): `App` holds a map of `LiveSession`s — each its own destination,
agency (worker, container), grants, fold, stream and event channel — and which one was
used most recently. `POST /api/sessions` makes one **beside** the others, built on
`LiveSession::blank`, and makes it current; `POST /api/sessions/:id/resume` makes a stored
one live the same way, or, when it is already live, attaches to it as it is — **unless the
body names another provider or model**: then it is moved, between turns (`409` while a turn
runs or its gate waits), by the same resume run on its own checkpoint under the posture and
agency it already has, rebuilt under its id with the history re-folded for the new destination
and a header where it changed; an engine only the old destination used is released. That is
the picker's switch and *Continue here*, which until 2026-11-08 attached and moved nothing
([`RECORD/2026-11-08.a-live-session-moves-when-asked.completed.md`](RECORD/2026-11-08.a-live-session-moves-when-asked.completed.md)).
Neither ends anything: a turn in one runs while another is on screen. **Addressed by
`?session=<id>`** on `/ws` and on any route (a middleware puts it in a task-local,
`App::addressed`); without it, a route acts on the current one and a socket follows the
current one, saying `hello` again when it changes. A socket that names a session keeps to that
id, so it follows a move too. **`[sessions] max-live`** (4) bounds them: one more puts the least recently
used idle one to sleep — checkpointed, its worker ended, out of the map, resumed when opened —
and is refused only when none may sleep. **`idle-minutes`** (30) sleeps an idle one on its own;
the current one, one with a client, a turn or a proposal never sleeps. `DELETE
/api/sessions/:id/live` sleeps one on request; a live session cannot be deleted, and archiving
one sleeps it first. Engines stop only when no live session sends to them, and **a second local
model is said before the click**: the new session's dialog asks `GET /api/engines/beside` what
the chosen provider and model would load and what the engines already hold, and names both with
their weights' size on disk and the total — or, where the same engine holds another model for a
live session, that every turn of either reloads it
([`RECORD/2026-11-09.a-second-local-model-warned.completed.md`](RECORD/2026-11-09.a-second-local-model-warned.completed.md)).
**Each works in its own folder**,
chosen under where `serve` was started (`folder` on `POST /api/sessions`, root-relative, never
above the root): it is the base of its sandbox, so its tree, its git panel (status paths made
the folder's with `git rev-parse --show-prefix`), its repository map and its selection walk are
that folder's — roadmap row 49's *the folder chosen becomes the session's base rather than a
filter*. `record::Posture` names it (`record::FORMAT` 27) and a resume makes the session again
there; a runtime or posture move keeps it. `PUT /api/session/folder` moves a session **before
its first turn** — after it, its history is about the tree it worked in, and another folder is
another session. The folder picker browses the root (`GET /api/folders`) and makes a folder
in it (`POST /api/folders {path, name}`: one name, one level, never over what is there, through
a sandbox granting `read-write` on the root alone; who may is who may rename a file — this
machine, or a user in their own folder), going into the one it made. *Use this folder*
moves a fresh session and is remembered for the next ones, and `/api/settings` says `root`,
`folder` and the other live sessions `shared_with` it. **The page shows them**: each row of
`GET /api/sessions` that is live carries `live: { state, current }` — `running`, `gate`
(a proposal, a refused call or a tool limit waits) or `idle` — and the history marks a live
session not on screen with it, offers *Put to sleep* in place of *Delete*, and lists one that
is running or waiting before its first turn ends (an empty idle one stays out, as before).
While one not on screen runs or waits, the page asks for the list every 4 s; one that ends a
turn or opens a gate there is a dot on the history button — amber for a gate — until it is
opened. `DELETE /api/sessions/:id` removes past
sessions. The web UI header displays stored sessions in a switcher
dropdown alongside a `+ New` button. See
[`RECORD/2026-09-04.session-resume.completed.md`](RECORD/2026-09-04.session-resume.completed.md) and
[`RECORD/2026-09-04.multi-session-in-serve.completed.md`](RECORD/2026-09-04.multi-session-in-serve.completed.md).

**A resumed turn gets its code back by reading it again — the reference, never
the bytes.** Until 2026-09-19 `from_view` rebuilt every turn with an empty
`code_context`, which was the one place in this system where something was
genuinely lost rather than merely not sent: an evicted turn has a tombstone and
a pruned turn has a citation, and a turn whose spans went through a resume was
silently a turn that never had any. What the store holds is the **spec** —
`src/lib.rs:12-40`, on a `grounded` protocol line beside the turn it belongs to,
with the origin (`attached` for what a person typed, `selected` for what
relevance selection chose) — and `from_view` takes a sandbox and reads each one
again. Storing the bytes was rejected on the sandbox and not on staleness: bytes
in a store come back **without being re-read**, so a session resumed under a
narrower posture would get back a file it is no longer allowed to open. A span
this posture cannot read comes back as rule B's citation with the reason in it,
and the resume says which ones out loud rather than restoring four of six in
silence. Two consequences worth stating: the sandbox is the **resume's**, so a
session resumed somewhere else finds none of its spans and comes back all
citations; and because reading again is the only way back, a resume is the one
place item 19's stale-bytes defect is repaired — for one moment, after which the
session goes stale again exactly as a live one does. See
[`RECORD/2026-09-19.fragments-by-reference.completed.md`](RECORD/2026-09-19.fragments-by-reference.completed.md).

- **Whatever the store holds must be reproducible by folding the record.** The
  JSON-lines stream is the account of what happened, and `api::SessionView` already
  folds it; a store that accumulates state the events cannot regenerate is a second
  truth, which is how the static mirror and the live server start disagreeing.
- **Forgetting is an event too.** Built for eviction: an `evicted` line names the
  turns that left, what they were worth, who counted them and which policy cut —
  so a recording says what a session forgot instead of only showing the history
  bucket shrink. The transcript keeps those turns and marks them, because a view
  that agreed with the prompt could no longer show the difference between them.
  The shape is OpenHands' condensation tombstones, read in
  [`RECORD/2026-08-27.cline-openhands.completed.md`](RECORD/2026-08-27.cline-openhands.completed.md);
  the reasoning is in
  [`RECORD/2026-08-31.eviction-tombstones.completed.md`](RECORD/2026-08-31.eviction-tombstones.completed.md).
  Compaction's own tombstone already exists as `task_closed`; pruning tool results
  out of a live turn would need a third, and deliberately has none until it does.
  **And the page reads both cuts, drawn differently on purpose.** Pruning's own
  line is on the trace channel rather than the protocol — what a pruned turn lost
  is a fact about the prompt, not about the conversation — and the panel names the
  turns that paid and what the window saved beside eviction's sentence, while the
  transcript marks a pruned turn *without* striking it through: it is still there
  to be answered from, which is the whole of what rule B buys. Until 2026-09-16
  the page had no consumer for that line at all, so the one rule that gives way
  without losing a turn was the one cut with no mark anywhere on the screen. See
  [`RECORD/2026-09-16.the-panel-reads-the-pruned-lines.completed.md`](RECORD/2026-09-16.the-panel-reads-the-pruned-lines.completed.md).
- A stored turn keeps `code_context` separate from the prompt (per the fusion rule
  above) and its token count together with the counter that produced it. Store the
  fused rendering instead and a resumed session either recomputes everything or sums
  two different units into one bar.
- **The parity is a test, not a promise.** `fold(record) == load(store, id)`, over
  recordings produced by running the binary rather than hand-written, so a store
  that drifted from the fold is a red test instead of a support question. Writes
  happen at checkpoints — a turn ending, a task changing state — so the store is
  allowed to *lag* the record and never to contradict it.
- Compression is deferred until a real session has been measured and is not tens
  of kilobytes of JSON: `zstd` is a dependency, a format decision, and a thing to
  get wrong.

## A session stays on the host that made it

**Sessions do not move between machines, and there is no portal.** Not
"discouraged" and not "an explicit act you may take": there is no mechanism, so
the tree says what this file says.

The reason the question came up was that the model somebody wants is often on a
bigger machine — 32b fits in 48 GB and not in 16 — and the reason it is settled
is that **the model is reachable without moving anything**: `--backend openai
--openai-url http://other-box:8080/v1` has pointed at another machine's
`llama-server` or vLLM since
[`RECORD/2026-09-01.an-openai-compatible-backend.completed.md`](RECORD/2026-09-01.an-openai-compatible-backend.completed.md).
The GPU is a URL; the session, its history, its approvals and its evidence stay
where the person is. And what a session is *about* — this repository — already
moves by the means everyone has: the map is rebuilt from the checkout, fragments
are read from disk at run time, and a plan names paths that would have to be
re-resolved on any other tree anyway.

Three things fall out of the rule rather than being managed by it. **Evidence
never leaves the machine** — a `tool_result` carries the bytes the model was
given, which was the largest thing in this design pointing away from local-first.
**A session cannot fork**, which with an append-only stream is what two copies
of one session are. And **a history cannot be continued under a second
tokenizer**, which would be a budget counted with two rulers.

None of this touches the worker seam: what crosses *there* is the policy and one
tool call, never the session, so a container — local or remote — is unaffected.
A session that has to be read somewhere else is a job for `luu export`, which
folds a recording into the static twin of the read API and moves a recording
rather than a conversation somebody continues.

Argued in
[`RECORD/2026-09-04.sessions-stay-home.completed.md`](RECORD/2026-09-04.sessions-stay-home.completed.md),
against the mechanism that was built first and removed:
[`RECORD/2026-09-04.the-border-and-the-gate.completed.md`](RECORD/2026-09-04.the-border-and-the-gate.completed.md).

### Another host is another `luu serve`, reached through this one

**The rule above is why a remote project is a page that moves, not a session.**
Another machine's luu is one linked by key (the section below), and this
server forwards `/h/<name>/api/*` and `/h/<name>/ws*` to it over the link.
Everything else under `/h/<name>/` is **this** server's page, whose every
request is relative, so served there its API is the other luu's. The session
is made, recorded and approved there. This server carries bytes and keeps
nothing.

The browser names a linked luu and never a URL. `/h/*` answers only on a
loopback-bound server to a loopback `Host`, and an `Origin`, when there is one,
must be this server: off loopback, this server's token would carry what the
link lets this machine do. **`[host.<name>]`** — a URL and a bearer token in a
file, the first way this was built — **was removed on 2026-11-09**, with no
compatibility: a link by key did everything it did
([`RECORD/2026-11-09.five-decisions.completed.md`](RECORD/2026-11-09.five-decisions.completed.md) §72(c)). The project
modal behind the inspector's foot is host, then folder, and *Use this folder*
keeps the session on screen — or, on another host, loads that host's page and
the session it has. Where a session runs and what it sends to are the sessions
dialog's: the modal chose them too until 2026-10-27, a second way to make a
session. See
[`RECORD/2026-10-02.a-project-is-a-host-a-folder-and-a-session.completed.md`](RECORD/2026-10-02.a-project-is-a-host-a-folder-and-a-session.completed.md)
and [`RECORD/2026-10-27.a-project-is-a-host-and-a-folder.completed.md`](RECORD/2026-10-27.a-project-is-a-host-and-a-folder.completed.md).

### A luu linked by key, over SSH: the online page as a way into one at home

**One SSH connection, opened by whichever side can dial**, which is the one
behind NAT: the luu at home dials the online one, the way intergate's client
dials intergate. `russh` (with `ring`, no OpenSSL) on both ends.

```sh
luu link add https://luu.example.com --name casa   # at home: pins its key
luu user key add ana@example.com "$(luu link key)"  # online, or Account → Keys
```

- **Keys, like ssh.** Every luu has `<state>/id_ed25519`; a server that accepts
  links has `ssh_host_ed25519_key`. Both are OpenSSH ed25519 keys made from
  `/dev/urandom`, `0600`, with their mode checked. A server with users keeps
  each user's public keys in `auth.db` (schema 3), and a key belongs to one
  user. A suspended or removed user's key lets nothing in, and a sweep every
  30 s closes a link whose key left its account.
- **The server's key is pinned from its page, over HTTPS.**
  `GET /api/link.json` says where to dial (`[server] ssh`, or `ssh-public`) and
  the key to expect, so the trust is the certificate's on the address that was
  typed. A handshake with any other key is refused.
- **`[server] ssh`** is where links are accepted: `0.0.0.0:2222` by default
  from `luu config server`, and read only on a server with users. Its own
  port, because an Ingress or Caddy carries HTTP only. The chart gives it a
  Service, and compose publishes it.
  **Read when `serve` starts, or started later from Remote access** (*Take
  links*, `POST /api/peers/listen`), which binds it at once and writes the
  table; once listening, the port stays for the life of `serve`, since moving
  it would drop every link
  ([`RECORD/2026-11-09.a-linked-request-moves-the-engine.completed.md`](RECORD/2026-11-09.a-linked-request-moves-the-engine.completed.md)).
- **The online side.** A key's `tcpip-forward` registers its user and its
  name (the SSH user), and a newer link with the same pair replaces the older
  at once. `/h/<name>/api/*` and `/h/<name>/ws*` go over one
  `forwarded-tcpip` channel per request, HTTP/1.1 through `hyper`. They are
  for that user only: anyone else gets the 404 a missing one gets.
  `/api/hosts` lists a user's linked luus.
- **The dialing side.** `[peer.<name>]` holds `url`, `ssh`, `host-key`,
  `name`, `dial` and `may`. `luu serve` dials each peer:
  - the wait starts at 1 s and doubles up to 30 s, and goes back to 1 s once
    a connection has lasted a minute;
  - a refusal is retried every 30 s, so a link follows by itself once its key
    is added on the other side;
  - a keepalive goes every 30 s.
- **A channel is served by this luu's own router behind a peer gate, never as
  loopback.** `may` is `sessions` (by default: every read, and a session's
  writes), `terminal` and `settings`. Remote access, logins and
  `/h/*` are never a peer's. Past the gate the request is made to look like
  this machine's own page, so every check below it reads it as it already
  knows how.
- **Settings → Remote access.** On a luu with no users it holds the peers:
  - add one by its page's address;
  - see each one's state;
  - switch `dial` and `may`;
  - unlink;
  - copy this luu's key.

  It is written from this machine only. On a server with users it holds
  your linked luus (*Open* goes to `/h/<name>/`) and your keys. A link to
  `/?add-key=<key>&name=<name>` opens it with the key filled in, and the
  first-run folder picker waits for the next visit.

**Providers across luus, by name.** A provider one luu offers is chosen on the
other as `<provider>@<peer>`, while the link is up: `gpu@casa` online,
`claude@online` at home. Nothing is written for it, and a profile with that
exact name wins.

- **The key and the engine stay where they are.** The offering luu serves
  `GET /api/infer` (what it offers: backend, model, window, transport),
  `GET /api/infer/<p>/models`, and `/api/infer/<p>/to/<path>`, which passes a
  request to that provider's own URL with its engine started and its key added.
  **The engine is started on the model the request names**, as a session's
  choice moves it at home: a catalog reference for llama.cpp and mlx, a Strata
  id for Strata, and one the profile has not switched off; anything else
  leaves it on the table's model.
- **It offers everything a session there can use**, less a provider with
  `offer = false`: a switch in Remote access at home, the file on a server.
- **Who reaches it.**
  - At home, `/api/infer` is `sessions` behind the peer gate.
  - Online, a linked luu's own `direct-tcpip` channels reach a router with
    `/api/infer` and nothing else, as the key's user.
  - A user's linked providers are that user's only.
- **A backend reaches it through a unix socket**, never a port on loopback:
  - `<state>/sockets/links-<pid>.sock`, `0600` in a `0700` folder (a
    folder under the temp dir when that path is too long for a socket);
  - the three backends take its client (`with_http`) and are otherwise
    unchanged;
  - it carries `/via/<owner>/<mark>/<peer>/api/infer/…` and nothing else
    over that peer's link.

  `<mark>` signs the path for its owner with a secret that never leaves
  the process. A session's commands run as luu's user and could connect to
  the socket, since Landlock does not hold `connect` on one, but without the
  secret they cannot write another owner's path.
- **The rule that keeps a server's prompts on the machine** (*a token says
  who may reach the port*) does not reach a provider through the user's own
  link: the link is theirs, and choosing it per session is typing it.

**A luu without users accepts links too**, and that is what replaced
`[host.*]` and its token:
- `[server] ssh` is read on it as well. Who may link is a `[peer.<name>]`
  with `key = "ssh-ed25519 …"`, written by `luu link allow <name> <key>` or
  Remote access's *Let luus link to this one*, from this machine only. The
  link is known by that table's name, and the table's `may` says what it may
  do here.
- **Either side opens the other's page under `/h/<name>/`.** The dialling
  side does it over `direct-tcpip` channels, which the accepting side answers
  with its whole router behind the peer gate. The accepting side does it over
  `forwarded-tcpip`, as an online server does. On both, `/h/*` is this
  machine's own page's only (`hosts_allowed`).
- **Providers cross on these links too**, both ways.
- `/api/link.json` gives the address from the request's own `Host` when
  there is no `ssh-public` and no origin.
- The project modal lists the linked luus, and *Link a luu* opens Remote
  access.
- **`[host.*]` is gone** (2026-11-09): a `config.toml` that still has one is
  refused like any unknown table.

**What a link trusts:** the online server ends TLS for the browser and holds
the connection, so it sees what crosses it. See
[`RECORD/2026-11-03.one-luu-to-another-over-ssh.completed.md`](RECORD/2026-11-03.one-luu-to-another-over-ssh.completed.md).

## Suggested work order

1. `agent-core`: base types (`Task`, `Context`, `Tool`, `SandboxPolicy`) + inference backend (Ollama/llama.cpp). *Done.*
2. Context manager (the differentiating piece) working in plain CLI, without a container — to measure and iterate on performance quickly. *History, the budget, whole-turn eviction, block eviction, compaction on task boundaries and the repository map exist; eviction is recorded rather than only applied, and prefix reuse is measured per turn. The reference graph and the ranking exist and are **off by default**: measured against the path-order baseline on this tree they hold two files where the alphabet holds five, because rank order leads with the big central files and the fill rule stops at the first that does not fit. So what is left of the step is the same item with a sharper question — ranking and the fill rule are one decision, not two, and the corpus that would settle them has to be built first, because the existing one defines its control group as "the files a path-ordered map holds". See [`RECORD/2026-09-02.ranking-the-map.completed.md`](RECORD/2026-09-02.ranking-the-map.completed.md).*
3. Agent protocol + `luu serve` + debug web client — early, because it is the instrument used to
   measure step 2. *Done.*
4. Path/command sandbox — in-process checks, then the kernel holding subprocesses. *Done; see the section above. What is still open is per-task policy, which waits on tasks.*
5. Container packaging (level 3), with the level-2 restrictions still applied inside it.
   *The development posture is built and verified live — the worker, the seam,
   the runtime layer, the image, and Landlock ABI v8 active inside Docker
   Desktop on macOS ([`RECORD/2026-09-03.the-container-observed.completed.md`](RECORD/2026-09-03.the-container-observed.completed.md)).
   What is left of the step is the narrowing: egress through the host, and
   `network` per plan. It no longer blocks the exit-code rung or the gate probe's
   command prompts on macOS.*
6. ~~VSCode extension last, once the core is stable — it reuses the protocol from step 3.~~
   Out of the MVP since 2026-10-30, with `luu stdio`; see [`RECORD/2026-10-30.no-editor-in-the-mvp.completed.md`](RECORD/2026-10-30.no-editor-in-the-mvp.completed.md).

The six steps are the *shape* of the work and have not changed. What is being
built next, in what order, and what blocks what is a separate question with a
separate answer: [`ROADMAP/`](ROADMAP/), latest revision. **Federation is
closed**, and the two pieces of it that were built stay because neither was about
moving a session: the wire says its version, so two `luu` builds refuse each
other out loud rather than by misparsing, and an approval is signed with a key no
relay holds, so *who approved* is answered where a bearer token only answers who
could reach the port. Transfer, the probe and the portal are decided against —
see the section above and
[`RECORD/2026-09-04.sessions-stay-home.completed.md`](RECORD/2026-09-04.sessions-stay-home.completed.md);
the argument they were measured against is
[`RECORD/2026-08-31.the-portal-and-the-gate.completed.md`](RECORD/2026-08-31.the-portal-and-the-gate.completed.md).

## Getting it onto a machine

```sh
curl -fsSL https://jgermade.github.io/luu/setup.sh | sh   # asks: install, update, reinstall, uninstall
curl -fsSL https://jgermade.github.io/luu/setup.sh | sh -s -- install | reinstall | uninstall [--purge]
```

One binary from a GitHub release — Linux x86_64 and arm64 (glibc ≥ 2.34), macOS
Apple Silicon and Intel — into `~/.local/bin`, with no root and no shell profile
edited. With no command on a terminal the script *asks* what to do, offering
reinstall and uninstall only when it finds a binary in the install directory;
with no terminal to ask on it installs, so the one line is still an install in a
script. The download is checked against the release's `SHA256SUMS` (or GitHub's
asset digest, for a release older than that file), run once from a temporary
directory, and only then renamed over the old one. `uninstall` keeps the state
directory; `--purge` deletes it after asking, and without a terminal the answer is
no. The landing page shows the one line and nothing else, because the script now
says the rest. The script and the landing that shows it are `pages/`, the root of
GitHub Pages; the replay of recorded sessions is under `demo/`, and the default theme's demo — the
styleguide — under `theme/default/`, where the app serves it, with `styleguide/` redirecting to it and
linked from the landing's foot, and its header from 720px (see [`RECORD/2026-12-15.the-styleguide-on-pages.completed.md`](RECORD/2026-12-15.the-styleguide-on-pages.completed.md)). The landing says each thing in an
inline SVG drawing and a line rather than a paragraph, opens on `luu serve` drawn in HTML playing one
job (illustrated, and captioned so), and has auto, light and dark themes kept under the web UI's own
`luu.theme`. See
[`RECORD/2026-10-23.an-installer-and-a-landing.completed.md`](RECORD/2026-10-23.an-installer-and-a-landing.completed.md)
and [`RECORD/2026-10-27.a-landing-that-looks-like-an-agent.completed.md`](RECORD/2026-10-27.a-landing-that-looks-like-an-agent.completed.md).

## Naming

- Project name: **luu**. One name — the crate, the binary, the policy files
  (`luu.toml`, `luu.container.toml`), the container image (`luu-worker`) and the
  repository all say it, so there is nothing to keep in sync.
- It used to be **Loude** with `luu` as a CLI alias, installed as two `[[bin]]`
  entries over one `main`. The alias won: everything a person typed was already
  `luu`, and the old name survived only in the places nobody types — a title, a
  second binary, an image tag, a string inside a signature. A second name that
  appears only where you do not type it is drift, not an alias, so it is gone.
  See [`RECORD/2026-09-04.the-name-and-the-config-dir.completed.md`](RECORD/2026-09-04.the-name-and-the-config-dir.completed.md).
- `RECORD/` still says *Loude* wherever it was written before that date, and its
  links to this file still point at `loude-design.md`. It is append-only: a
  record is what was believed on the day it was written, and repairing the links
  would erase the only evidence that the name ever moved.

## Open questions / next steps

- **`limits` is the last thing in the sandbox a plan cannot narrow.** `files`,
  `writes`, `commands`, `network`, `egress` and now `enforcement` are all
  per-job; what a child may *spend* is still decided once, in `luu.toml`, and a
  plan has no words for a number of seconds or megabytes. Whether it should is
  the open half of
  [`RECORD/2026-09-01.what-the-audit-left.completed.md`](RECORD/2026-09-01.what-the-audit-left.completed.md).
- **The debug UI's gate exposes none of the three narrowing fields.** `network`,
  `egress` and `enforcement` are on the protocol and reachable from a script and
  from any client; the approve button sends files, writes, commands and
  `closes_on`. A UI gap rather than a protocol one, and the same gap for all
  three.
- **A sandbox does not remember which authority *set* its enforcement**, only
  which one is holding the child. A denial inside a job says the job, which is
  true and is not the same as saying the plan is where the value came from.
- **`Sandbox::new` canonicalizes its roots once, at startup**, before any model
  has said anything — so a granted root that is itself a symlink is resolved
  once and trusted afterwards. And `run_command`'s `cwd` is checked and then
  handed to a child as a path; the child is held by Landlock where Landlock
  exists, and where it does not this is the same window one process out.
- **`Sandbox::check_path` still canonicalizes inline**, which is the last
  filesystem call in a turn that a deadline cannot abandon. One bounded syscall
  on a path rather than a read of unknown length, so it is a much smaller window
  than the one the loop's clock closed — and it is the same kind of window.
  `openat2(RESOLVE_BENEATH)` touches that code anyway. Nor does anything bound
  the blocking pool: enough abandoned reads in one session and there are no
  slots left for the ones that would answer.
- Whether `writes` should also bound `run_command`: a child can write whatever
  the task's roots allow, and a plan's `commands` list says nothing about paths.
  Narrower than it was — the child is held to the *task's* roots now — but a
  command is still the widest thing a plan can ask for.
- Who else may close a task: **exit codes are in** — a plan's `closes_on`, matched
  whole, on an exit of 0, and every close says which authority folded it. Tests
  as a distinct rung, and then the judge in shadow mode, are still ahead. Nothing
  counts the two authorities against each other yet, which wants closed tasks in
  quantity and therefore the store.
- Design the concrete GBNF grammar to force valid tool calls with the target model
  (Qwen2.5-Coder), replacing the text parse.
- The CLI has no gate: `luu chat "prompt"` runs one turn with the policy file as
  the standing approval, because a one-shot has no human loop to gate. Whether it
  should grow one, or stay the scripted/one-shot surface it is, is open. It has
  no approver either, for the same reason: its jobs are `approved_by: operator`.
- **Nothing rotates or revokes an approval key.** A compromised one is removed by
  editing `luu.toml` and restarting — the same shape as everything else that file
  decides, and not enough once the fleet is more than the boxes in one room.
- **Nothing signs a *recording*.** A signed approval can be re-verified out of the
  record stream, but a reader that dropped lines is not detected by that. There
  is no relay now, and `luu export` still writes files that travel.
