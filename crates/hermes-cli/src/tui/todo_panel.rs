// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The agent's to-do list, shown above the message box.

use serde_json::Value;

use super::one_line::{keep_start, plain};
use super::*;
use crate::theme::RatatuiColors;

const MAX_ITEMS_SHOWN: usize = 6;
/// More than most screens show. A title can be very long.
const MAX_TITLE_COLS: usize = 200;
/// The rows that the conversation keeps, with its borders, before the list gets any.
const CONVERSATION_ROWS: u16 = 10;

struct TodoItem {
    id: String,
    title: String,
    /// How far the item is, as shown between its brackets.
    mark: char,
    /// Whether this chat created or updated the item. The tool's list holds those of every chat.
    own: bool,
    /// Its place in the list.
    place: usize,
}

impl TodoItem {
    fn is_closed(&self) -> bool {
        matches!(self.mark, 'x' | '-')
    }
}

/// The items that this session's calls of the `todo` tool have named.
#[derive(Default)]
pub(super) struct TodoList {
    session: String,
    items: Vec<TodoItem>,
    next_place: usize,
    batch: Batch,
}

/// What the model asked for in one step. The calls end in any order. The result of an update names
/// only the item, a failed one not even that, and a step that the agent rolls back sends none.
#[derive(Default)]
struct Batch {
    /// The title of each item to create, with its place.
    creates: Vec<(Value, usize)>,
    updates: Vec<Value>,
    /// The item of each update that succeeded.
    updated: Vec<Value>,
}

impl TodoList {
    /// Takes in a step of the model, a call of the tool or its result. Other calls have no `todo`.
    pub(super) fn on_event(&mut self, event: &Value) {
        let todo = &event["todo"];
        if event["ui_event"] == "step" {
            self.batch = Batch::default();
        } else if event["ui_event"] == "tool_start" {
            if todo["action"] == "update" {
                self.batch.updates.push(todo.clone());
            } else if todo["action"] == "create" {
                let place = self.new_place();
                self.batch.creates.push((todo["title"].clone(), place));
            }
        } else if event["ui_event"] == "tool_complete" {
            if let Some(items) = todo["todos"].as_array() {
                items.iter().for_each(|item| self.put(item, false));
            }
            // Only the result of a call that created or updated an item has an `id`.
            self.put(todo, true);
            if todo["action"] == "updated" {
                self.batch.updated.push(todo["id"].clone());
                self.apply_updates(&todo["id"]);
            }
        }
    }

    /// Shows the updates of an item once all of them have succeeded. Before that, nobody can tell
    /// which of them the results are for, and a failed one must not show.
    fn apply_updates(&mut self, id: &Value) {
        let updates = self.batch.updates.iter();
        let updates: Vec<_> = updates
            .filter(|update| update["id"] == *id)
            .cloned()
            .collect();
        let succeeded = self.batch.updated.iter().filter(|done| *done == id).count();
        if succeeded == updates.len() {
            updates.iter().for_each(|update| self.put(update, true));
        }
    }

    fn new_place(&mut self) -> usize {
        self.next_place += 1;
        self.next_place
    }

