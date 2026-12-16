//! The owner's todo list in `todos.json` in the state folder, and `waddle todo`, which agents use
//! to keep it. Every change is a read-modify-write under an exclusive `flock` on `todos.json.lock`,
//! written through a temp file and a rename, so the CLI and `waddle serve` (the Todos pane's
//! check mark and drag) can write at the same time without dropping each other's change. After a
//! change the CLI sends `{"op":"todos"}` on `waddle.sock`; the server reloads the file and pushes
//! it to the windows.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

pub use waddle_protocol::todo::{Todo, TodoStatus};
use waddle_protocol::time::utc_iso;

pub fn file() -> PathBuf {
    crate::store::state_dir().join("todos.json")
}

/// Every todo in `path`; none when it doesn't exist.
pub fn load(path: &Path) -> Result<Vec<Todo>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Runs `change` on the todos in `path` and saves them, holding the lock throughout.
pub fn mutate<T>(path: &Path, change: impl FnOnce(&mut Vec<Todo>) -> Result<T, String>) -> Result<T, String> {
    let dir = path.parent().ok_or("todos.json has no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let lock = std::fs::File::create(path.with_extension("json.lock")).map_err(|e| e.to_string())?;
    // SAFETY: the descriptor is open for the call; the lock goes when `lock` is dropped.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("cannot lock todos: {}", std::io::Error::last_os_error()));
    }
    let mut todos = load(path)?;
    let result = change(&mut todos)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(&todos).unwrap())).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(result)
}

/// Fields to change; `Some(None)` clears an optional text.
#[derive(Default)]
pub struct Patch {
    pub title: Option<String>,
    pub status: Option<TodoStatus>,
    pub waiting_on: Option<Option<String>>,
    pub description: Option<Option<String>>,
    pub links: Option<Vec<String>>,
}

pub fn add(todos: &mut Vec<Todo>, title: String, patch: Patch, now: &str) -> Result<Todo, String> {
    let id = loop {
        let id = random_id();
        if !todos.iter().any(|t| t.id == id) { break id }
    };
    todos.push(Todo {
        id: id.clone(),
        title: String::new(),
        status: TodoStatus::Planned,
        waiting_on: None,
        description: None,
        links: vec![],
        created_at: now.into(),
        updated_at: now.into(),
        closed_at: None,
    });
    update(todos, &id, Patch { title: Some(title), ..patch }, now)
}

/// Changes a todo; closing it sets `closedAt`, reopening clears it.
pub fn update(todos: &mut [Todo], id: &str, patch: Patch, now: &str) -> Result<Todo, String> {
    let todo = todos.iter_mut().find(|t| t.id == id).ok_or_else(|| format!("no todo with id {id}"))?;
    if let Some(title) = patch.title {
        if title.trim().is_empty() { return Err("the title is empty".into()) }
        todo.title = title;
    }
    if let Some(status) = patch.status {
        if status.is_open() != todo.status.is_open() {
            todo.closed_at = (!status.is_open()).then(|| now.to_string());
        }
        todo.status = status;
    }
    if let Some(waiting_on) = patch.waiting_on { todo.waiting_on = waiting_on }
    if let Some(description) = patch.description { todo.description = description }
    if let Some(links) = patch.links { todo.links = links }
    todo.updated_at = now.into();
    Ok(todo.clone())
}

/// Closes a todo, with `note` as a last line of its description so the reason stays with it.
pub fn close(todos: &mut [Todo], id: &str, status: TodoStatus, note: &str, now: &str) -> Result<Todo, String> {
    if status.is_open() { return Err("close takes done or canceled".into()) }
    let old = todos.iter().find(|t| t.id == id).ok_or_else(|| format!("no todo with id {id}"))?;
    let line = format!("{}: {note}", status.title());
    let description = match &old.description {
        Some(d) => format!("{d}\n\n{line}"),
        None => line,
    };
    update(todos, id, Patch { status: Some(status), description: Some(Some(description)), ..Patch::default() }, now)
}

fn random_id() -> String {
    let mut b = [0u8; 3];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).expect("cannot read /dev/urandom");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn now() -> String {
    utc_iso(crate::store::now_ms())
}

