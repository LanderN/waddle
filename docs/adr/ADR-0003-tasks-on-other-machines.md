# ADR-0003: Tasks on other machines

Status: accepted.

## Context

hc reaches other machines (`hc machine add`): `hc ls` and `hc events` include their terminals as
`<machine>/t7`, and `hc run`, `hc exec`, `file.read`, `file.write` and `doc.*` take the machine to
act on. Paddock read its tasks, transcripts and first messages from this machine's disk, and
`paddock split` reached the window over a local socket.

## Decision

- A whole task lives on one machine: its folder `~/.paddock/tasks/<task-slug>/` there, its
  worktrees, chats and terminals. New task picks the machine; the sidebar tags a task with its
  machine.
- A path on another machine is written `<machine>:<path>` wherever Paddock keys by folder
  (sessions, tabs, the sidebar, terminals' working directories), and taken apart where Paddock calls
  hc. Local paths are absolute, so the two never mix.
- Each machine runs `paddock` from hc's `PATH` there, built by the owner for that machine. Its
  bridge runs chats as here, and `paddock remote …` (through `hc exec`) does what Paddock does on
  disk here: list the task folders, links and installed agents, make and remove a task, look up merge requests with
  that machine's `git`, `glab` and `gh`.
- Paddock reads a remote transcript through hc's `file.read`, whole lines at a time, twice a second,
  and writes first messages and large messages there with `hc file write`.
- `paddock split` on another machine adds the split to the hc document `paddock-splits` there.
  Paddock hears the document change as an hc event, places the splits and clears the document.

## Consequences

- Every machine needs a `paddock` as new as the window's; a missing or failing one shows as an error
  and that machine's tasks are not listed.
- Bots stay on this machine.
- A split made while Paddock could not hear the machine is dropped when the machine is next listed,
  as one made while Paddock is closed here.
