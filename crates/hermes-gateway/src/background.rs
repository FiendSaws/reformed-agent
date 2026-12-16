//! Background task management for the gateway.
//!
//! Supports /background and /btw commands that run agent tasks asynchronously.

use hermes_core::sync::MutexExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Status of a background task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Running,
    Completed,
    Failed(String),
    Cancelled,
}

/// A background task entry.
#[derive(Debug)]
pub struct BackgroundTask {
    pub id: String,
    pub prompt: String,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub created_at: jiff::Timestamp,
}

/// Manages background tasks.
pub struct BackgroundTaskManager {
    tasks: Arc<Mutex<HashMap<String, BackgroundTask>>>,
    max_concurrent: usize,
}

impl BackgroundTaskManager {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            tasks: Arc::new(Mutex::new(HashMap::new())),
            max_concurrent,
        }
    }

    /// Submit a new background task.
    pub fn submit(&self, prompt: String) -> Result<String, String> {
        self.submit_with_id(Uuid::new_v4().to_string(), prompt)
    }

    /// Submit a background task with a caller-chosen id (e.g. Python-shaped `bg_…` / `btw_…`).
    pub fn submit_with_id(&self, id: String, prompt: String) -> Result<String, String> {
        let tasks = self.tasks.lock_or_recover();
        let running_count = tasks
            .values()
            .filter(|t| t.status == TaskStatus::Running)
            .count();
        if running_count >= self.max_concurrent {
            return Err(format!(
                "Maximum concurrent background tasks ({}) reached. Wait for a task to complete.",
                self.max_concurrent
            ));
        }
        if tasks.contains_key(&id) {
            return Err("Task id already exists".to_string());
        }
        drop(tasks);

        let task = BackgroundTask {
            id: id.clone(),
            prompt,
            status: TaskStatus::Running,
            result: None,
            created_at: jiff::Timestamp::now(),
        };

        self.tasks.lock_or_recover().insert(id.clone(), task);
        Ok(id)
    }

    /// Mark a task as completed with a result.
    pub fn complete(&self, id: &str, result: String) {
        if let Some(task) = self.tasks.lock_or_recover().get_mut(id) {
            task.status = TaskStatus::Completed;
            task.result = Some(result);
        }
    }

    /// Mark a task as failed.
    pub fn fail(&self, id: &str, error: String) {
        if let Some(task) = self.tasks.lock_or_recover().get_mut(id) {
            task.status = TaskStatus::Failed(error);
        }
    }

    /// Cancel a running task.
    pub fn cancel(&self, id: &str) -> bool {
        let mut tasks = self.tasks.lock_or_recover();
        if let Some(task) = tasks.get_mut(id) {
            if task.status == TaskStatus::Running {
                task.status = TaskStatus::Cancelled;
                return true;
            }
        }
        false
    }

    /// Get the status of a task.
    pub fn get_status(&self, id: &str) -> Option<TaskStatus> {
        self.tasks
            .lock_or_recover()
            .get(id)
            .map(|t| t.status.clone())
    }

    /// List all tasks.
    pub fn list_tasks(&self) -> Vec<(String, TaskStatus, String)> {
        self.tasks
            .lock_or_recover()
            .values()
            .map(|t| (t.id.clone(), t.status.clone(), t.prompt.clone()))
            .collect()
    }

    /// Get a task's result.
    pub fn get_result(&self, id: &str) -> Option<String> {
        self.tasks
            .lock_or_recover()
            .get(id)
            .and_then(|t| t.result.clone())
    }

    /// Clean up completed/failed/cancelled tasks older than the given duration.
    pub fn cleanup(&self, max_age: jiff::SignedDuration) {
        // An age beyond the earliest instant keeps every task.
        let cutoff = jiff::Timestamp::now()
            .checked_sub(max_age)
            .unwrap_or(jiff::Timestamp::MIN);
        let mut tasks = self.tasks.lock_or_recover();
        tasks.retain(|_, t| t.status == TaskStatus::Running || t.created_at > cutoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_submit_and_complete() {
        let mgr = BackgroundTaskManager::new(5);
        let id = mgr.submit("test task".to_string()).unwrap();
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Running));
        mgr.complete(&id, "done".to_string());
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Completed));
        assert_eq!(mgr.get_result(&id), Some("done".to_string()));
    }

    #[test]
    fn test_max_concurrent() {
        let mgr = BackgroundTaskManager::new(1);
        let _id1 = mgr.submit("task 1".to_string()).unwrap();
        let result = mgr.submit("task 2".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_cancel() {
        let mgr = BackgroundTaskManager::new(5);
        let id = mgr.submit("task".to_string()).unwrap();
        assert!(mgr.cancel(&id));
        assert_eq!(mgr.get_status(&id), Some(TaskStatus::Cancelled));
    }

    #[test]
    fn test_list_tasks() {
        let mgr = BackgroundTaskManager::new(5);
        mgr.submit("task 1".to_string()).unwrap();
        mgr.submit("task 2".to_string()).unwrap();
        assert_eq!(mgr.list_tasks().len(), 2);
    }

    #[test]
    fn test_submit_with_id_duplicate_and_cleanup() {
        let mgr = BackgroundTaskManager::new(3);
        let id = mgr
            .submit_with_id("bg_1".to_string(), "p1".to_string())
            .unwrap();
        assert_eq!(
            mgr.submit_with_id("bg_1".to_string(), "dup".to_string()),
            Err("Task id already exists".to_string())
        );
        let running = mgr
            .submit_with_id("bg_2".to_string(), "p2".to_string())
            .unwrap();
        mgr.complete(&id, "ok".to_string());
        mgr.cleanup(jiff::SignedDuration::from_secs(-60));
        assert_eq!(mgr.get_status(&id), None);
        assert_eq!(mgr.get_status(&running), Some(TaskStatus::Running));
    }
}
