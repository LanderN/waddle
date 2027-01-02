# Waddle user guide

How Waddle behaves, feature by feature. For installing and running it, see the
[README](../README.md); for how the code is put together, see [AGENTS.md](../AGENTS.md).

Settings named here as `key` live in `~/.config/waddle/settings.json`; most of them are also in
the Settings modal.

## Getting around

Every action is reachable with the mouse: the "⋯" menu of each pane header (or a right-click on
it), the right-click menu of each terminal pane, the right-click menu of the chat transcript, the
right-click menu of each sidebar row (a long press on touch), the buttons at the top of the
sidebar, and the command palette (Search, or `ctrl+shift+p` from anywhere, a text field or
terminal included). Menus and the palette show each action's key on the right. Typing in the
palette also finds every task (by name, repo, branch or issue key), which it opens, and every pane
on any tab (by its title), which it shows.

### Back and forward

The mouse's back and forward buttons (or *Back* / *Forward* in the palette) step through the
panes the window showed, as in a browser. Opening a chat, task, bot, terminal or Todos from the
sidebar, the palette, a notification or a todo, a new chat, pane, shell or tab, a new task or bot,
and `ctrl+b` `n` / `p` / `1`–`9` add a step; clicking between panes of a tab, and what agents
open, do not. Going somewhere new after going back drops the steps ahead, and closed panes are
skipped. Each window keeps its own history (the last 50 steps), in memory.

## Tasks

A task is one piece of work, often across several repos: the folder
`~/.waddle/tasks/<task-slug>/` holding one link per repo it works on, named after the repo, to the
worktree made for it (`~/.worktrees/<task-slug>/<repo>`) or to the repo's main checkout
(`~/dev/<repo>`) (ADR-0002). A second branch of a repo gets its own worktree and link,
`<repo>-<short-branch>`; each link shows as its own row with its branch and MR. Every folder
directly under `~/.waddle/tasks` is a task for as long as it exists. Chats started before tasks
existed are listed under their own folder.

Each task has one view, a tab, split into panes. Clicking a task in the sidebar (or *Open* in its
menu) brings up its tab as it was; a task without one gets a tab showing its most recently active
chat, or a new chat when it has none. `ctrl+b` `n` / `p` step through the tasks in the sidebar's
order and `1`–`9` pick one by its place there. *New pane* in a task's menu (`ctrl+b` `a` in the
task's tab) opens an empty pane there, whose choice opens in the task folder, or in one of its
repos when the focused pane is there; *New chat* and *New terminal* in the command palette open a
chat or a shell directly.

The sidebar's *Shell* button opens a tab of its own, with no task, holding a shell in `~` (when
other machines are connected, it lets you pick this machine or any connected machine, and the
command palette lists each machine too); it is listed under Terminals, and closing the tab ends
the shell. `ctrl+b` `n` / `p` and `1`–`9` skip such tabs. A tab with nothing in it closes once
another opens.

### New task

Describe the task in the composer (Enter makes a new line; `Ctrl+Enter` or the send button creates
it; `+`, `Ctrl+V` or a drop attaches images, sent with the text, as in a chat; a dropped file that
is not an image types its path, and in the browser is refused), pick Claude, Antigravity, or Codex
(remembered as the default for *New chat* and new tasks in `settings.json`), and pick the model,
effort and permission mode (or `Shift+Tab` to step through modes), plus any context projects.

Context projects are a multi-select from the folders `project_roots` lists (set under Project
folders in Settings), or typed `~/…`/`/…` paths; the last picked set is remembered per machine in
`last_projects`. `project_roots` lists parent directories whose depth-1 subfolders populate the
picker (none when unset), along with the git repos directly inside a subfolder that is not a repo
itself (`~/dev/group/repo`); the scan never looks inside a repo. The picker lists the last 10
projects picked in the dialog under Recently used, newest first (`recent_projects` per machine),
then every other project under All projects; the filter applies to both.

The modal closes at once and a row in the sidebar shows the progress while `claude -p`, `agy -p`,
or `codex exec` (falling back to the other CLIs) names it, using the selected project names as
context: a kebab-case slug, starting with the ticket key when the text names one; a slug whose
folder exists gets `-2`, `-3`, …. Waddle then makes `~/.waddle/tasks/<task-slug>/` (saving any
selected projects in `.projects` without pre-linking repos) and opens the task's tab with a chat
there whose first message is the text and images, so the agent starts at once. The agent decides
per repo whether to make a worktree or work in the main checkout, and links the repo into the task
folder either way: its system prompt tells it to link each repo it works on before changing it,
and not to switch the branch of a main checkout another task links or that is not on its default
branch. The sidebar picks the link up within seconds. If naming fails, the row shows why; clicking
it reopens the modal with the text.

### Removing a task

*Remove task…* in a task's menu asks first, then removes the worktrees its links point to under
`~/.worktrees/<task-slug>/` (`git worktree remove --force`, submodules included) and that folder
once empty, then its links and its folder, and then archives its chats and closes its tab. When any
of those worktrees has uncommitted changes, in a submodule too, nothing is removed; when removal
stops, the chats and tab stay. Branches and main checkouts stay as they are. When the folder holds
anything besides its links (a `scratchpad/`, say), it asks before anything is removed: *Move to
trash* moves those to the freedesktop trash and removes the task, *Keep* leaves the task as it is.
A task on another machine is not checked first; its removal stops with what its folder still
holds.

### Task names

