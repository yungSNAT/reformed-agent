// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Real todo backend: JSON file-based task list.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::tools::todo::TodoBackend;
use hermes_core::ToolError;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TodoItem {
    id: String,
    title: String,
    description: Option<String>,
    status: String,
    priority: String,
    created_at: String,
    /// Fields from a newer version or added by hand, written back as they were.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// File-based todo backend storing tasks as JSON.
pub struct FileTodoBackend {
    file_path: std::path::PathBuf,
}

fn check_title(title: &str) -> Result<(), ToolError> {
    if title.trim().is_empty() {
        return Err(ToolError::InvalidParams("'title' cannot be blank".into()));
    }
    Ok(())
}

impl FileTodoBackend {
    pub fn new(file_path: std::path::PathBuf) -> Self {
        Self { file_path }
    }

    pub fn default_path() -> Self {
        Self::new(hermes_config::hermes_home().join("todos.json"))
    }

    /// Keeps other running copies out from before the read until after the save.
    /// The lock sits beside the file that a link names, as the save replaces that
    /// file and another home may link to it too.
    fn lock(&self) -> Result<std::fs::File, ToolError> {
        let target = hermes_config::resolve_symlink_target(&self.file_path);
        hermes_config::loader::lock_for_update(&target)
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to lock todos: {}", e)))
    }

    /// Reads the file each time, as another running copy may have changed it.
    /// Only a missing file is an empty list: a file that cannot be read is an
    /// error, so that nothing is saved over it.
    fn load(&self) -> Result<Vec<TodoItem>, ToolError> {
        match std::fs::read(&self.file_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            read => read
                .map_err(|e| e.to_string())
                .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
                .map_err(|e| {
                    ToolError::ExecutionFailed(format!(
                        "Cannot read the to-do list {}, so it was left unchanged: {}. Repair or move the file.",
                        self.file_path.display(),
                        e
                    ))
                }),
        }
    }

    fn save(&self, items: &[TodoItem]) -> Result<(), ToolError> {
        hermes_config::atomic_json_write_pretty(&self.file_path, &json!(items))
            .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write todos: {}", e)))
    }
}

#[async_trait]
impl TodoBackend for FileTodoBackend {
    async fn create(
        &self,
        title: &str,
        description: Option<&str>,
        priority: Option<&str>,
    ) -> Result<String, ToolError> {
        check_title(title)?;
        let _lock = self.lock()?;
        let mut items = self.load()?;
        let id = uuid::Uuid::new_v4().to_string();
        let item = TodoItem {
            id: id.clone(),
            title: title.to_string(),
            description: description.map(String::from),
            status: "pending".to_string(),
            priority: priority.unwrap_or("medium").to_string(),
            created_at: hermes_core::time::now_rfc3339(),
            extra: Default::default(),
        };
        items.push(item.clone());
        self.save(&items)?;
        Ok(json!({"status": "ok", "id": id, "title": title}).to_string())
    }

    async fn update(
        &self,
        id: &str,
        title: Option<&str>,
        description: Option<&str>,
        status: Option<&str>,
        priority: Option<&str>,
    ) -> Result<String, ToolError> {
        title.map_or(Ok(()), check_title)?;
        let _lock = self.lock()?;
        let mut items = self.load()?;
        let item = items
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or_else(|| ToolError::NotFound(format!("Todo '{}' not found", id)))?;

        if let Some(t) = title {
            item.title = t.to_string();
        }
        if let Some(d) = description {
            item.description = Some(d.to_string());
        }
        if let Some(s) = status {
            item.status = s.to_string();
        }
        if let Some(p) = priority {
            item.priority = p.to_string();
        }

        self.save(&items)?;
        Ok(json!({"status": "ok", "id": id, "action": "updated"}).to_string())
    }

    async fn list(&self, status: Option<&str>) -> Result<String, ToolError> {
        let items = self.load()?;
        let filtered: Vec<&TodoItem> = match status {
            Some(s) => items.iter().filter(|i| i.status == s).collect(),
            None => items.iter().collect(),
        };
        let result: Vec<serde_json::Value> = filtered
            .iter()
            .map(|i| {
                json!({
                    "id": i.id,
                    "title": i.title,
                    "description": i.description,
                    "status": i.status,
                    "priority": i.priority,
                    "created_at": i.created_at,
                })
            })
            .collect();
        Ok(json!({"todos": result, "total": result.len()}).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_save_or_lock_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("todos.json");
        tokio::fs::create_dir(&folder).await.unwrap();
        let error = FileTodoBackend::new(folder).save(&[]).unwrap_err();
        assert!(error.to_string().contains("Failed to write todos: "));

        let file = tmp.path().join("file");
        tokio::fs::write(&file, "").await.unwrap();
        let backend = FileTodoBackend::new(file.join("todos.json"));
        for error in [
            backend.create("a", None, None).await.unwrap_err(),
            backend
                .update("id", None, None, None, None)
                .await
                .unwrap_err(),
        ] {
            assert!(
                error.to_string().contains("Failed to lock todos: "),
                "{error}"
            );
        }
    }
}
