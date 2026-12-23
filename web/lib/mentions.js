// @ts-check
/// `@file` in a prompt: the files offered while one is typed, and the ones a
/// prompt names, which go with it. The same rules as the terminal's
/// (`crates/luu/src/code/files.rs`). See `RECORD/2026-12-22.luu-code.WIP.md`.

import { $reactive } from "@web/vendor/jq79.js"
import { apiHeaders } from "./store.js"

/// What the server keeps of one file, as of a tool's output
/// (`MAX_OUTPUT_BYTES`).
const SENT_BYTES = 8 * 1024
const OFFERED = 6

export const mentions = $reactive({
  /// `[{ path, bytes }]`, or `null` until a prompt has an `@`.
  files: null,
})

/** @type {Promise<void> | null} */
let asking = null

/// The folder's files, asked for once a prompt. A server that has none to give
/// leaves an `@` a character like any other.
export function loadFiles() {
  if (asking) return asking
  const mine = (async () => {
    let files = []
    try {
      const answer = await fetch("./api/workspace/files", { headers: apiHeaders() })
      if (answer.ok) files = await answer.json()
    } catch {
      // The socket says that the server went.
    }
    // Unless it was forgotten on the way: it may be another folder's.
    if (asking === mine || !mentions.files) mentions.files = files
  })()
  asking = mine
  return mine
}

/// Asked again at the next `@`: a turn makes files, and another session may be
/// in another folder. What is known stays, for the lines already drawn.
export function forgetFiles() {
  asking = null
}

/// The `@` being typed at `caret`: where it is and what follows it.
export function mentionAt(text, caret) {
  const from = text.slice(0, caret).search(/\S*$/)
  // In the middle of a word it is being moved over, not typed.
  if (text[from] !== "@" || caret === from || /\S/.test(text[caret] ?? " ")) return null
  return { from, typed: text.slice(from + 1, caret) }
}

/// The likeliest first: by the name's beginning, then anywhere in it, then
/// anywhere in the path.
export function matching(files, typed) {
  const wanted = typed.toLowerCase()
  const found = []
  for (const file of files || []) {
    const path = file.path.toLowerCase()
    const name = path.slice(path.lastIndexOf("/") + 1)
    const rank = name.startsWith(wanted) || path.startsWith(wanted) ? 0
      : name.includes(wanted) ? 1
      : path.includes(wanted) ? 2 : -1
    if (rank >= 0) found.push({ file, rank, depth: path.split("/").length })
  }
  found.sort((a, b) => a.rank - b.rank || a.depth - b.depth
    || a.file.path.length - b.file.path.length || (a.file.path < b.file.path ? -1 : 1))
  return found.slice(0, OFFERED).map(one => one.file)
}

/// How a path is written in a prompt.
export const written = path => (/\s/.test(path) ? `@"${path}"` : `@${path}`)

/// The files `text` names, as the server is asked for them. Only ones that are
/// there: `@property` is a word, and stays one. `also` are paths known some
/// other way, a file git ignores but somebody opened.
export function named(text, also = []) {
  const known = new Set([...(mentions.files || []).map(file => file.path), ...also])
  const isFile = spec => known.has(spec) || known.has(spec.replace(/:\d+-\d+$/, ""))
  const found = new Set()
  for (const [, , quoted, bare] of text.matchAll(/(^|[\s([{"'])@(?:"([^"]*)"?|(\S+))/g)) {
    const spec = quoted ?? (isFile(bare) ? bare : bare.replace(/[.,;:!?)\]}'"]+$/, ""))
    if (isFile(spec)) found.add(spec)
  }
  return [...found]
}

/// Said beside a file the server will cut, and nothing beside one it will not.
export function cutNote(spec) {
  const file = (mentions.files || []).find(one => one.path === spec)
  if (!file || file.bytes <= SENT_BYTES) return ""
  return `the first ${SENT_BYTES / 1024} KB of ${Math.floor(file.bytes / 1024)}`
}