A task's name is its slug without a leading `<repo>-` of a repo it links and with its ticket key
(`abc-123-` shows as ABC-123) apart, dashes as spaces and the first letter up, unless the task has
a title (`.title` in the task folder, set with `waddle task title` or *Rename…* in the task menu,
whose dialog clears it when left empty), which shows in its place after the key, or alone when it
starts with the key. The folder and branches keep the slug. A key counts only as described under
[Time tracking](#time-tracking); a click on it opens the issue in Linear.

## Panes

Herdr's keys, behind the `ctrl+b` prefix: `v` / `-` split right / down, `h/j/k/l` (or arrows) move
focus, `x` close the pane, `X` close the task's tab, `a` a new empty pane in the task, `z` zoom
(the focused pane fills the task's view until `z` again or focus moves; the others keep running;
not kept across restarts), `f` fold or open it (see [Folded panes](#folded-panes)), `r` resize mode (`h/j/k/l` move the pane's borders, any other key ends
it), `b` show or hide the sidebar, `1`–`9` the task at that place. While the prefix waits for its
key, a sheet in the window's centre lists every key behind it; the key runs its action and Esc
closes the sheet. In a terminal pane, or a chat showing its CLI, `ctrl+b` `ctrl+b` sends one
`ctrl+b` to the terminal, as in tmux. The `ctrl+b` or resize mode floats over the bottom right of
the panes on desktop.

A pane's header has buttons for split right, split down, keep open, zoom and close beside its "⋯"
menu; in a narrow pane the header's text truncates first, and below a minimum width the buttons fold into
the menu.

A split opens an empty pane, which takes the focus. Every new pane (a split, a chat, subagent or
agent's split opened beside another pane) goes under the pane instead of right of it when the two
would be narrower than a minimum and stacked they would not; likewise right instead of under for a
minimum height. When neither way fits, it goes the way asked.

An empty pane offers Terminal, then Claude, Antigravity and Codex, numbered in that order; the
digit picks one. It opens in that pane: in the folder of the pane it was split from, else the tab's
task folder, else `~`. A Terminal split from a Claude chat on this machine (in Waddle's chat or its
CLI) starts where that chat's Bash commands run now, after any `cd`, if that folder still exists.
A tab with no task offers only Terminal. A new chat belongs to the tab's task and remembers its
agent as the default for *New chat* (the command palette also offers the other agents). Esc closes
the empty pane.

Dragging the border between two panes resizes them. To move a pane, drag the grip that shows at
the top centre of its header on hover: dropped on the centre of another pane the two swap, on an
edge it goes beside that pane on that side, and a preview shows where it lands. Escape, or dropping
outside another pane, cancels; a tab with one pane, or zoomed, has no grip. Clicking a pane focuses
it. Opening a chat or terminal from the sidebar focuses the pane that shows it, else puts it in the
focused pane of its task's tab (beside it when that pane is a terminal). Shell outside any task
opens in `~`.

### Folded panes

Panes side by side or stacked fold like an accordion. In a row a folded pane is a narrow strip with
its name sideways; in a column it is a bar as high as a header, with a terminal's last line of
output at its right end. A column in a row whose panes are all folded is one strip, its panes above
each other, and a fully folded row in a column is one bar.

A click on an open pane's title or arrow folds it, a click anywhere on a folded one opens and
focuses it; `ctrl+b` `f` and Fold pane / Open pane in the pane's menu do the same. Folding gives the
room to the open panes and never opens another. Folding the focused pane focuses the open pane used
last; with none open, keys go to no pane until one opens. Whatever focuses a folded pane opens it:
its sidebar row, the palette, `ctrl+b` `h/j/k/l`.

Panes also fold by themselves when they would get narrower than 300 px or lower than 150 px (a chat:
420 and 220 px, all at 100% zoom): the one used longest ago first, a kept-open pane or a chat last,
the focused one never. They open again, the one used last first, when the window grows or a pane
closes. A pane folded by hand stays folded until it is opened. The header's pin, or Keep open in the
menu, marks a pane to fold last. Folds by hand and pins are kept across restarts and are the same in
every window; panes that folded by themselves are each window's own.

A folded pane doesn't count as seen, so a turn that ends there still marks its chat. Its dot has the
usual status colours, blue also for a terminal's output since it folded and red also for a terminal
that exited with an error. New output opens nothing. A folded terminal keeps its size. Dragging
the border on either side of a folded pane resizes the open panes around it. Tab view and zoom show panes as if none were folded.

### Tab view

On a touch device or in a window too narrow for two panes side by side, when a split in the task's
tab would leave either half below that minimum width or height in the window (each split counted
as halving its space, whatever its border's position; height measured without the on-screen
keyboard), the window shows the tab's panes one at a time.

The shown pane's header title becomes a selector: its title, a chevron, its place among the panes
(`2/4`) and, when another pane needs you or is done, a badge in that status colour. The selector
opens a list of the tab's panes in reading order (icon, title, status), the shown one marked, and
New pane, which splits the shown pane. Tapping a pane shows it full size, a long press or
right-click opens its pane menu, and `ctrl+b` `h/j/k/l` step through the panes.

Which pane shows is the window's own, like zoom: other windows keep their focus. A split, a new
pane or a chat opened from that window shows the new pane; closing the shown pane shows the next
one (the one before when it was the last). A new pane opened from a window in tab view goes where
the last window showing the splits would put it. When the window grows so every split fits, the
panes show as splits again.

### Terminal panes

Any live hc terminal, or a shell a pane started. Closing the pane ends a shell it started; other
terminals keep running. When a terminal's program exits, its pane closes, and so does a pane whose
terminal has already finished when Waddle starts.

- **Selection and clipboard**: drag selects and copies, also into the scrollback when dragged past
  the top or bottom; a double click selects a word, a triple click a line, and shift+click moves
  the selection's end. The selection stays on its text while output scrolls, and typing clears it.
  ctrl+shift+c or ctrl+insert copies, ctrl+shift+v or shift+insert pastes, cmd+c, cmd+v and cmd+a
  copy, paste and select all; a middle click pastes the primary selection (Linux).
- **Dropped files** from the file manager are pasted as their paths, shell-quoted, separated and
  followed by a space (desktop only; the browser does not expose file paths).
- **Links**: ctrl+click (cmd+click on macOS) opens a URL or an OSC 8 link; holding ctrl underlines
  the one under the pointer.
- **Menu**: a right-click (a long press on touch) opens the pane's menu: Paste, Split right, Split down,
  Zoom pane, Fold pane, Keep open, Send right-clicks to pane, and Close pane, each with its key. Send right-clicks to pane
  (`terminal_right_click_to_pane`, off by default) gives right-clicks to the program instead, and
  shift+right-click opens the menu.
- **Mouse**: a program that asks for the mouse gets its other clicks, drags and wheel (shift keeps
  them for selecting); on the alternate screen the wheel sends arrow keys, elsewhere it scrolls
  back.
- **Images**: Kitty graphics images show, placed directly or through Unicode placeholders (as
  Claude Code draws them), from inline RGB, RGBA or PNG data.
- **Touch**: while a terminal (or a chat showing its CLI) has focus, one key bar spans the bottom
  of the window above the on-screen keyboard: Esc, Tab, Ctrl and Alt (each held for the next key),
  arrows, `|` `/` `-` `~`, Home, End, PgUp and PgDn, scrolling sideways, and buttons that paste
  from the clipboard and open or close the keyboard.

A terminal row, like its pane header, shows the title its program last set (fish sets the running
command, e.g. `htop`), known while a pane shows the terminal, else its hc name or command.

## Window

The desktop window draws its own frame: a strip over the panes names the active tab's task with its
first repo and branch, or its bot, and holds the minimize, maximize and close buttons. Dragging the
strip moves the window, a double click maximizes or restores it, and a right click opens the window's
menu. macOS keeps its traffic lights, at the top left. Where the compositor doesn't leave the frame
to the window, its own title bar stays and there is no strip.

The blurred desktop shows through the window where the system can blur it (KDE on Wayland, macOS
unless Reduce transparency is on), read when the window starts. Elsewhere, and in the browser, the
window is solid. The *Opacity* setting says how much shows through.

## Sidebar

`ctrl+b` `b` or the button at the start of the top left pane's header shows or hides it. In a
window too narrow for it beside a readable chat it is hidden, and opening it shows it over the
panes until a click outside, Esc, or opening something from it; in a wider window, whether it shows
is kept as `sidebar`, and dragging its right border resizes it (double-clicking resets to default),
kept as `sidebar_width`. On touch devices the top-left sidebar toggle carries an urgent-status dot.

### Bots

Bots are pinned at the top as cards, two per row:

- an avatar on the left: `avatar.png` or `avatar.jpg` from the bot's folder (PNG or JPEG up to
  1 MB, picked up on the next bot refresh), else its first letter in a colour from the name; its
  status dot on it unless idle or ended;
- beside it its name, and under that the first line of a `subtitle` file in the bot's folder when
  it has one, faint and cut short with an ellipsis, followed by the machine's name for a bot on
  another machine (see [Time tracking](#time-tracking) for its `timer` file);
- all dimmed while the bot's agent isn't running;
- a count of the other terminals in the bot's folder on its bottom corner, which opens the only one
  or lists them; its menu opens each too.

### Tasks

Each task is a card: a heading with a letter badge, the task's name and its state dot, under it
one line per repo, then below a divider its chats, latest activity first, and its terminals.

A repo line shows the repo's name, its merge request as an outlined pill in the state's colour
(icon and number, the state as its tooltip), the pipeline as a coloured icon and the branch ("no
MR" without one, "no remote" without a forge, "?" when `glab` or `gh` failed; a "main" tag on a
link to a main checkout). A sidebar narrower than 250 px leaves out the branch and the tag. A click
opens the merge request in the browser. Merge requests are looked up at start, when a task's folder
gains or loses a repo, and every 2 minutes, through `glab` for GitLab remotes and `gh` for GitHub
ones (picked by the remote's host); a detached HEAD has none.

An hc terminal belongs to the task of the chat whose `waddle split` opened it, else the task whose
folder holds its working directory, or that links the worktree or main checkout it is in. Terminals
outside any task and any bot's folder come last, under Terminals. A task with archived chats ends
in a collapsed "Archived (n)" row; opened, it lists them, latest first, and clicking one
unarchives it, resumes its agent and shows it.

Names leave out what the task already says (see [Task names](#task-names)): a chat title's leading
`<repo>: ` drops in a task with that one repo and shows faint in a task with several; a repo line
names its repo only in a task with several, and shows the branch only when its last segment is not
the task's slug (with or without key and repo) and it is not a main checkout's default branch; a
row's folder line drops when it is the task's only repo.

### Status dots

Each chat, bot and terminal has a status dot, after Herdr's: filled in the warning colour while it
works, in the error colour while it needs the owner (a permission request or question, or an
error), in the info colour once a turn has finished that the owner has not opened since, a ring in
the success colour when idle, and a ring in the faint colour while its agent isn't running (ended,
or new and not started). A task's heading has, on its right, the dot of its most urgent chat or
terminal, as Herdr's workspaces do: needs the owner, then done, then working, else the idle ring.

A chat that needs the owner or is done has its title in bold; opening it makes it idle, but only
while the Waddle window is active, and the open chat turns idle when the window becomes active
again. A done terminal turns idle the same way when its pane is focused; Waddle remembers that
across restarts until its next turn.

### Footer

Top to bottom, every row at a fixed height:

- a status strip with how many chats need you, are done and are working (as their sidebar dots,
  zero counts left out; "No agents" when none), and heavy builds (running of their slots, `+N`
  queued);
- a meter grid of Claude plan usage of the 5-hour window and the week (no reading after 15 minutes
  without a successful usage reading), the server machine's CPU and power, and its RAM and fullest
  disk, sampled every 3 s;
- the automations button, the clock and the settings button.

A reading the machine lacks shows `—`. Each part opens a popover on click (click again, click
outside or Esc closes it): the counts list their chats to open one; builds list each build with its
RAM; usage shows each limit's percent and local reset time; the resource meters show CPU with its
temperature, power with the limit capping it, the dGPU's draw while it is awake, RAM, swap and
every local disk. Meters stay grey; amber marks usage or RAM at 90% or more, red a CPU at 90 °C or
more, power held at its PL1/PL2 or power cap, or a disk under 10% free. macOS has no temperature,
power or GPU readings.

Waddle's last error (click to dismiss) floats over the bottom right of the panes on desktop; on
touch devices a dismissible bottom strip shows only while there is an error.

## Chats

### Sending

Enter or the send button sends, Shift+Enter is a new line, Esc or the stop button interrupts.

While claude works, Enter queues the message: it waits at the bottom of the chat as "Queued" and
goes when the turn ends (an interrupted one too), all queued messages joined into one as Claude
Code does. Ctrl+Enter (Cmd+Enter on macOS) sends it now, and claude takes it in at its next tool
call; in a Claude chat it also moves the Bash calls the turn waits on to the background first, and
everything when a subagent runs, as Claude Code's ctrl+b does. "Send now" on a queued message, or on
review comments above the composer, does the same. With the composer empty, Ctrl+Enter sends all
queued messages now, in their order; queued `!` commands stay queued. A slash command always goes
at once, and so does a message to a chat whose bridge predates queueing.

In a Claude chat a message starting with `!` runs as a shell command, as in Claude Code's bash
mode: it shows as a Bash row with its output, and claude gets the command and its output without
starting a turn, to read with the next message. One sent while a turn or another `!` command runs
waits until that ends, and so does any message sent while a `!` command runs; Esc stops a running
one.

A sent message shows at once as "Pending" at the bottom and moves into the chat where claude takes
it in. A message that cannot be sent stays in the composer and Waddle's error says why. A message
claude never took in when it exited or was ended (one the bridge held, a `!` command that never
ran, or one claude had not taken in yet) stays at the bottom as "Not sent", also after a reload; so
does one claude had not taken in when a bot restarts with a fresh context, while queued ones stay
queued. Edit puts its text and images back in the composer and Drop removes it; nothing sends it
again by itself.

After a turn the empty composer shows claude's suggested next message as its placeholder; Tab or
the right arrow puts it in the composer, and it goes when the next turn starts. While a chat's
agent isn't running, the chat ends in a faint "Session ended" line with a Resume button and the
composer's placeholder is "Send to resume" (a subagent's view shows neither).

### Attachments

Pasting an image, picking one with "+", or dropping one on the composer attaches it. Another file
dropped on the composer types its path at the cursor, quoted as in a terminal pane; the browser has
no paths, so it uploads the file (up to 64 MiB), the server saves it under `uploads/` in the state
folder of the chat's machine and types that path. The composer is outlined while files are dragged
over it.

### Model, effort and mode

The composer's dropdowns pick the model (Claude Code's aliases, which follow its newest versions,
or the models Antigravity and Codex report live), effort and permission mode (including bypass permissions / full access,
highlighted in the warning colour), and Shift+Tab steps through the active agent's modes. A change
reaches the running agent at once and is kept for its next start.

Claude's models are named with the versions claude reports when a chat starts: `Default (Opus 5.6)`,
`Opus 5.6`, `Sonnet 5.6`. New task, the automation editor and a chat not started yet use the last
names a chat in Waddle's chat got on the same machine, and plain `Opus` before there are any. A chat
whose bridge predates this shows the version claude reports for its picked model once it has
answered, else plain `Opus`.

While a Claude chat has no effort or mode picked, its chips show what claude runs at, as
`Medium · default`: the effort and default permission mode claude's settings give (asked at start,
after each turn and after a model or effort change), and the mode claude last reported before the
settings' one; the dropdown's unset effort entry reads `Default (Medium)`.

In a narrow pane the chips show only their icons, with the label in a tooltip, then Effort, Mode,
the context ring and Model drop in that order, so the send button keeps its room.

### The transcript

The owner's messages and claude's text run the chat's full width; everything else claude does sits
on a thin rail to their left, a row per step with a dot for its state: a check for a command that
succeeded, a cross for one that failed, a shield for a permission request, a dot circling a faint
track for a running subagent or the call claude's turn waits on, else the tool's icon.

- **Folded runs**: consecutive reads, searches and globs fold into one row ("Explored 3 files, 1
  search, 1 glob"), consecutive edits into another ("Edited 4 files +121 −9"); a click opens it to a
  row per call, with the first lines of each edit's diff, and a click on a call or `… N more lines`
  expands the full diff inline.
  Anything else between two calls ends the run.
- **Commands**: a command's row shows its test count ("7 passed", "1 failed", from cargo, pytest or
  jest) or the hash `git commit` made, and a failed command the line of its output that says what
  went wrong. A command the owner ran with `!` shows as a Bash row too, its stderr after its output
  in the error colour. A call the permission check refused says why on its card ("Denied: …").
- **Thinking** shows as a faint line; a thinking block the server tagged as narration (its summary
  of the prose between tool calls) shows as claude's prose instead, with a faint "summary" under
  it.
- **Todo list** updates show as their progress, current item and count.
- **Collapsed by default**: thinking and tool calls; click one to open it (an edit shows as a diff,
  highlighted by the file's language, the words that differ marked, with line numbers and context when claude reports them). Both
  stream while claude writes them.
- **Turn change summary and Review pane**: at the end of any turn that changed files, a card shows
  the changed-file and line counts (`1 file changed +2 -2`) with a **Review** button. Clicking the
  left side expands the file list inline (the first 50 files, then a row with how many more there
  are), under a heading with the folder and line counts of each repo or worktree unless they are all
  in the chat's own; clicking **Review**, a file or that row opens a Review pane beside the chat filtered to that
  turn (`For Turn` chip). Clear the chip (or, except in a bot's chat, run *Review changes* or click the
  Review icon in the chat header) to view the full session's net diff, which updates live as new
  turns finish. The pane opens file-by-file with previous/next arrows and a file picker, or toggles
  to a virtualized stacked view of all files. In linked git repos, bridges snapshot working trees
  before and after each turn (so shell edits such as formatters appear too), reading the repo without
  writing to it; the agent's own edits show for files git doesn't list: those outside a repo,
  ignored or in a submodule, and those of older sessions. A turn lasts until its background subagents
  are done: its card comes then, and messages sent before that belong to it. Edits made in the same repo by others during
  a turn (another chat, your editor) are attributed to it. What a rebase, pull or merge brings in from
  the remote's default branch is left out, except commits made during the turn with your git email;
  the lines of a conflict resolved on the way show as edits of the lines the turn began with. After a
  switch to another branch, the turn is compared with that branch as it was when the turn began, or
  where it was made during the turn. What comes in from any other branch counts as the turn's, and so
  does everything when git can't tell: no remote with a default branch (`refs/remotes/<remote>/HEAD`),
  a detached `HEAD`, a conflict over a deleted or renamed file, or git older than 2.45. A repo linked during a turn is compared with
  the commit it was at when the turn began; if its checkout is older than the turn and has uncommitted
  changes, the card and the pane say that the diff may include earlier ones. New files that git doesn't track are left
  out above 5 MiB each, or beyond 2000 files or 100 MiB per repo, and a turn lists at most 2000
  changed files per repo; the card and the Review pane then say the diff is incomplete. The pane shows
  the first 5000 lines or 512 KiB of a file's diff, 2000 characters of a line, and 4 MiB of diff per repo, and says where it cuts. When git takes more than 30 seconds, the turn goes on without a
  snapshot and its card says so; the chat's later turns then give git 2 seconds, until its session restarts. A turn's diff stays readable after its worktree is removed. Archiving a chat deletes
  its snapshots, after which its diffs show only the agent's own edits. Click `+N more
  lines` or `+10` to expand unchanged context, and click `+` on any diff line to add draft inline
  comments (editable and deletable) that send together to the chat via **Send N comments** or attach
  to your next chat message. A comment shows in every diff with the same code on that line. When a later
  turn moves or changes the line, the comment, or one you are still typing, stays at the top of its
  file in the diff it was written on, with its old line number and code.

While claude's turn runs, the chat ends in a row with that circling dot and a silver label with a
soft highlight sweeping across it, then the turn's time: "Thinking" while claude starts a thinking
block, "Compacting" while it compacts the context (a `/compact` between turns counts as a turn),
"Writing" under the text it streams, the call it is still writing ("Running cargo test", "Reading
main.rs"), else one of Waddle's penguin verbs ("Waddling"), one per turn, with claude's
`spinnerVerbs` setting applied. Once a call runs, its own row carries the shimmer instead: its verb
shimmers and the call's own time sits at the row's right end, before its Background button. Calls
claude sent along with it that wait for it to finish read "Up next". Subagents left running after the turn don't show it.

### Subagents and background commands

A subagent's call shows as its description, type, steps and time with its report below; a click
opens its steps, with Open for its own pane. While a subagent runs, its Agent call shows its latest
call in a faint line ("Edit chat.rs", "Bash: cargo test"), and a panel above the composer lists
each running subagent on two lines: its description in a shimmering label, its type unless
general-purpose, and its time; then, faint, its latest call and its tokens (a subagent counts as
ended when claude restarts or exits). In a narrow pane a subagent's description wraps onto two
lines above its time, and its type, latest call and tokens drop.

A subagent call's Open, or its subagent's row in the panel, opens the subagent's conversation in a
pane right of the chat (or focuses the pane already showing it): its prompt, messages, tool calls
and results and its report (or why it failed), as the chat shows them and updating while it runs,
under a header with its description. It has no composer; close it like any pane.

A Bash call claude waits on has a Background button, and `ctrl+b` `ctrl+b` in the chat moves every
command and subagent the turn waits on to the background, as Claude Code's ctrl+b does. While shell
commands run in the background (started so or moved there in Claude, or backgrounded `run_command`
calls in Antigravity), a pill above the composer counts them ("1 background task"); its tooltip
lists what each does. Clicking the pill opens a panel under it with each command: what it does, how
long it has run, its command (whole in a tooltip), and in Claude chats the last 10 lines of its
output file (reread each second while open; "Output unavailable" for a chat on another machine) and
a Stop button, which asks claude to stop it. Clicking the pill again closes it. In Antigravity,
messages sent while only background commands are running go straight through without cancelling
them.

The command's own row reads "Running in background" with the circling dot and its time until it
ends: then "Ran" with a green check, "Ran" in red when it failed, or "Stopped" when it was stopped
or its session ended first. Opened, it keeps claude's answer to the call.

### Messages from elsewhere

A task's notification shows as a faint line, `↻` and its summary, so a turn it starts has a visible
cause; so does a scheduled task firing, as one line ("Running scheduled task · Dec 17 9:13am", the
time as claude wrote it) that opens to its prompt, and claude's copy of the prompt is left out. A
background command that ends while claude is idle shows as "Background command finished: Watch the
MR" ("failed" or "stopped" when it did) above the turn it starts; one that ends during a turn shows
only on its own row.

A message from another session (an `hc send` run from an hc terminal, or one of Claude Code's
messages between sessions), or a background subagent's report as it hands it back, shows on the
left as a neutral bubble with the sender's avatar beside it and its name, kind and time above it: a
bot (hc's `bot-<name>`) by name with its avatar, a chat (`pd-<session id prefix>`) by its title, a
subagent by its Agent call's description (its Agent row keeps the report too; one whose call isn't
in the chat by its Claude name), anything else by its terminal or Claude name. In a pane under
32rem wide a long one folds to its first lines until "Show all"; a subagent's report over 12 lines
folds at any width. One still on its way to claude shows the same, faded. claude still gets an hc
message as it came.

### What else shows

The chat leaves out the bookkeeping Claude Code's TUI doesn't show (background task lists,
permission check progress, hooks that ran fine, heartbeats, each command's queued/started/completed
states) and shows the rest of what claude prints in faint text:

- a divider where the context was compacted (trigger, tokens before);
- each API message's tokens under it;
- one line for a run of API retries ("Retrying API call (attempt 2/10)…");
- one warning-coloured row per hit of the plan's usage limit ("Usage limit · resets 13:40", from
  the reset time on claude's limit message; the limit messages and error results that follow fold
  into it until the next reply or user message);
- a subagent's notification when the limit stopped it ("↻ <description> stopped: usage limit");
- a hook that failed, and a line for any other system event;
- collapsed items, opening to their content, for hidden (meta or synthetic) messages, content
  blocks and line types Waddle doesn't render, and system lines too long for one.

### Markdown

Code blocks, tables and quotes sit in cards; each code block has its language and a Copy button,
scrolls sideways instead of wrapping, and scrolls inside itself past a fixed height. A block in
`sh`, `bash`, `shell`, `zsh`, `fish` or `console`, or with no language, also has a Run button: it
splits a terminal beside the chat, in the chat's task and folder (on the chat's machine), running
an interactive fish (the login shell where fish is missing), focuses it and types the block into
it; a `console` block types only its lines after a `$ ` prompt, without it.

A paragraph of only images (`![alt](src)`) shows each image in a card with its alt text, scaled to
the pane, and a click opens it in the image viewer; an image inside text shows in the line at its
own size, up to the text's width, and a click opens it there too. `src` is an http(s), `data:`
(base64) or `file://` URL, an absolute path or a path relative to the chat's folder. The desktop
window reads paths itself when the server runs on its machine; otherwise, and in the browser, paths
load from the server, which serves any PNG, JPEG, GIF or WebP file (up to 20 MB) its user can read,
decided by the file's content, and nothing else. In the browser an http(s) image loads only when
its server allows cross-origin requests (CORS).

In the desktop window, for a chat on the server's machine (as the git popover's Open buttons), a
file reference in text or inline code (`src/a.rs`, `src/a.rs:42`, `src/a.rs:42:5`, `src/a.rs:42-50`,
an absolute or `~/` path) that names an existing file, looked up in the chat's folder and then its
task's repos, becomes a link, and a link to a path (a relative one against the chat's folder) opens
the file in the program `open_folder_target` names: VS Code (`code -g <file>:<line>[:<col>]`) or
Zed (`<file>:<line>[:<col>]`) at its line, the file browser's system opener without one. Elsewhere
links to paths show as text, except links to an image the chat shows, which open it in the image
viewer.

### Right-click menu

A right-click on the transcript (a long press off text on touch) offers Copy (the selection), Copy
link or Copy code when the pointer is on a link or a code block, Copy message (a tool call's row:
Copy call and output) and, on markdown, Select message.

### Image viewer

Images in chats and from `waddle show` open here. An image opens at 100% (one image pixel per
logical pixel), or scaled down to fit the window when larger, never above 100%. The mouse wheel
(also with Ctrl), a trackpad pinch, a two-finger pinch on a touchscreen in the web client, and
`+`/`=` and `-` zoom, around the pointer or the pinch centre, from 10% (or the fit, when smaller) up
to 800%. Dragging (one finger on a touchscreen) pans an image larger than the view, up to its
edges. Double-click or `0` goes back to the opening size, `1` shows 100%. The zoom shows faintly in
the bottom left corner. Esc, a click outside or the close button closes it.

### Permissions

The choices and words of Claude Code's own prompt. Yes; "Yes, and don't ask again for …" when the
request carries permission suggestions, labelled from them and applying all of them (the card also
says where each is kept: this session or a settings file); No, which sends Claude Code's rejection
and stops the turn. A request claude withdraws disappears. With a message typed in the composer,
Yes becomes "Yes, and tell Claude what to do next" and sends the message right after the approval;
Enter instead denies with the message as what Claude should do instead ("No, and tell Claude what
to do differently").

`add_dirs` (a list of absolute or `~/` directory paths) adds extra workspace directories to
Antigravity and Codex sessions, alongside each task's worktree root, linked repos, selected context
projects (which are also listed in the system prompt and passed to Claude as extra directories),
and the folders of Waddle's and hc's sockets, so sandboxed agents can run `waddle` and `hc`.

### Questions

AskUserQuestion shows one question at a time, with a tab per question that shows a tick and the
answer once it has one. Options are a numbered list (several picks for a multi-select question),
the recommended one marked, with a free-text answer last; picking an option of a single-choice
question moves to the next. Send answers needs an answer to every question; Skip declines them all.
A message typed while a question is open is the free-text answer to the first unanswered question;
the answers go once each question has one.

### Context ring and status line

A circular context ring beside the send button opens a popover with context tokens/% (updated on
every reply once the model's context window is known, from a finished turn in this or any other
session on that model), session uptime, Claude prompt cache countdown, working directory, and the
session's agent quota (Claude plan usage, Antigravity's or Codex's rate limits).

A faint row under the composer, after the owner's Claude Code status line, shows the folder claude
runs in, the context used (a bar and percentage, warning-coloured from 50 %, error from 80 %), the
prompt cache's time left ("cache 4:12", warning-coloured under a minute, "cache cold" once expired)
and how long claude has run ("up 0:02", hours and minutes). The cache lives from the main chat's
last API request for 5 minutes or an hour, as the cache claude last wrote says; 5 minutes until it
writes one. In a narrow pane the row drops how long claude has run, then the cache, then the
context bar (the percentage stays), before the folder truncates.

### Git footer

Below the composer, a single-line git status bar shows the active repo's branch,
staged/modified/untracked/conflict counts, diff stats, and upstream ahead/behind (with a `+N`
switcher on narrow/multi-repo tasks, falling back to the working directory when a task has no
linked repos). Clicking opens a popover with repo switcher tabs, the repo's branch, MR link and own
folder (its worktree or main checkout, not the task's link to it), the changed files, and, below a
divider, the task folder. A long folder is cut in the middle, keeping its last component.

In the desktop window, each folder has an outlined `[icon] Open | ⌄` split button: *Open* opens it
with the program last used (the system file browser until a pick, VS Code, Zed; its monochrome icon
shows which), and `⌄` lists the programs under *Open with* (the file browser is named after the
default handler's `.desktop` entry, `Finder` on macOS); picking one opens the folder with it. A
pick is remembered as `open_folder_target`. An editor is listed only when its command (`code`;
`zed`, then `zeditor` on Linux) is on `PATH`. The buttons and the sidebar task menu's *Open folder*
are hidden in the browser, for a window connected to a server on another machine (`--url`), and for
folders on another hc machine.

### Chat titles

A chat's title is its first message's first line until its first turn ends; then Antigravity and
Codex chats use the title their agent reports, falling back to a one-shot `claude -p`, `agy -p`, or
`codex exec` titling from the first exchange, in a few words, leaving out the task's name. A chat in
claude's own CLI takes its first exchange (its first message claude answered with text) from
claude's transcript once a turn ends with one; a chat in Codex's or Antigravity's CLI keeps its
first message's first line. Only the server on the chat's machine titles it. A bot keeps its name.

*Rename…* in a chat's menus (a bot's too) sets its title in a dialog, and Waddle stops titling it;
it tells the agent too. A claude chat on this
machine follows a title given in claude (`/rename`) the same way: when a turn ends, the title claude
last recorded becomes the chat's. The pane header shows the chat's title as the sidebar does (a
bot's name, then its title once renamed).

### Ending and archiving

A chat's pane menu holds End (kills the terminal), Resume, and Open MEMORY.md for a bot. Closing a
chat's pane (its × button, `ctrl+b x`, Close pane, or closing the task's view) ends its agent and
archives the chat; while claude is mid-turn it asks first, once for all the chats being closed. A
bot's chat is only ended, so opening the bot resumes it.

### Agent CLI

*Run agents in their own CLI* in Settings, or *Agent CLI instead of chat* in the palette
(`"agent_cli": true`) runs each new chat in the agent's own interactive CLI (`claude`, `codex`,
`agy`) in place of Waddle's chat, and so do this machine's bots from their next start (with a fresh
context when that changes how they run); a bot on another machine follows the setting there.

Existing chats keep the way they started in, unless moved: a Claude chat on this machine that is
not a bot has *Switch to CLI* or *Switch to chat view* in its menus, which ends it if it runs and
resumes the same conversation (the newest after a `/clear`) the other way. Waddle's chat then shows
the turns that ran in the CLI, copied from claude's transcripts into the chat's own when it starts;
the CLI replays the chat's turns itself.

The chat's pane shows the CLI's terminal above the chat's folder footer; it is listed, named,
closed and archived like any chat, with the status hc reads from the agent. Claude and Codex start
with the chat's model, effort, permission mode, extra directories and Waddle's system note, without
its markdown part; Antigravity with its model and effort only. New task's text is the first prompt;
a chat added to a task starts without one; its images, and a text over 64 KiB, are saved with the
session and passed as files. Once the CLI exits, the pane shows "Session ended" and a Resume
button, which starts it again: Claude resumes its conversation by id, Codex the latest in the
folder, and Antigravity starts afresh. Waddle keeps no transcript of a CLI chat while it runs
there, so it has no history view or subagent panes, and a bot in a CLI is not restarted at 70%
context: the agent compacts it. A machine running CLI chats needs this version of `waddle`
(ADR-0006).

### Auto-resume

*Resume after usage limits* in Settings, or *Auto-resume after usage limit* in the palette (on
unless `"auto_resume": false`, read on the machine the chat runs on). When a Claude chat's turn
ends on the plan's usage limit, Waddle sends "continue" the way a queued message goes, 30 s after
the reset time on claude's limit message, once. The limit row says "Usage limit · resumes at 13:40"
with a Cancel button. A message from the owner or a real reply from claude drops it, and it ends
with the chat's bridge.

## Bots

A bot is a long-lived agent pinned in the sidebar: a folder `~/.config/waddle/bots/<name>/` (on
this machine or a connected machine, with unique names across machines) with `SOUL.md` (its job,
written by the owner), `MEMORY.md` (kept by the bot), `CLAUDE.md` (imports both for Claude),
`AGENTS.md` (for Antigravity and Codex), and an optional `agent` file (`antigravity` or `codex`,
defaulting to Claude). Its agent runs in that folder (Antigravity and Codex get `SOUL.md` and
`MEMORY.md` in their system prompt on each context start). When a turn ends with the context above
70% of the window, Waddle asks the bot to update `MEMORY.md`, then starts a fresh context in the
same terminal; a bot in its agent's CLI (see [Agent CLI](#agent-cli)) relies on the agent's
compaction instead.

The "+" beside *Bots* (or *New bot…* in the palette) picks the machine (when remote machines
support bots) and agent, asks for a name and creates one from the template, starting in the default
permission mode. *Remove bot…* in a
bot's menu asks first, then ends its agent, moves the folder on its machine to the trash (`gio
trash`, else `trash`) and archives its chats. If the trash fails the folder stays.

Other agents message a bot with `hc send bot-<name> "…"`. The list button on a bot chat's header
opens the [Todos](#todos) pane.

### Scheduled prompts

A bot's folder can hold `schedule.toml`, prompts `waddle serve` sends it on a schedule:

```toml
[[run]]
cron = "30 8 * * 1-5"   # minute hour day-of-month month day-of-week, in the server's local time
prompt = "Morning review"
```

The server reads every bot's file at the start of each minute and sends its own bots the prompts
due then, joined into one message (a bot on another machine gets them from that machine's server):
after the running turn, or as the first message when the bot isn't running. A bot waiting on a
permission or question refuses it, and the window shows hc's error. Minutes a slow read held up are
checked late; a run that falls while the server is down, or more than five minutes back, is
skipped. Times are wall-clock minutes, so a run in the hour daylight saving skips doesn't happen,
and one in the hour it repeats happens twice. A file that doesn't parse, or has a field other than
`run`, `cron` and `prompt`, shows as an error in the connected windows, again only when the error
changes.

## Automations

### Task automations

A task automation makes a new task each run (ADR-0008). Each is a file `automations/<name>.toml` in
Waddle's config folder (`~/.config/waddle/`):

```toml
cron = "0 7 * * 1-5"    # as in schedule.toml
prompt = "Run cargo update, build and test; summarise what moved."
project = "~/dev/example" # a repo's main checkout on the server's machine
agent = "claude"         # optional: claude, antigravity or codex; else the default agent
model = "opus"           # optional, as is effort; else the agent's
cleanup_days = 7         # optional, 7 when left out
notes = true             # optional: runs read automations/<name>/notes.md first
```

A run makes the task folder `auto-<name>-<yyyymmdd-hhmm>` (the name slugged, the run's local
minute) titled `<name> · 18 Dec`, with the project in its `.projects` and a worktree of it in
`~/.worktrees/<task-slug>/<repo>` on the new branch `auto/<name>-<yyyymmdd-hhmm>`, from the
remote's default branch (`origin/HEAD`) when there is one, else the project's `HEAD`, linked in the
folder under the repo's name. Its one chat, with the automation's agent, model and effort and the
default permission mode, starts with a note that this is an automated run of the automation, that
it doesn't push or open merge requests unless the prompt says so, and, with `notes`, that it reads
`notes.md` first and appends to it only when the prompt asks; then the prompt. The task stays in
the background in the sidebar like any other, with a line under its title naming the automation and
the run's time.

The server reads the files at start, at the start of each minute and right after a save or a run,
and runs each automation once for the latest minute its cron line matched since its last run or
since the file was written, whichever is later: a server that was down or asleep across one or more
runs makes one, for the latest, once hc has listed its terminals. A run whose previous run's chat
still works or waits on the owner is skipped.

Each run is a line in `automations/<name>/runs.jsonl` in the state folder: its time, task folder
and outcome (`started`, `skipped`, `done`, `failed`, `needs-you`), which follows its chat's status:
working is started, waiting on a permission or question needs-you, done or idle done, and a chat
that ends while started failed. A run that fails (its task can't be made, its chat can't start or
ends mid-turn) notifies as a chat that needs the owner does; one waiting on the owner notifies as
any chat does; one that finishes cleanly gets only its unread dot. A done run older than
`cleanup_days` has its task removed as *Remove task* does, once: one that refuses (uncommitted
changes, other files in the folder) stays, and its line in the log says why. Its branch stays. Only
this machine's projects; remote machines don't run task automations.

### The Automations modal

The calendar button at the bottom left of the sidebar (or *Automations* in the palette) opens
Automations as a modal over the window, like Settings: every bot's scheduled prompts, on this
machine and on remote machines, and this machine's task automations, soonest first. Each shows the
bot or automation's name, the cron line in plain words where it is simple (`Weekdays 08:30`, `Every
15 minutes`) or as written, the next run in the client's local time (`Wed 08:30`, `in 12d` beyond
the coming week), the prompt's first line, and a chip saying what a run does (`New task ·
<project>` or `<bot>'s chat`); a task automation also shows its last five runs as dots and the last
one's outcome. A bot's chat button opens its chat, a task automation's *Runs* button its editor's
Runs tab.

Clicking one opens its editor: the cron line, read back live by the server in plain words with its
next run (or why it doesn't parse), *Each run* (continue a bot's chat or make a new task, fixed
once made), and the prompt; for a bot the bot, for a task automation its name (fixed once made),
project (this machine's repos, recently used first), agent, model and effort, the notes switch and
the days after which finished runs are removed, with a Runs tab listing its runs (outcome, time,
why it failed or stayed; a click opens the run's task) and *Run now*, which starts a run at once.
*New* opens a blank editor: a bot's run is added at the end of its `schedule.toml`, a task
automation writes a new file. Save rewrites only what changed, keeping the file's other runs or
fields, comments and formatting; the server refuses a line that doesn't parse, an empty prompt, a
project that isn't a git repo, a taken name, or a run or file that changed since the list was read,
and writes nothing. The list follows the files at the start of each minute, and right after a save.

## Todos

The owner's todo list, kept by agents with `waddle todo list|add|update|close` (`waddle todo
--help`) in `~/.local/state/waddle/todos.json`. A todo has a title, a status (`needs_you`,
`waiting` with what it waits on, `planned`, `parked`: set aside on purpose, open but nobody working
on it and not blocked; `done`, `canceled`), an optional markdown description and links.

*Todos* in the palette, or the list button on a bot chat's header, opens the Todos pane beside the
focused pane: a tab per open status with its count, over the list of the selected status (title, a
line of its notes or what it waits on, links, age). From 760 px wide the selected todo's details
show beside the list: its status (a menu to move or close it), times and id, title, links with
their state, notes as markdown, and *Chat*, *Done* and *Cancel*; a narrower pane shows them in
place of the list, with a link back. *Closed · N* in the header shows the last week's closed todos
below the list. Dropping a dragged todo on a tab moves it there. *Chat* puts `About todo <id>
(<title>): ` in the composer of a chat in the tab, a bot's first; a CLI chat gets it pasted into its
terminal without Enter, and one whose terminal ended is skipped.

Links show as their reference (`group/project!123`, `ABC-123`) with the merge request's state from
`glab` or the Linear issue's state, using the API key in `~/.config/waddle/linear-api-key` (without
it, Linear links show no state), refreshed every 2 minutes.

## Time tracking

Waddle shows and switches the timer of the MetroGnome desktop app on the server's machine. *Pair* in
Settings makes the MetroGnome character ask whether Waddle may use it; after a yes, a strip on top of
the sidebar shows the running timer's target and title, its elapsed time and a stop button, or "Not
tracking", "MetroGnome isn't running" or "Not signed in to MetroGnome". A click on the target opens a
popover with the title, elapsed time, start time and a link to Linear. The server asks the app every
5 s and after each start or stop. While not paired none of this shows.

A task's target is its hand-set issue, else the key its name starts with, else the issue key one of
its branches starts with after the type prefix (`feature/abc-123-…` → `ABC-123`). Such a key counts
only when its team is one of Linear's team keys, which the server fetches at start and hourly with
the API key in `~/.config/waddle/linear-api-key` (so `mr-3434-…` gives none); without that list any
`<letters>-<digits>` counts. The same rule takes the key out of the task's name, where a click on it
opens the issue in Linear once the same query has given the workspace's URL key. A hand-set issue
is kept whatever its team. A bot's target is the first line of a `timer` file in its folder.
An issue key starts the timer on that issue; any other target is the name of a MetroGnome fixed task.

A task with a target shows a faint outlined pill with the target under its heading; a click (or
tap) starts the timer on it. While it runs, the pill turns green and adds the elapsed time, and a
running bot shows a green pill with the elapsed time under its subtitle; a click on a green pill
stops the timer. Hovering a bot with a target shows ⏱ on its tile. The task and bot menus also
start and stop the timer, and the task menu opens the issue popup ("Set issue…"), which sets the
issue (Enter; an empty field or Clear removes it); `waddle task issue` does the same from a shell.

## Notifications

As Herdr's, a desktop notification (`notify-send`, app "Waddle") when a chat or bot starts needing
the owner ("needs attention") or finishes a turn from working or needing the owner ("finished"),
unless its pane is the focused one in the active Waddle window. Its title is the chat's title or the
bot's name. One per change; none at start. Only the server on the chat's machine notifies (desktop
and push), so a chat on a machine whose server is not running notifies nowhere. Clicking it shows
the chat and asks for the window (on Wayland KDE marks the window as wanting attention rather than
raising it).

In the browser/PWA (over HTTPS, e.g. `tailscale serve`; added to the Home Screen on iOS), *Push
notifications* in Settings or the palette subscribes to Web Push (Declarative Web Push on Safari/iOS
18.4+, Service Worker fallback elsewhere) with app badge updates and tap-to-open chat deep links,
suppressed when any connected client is actively viewing that chat. `"notifications": false` turns
them off.

## Settings

The gear button at the bottom of the sidebar, or *Settings* in the palette, opens Settings as a
modal over the window (filling the screen on touch; Esc, the close button or a click outside closes
it): zoom, opacity, chat width, fonts, default agent and permission mode, agent CLI, auto-resume,
local agent CLI versions and updates (running each CLI's own `update` command, also via *Update
agents* in the palette),
project folders (`project_roots`; *+ Add folder* opens the system's folder picker when the server
runs on the same machine, else a field), *Pair* or *Unpair* for MetroGnome (see [Time
tracking](#time-tracking)) and, in the browser, push notifications. In a narrow column each control
sits under its label. A change applies at once and is kept in `settings.json` (zoom and opacity per
machine).

- **Look**: Waddle has one look, built in: grey glass panels on a darker window, a floating
  sidebar, capsule controls and a glass chat view.
- **Animations**: the sidebar, panes, task cards, dialogs and alerts move to their place
  in up to a third of a second; rows, cards and bot tiles fade as the pointer or the selection comes
  and goes. In a chat, whatever comes in or goes away opens and closes smoothly, and text fades in as
  claude writes it. An image opens from its place in the chat and goes back to it. With the system's
  reduced motion setting on, everything changes at once.
- **Size**: Zoom in (`ctrl+=`), Zoom out (`ctrl+-`) and Reset zoom (`ctrl+0`), in Settings and the
  palette, scale the whole window, terminals included, in steps of 0.1. The scale is kept as
  `ui_scale` (1.0 by default).
- **Opacity**: where the desktop shows through the window (see [Window](#window)), 50% to 100% in
  steps of 5 (90% by default, kept as `opacity`); at 100% the window is solid. Other open
  windows follow when they start again.
- **Fonts**: the terminal font and size, the code font and size (code in chats and diffs, and the
  other monospaced labels) and the interface font, set in Settings with a preview below them, are
  kept as `terminal_font`, `terminal_font_size`, `code_font`, `code_font_size` and `ui_font`
  (defaults MonaspiceNe Nerd Font Mono at 14 and 13 px, and Inter; sizes are whole px at 100% zoom,
  8–32 px). A font field lists the families the window's system has and also takes a typed name.
  Every window draws with the families by name and falls back to its default font for one it lacks;
  the browser fetches the server's files for them (falling back to sans-serif, monospace, and the
  code font for the terminal) and fetches again when they change.
- **Chat width**: Full, 960, 800 or 720 px at 100% zoom (960 by default, kept as `chat_width`,
  `"full"` for Full) caps the chat view's content: in a wider pane the transcript, the subagent
  list, the todos and background-task pills and panels, the composer and the footer under it share
  one centred column of that width, which images and the composer's chips are laid out for. The pane
  header and the scrollbar stay at the pane's edges. Subagent views and bot chats follow it; a CLI
  chat's terminal does not.
- **Window**: it first opens at 80% of the display, centred, then where you left it (`window`),
  moved back onto the display if that changed. Wayland does not let a program place its window, so
  there only the size comes back.

## Other machines

While hc is connected to another machine (`hc machine add`), New task and New bot also offer it
(with the agents installed on that machine's `PATH`), and the task's or bot's folder, worktrees,
chats and terminals are all on that machine; its sidebar heading or bot tile carries a server icon
with the machine's name as its tooltip (ADR-0003). Its terminals outside its tasks are listed under
Terminals with that icon, and *Shell* can open a shell in its home directory.

The machine needs `waddle` built for it on hc's `PATH` there, as new as this one; Waddle lists its
tasks, bots, sessions and installed agents every 10 seconds through it, and shows the error when
that fails. Empty panes and the command palette offer only the agents available on that task's
machine. Bot names are unique across all connected machines. A `waddle split` there is placed when
a chat runs it, not from a plain shell.

## Commands for agents

Agents in Waddle chats get a note on these commands in their system prompt. The calling chat is
the one in `WADDLE_SESSION`, which Waddle sets for its agents. Each command that prints JSON prints
the error and exits 1 when it fails.

Other agents reach a session through hc like any terminal: `hc send pd-<id8> "…"`
(`<machine>/pd-<id8>` on another machine), `hc send bot-<name> "…"`, `hc read`, `hc wait`,
`hc interrupt`.

### `waddle split`

An agent runs something the person should see (a dev server, a watcher, a test run, logs) with
`waddle split [--place right|down] [--folder <dir>] [--name <name> | --pane <address>] -- <command>
[args…]`. It starts
the command in an hc terminal (in `--folder`, relative to the current folder, which is also the
default), shows it right of (default) or under the calling chat's pane (the other way when only that
fits; see [Panes](#panes)), and prints the terminal's address for `hc read`, `hc wait`, `hc send`
and `hc kill`. Once the tab has agents' terminals beside the chat, the next one goes on top of their
column (the one with the most of them) instead of right of the chat; `--place down` still puts it
under the chat.

With `--name` (a-z, 0-9, `-` and `_`, at most 25), a second split of that name in the same task
(`WADDLE_TASK`, which Waddle gives its agents: the session's task folder, else its own; else
`WADDLE_SESSION`, else the current folder) ends the first one's program if it still runs, removes it
and shows the new one in its pane, in the same place; with no such pane it opens as usual. The hc
name is `<name>-<6 hex digits from the task>`, as hc names are unique on a machine; Waddle shows
just `<name>` in the pane's header, the sidebar, the pane list and the command palette.

With `--pane`, the command takes over a terminal pane beside the chat, by the address
`waddle panes` gives, whoever opened it: what runs there ends, and the new terminal keeps its name.
A pane without a terminal is refused.

The focused pane keeps the focus; when no pane shows the calling chat, its task's tab comes up and
the split goes beside that tab's focused pane. hc keeps no screen once a program exits, so
`hc read` it while it runs. When the command exits, its pane stays with the screen it drew and
`exited <code>` in its header, until the person closes it; `hc kill` while it runs, or `hc rm`
after, closes it too. After a restart, when the screen is gone, an exited one closes. From a shell
that is not a chat's, the split goes beside the focused pane. Without a running Waddle the terminal
still starts, and the sidebar lists it under its task once Waddle opens.

### `waddle panes`

`waddle panes [--json]` lists the panes in the calling chat's tab, from left to right and top to
bottom: the side of the chat each is on (`right`, `left`, `above`, `below`, or `this chat`), what it
shows, its hc address, its `--name`, its status and its title. When no pane shows the chat, it lists
its task's tab, without sides. It is not available to chats on another machine.

### `waddle chat new`

`waddle chat new [--place right|down] [--agent claude|antigravity|codex] [--model <m>]
[--effort <e>] [--mode <mode>] [--prompt <text>|-]` adds a chat to the caller's task as *New chat*
in the palette does, in the task folder, and shows it right of (default) or under the calling chat's
pane, placed as `waddle split` places its terminal. The agent and mode default to *New chat*'s, the
model and effort to the agent's; with `agent_cli` the agent's CLI starts at once. `--prompt` sends
its first message (`-` reads it from stdin). It prints `{"session":"<id>","address":"<hc address>"}`;
outside a Waddle chat, or in a chat that is not in a task, it fails.

### `waddle task`

- `waddle task new [--project <dir>]… [--agent claude|antigravity|codex] [--model <m>]
  [--effort <e>] [--mode <mode>] --prompt <text>|-` asks the running `waddle serve` to start a task
  on this machine as New task does: the same pending row, naming, task folder, `.projects`, tab and
  first message. `--prompt -` reads the prompt from stdin; a relative `--project` is taken from the
  current folder. The agent and mode default to New task's defaults, the model and effort to the
  agent's; the dialog's remembered choices stay as they are. It waits until the chat is made and
  prints `{"task":"<folder>","session":"<id>"}`.
- `waddle task remove [--trash-leftovers] [<folder>]` removes a task as Remove task does, by default
  the caller's: it removes the folder and its worktrees (other files in the folder block it unless
  `--trash-leftovers`; a folder that is already gone counts as removed), then ends the task's chats
  and closes its tab. It prints `{"task":"<folder>"}` before the sessions end, so an agent can
  remove its own task.
- `waddle task issue <key>|clear` sets or clears the timer target of the caller's task (the task of
  `WADDLE_SESSION`, else the task holding the current folder), kept as `.issue` in the task folder;
  it prints `{"task":"<folder>"}`.
- `waddle task title <text>|clear` sets or clears the caller's task's title the same way, kept as
  `.title` in the task folder (see [Task names](#task-names)).

### `waddle show`

`waddle show <file>…` opens PNG, JPEG, GIF or WebP files (up to 20 MB each) in the image viewer of
the windows looking at the calling chat, or of every window when none is; closing one shows the
next. It exits 1 with the reason when there is no server or window, or a file is missing or not such
an image.

### Others

- `waddle ls [--all] [--json]` lists active (or all) tasks and sessions; `done` there means idle.
- `waddle todo list|add|update|close` keeps the [todo list](#todos).
- `waddle sudo token <host> | list | revoke <host>` manages per-host bearer tokens for remote SSH
  `sudo` approval (`POST /api/sudo/request`, paired with `scripts/waddle-sudo-pam.py` via
  `pam_exec.so`): pending requests show an Allow/Deny prompt across connected Waddle windows (and
  across peer `waddle serve` instances linked over `hc machine`) and send desktop/Web Push
  notifications.