const USAGE: &str = "\
usage: waddle todo list [--status <status>[,<status>…]] [--link <text>]
       waddle todo add <title> [--status <status>] [--waiting-on <text>] [--description <markdown>] [--link <url>]…
       waddle todo update <id> [--title <text>] [--status <status>] [--waiting-on <text>] [--description <markdown>]
                                [--link <url>]… [--clear waiting-on|description|links]
       waddle todo close <id> done|canceled <note>

The owner's todo list. Statuses: needs_you (the owner has to act), waiting (blocked on someone or
something: say what in --waiting-on), planned (not started; the default), parked (set aside on
purpose; open, nobody working on it, not blocked), done, canceled.
list prints the open todos unless --status says otherwise; --link keeps those with a link
containing the text. --link replaces all links on update. close appends `Done: <note>` or
`Canceled: <note>` (one short line: what got it done, or why it was dropped) to the description.
Every command prints the todos it shows or changed as JSON.";

/// The `waddle todo` command.
pub fn cli(args: &[String]) -> i32 {
    if std::env::var_os(crate::control::RELAY).is_some() && std::env::var_os("WADDLE_SOCKET").is_none() {
        eprintln!("waddle todo: the todo list is on the machine running Waddle, not this one");
        return 1;
    }
    match run(args, &file(), &now()) {
        Ok(Some(out)) => {
            if matches!(args.first().map(String::as_str), Some("add" | "update" | "close")) { notify_server() }
            println!("{out}");
            0
        }
        Ok(None) => {
            println!("{USAGE}");
            0
        }
        Err(e) => {
            eprintln!("waddle todo: {e}");
            if e.starts_with("usage") || e.starts_with("unknown") { 2 } else { 1 }
        }
    }
}

/// What `waddle todo <args>` prints; `None` for help.
fn run(args: &[String], path: &Path, now: &str) -> Result<Option<String>, String> {
    let Some((command, rest)) = args.split_first() else { return Err(USAGE.into()) };
    let (positional, opts) = parse_opts(rest)?;
    if opts.help { return Ok(None) }
    let changed = |todo: Todo| Ok(Some(json(&todo)));
    match (command.as_str(), positional.as_slice()) {
        ("-h" | "--help" | "help", _) => Ok(None),
        ("list", []) => {
            if opts.links.len() > 1 { return Err("list takes one --link".into()) }
            let statuses = opts.statuses.unwrap_or(TodoStatus::OPEN.to_vec());
            let todos: Vec<Todo> = load(path)?
                .into_iter()
                .filter(|t| statuses.contains(&t.status))
                .filter(|t| opts.links.first().is_none_or(|l| t.links.iter().any(|u| u.contains(l.as_str()))))
                .collect();
            Ok(Some(json(&todos)))
        }
        ("add", [title]) => {
            if opts.statuses.as_ref().is_some_and(|s| s.len() != 1 || !s[0].is_open()) {
                return Err("add takes one open --status: needs_you, waiting, planned or parked".into());
            }
            let patch = opts.patch()?;
            changed(mutate(path, |todos| add(todos, title.clone(), patch, now))?)
        }
        ("update", [id]) => {
            let patch = opts.patch()?;
            changed(mutate(path, |todos| update(todos, id, patch, now))?)
        }
        ("close", [id, status, note]) => {
            let status = TodoStatus::parse(status).filter(|s| !s.is_open()).ok_or("close takes done or canceled")?;
            if note.trim().is_empty() { return Err("the note is empty".into()) }
            changed(mutate(path, |todos| close(todos, id, status, note, now))?)
        }
        ("list" | "add" | "update" | "close", _) => Err(USAGE.into()),
        (other, _) => Err(format!("unknown command {other}\n{USAGE}")),
    }
}

fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string_pretty(value).unwrap()
}

#[derive(Default)]
struct Opts {
    help: bool,
    title: Option<String>,
    statuses: Option<Vec<TodoStatus>>,
    waiting_on: Option<String>,
    description: Option<String>,
    /// Links to set (`add`, `update`) or the text to filter on (`list`).
    links: Vec<String>,
    clear: Vec<String>,
}

