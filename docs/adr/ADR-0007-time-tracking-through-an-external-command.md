# ADR-0007: Time tracking through an external command

Status: accepted.

## Context

The owner books time on issues and fixed tasks in a time tracker. The sidebar shows the tasks and
bots the time belongs to, so starting and stopping the tracker's timer from there saves a trip to
the tracker. Trackers differ, and Waddle should not carry one tracker's API, login or issue
lookup.

## Decision

- Waddle talks to the tracker through one command, `timer_command` in `settings.json`: an argv
  prefix (an argument's leading `~/` is the home folder) to which Waddle appends `start <target>`,
  `stop` or `current`. `current` prints one line of JSON, `{"target":"COR-1631","since":"<RFC 3339
  time>"}` or `{"target":null}`. A running timer may carry optional fields for display: `title`,
  `project`, `labels` (`[{"name","color":"#rrggbb"}]`) and `links` (`[{"text","url"}]`). Waddle
  shows them as given (the title beside the target in the strip, everything in the strip's
  popover, links opened in the browser) and a tracker that prints none still works; malformed
  optional fields are dropped together, keeping the target and start. A non-zero exit is an error whose message is the last line of
  stderr. A target is an opaque label (an issue key, or a name like `Support`); Waddle compares
  targets ignoring case and never interprets them otherwise. A small script adapts any tracker to
  this contract.
- Without `timer_command`, no timer appears anywhere. The server reads the setting on every run,
  so adding or changing it needs no restart.
- `waddle serve` owns the timer state: it runs `current` every 60 s and right after each `start`
  or `stop` it ran, off the state lock, and sends the result to every client (`timer` in the
  snapshot, `TimerChanged`). Clients ask with `StartTimer` and `StopTimer` and never run the
  command themselves, so the web client works the same and every window agrees. A failed
  `current` keeps the last state and is only logged; a failed `start` or `stop` shows its message
  as an error in the window that asked.
- A task's target is its hand-set issue (`.issue` in the task folder, set by `waddle task issue`
  or the card's popup), else the key its slug starts with, else the issue key one of its branches
  starts with after the type prefix (`feature/cor-1616-…` → `COR-1616`). The slug's key comes
  first because it names the issue the task was made for; a branch can be another issue's work
  the task picks up (a rebase, a review), and the card's title shows the slug's key. A branch or slug key
  counts only when its team is one of Linear's team keys, so a merge request number
  (`mr-3434-…`) is not taken for an issue. The server fetches the team keys from Linear with the
  API key it already reads for todo links, at start and hourly, and sends them to clients
  with the workspace's URL key for issue links (`issue_teams` and `linear_url_key` in the
  snapshot, `IssueTeamsChanged`); the tracker command can't list them, and
  its contract stays as it is. Without the list (no API key, Linear unreachable) any
  `<letters>-<digits>` counts. A hand-set issue is accepted whatever its team. Clients work the
  target out from what they already have (branches from the review lines, the slug, the team
  keys), so only the hand-set issue travels in `TaskInfo`. Hand-set issues are kept for tasks on this machine only.
- A bot's target is the first line of a `timer` file in its folder, read like its `subtitle`.
