# ADR-0007: Time tracking through the MetroGnome desktop app

Status: accepted.

## Context

The owner books time on issues and fixed tasks in MetroGnome. The sidebar shows the tasks and bots
the time belongs to, so starting and stopping the timer from there saves a trip to the tracker. The
MetroGnome desktop app serves a local HTTP API for its browser extension.

## Decision

- Waddle uses that API as the extension does: `http://127.0.0.1:19783`, with the app's bearer token.
  An external tracker command was dropped: there is one tracker, and its login and issue lookup
  already live in the desktop app.
- *Pair* in Settings posts to `/pair`, which has the MetroGnome character ask the owner, and polls
  for the answer, which carries the token once. Waddle never reads the token file the app keeps: the
  owner's click is the consent. The token is kept in `metrognome-token` in the state folder (mode
  0600) and goes to no client and no log. *Unpair* deletes it, and so does a 401 from the app.
  Without a token, no timer appears anywhere.
- `waddle serve` is the API's only client, so the web client works the same and every window agrees.
  It asks `/tracking/status` every 5 s and right after each start or stop, off the state lock, and
  sends a change to every client (`timer` and `timer_pairing` in the snapshot, `TimerChanged`). The
  app answers that from memory, but one call at a time: a status that times out behind another
  client's start or stop keeps the last state. An app that isn't running or isn't signed in shows as
  such in the strip in place of the timer.
- Clients ask with `StartTimer`, `StopTimer`, `PairTimer` and `UnpairTimer`. A failure shows in the
  window that asked.
- A target that is an issue key starts as `ticketId`, any other label (`Support`) as `fixedTask`, a
  fixed task's name. Waddle compares targets ignoring case.
- A task's target is its hand-set issue (`.issue` in the task folder, set by `waddle task issue` or
  the card's popup), else the key its slug starts with, else the issue key one of its branches
  starts with after the type prefix (`feature/cor-1616-…` → `COR-1616`). The slug's key comes first
  because it names the issue the task was made for; a branch can be another issue's work the task
  picks up (a rebase, a review), and the card's title shows the slug's key. A branch or slug key
  counts only when its team is one of Linear's team keys, so a merge request number (`mr-3434-…`) is
  not taken for an issue. The server fetches the team keys from Linear with the API key it already
  reads for todo links, at start and hourly, and sends them to clients with the workspace's URL key
  for issue links (`issue_teams` and `linear_url_key` in the snapshot, `IssueTeamsChanged`);
  MetroGnome's API doesn't list them. Without the list (no API key, Linear unreachable) any
  `<letters>-<digits>` counts. A hand-set issue is accepted whatever its team. Clients work the
  target out from what they already have (branches from the review lines, the slug, the team keys),
  so only the hand-set issue travels in `TaskInfo`. Hand-set issues are kept for tasks on this
  machine only.
- A bot's target is the first line of a `timer` file in its folder, read like its `subtitle`.
