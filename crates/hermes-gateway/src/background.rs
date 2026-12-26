// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Background task management for the gateway.
//!
//! Supports /background and /btw commands that run agent tasks asynchronously.

use crate::session_control::ActiveSessionControl;
use hermes_core::sync::MutexExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Default retention window for finished (`Completed`, `Failed`, `Cancelled`) tasks.
pub const DEFAULT_TASK_RETENTION: jiff::SignedDuration = jiff::SignedDuration::from_hours(1);

const CANCEL_MESSAGE: &str = "User cancelled this background task.";

/// Status of a background task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Completed,
    Failed(String),
    Cancelled,
}

/// A background task entry.
pub struct BackgroundTask {
    pub id: String,
    /// The conversation that started it, and the only one that can see or cancel it.
    pub session_key: String,
    pub prompt: String,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub created_at: jiff::Timestamp,
    /// When the run ended. A cancelled task has none until its run stops.
    pub finished_at: Option<jiff::Timestamp>,
    /// Interrupts the run, once its agent has attached.
    control: Option<Arc<dyn ActiveSessionControl>>,
}

impl std::fmt::Debug for BackgroundTask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackgroundTask")
            .field("id", &self.id)
            .field("session_key", &self.session_key)
            .field("prompt", &self.prompt)
            .field("status", &self.status)
            .field("result", &self.result)
            .field("created_at", &self.created_at)
            .field("finished_at", &self.finished_at)
            .field("has_control", &self.control.is_some())
            .finish()
    }
}

/// Manages background tasks.
pub struct BackgroundTaskManager {
    tasks: Arc<Mutex<HashMap<String, BackgroundTask>>>,
    max_concurrent: usize,
    retention: jiff::SignedDuration,
}

impl BackgroundTaskManager {
    pub fn new(max_concurrent: usize) -> Self {
        Self::with_retention(max_concurrent, DEFAULT_TASK_RETENTION)
    }

    /// Create a manager with an explicit retention window for finished tasks.
    #[must_use]
    pub fn with_retention(max_concurrent: usize, retention: jiff::SignedDuration) -> Self {
        Self {
            tasks: Arc::new(Mutex::new(HashMap::new())),
            max_concurrent,
            retention,
        }
    }

    fn retain_active_after(tasks: &mut HashMap<String, BackgroundTask>, cutoff: jiff::Timestamp) {
        tasks.retain(|_, t| t.finished_at.is_none_or(|at| at > cutoff));
    }

    fn retain_active_and_fresh(
        tasks: &mut HashMap<String, BackgroundTask>,
        max_age: jiff::SignedDuration,
    ) {
        // An age beyond the earliest instant keeps every task.
        let Ok(cutoff) = jiff::Timestamp::now().checked_sub(max_age) else {
            return;
        };
        Self::retain_active_after(tasks, cutoff);
    }

    /// Submit a new background task.
    pub fn submit(&self, session_key: &str, prompt: String) -> Result<String, String> {
        self.submit_with_id(Uuid::new_v4().to_string(), session_key, prompt)
    }

    /// Submit a background task with a caller-chosen id (e.g. `bg_…` / `btw_…`).
    ///
    /// The error is the reply for the person who asked, so it names no id or internal detail.
    pub fn submit_with_id(
        &self,
        id: String,
        session_key: &str,
        prompt: String,
    ) -> Result<String, String> {
        // Held until the task is stored, so 2 submissions cannot both take the last place.
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, self.retention);
        let running_count = tasks.values().filter(|t| t.finished_at.is_none()).count();
        if running_count >= self.max_concurrent {
            return Err(format!(
                "⏳ This background task did not start, because {} are already running across all \
                 chats, which is the limit. Wait for one to finish, or use /background list to see \
                 this chat's tasks and /background cancel <task-id> to free a place. Then send \
                 your command again.",
                self.max_concurrent
            ));
        }
        if tasks.contains_key(&id) {
            return Err("This background task did not start. Send your command again.".to_string());
        }

