# ADR-0008: Task automations: a new task each run

Status: accepted.

## Context

A bot's scheduled prompt (ADR-0005) continues the bot's one chat. Work that should start fresh
each time, in its own worktree, such as a weekly dependency bump or a flaky-test hunt, piles up in
that chat instead and has no branch of its own. The owner wants automations whose every run is a
new task, next to the bots' scheduled prompts in the Automations pane.

## Decision

- Bots' scheduled prompts stay as they are, in `schedule.toml`, and keep their behaviour.
- A task automation is one file, `automations/<name>.toml` in the config folder: `cron`, `prompt`,
  `project` (a local repo), and optional `agent`, `model`, `effort`, `cleanup_days` (default 7) and
  `notes`. The file's name is the automation's name and doesn't change once made. The editor saves
  it with `toml_edit`, rewriting only the fields that changed, and refuses when the file no longer
  holds what the list read, as the bots' editor does.
- Its runs are lines in `automations/<name>/runs.jsonl` in the state folder: time, task folder,
  outcome (`started`, `skipped`, `done`, `failed`, `needs-you`), and a note. A line is rewritten as
  its outcome changes, so a run stays one line.
- A run makes a task as `waddle task new` does, but named without the planner:
  `auto-<name>-<yyyymmdd-hhmm>`, titled `<name> · <d Mon>` through `.title`, with a worktree of the
  project in `~/.worktrees/<task-slug>/<repo>` on the branch `auto/<name>-<yyyymmdd-hhmm>`, and one
  chat whose first message is a short note on what the run may do, then the prompt. No tab opens
  for it; it waits in the sidebar with a line naming its automation.
- The server checks the files every minute and runs an automation once for the latest minute its
  cron line matched since its last run or since the file was written: a server that was down or
  asleep runs it once on wake, not once per missed minute.
- A run whose previous one still works or waits on the owner is skipped and logged as skipped.
- A run's outcome follows its chat's status. A failed run notifies, a run waiting on the owner
  notifies as any chat does, and a clean finish only gets its unread dot.
- A done run older than `cleanup_days` is removed through *Remove task*, once. One that refuses
  stays, with the reason in its log line, and isn't retried.
- Only the server's own machine runs task automations, with its own projects.

## Consequences

- An automation can't be renamed or switched between the two kinds from the editor; the owner
  renames or moves the files.
- Each run leaves its `auto/…` branch in the project after cleanup, as *Remove task* leaves
  branches.
- A server that was down at a bot's scheduled minute still skips that run (ADR-0005); a task
  automation runs late instead.
- Statuses come from hc, so a server just started settles outcomes and starts due runs at the
  first minute after hc has listed its terminals.
