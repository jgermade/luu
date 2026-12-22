// @ts-check
/// What to change in a list so that a refused call is not refused the next
/// time: the way out a refusal carries, outside the conversation. Row 51; see
/// `RECORD/2026-12-22.add-to-the-policy.completed.md`.
///
/// **Only where a list is the reason.** A person's no, a plan that did not
/// name the program, the draft's floor and a kernel that cannot hold a child
/// are refusals no list changes, and offering one there sends a person to
/// edit the wrong thing. The verdict's own words, in `sandbox/mod.rs`, are
/// how the last three are told apart.

const NOT_LISTED = /no commands are allowed by|is not in commands/
const NO_ACCESS = /^no rule grants|does not grant/
const BY_PLAN = "the approved plan for job"
/// `run_command`'s program aside, what `install` runs: `tools::install::APT`.
const APT = "apt-get"
/// The name a session records for a list nobody chose — `policies::EMPTY`.
const EMPTY = "(empty)"

/// `path` as written by the model, without `.` and `..`, absolute.
function absolute(path, base) {
  const parts = []
  for (const part of (path.startsWith("/") ? path : `${base}/${path}`).split("/")) {
    if (!part || part === ".") continue
    if (part === "..") parts.pop()
    else parts.push(part)
  }
  return `/${parts.join("/")}`
}

/// `{ kind, list, op, zone, entry, label }`, or `null` where no list is the
/// answer. `list` is the session's own list of that axis, `null` for the empty
/// one. `op` is `add` to `allow`, or `drop` from `deny`: what is in neither
/// zone is asked, so lifting a deny does not allow anything by itself.
export function policyFix(call, lists, base) {
  const verdict = call?.verdict
  if (!lists?.composed || !verdict || verdict.allowed) return null
  // A person said no, now or for the session: there is nothing to fix.
  if (call.asked === false || call.grant === "session") return null
  const rule = verdict.rule || ""
  const args = call.arguments || {}
  const named = kind => lists[kind].name === EMPTY ? null : lists[kind].name

  if (call.name === "run_command" || call.name === "install") {
    const program = call.name === "install" ? APT
      : Array.isArray(args.argv) ? String(args.argv[0] ?? "") : ""
    if (!program || /[\s/]/.test(program) || !NOT_LISTED.test(rule)) return null
    const at = { kind: "shell", list: named("shell"), entry: program, label: program }
    if ((lists.shell.deny || []).includes(program)) return { ...at, op: "drop", zone: "deny" }
    if ((lists.shell.allow || []).includes(program) || rule.includes(BY_PLAN)) return null
    return { ...at, op: "add", zone: "allow" }
  }

  // Inside the folder every session reads, and a write is asked or the
  // plan's: only a path outside it wants a rule.
  if (typeof args.path !== "string" || !args.path || !base || !NO_ACCESS.test(rule)) return null
  if (args.path.startsWith("~")) return null
  const path = absolute(args.path, base)
  if (path === base || path.startsWith(`${base}/`)) return null
  const access = call.name === "write_file" || call.name === "edit_file" ? "read-write" : "read"
  const enough = (lists.files.allow || []).some(held => {
    const root = absolute(held.path, base)
    const covers = root === "/" || path === root || path.startsWith(`${root}/`)
    return covers && (access === "read" || held.access === "read-write")
  })
  if (enough) return null
  return {
    kind: "files", list: named("files"), op: "add", zone: "allow",
    entry: { path, access }, label: path,
  }
}