        let task = BackgroundTask {
            id: id.clone(),
            session_key: session_key.to_string(),
            prompt,
            status: TaskStatus::Running,
            result: None,
            created_at: jiff::Timestamp::now(),
            finished_at: None,
            control: None,
        };
        tasks.insert(id.clone(), task);
        Ok(id)
    }

    /// Record that a task's run ended with a result. Returns `false`, and keeps the status,
    /// if the task was no longer running: its result must not be posted.
    #[must_use]
    pub fn complete(&self, id: &str, result: String) -> bool {
        self.finish(id, TaskStatus::Completed, Some(result))
    }

    /// Record that a task's run ended with an error. Returns `false` as [`Self::complete`] does.
    #[must_use]
    pub fn fail(&self, id: &str, error: String) -> bool {
        self.finish(id, TaskStatus::Failed(error), None)
    }

    fn finish(&self, id: &str, status: TaskStatus, result: Option<String>) -> bool {
        let mut tasks = self.tasks.lock_or_recover();
        let Some(task) = tasks.get_mut(id) else {
            return false;
        };
        task.finished_at.get_or_insert_with(jiff::Timestamp::now);
        let control = task.control.take();
        let updated = if task.status == TaskStatus::Running {
            task.status = status;
            task.result = result;
            true
        } else {
            false
        };
        drop(tasks);
        drop(control);
        updated
    }

    /// Attach the control that interrupts a task's run. A task cancelled before its agent
    /// was ready is interrupted now.
    pub(crate) fn attach_control(&self, id: &str, control: Arc<dyn ActiveSessionControl>) -> bool {
        let mut tasks = self.tasks.lock_or_recover();
        let Some(task) = tasks.get_mut(id) else {
            return false;
        };
        let interrupt_now = task.status == TaskStatus::Cancelled;
        if !interrupt_now {
            task.control = Some(Arc::clone(&control));
        }
        drop(tasks);
        if interrupt_now {
            control.interrupt(CANCEL_MESSAGE);
        }
        true
    }

    /// Cancel a running task of this conversation and interrupt its run. The task keeps its
    /// place until [`Self::complete`] or [`Self::fail`] records that the run has ended.
    pub fn cancel(&self, session_key: &str, id: &str) -> bool {
        let mut tasks = self.tasks.lock_or_recover();
        let control = tasks
            .get_mut(id)
            .filter(|t| t.session_key == session_key && t.status == TaskStatus::Running)
            .map(|task| {
                task.status = TaskStatus::Cancelled;
                task.control.take()
            });
        drop(tasks);
        let Some(control) = control else {
            return false;
        };
        if let Some(control) = control {
            control.interrupt(CANCEL_MESSAGE);
        }
        true
    }

    /// Get the status of a task of this conversation.
    pub fn get_status(&self, session_key: &str, id: &str) -> Option<TaskStatus> {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, self.retention);
        tasks
            .get(id)
            .filter(|t| t.session_key == session_key)
            .map(|t| t.status.clone())
    }

    /// List the tasks of this conversation that are active or finished recently.
    pub fn list_tasks(&self, session_key: &str) -> Vec<(String, TaskStatus, String)> {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, self.retention);
        tasks
            .values()
            .filter(|t| t.session_key == session_key)
            .map(|t| (t.id.clone(), t.status.clone(), t.prompt.clone()))
            .collect()
    }

    /// Get the result of a task of this conversation.
    pub fn get_result(&self, session_key: &str, id: &str) -> Option<String> {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, self.retention);
        tasks
            .get(id)
            .filter(|t| t.session_key == session_key)
            .and_then(|t| t.result.clone())
    }

    /// Clean up completed/failed/cancelled tasks finished longer ago than `max_age`.
    pub fn cleanup(&self, max_age: jiff::SignedDuration) {
        let mut tasks = self.tasks.lock_or_recover();
        Self::retain_active_and_fresh(&mut tasks, max_age);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_submit_and_complete() {
        let mgr = BackgroundTaskManager::new(5);
        let id = mgr.submit("chat", "test task".to_string()).unwrap();
        assert_eq!(mgr.get_status("chat", &id), Some(TaskStatus::Running));
        assert!(mgr.complete(&id, "done".to_string()));
        assert_eq!(mgr.get_status("chat", &id), Some(TaskStatus::Completed));
        assert_eq!(mgr.get_result("chat", &id), Some("done".to_string()));
    }

    #[test]
    fn test_max_concurrent() {
        let mgr = BackgroundTaskManager::new(1);
        let _id1 = mgr.submit("chat", "task 1".to_string()).unwrap();
        let result = mgr.submit("chat", "task 2".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_cancel() {
        let mgr = BackgroundTaskManager::new(5);
        let id = mgr.submit("chat", "task".to_string()).unwrap();
        assert!(mgr.cancel("chat", &id));
        assert_eq!(mgr.get_status("chat", &id), Some(TaskStatus::Cancelled));
    }

    #[test]
    fn test_list_tasks() {
        let mgr = BackgroundTaskManager::new(5);
        mgr.submit("chat", "task 1".to_string()).unwrap();
        mgr.submit("chat", "task 2".to_string()).unwrap();
        assert_eq!(mgr.list_tasks("chat").len(), 2);
    }

    #[test]
    fn test_submit_with_id_duplicate_and_cleanup() {
        let mgr = BackgroundTaskManager::new(3);
        let id = mgr
            .submit_with_id("bg_1".to_string(), "chat", "p1".to_string())
            .unwrap();
        assert_eq!(
            mgr.submit_with_id("bg_1".to_string(), "chat", "dup".to_string()),
            Err("This background task did not start. Send your command again.".to_string())
        );
        let running = mgr
            .submit_with_id("bg_2".to_string(), "chat", "p2".to_string())
            .unwrap();
        assert!(mgr.complete(&id, "ok".to_string()));
        mgr.cleanup(jiff::SignedDuration::from_secs(-60));
        assert_eq!(mgr.get_status("chat", &id), None);
        assert_eq!(mgr.get_status("chat", &running), Some(TaskStatus::Running));
    }

    #[test]
    fn auto_retention_evicts_finished_tasks_on_submit_and_list_whilst_keeping_running() {
        let mgr = BackgroundTaskManager::with_retention(3, jiff::SignedDuration::from_secs(-1));
        for id in ["done", "failed", "cancelled"] {
            mgr.submit_with_id(id.into(), "chat", "p".into()).unwrap();
        }
        assert!(mgr.complete("done", "ok".into()));
        assert!(mgr.fail("failed", "boom".into()));
        assert!(mgr.cancel("chat", "cancelled"));
        // Cancelling an already-completed task returns false without overwriting status.
        assert!(!mgr.cancel("chat", "done"));
        // With negative retention, get_status prunes expired finished tasks immediately.
        assert_eq!(mgr.get_status("chat", "done"), None);
        let fresh = BackgroundTaskManager::with_retention(3, jiff::SignedDuration::from_secs(60));
        fresh
            .submit_with_id("kept".into(), "chat", "p".into())
            .unwrap();
        assert!(fresh.complete("kept", "ok".into()));
        assert!(!fresh.cancel("chat", "kept"));
        assert_eq!(
            fresh.get_status("chat", "kept"),
            Some(TaskStatus::Completed)
        );

        // Submitting reuses an evicted id and clears expired finished tasks. A cancelled task
        // stays until its run ends.
        mgr.submit_with_id("done".into(), "chat", "reused".into())
            .unwrap();
        assert_eq!(mgr.get_status("chat", "done"), Some(TaskStatus::Running));
        assert_eq!(mgr.get_status("chat", "failed"), None);
        assert_eq!(
            mgr.get_status("chat", "cancelled"),
            Some(TaskStatus::Cancelled)
        );
        assert!(!mgr.fail("cancelled", "late".into()));

        // Listing also prunes finished tasks whilst preserving running ones.
        let listed = mgr.list_tasks("chat");
        assert_eq!(
            listed,
            [(
                "done".to_string(),
                TaskStatus::Running,
                "reused".to_string()
            )]
        );
        assert_eq!(mgr.get_status("chat", "cancelled"), None);
    }

    #[test]
    fn cleanup_measures_age_from_finished_at_and_handles_max_duration() {
        let mgr = BackgroundTaskManager::new(3);
        let id = mgr.submit("chat", "p1".into()).unwrap();
        let set_times = |created_at, finished_at| {
            let mut tasks = mgr.tasks.lock_or_recover();
            let task = tasks.get_mut(&id).expect("task");
            task.created_at = created_at;
            task.finished_at = finished_at;
        };
        let two_hours_ago = jiff::Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(2))
            .expect("timestamp");
        set_times(two_hours_ago, None);
        assert!(mgr.complete(&id, "fresh finish".into()));

        // A task that has just finished stays, however long ago it started.
        mgr.cleanup(DEFAULT_TASK_RETENTION);
        assert_eq!(mgr.get_status("chat", &id), Some(TaskStatus::Completed));

        // An age that reaches past the earliest instant keeps every task.
        set_times(two_hours_ago, Some(jiff::Timestamp::MIN));
        mgr.cleanup(jiff::SignedDuration::MAX);
        assert_eq!(
            mgr.tasks
                .lock_or_recover()
                .get(&id)
                .map(|t| t.status.clone()),
            Some(TaskStatus::Completed)
        );

        set_times(two_hours_ago, Some(two_hours_ago));
        mgr.cleanup(DEFAULT_TASK_RETENTION);
        assert_eq!(mgr.get_status("chat", &id), None);
    }

    #[test]
    fn cleanup_zero_drops_same_tick_finish_and_getters_prune_expired_tasks() {
        let mgr = BackgroundTaskManager::new(2);
        let id = mgr.submit("chat", "p".into()).unwrap();
        assert!(mgr.complete(&id, "answer".into()));
        let dbg = format!("{:?}", mgr.tasks.lock_or_recover().get(&id).unwrap());
        assert!(
            dbg.contains("BackgroundTask") && dbg.contains("has_control"),
            "{dbg}"
        );
        let exact = mgr
            .tasks
            .lock_or_recover()
            .get(&id)
            .unwrap()
            .finished_at
            .unwrap();
        BackgroundTaskManager::retain_active_after(&mut mgr.tasks.lock_or_recover(), exact);
        assert_eq!(mgr.get_status("chat", &id), None);

        let retained = BackgroundTaskManager::with_retention(2, DEFAULT_TASK_RETENTION);
        let expired = retained.submit("chat", "old".into()).unwrap();
        assert!(retained.complete(&expired, "stale".into()));
        let two_hours_ago = jiff::Timestamp::now()
            .checked_sub(jiff::SignedDuration::from_hours(2))
            .expect("timestamp");
        retained
            .tasks
            .lock_or_recover()
            .get_mut(&expired)
            .expect("task")
            .finished_at = Some(two_hours_ago);
        assert_eq!(retained.get_status("chat", &expired), None);

        let expired_res = retained.submit("chat", "old2".into()).unwrap();
        assert!(retained.complete(&expired_res, "stale2".into()));
        retained
            .tasks
            .lock_or_recover()
            .get_mut(&expired_res)
            .expect("task")
            .finished_at = Some(two_hours_ago);
        assert_eq!(retained.get_result("chat", &expired_res), None);
    }

    #[test]
    fn finish_preserves_first_timestamp_and_interrupts_run_outside_lock() {
        struct ReentrantControl {
            mgr: BackgroundTaskManager,
            task_id: String,
            seen_status: std::sync::Mutex<Option<TaskStatus>>,
        }

        impl ActiveSessionControl for ReentrantControl {
            fn interrupt(&self, _message: &str) {
                *self.seen_status.lock_or_recover() = self.mgr.get_status("chat", &self.task_id);
            }
        }

        let mgr = BackgroundTaskManager::new(2);
        let id = mgr.submit("chat", "task".into()).unwrap();
        let control = Arc::new(ReentrantControl {
            mgr: BackgroundTaskManager {
                tasks: Arc::clone(&mgr.tasks),
                max_concurrent: mgr.max_concurrent,
                retention: mgr.retention,
            },
            task_id: id.clone(),
            seen_status: std::sync::Mutex::new(None),
        });
        assert!(mgr.attach_control(&id, control.clone()));
        assert!(mgr.cancel("chat", &id));
        assert_eq!(
            *control.seen_status.lock_or_recover(),
            Some(TaskStatus::Cancelled)
        );
        // Attaching after cancellation also interrupts without holding the tasks lock.
        let late_id = mgr.submit("chat", "late".into()).unwrap();
        assert!(mgr.cancel("chat", &late_id));
        let late_control = Arc::new(ReentrantControl {
            mgr: BackgroundTaskManager {
                tasks: Arc::clone(&mgr.tasks),
                max_concurrent: mgr.max_concurrent,
                retention: mgr.retention,
            },
            task_id: late_id.clone(),
            seen_status: std::sync::Mutex::new(None),
        });
        assert!(mgr.attach_control(&late_id, late_control.clone()));
        assert_eq!(
            *late_control.seen_status.lock_or_recover(),
            Some(TaskStatus::Cancelled)
        );
        // Duplicate finish preserves the original finished_at and drops control.
        assert!(!mgr.fail(&id, "stopped".into()));
        let first_finish = mgr.tasks.lock_or_recover().get(&id).unwrap().finished_at;
        assert!(first_finish.is_some());
        assert!(mgr
            .tasks
            .lock_or_recover()
            .get(&id)
            .unwrap()
            .control
            .is_none());
        let earlier = first_finish
            .unwrap()
            .checked_sub(jiff::SignedDuration::from_secs(60))
            .unwrap();
        mgr.tasks
            .lock_or_recover()
            .get_mut(&id)
            .unwrap()
            .finished_at = Some(earlier);
        assert!(!mgr.complete(&id, "ignored".into()));
        assert_eq!(
            mgr.tasks.lock_or_recover().get(&id).unwrap().finished_at,
            Some(earlier)
        );
    }

    #[test]
    fn submissions_at_the_same_time_accept_exactly_the_limit() {
        for _ in 0..50 {
            let mgr = BackgroundTaskManager::new(4);
            let start = std::sync::Barrier::new(16);
            let accepted = std::thread::scope(|scope| {
                let submissions: Vec<_> = (0..16)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            mgr.submit("chat", "task".into()).is_ok()
                        })
                    })
                    .collect();
                submissions
                    .into_iter()
                    .map(|submission| submission.join().unwrap())
                    .filter(|accepted| *accepted)
                    .count()
            });
            assert_eq!(accepted, 4);
            assert_eq!(mgr.list_tasks("chat").len(), 4);
        }
    }

    #[test]
    fn a_run_that_ends_as_it_is_cancelled_has_one_outcome() {
        for _ in 0..50 {
            let mgr = BackgroundTaskManager::new(1);
            let id = mgr.submit("chat", "task".into()).unwrap();
            let start = std::sync::Barrier::new(2);
            let (completed, cancelled) = std::thread::scope(|scope| {
                let run = scope.spawn(|| {
                    start.wait();
                    mgr.complete(&id, "answer".into())
                });
                start.wait();
                let cancelled = mgr.cancel("chat", &id);
                (run.join().unwrap(), cancelled)
            });
            assert_ne!(completed, cancelled);
            let expected = if cancelled {
                (Some(TaskStatus::Cancelled), None)
            } else {
                (Some(TaskStatus::Completed), Some("answer".to_string()))
            };
            let outcome = (mgr.get_status("chat", &id), mgr.get_result("chat", &id));
            assert_eq!(outcome, expected);
            // Either way the run has ended, so its place is free.
            mgr.submit("chat", "next".into()).unwrap();
        }
    }
}
