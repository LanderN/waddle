# ADR-0005: The owner's todo list and bots' scheduled prompts

Status: accepted.

## Context

A bot keeps the owner's open work: it reads the sessions and the state of their merge requests
and issues, adds what a session left open, and closes what is done. It needs a list it and other
agents can write, a pane where the owner sees and sorts that list, and a way to start a review on
a schedule (every weekday morning) without the owner asking. Paddock already calls work folders
"tasks", so the list's items are todos.

## Decision

- The list is `todos.json` in Paddock's state folder, on the machine running `paddock serve`. Its
  items have the field names of the list Paseo's Tasks plugin kept, so that file copies over as it
  is.
- Agents use `paddock todo list|add|update|close`, which prints JSON. A CLI works the same for
  Claude, Antigravity and Codex without per-agent tool or MCP configuration, as `paddock split` and
  `paddock ls` do. The CLI writes the file itself, under a `flock`, and then tells a running server
  over `paddock.sock` to reload it; so agents can keep the list while no server runs, and the
  server's own writes (the pane's check mark and drag) go through the same lock.
- A bridge on another machine refuses `paddock todo`: its writes would land in a file no server
  shows.
- The Todos pane is a pane content like a chat or terminal, so it splits, moves and closes like
  them and works in the web client.
- A bot's scheduled prompts live in `schedule.toml` in its folder, so they move with the bot. The
  server reads them each minute and sends the prompts due for a bot as one message, through the
  same path as the owner's messages (`paddock_queue` to a running bot, a first message to start
  one). Minutes a slow read held up are checked late; a gap of more than five minutes (the server
  down, a suspend) is not caught up.
- The Automations pane is a pane content like the Todos pane and lists every bot's scheduled
  prompts. The server sends them (`automations` in the snapshot, `AutomationsChanged`) from the
  same minute read that sends due prompts, plus one read at start, so the list costs no extra file
  reads and covers bots on remote machines. Each carries the cron line in plain words (or as
  written) and the next run in seconds since the epoch, both from `schedules.rs`; the client
  formats the next run in its own local time. The pane is read-only.
- Cron lines are matched by a small parser in `schedules.rs` rather than a cron crate, which would
  bring a date-time library for five fields matched against `localtime_r`.

## Consequences

- An agent in a sandbox that cannot write the state folder cannot change the list.
- A server that was down at a scheduled minute skips that run; the owner asks the bot instead.
- A change to `schedule.toml` shows in the Automations pane at the next minute, not at once. A bot
  whose file doesn't parse drops out of the list until it does; the error shows in the window.
- The plain-words schedule is in the server's local time, the next run in the client's; they differ
  for a web client in another time zone.
- Link states cost one `glab api graphql` call per GitLab host and one Linear query every
  2 minutes, whatever the number of todos.