    /// Changes the item that has the same `id`, or adds it.
    fn put(&mut self, item: &Value, own: bool) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        let title = item["title"]
            .as_str()
            .map(|title| keep_start(&plain(title), MAX_TITLE_COLS))
            .filter(|title| !title.is_empty());
        // The result of a new item has the status `ok`.
        let status = item["status"].as_str().filter(|status| *status != "ok");
        let mark = status.map(|status| match status {
            "completed" => 'x',
            "cancelled" => '-',
            "in_progress" => '>',
            _ => ' ',
        });
        if !self.items.iter().any(|known| known.id == id) {
            let creates = &mut self.batch.creates;
            let asked = creates
                .iter()
                .position(|(title, _)| *title == item["title"]);
            let asked = asked.map(|at| creates.remove(at).1);
            let place = asked.unwrap_or_else(|| self.new_place());
            self.items.push(TodoItem {
                id: id.to_string(),
                title: String::new(),
                mark: ' ',
                own: false,
                place,
            });
            self.items.sort_by_key(|item| item.place);
        }
        for known in self.items.iter_mut().filter(|known| known.id == id) {
            known.own |= own;
            known.mark = mark.unwrap_or(known.mark);
            if let Some(title) = &title {
                known.title.clone_from(title);
            }
        }
    }

    /// The items to show. The title of an earlier chat's item is unknown until a result lists it.
    fn shown(&self) -> impl Iterator<Item = &TodoItem> {
        let own = self.items.iter().filter(|item| item.own);
        own.filter(|item| !item.title.is_empty())
    }

    /// A finished list goes when the next turn or command starts.
    pub(super) fn turn_started(&mut self) {
        self.batch = Batch::default();
        let mut own = self.items.iter().filter(|item| item.own);
        if own.all(TodoItem::is_closed) {
            self.items.iter_mut().for_each(|item| item.own = false);
        }
    }

    /// Drops the list once the conversation holds no prompt. `/reset` keeps the session's ID.
    pub(super) fn conversation_changed(&mut self, app: &App) {
        let is_prompt = |message: &Message| message.role == hermes_core::MessageRole::User;
        if !app.messages.iter().any(is_prompt) {
            *self = Self::default();
        }
    }

    /// Drops the list of another session. One that gets a new ID during a turn is the same session.
    fn enter(&mut self, session: &str, working: bool) {
        if self.session != session {
            if !working {
                *self = Self::default();
            }
            self.session = session.to_string();
        }
    }

    /// At most `rows` lines: the items in work whilst a turn runs, else only a count.
    fn lines(&self, working: bool, rows: usize) -> Vec<String> {
        let items: Vec<_> = self.shown().collect();
        let total = items.len();
        if total == 0 || rows == 0 {
            return Vec::new();
        }
        let done = items.iter().filter(|item| item.is_closed()).count();
        if !working {
            let mut line = format!(" ▸ To-do ({done}/{total})");
            if done < total {
                line.push_str(&format!(" · {} still pending", total - done));
            }
            return vec![line];
        }
        let room = MAX_ITEMS_SHOWN.min(rows - 1);
        let first_open = items.iter().position(|item| !item.is_closed());
        // The first open item stays in view, below the last closed one if there is room for both.
        let start = first_open
            .unwrap_or(total)
            .saturating_sub(usize::from(room > 1))
            .min(total.saturating_sub(room));
        let shown = items.iter().skip(start).take(room);
        let items = shown.map(|item| format!("   [{}] {}", item.mark, item.title));
        std::iter::once(format!(" ▾ To-do ({done}/{total})"))
            .chain(items)
            .collect()
    }
}

/// Draws the list at the foot of `area` and returns what is left for the conversation.
pub(super) fn render(
    frame: &mut Frame,
    app: &App,
    state: &mut TuiState,
    area: Rect,
    colors: &RatatuiColors,
) -> Rect {
    state.todos.enter(&app.session_id, state.processing);
    let rows = usize::from(area.height.saturating_sub(CONVERSATION_ROWS));
    let lines = state.todos.lines(state.processing, rows);
    let constraints = [Constraint::Min(0), Constraint::Length(lines.len() as u16)];
    let [conversation, panel] = Layout::vertical(constraints).areas(area);
    let width = usize::from(panel.width);
    let lines = lines.iter().map(|line| Line::from(keep_start(line, width)));
    let style = Style::default()
        .fg(colors.status_bar_text)
        .bg(colors.background);
    let list = Paragraph::new(lines.collect::<Vec<_>>()).style(style);
    frame.render_widget(list, panel);
    conversation
}

#[cfg(test)]
#[path = "tests/todo_panel_contract.rs"]
mod tests;
