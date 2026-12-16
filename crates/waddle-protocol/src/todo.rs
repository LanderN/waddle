//! The owner's todo list: open work the agents keep track of, shown in the Todos pane. `waddle
//! todo` and the server keep it in `todos.json` (see the `todos` module of the `waddle` crate).

use serde::{Deserialize, Serialize};

use crate::model::ReviewState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    /// The owner has to act.
    NeedsYou,
    /// Blocked on someone or something, named in `waiting_on`.
    Waiting,
    /// Not started.
    Planned,
    /// Set aside on purpose: open, nobody working on it, not blocked.
    Parked,
    Done,
    Canceled,
}

impl TodoStatus {
    pub const OPEN: [TodoStatus; 4] = [TodoStatus::NeedsYou, TodoStatus::Waiting, TodoStatus::Planned, TodoStatus::Parked];
    pub const ALL: [TodoStatus; 6] = [
        TodoStatus::NeedsYou,
        TodoStatus::Waiting,
        TodoStatus::Planned,
        TodoStatus::Parked,
        TodoStatus::Done,
        TodoStatus::Canceled,
    ];

    pub fn is_open(self) -> bool {
        Self::OPEN.contains(&self)
    }

    /// The name `waddle todo` and `todos.json` use.
    pub fn name(self) -> &'static str {
        match self {
            TodoStatus::NeedsYou => "needs_you",
            TodoStatus::Waiting => "waiting",
            TodoStatus::Planned => "planned",
            TodoStatus::Parked => "parked",
            TodoStatus::Done => "done",
            TodoStatus::Canceled => "canceled",
        }
    }

    pub fn parse(name: &str) -> Option<TodoStatus> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }

    /// The column heading in the Todos pane.
    pub fn title(self) -> &'static str {
        match self {
            TodoStatus::NeedsYou => "Needs you",
            TodoStatus::Waiting => "Waiting",
            TodoStatus::Planned => "Planned",
            TodoStatus::Parked => "Parked",
            TodoStatus::Done => "Done",
            TodoStatus::Canceled => "Canceled",
        }
    }
}

/// Field names are camelCase so `todos.json` reads the same as the list Paseo's Tasks plugin kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    pub id: String,
    pub title: String,
    pub status: TodoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
    /// Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Full URLs: merge requests, issues, docs.
    #[serde(default)]
    pub links: Vec<String>,
    /// UTC, `2026-12-15T08:30:00.000Z`.
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
}

/// The state of a linked GitLab merge request or Linear issue.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LinkState {
    /// `blocked`: a failed pipeline or merge conflicts.
    Mr { state: ReviewState, blocked: bool },
    /// Linear's workflow state: `kind` is its type (triage, backlog, unstarted, started,
    /// completed, canceled), `color` its `#rrggbb`.
    Issue { kind: String, name: String, color: String },
}

/// A link as its reference: `clogics!3447`, `hawkeye#12`, `COR-1191`, else the URL without its scheme.
pub fn link_label(url: &str) -> String {
    if let Some((before, after)) = url.split_once("/-/") {
        let repo = before.rsplit('/').next().unwrap_or(before);
        for (kind, sign) in [("merge_requests/", '!'), ("issues/", '#')] {
            if let Some(rest) = after.strip_prefix(kind) {
                let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if !number.is_empty() {
                    return format!("{repo}{sign}{number}");
                }
            }
        }
    }
    if let Some((_, rest)) = url.split_once("linear.app/")
        && let Some((_, rest)) = rest.split_once("/issue/")
    {
        let key = rest.split('/').next().unwrap_or(rest);
        if crate::time::is_issue_key(key) {
            return key.to_string();
        }
    }
    url.trim_start_matches("https://").trim_start_matches("http://").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_show_as_their_reference() {
        assert_eq!(link_label("https://gitlab.com/basaltians/core/clogics/-/merge_requests/3447"), "clogics!3447");
        assert_eq!(link_label("https://gitlab.com/g/hawkeye/-/issues/12#note_1"), "hawkeye#12");
        assert_eq!(link_label("https://linear.app/basalte/issue/COR-1191/some-title"), "COR-1191");
        assert_eq!(link_label("https://example.com/doc"), "example.com/doc");
    }

    #[test]
    fn reads_a_paseo_task() {
        let json = r#"{"id":"abe5f9","title":"Land it","status":"waiting","waitingOn":"review",
            "links":["https://x"],"createdAt":"2026-12-10T08:00:00.000Z","updatedAt":"2026-12-10T08:00:00.000Z"}"#;
        let todo: Todo = serde_json::from_str(json).unwrap();
        assert_eq!(todo.status, TodoStatus::Waiting);
        assert_eq!(todo.waiting_on.as_deref(), Some("review"));
        assert!(serde_json::to_string(&todo).unwrap().contains(r#""waitingOn":"review""#));
        let parked: Todo = serde_json::from_str(&json.replace(r#""waiting""#, r#""parked""#)).unwrap();
        assert!(parked.status.is_open());
        assert!(serde_json::to_string(&parked).unwrap().contains(r#""status":"parked""#));
        assert_eq!(TodoStatus::parse("parked"), Some(TodoStatus::Parked));
    }
}
