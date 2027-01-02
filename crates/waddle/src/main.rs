//! Waddle: desktop GUI, `waddle serve` daemon, `waddle bridge`, `waddle split`, `waddle ls`,
//! `waddle show`, `waddle task`, `waddle chat`, `waddle todo` and `waddle remote`.

mod agent;
mod attach;
mod automations;
mod blur;
mod bots;
mod bridge;
mod bridge_agy;
mod bridge_cli;
mod bridge_codex;
mod chat;
mod claude_env;
mod control;
mod desktop;
mod forge;
mod hc;
mod http;
mod layout;
mod links;
mod machine;
mod notify;
mod open_with;
mod placement;
mod planner;
mod probes;
mod projects;
mod push;
mod schedules;
mod server;
mod snapshot;
mod store;
mod sudo;
mod timer;
mod titles;
mod todos;
mod transport;

const HELP: &str = "\
usage: waddle [--url <url>]
       waddle <command> [args…]

Commands:
  ls [--all] [--json]               list active tasks and sessions
  split [--place right|down] [--folder <dir>] [--name <name> | --pane <address>] -- <cmd> [args…]
                                    run a command in a split pane beside this chat
  panes [--json]                    list the panes beside this chat
  chat new [--place right|down] [--agent <a>] [--model <m>] [--effort <e>] [--mode <mode>]
           [--prompt <text>|-]      open another agent chat in this chat's task beside it
  task new [--project <dir>]… [--agent <a>] [--model <m>] [--effort <e>] [--mode <mode>]
           --prompt <text>|-        start a local task with a chat, as the New task dialog does
  task remove [--trash-leftovers] [<folder>]
                                    remove a task (default: this chat's) and end its sessions
  task issue <key>|clear            set or clear the timer target of this chat's task
  task title <text>|clear           set or clear the title of this chat's task
  show <file>…                      open images in Waddle's image viewer
  todo list|add|update|close […]    read and change the owner's todo list
  sudo token <host> | list | revoke <host>
                                    manage tokens for remote sudo approval
  serve [--bind <ip>] [--port <port>] [--web-dir <dir>]
                                    run the Waddle server
  bridge --session <id> […]         run a session bridge inside an hc terminal
  remote <subcommand> […]           inspect or mutate tasks on a remote machine

Options:
  --url <url>                       connect desktop UI to a running server
  -h, --help                        show this help
  -V, --version                     show version";

enum DesktopArgs {
    Run(Option<String>),
    Help,
    Version,
    Error(String),
}

fn parse_desktop_args(args: &[String]) -> DesktopArgs {
    match args {
        [] => DesktopArgs::Run(None),
        [flag] if matches!(flag.as_str(), "-h" | "--help" | "help") => DesktopArgs::Help,
        [flag] if matches!(flag.as_str(), "-V" | "--version") => DesktopArgs::Version,
        [flag, url] if flag == "--url" => DesktopArgs::Run(Some(url.clone())),
        [flag] if flag == "--url" => DesktopArgs::Error("missing --url value".into()),
        [other, ..] => DesktopArgs::Error(format!("unknown command or option: {other}")),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rest = args.get(1..).unwrap_or(&[]);
    match rest.first().map(String::as_str) {
        Some("split") => std::process::exit(control::split(&rest[1..])),
        Some("panes") => std::process::exit(control::panes(&rest[1..])),
        Some("ls") => std::process::exit(control::ls(&rest[1..])),
        Some("task") => std::process::exit(control::task(&rest[1..])),
        Some("chat") => std::process::exit(control::chat(&rest[1..])),
        Some("show") => std::process::exit(control::show(&rest[1..])),
        Some("todo") => std::process::exit(todos::cli(&rest[1..])),
        Some("sudo") => std::process::exit(sudo::cli(&rest[1..])),
        Some("serve") => std::process::exit(server::run(&rest[1..])),
        Some("remote") => std::process::exit(machine::serve(&rest[1..])),
        Some("bridge") => {
            if rest[1..].iter().any(|a| a == "-h" || a == "--help") {
                println!("usage: waddle bridge --session <id> [--agent claude|antigravity|codex] [--task <folder>] [--resume] [--bot] [--cli] [--model <m>] [--effort <e>] [--permission-mode <p>]");
                return;
            }
            let flag = |name: &str| rest[1..].iter().any(|a| a == name);
            let value = |name: &str| rest[1..].iter().position(|a| a == name).and_then(|i| rest[1..].get(i + 1)).cloned();
            let session = value("--session").unwrap_or_else(|| {
                eprintln!("usage: waddle bridge --session <id> [--agent claude|antigravity|codex] [--task <folder>] [--resume] [--bot]");
                std::process::exit(2)
            });
            let agent = match value("--agent") {
                Some(a) => agent::Agent::parse(&a).unwrap_or_else(|| {
                    eprintln!("waddle bridge: unknown agent {a}");
                    std::process::exit(2)
                }),
                None => agent::Agent::Claude,
            };
            bridge::run(bridge::Args {
                session,
                agent,
                task: value("--task").map(Into::into),
                resume: flag("--resume"),
                bot: flag("--bot"),
                cli: flag("--cli"),
                model: value("--model"),
                effort: value("--effort"),
                mode: value("--permission-mode"),
            });
        }
        _ => match parse_desktop_args(rest) {
            DesktopArgs::Run(url) => desktop::run(url.as_deref()),
            DesktopArgs::Help => println!("{HELP}"),
            DesktopArgs::Version => println!("waddle {}", env!("CARGO_PKG_VERSION")),
            DesktopArgs::Error(msg) => {
                eprintln!("waddle: {msg}\n\n{HELP}");
                std::process::exit(2);
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| (*i).to_string()).collect()
    }

    #[test]
    fn parse_desktop_args_handles_help_version_url_and_unknown() {
        assert!(matches!(parse_desktop_args(&s(&[])), DesktopArgs::Run(None)));
        assert!(matches!(parse_desktop_args(&s(&["--help"])), DesktopArgs::Help));
        assert!(matches!(parse_desktop_args(&s(&["-h"])), DesktopArgs::Help));
        assert!(matches!(parse_desktop_args(&s(&["help"])), DesktopArgs::Help));
        assert!(matches!(parse_desktop_args(&s(&["--version"])), DesktopArgs::Version));
        assert!(matches!(
            parse_desktop_args(&s(&["--url", "http://127.0.0.1:7420"])),
            DesktopArgs::Run(Some(ref u)) if u == "http://127.0.0.1:7420"
        ));
        assert!(matches!(parse_desktop_args(&s(&["--url"])), DesktopArgs::Error(_)));
        assert!(matches!(parse_desktop_args(&s(&["--bogus"])), DesktopArgs::Error(_)));
        assert!(matches!(parse_desktop_args(&s(&["tasks"])), DesktopArgs::Error(_)));
    }
}
