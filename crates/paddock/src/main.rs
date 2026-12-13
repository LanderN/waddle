//! Paddock: desktop GUI, `paddock serve` daemon, `paddock bridge`, `paddock split`, and
//! `paddock remote`.

mod agent;
mod attach;
mod bots;
mod bridge;
mod bridge_agy;
mod bridge_codex;
mod chat;
mod control;
mod desktop;
mod forge;
mod hc;
mod layout;
mod machine;
mod notify;
mod placement;
mod planner;
mod probes;
mod projects;
mod server;
mod store;
mod titles;
mod transport;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("split") {
        std::process::exit(control::split(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("serve") {
        std::process::exit(server::run(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("remote") {
        std::process::exit(machine::serve(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("bridge") {
        let flag = |name: &str| args.iter().any(|a| a == name);
        let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
        let session = value("--session").unwrap_or_else(|| {
            eprintln!("usage: paddock bridge --session <id> [--agent claude|antigravity|codex] [--task <folder>] [--resume] [--bot]");
            std::process::exit(2)
        });
        let agent = match value("--agent") {
            Some(a) => agent::Agent::parse(&a).unwrap_or_else(|| {
                eprintln!("paddock bridge: unknown agent {a}");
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
            model: value("--model"),
            effort: value("--effort"),
            mode: value("--permission-mode"),
        });
    }

    let url = args
        .iter()
        .position(|a| a == "--url")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str);
    desktop::run(url);
}