impl Opts {
    fn patch(self) -> Result<Patch, String> {
        if let Some(link) = self.links.iter().find(|l| !l.starts_with("https://") && !l.starts_with("http://")) {
            return Err(format!("--link {link}: a link must be a full URL"));
        }
        if self.statuses.as_ref().is_some_and(|s| s.len() != 1) { return Err("give one --status".into()) }
        let mut patch = Patch {
            title: self.title,
            status: self.statuses.map(|s| s[0]),
            waiting_on: self.waiting_on.map(Some),
            description: self.description.map(Some),
            links: (!self.links.is_empty()).then_some(self.links),
        };
        for field in self.clear {
            match field.as_str() {
                "waiting-on" => patch.waiting_on = Some(None),
                "description" => patch.description = Some(None),
                "links" => patch.links = Some(vec![]),
                other => return Err(format!("--clear {other}: takes waiting-on, description or links")),
            }
        }
        Ok(patch)
    }
}

/// Positional arguments and options.
fn parse_opts(args: &[String]) -> Result<(Vec<String>, Opts), String> {
    let (mut positional, mut opts) = (vec![], Opts::default());
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| format!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "-h" | "--help" => opts.help = true,
            "--title" => opts.title = Some(value()?),
            "--status" => {
                let v = value()?;
                let statuses = v.split(',').map(|s| TodoStatus::parse(s.trim()).ok_or(format!("unknown status {s}")));
                opts.statuses = Some(statuses.collect::<Result<_, _>>()?);
            }
            "--waiting-on" => opts.waiting_on = Some(value()?),
            "--description" => opts.description = Some(value()?),
            "--link" => opts.links.push(value()?),
            "--clear" => opts.clear.push(value()?),
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}\n{USAGE}")),
            _ => positional.push(arg.clone()),
        }
    }
    Ok((positional, opts))
}

/// Tells a running `waddle serve` to reload the list; without one there is no window to update.
fn notify_server() {
    if let Ok(mut stream) = UnixStream::connect(crate::control::socket()) {
        writeln!(stream, "{}", serde_json::json!({"op": "todos"})).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn todos_go_through_add_update_and_close() {
        let dir = std::env::temp_dir().join(format!("waddle-todos-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("todos.json");
        let run = |a: &[&str], now: &str| run(&args(a), &path, now).map(|o| o.unwrap());

        let added: Todo = serde_json::from_str(&run(&["add", "Review clogics!3447", "--status", "waiting",
            "--waiting-on", "Jan", "--link", "https://gitlab.com/g/clogics/-/merge_requests/3447"], "t1").unwrap()).unwrap();
        assert_eq!((added.status, added.waiting_on.as_deref(), added.closed_at.as_deref()), (TodoStatus::Waiting, Some("Jan"), None));

        let updated: Todo = serde_json::from_str(&run(&["update", &added.id, "--status", "needs_you", "--clear", "waiting-on"], "t2").unwrap()).unwrap();
        assert_eq!((updated.status, updated.waiting_on, updated.updated_at.as_str()), (TodoStatus::NeedsYou, None, "t2"));

        let parked: Todo = serde_json::from_str(&run(&["add", "Someday", "--status", "parked"], "t2").unwrap()).unwrap();
        assert_eq!(parked.status, TodoStatus::Parked);
        let open: Vec<Todo> = serde_json::from_str(&run(&["list"], "t2").unwrap()).unwrap();
        assert_eq!(open.len(), 2);
        run(&["close", &parked.id, "canceled", "dropped"], "t2").unwrap();

        let closed: Todo = serde_json::from_str(&run(&["close", &added.id, "done", "merged"], "t3").unwrap()).unwrap();
        assert_eq!((closed.description.as_deref(), closed.closed_at.as_deref()), (Some("Done: merged"), Some("t3")));
        assert_eq!(run(&["list"], "t4").unwrap(), "[]");
        let found: Vec<Todo> = serde_json::from_str(&run(&["list", "--status", "done", "--link", "clogics"], "t4").unwrap()).unwrap();
        assert_eq!(found.len(), 1);

        let reopened = mutate(&path, |todos| update(todos, &added.id, Patch { status: Some(TodoStatus::Planned), ..Patch::default() }, "t5")).unwrap();
        assert_eq!(reopened.closed_at, None);

        assert!(run(&["close", &added.id, "planned", "x"], "t6").is_err());
        assert!(run(&["update", "nope", "--title", "x"], "t6").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
