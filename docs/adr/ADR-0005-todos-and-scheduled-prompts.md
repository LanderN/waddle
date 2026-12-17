# ADR-0005: The owner's todo list and bots' scheduled prompts

Status: accepted.

## Context

A bot keeps the owner's open work: it reads the sessions and the state of their merge requests
and issues, adds what a session left open, and closes what is done. It needs a list it and other
agents can write, a pane where the owner sees and sorts that list, and a way to start a review on
a schedule (every weekday morning) without the owner asking. Waddle already calls work folders
"tasks", so the list's items are todos.

## Decision

- The list is `todos.json` in Waddle's state folder, on the machine running `waddle serve`. Its
  items have the field names of the list Paseo's Tasks plugin kept, so that file copies over as it
  is.
- Agents use `waddle todo list|add|update|close`, which prints JSON. A CLI works the same for
  Claude, Antigravity and Codex without per-agent tool or MCP configuration, as `waddle split` and
  `waddle ls` do. The CLI writes the file itself, under a `flock`, and then tells a running server
  over `waddle.sock` to reload it; so agents can keep the list while no server runs, and the
  server's own writes (the pane's status changes) go through the same lock.
- A bridge on another machine refuses `waddle todo`: its writes would land in a file no server
  shows.
- The Todos pane is a pane content like a chat or terminal, so it splits, moves and closes like
  them and works in the web client.
- A bot's scheduled prompts live in `schedule.toml` in its folder, so they move with the bot. The
  server reads them each minute and sends the prompts due for a bot as one message, through the
  same path as the owner's messages (`waddle_queue` to a running bot, a first message to start
  one). Minutes a slow read held up are checked late; a gap of more than five minutes (the server
  down, a suspend) is not caught up.
- The Automations pane is a pane content like the Todos pane and lists every bot's scheduled
  prompts. The server sends them (`automations` in the snapshot, `AutomationsChanged`) from the
  same minute read that sends due prompts, plus one read at start, so the list costs no extra file
  reads and covers bots on remote machines. Each carries the cron line in plain words (or as
  written) and the next run in seconds since the epoch, both from `schedules.rs`; the client
  formats the next run in its own local time. The pane edits a run's cron line and prompt but
  doesn't add or remove runs. Its editor asks the server to read the cron line as it is typed
  (`CheckCron`), since the parser and `localtime_r` live in the server, and saves with
  `SaveAutomation`, which names the run by its index in the file plus the cron line and prompt it
  was read with: the server rewrites that one run with `toml_edit`, keeping the rest of the file,
  through `machine::write` for a remote bot, and refuses when the run no longer matches.
- Cron lines are matched by a small parser in `schedules.rs` rather than a cron crate, which would
  bring a date-time library for five fields matched against `localtime_r`.

## Consequences

- An agent in a sandbox that cannot write the state folder cannot change the list.
- A server that was down at a scheduled minute skips that run; the owner asks the bot instead.
- A change to `schedule.toml` made outside Waddle shows in the Automations pane at the next minute,
  not at once; a save from the editor shows at once. A bot
  whose file doesn't parse drops out of the list until it does; the error shows in the window.
- The plain-words schedule is in the server's local time, the next run in the client's; they differ
  for a web client in another time zone.
- Link states cost one `glab api graphql` call per GitLab host and one Linear query every
  2 minutes, whatever the number of todos.
