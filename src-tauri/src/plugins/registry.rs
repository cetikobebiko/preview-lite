//! Plugin registry data structures, typed envelopes, and thread-safe in-memory state tracking.

use super::error::PluginErrorWire;
use super::manifest::{PluginHook, PluginPermission};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::RwLock;

/// Maximum number of finished (terminal) execution records retained in memory.
pub const MAX_TERMINAL_EXECUTION_RECORDS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledPluginInfoV1 {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    pub permissions: Vec<PluginPermission>,
    pub hooks: Vec<PluginHook>,
    pub main_script: String,
    pub enabled: bool,
    pub installed_at_rfc3339: String,
    pub install_dir: String,
    pub package_digest: String,
    pub manifest_digest: String,
    pub script_digest: String,
    pub reviewed_package_digest: String,
    pub reviewed_permissions: Vec<PluginPermission>,
    pub consent_granted: bool,
    pub consent_policy_version: u32,
}

pub type InstalledPluginInfo = InstalledPluginInfoV1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginRegistryEnvelopeV1 {
    pub schema_version: u32, // Strictly 1
    pub entries: Vec<InstalledPluginInfoV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginHookRequestV1 {
    pub schema_version: u32, // Strictly 1
    pub execution_id: String,
    pub plugin_id: String,
    pub hook: PluginHook,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginHookResultV1 {
    pub schema_version: u32, // Strictly 1
    pub execution_id: String,
    pub text: Option<String>,
    pub logs: Vec<String>,
    pub notifications: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExecutionState {
    Pending,
    Running,
    Completed,
    Cancelled,
    Failed,
    TimedOut,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginExecutionStatus {
    pub execution_id: String,
    pub plugin_id: String,
    pub hook_name: String,
    pub state: ExecutionState,
    #[serde(default)]
    pub result: Option<PluginHookResultV1>,
    #[serde(default)]
    pub error: Option<PluginErrorWire>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginExecutionStartResult {
    pub execution_id: String,
    pub plugin_id: String,
    pub state: ExecutionState,
}

pub struct ActiveExecutionRecord {
    pub status: PluginExecutionStatus,
    pub cancel_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterExecutionError {
    PluginBusy,
    DuplicateExecutionId,
}

#[derive(Default)]
struct ExecutionRegistryState {
    records: HashMap<String, ActiveExecutionRecord>,
    terminal_order: VecDeque<String>,
}

impl ExecutionRegistryState {
    fn is_terminal(state: ExecutionState) -> bool {
        !matches!(state, ExecutionState::Pending | ExecutionState::Running)
    }

    fn record_terminal_and_evict(&mut self, execution_id: &str, max_terminal: usize) {
        self.terminal_order.push_back(execution_id.to_string());
        while self.terminal_order.len() > max_terminal {
            if let Some(evicted_id) = self.terminal_order.pop_front() {
                if self
                    .records
                    .get(&evicted_id)
                    .is_some_and(|rec| Self::is_terminal(rec.status.state))
                {
                    self.records.remove(&evicted_id);
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct PluginExecutionRegistry {
    state: Arc<RwLock<ExecutionRegistryState>>,
    max_terminal_records: usize,
}

impl Default for PluginExecutionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginExecutionRegistry {
    pub fn new() -> Self {
        Self::with_max_terminal_records(MAX_TERMINAL_EXECUTION_RECORDS)
    }

    pub fn with_max_terminal_records(max_terminal_records: usize) -> Self {
        Self {
            state: Arc::new(RwLock::new(ExecutionRegistryState::default())),
            max_terminal_records,
        }
    }

    /// Checks if a plugin already has an active (Pending/Running) execution.
    pub async fn is_plugin_busy(&self, plugin_id: &str) -> bool {
        let state = self.state.read().await;
        state.records.values().any(|rec| {
            rec.status.plugin_id == plugin_id
                && matches!(
                    rec.status.state,
                    ExecutionState::Pending | ExecutionState::Running
                )
        })
    }

    /// Atomically verifies the `execution_id` is unused and the plugin has no active execution,
    /// then registers the newly initiated execution under a single write lock.
    pub async fn register_execution(
        &self,
        execution_id: String,
        plugin_id: String,
        hook_name: String,
        cancel_tx: tokio::sync::oneshot::Sender<()>,
    ) -> Result<(), RegisterExecutionError> {
        let mut state = self.state.write().await;
        if state.records.contains_key(&execution_id) {
            return Err(RegisterExecutionError::DuplicateExecutionId);
        }
        let plugin_busy = state.records.values().any(|rec| {
            rec.status.plugin_id == plugin_id
                && matches!(
                    rec.status.state,
                    ExecutionState::Pending | ExecutionState::Running
                )
        });
        if plugin_busy {
            return Err(RegisterExecutionError::PluginBusy);
        }
        state.records.insert(
            execution_id.clone(),
            ActiveExecutionRecord {
                status: PluginExecutionStatus {
                    execution_id,
                    plugin_id,
                    hook_name,
                    state: ExecutionState::Running,
                    result: None,
                    error: None,
                },
                cancel_tx: Some(cancel_tx),
            },
        );
        Ok(())
    }

    /// Retrieves status of an execution.
    pub async fn get_status(&self, execution_id: &str) -> Option<PluginExecutionStatus> {
        let state = self.state.read().await;
        state
            .records
            .get(execution_id)
            .map(|rec| rec.status.clone())
    }

    /// Marks an execution as completed with a successful structured result.
    pub async fn finish_success(&self, execution_id: &str, result: PluginHookResultV1) {
        let mut state = self.state.write().await;
        let transitioned = if let Some(rec) = state.records.get_mut(execution_id) {
            let was_terminal = ExecutionRegistryState::is_terminal(rec.status.state);
            rec.status.state = ExecutionState::Completed;
            rec.status.result = Some(result);
            rec.cancel_tx = None;
            !was_terminal
        } else {
            false
        };
        if transitioned {
            state.record_terminal_and_evict(execution_id, self.max_terminal_records);
        }
    }

    /// Marks an execution as failed with an error.
    pub async fn finish_error(
        &self,
        execution_id: &str,
        terminal_state: ExecutionState,
        error: PluginErrorWire,
    ) {
        let mut state = self.state.write().await;
        let transitioned = if let Some(rec) = state.records.get_mut(execution_id) {
            let was_terminal = ExecutionRegistryState::is_terminal(rec.status.state);
            rec.status.state = terminal_state;
            rec.status.error = Some(error);
            rec.cancel_tx = None;
            !was_terminal && ExecutionRegistryState::is_terminal(terminal_state)
        } else {
            false
        };
        if transitioned {
            state.record_terminal_and_evict(execution_id, self.max_terminal_records);
        }
    }

    /// Triggers cooperative cancellation on the execution.
    pub async fn cancel_execution(&self, execution_id: &str) -> bool {
        let mut state = self.state.write().await;
        if let Some(rec) = state.records.get_mut(execution_id) {
            if matches!(
                rec.status.state,
                ExecutionState::Pending | ExecutionState::Running
            ) {
                if let Some(tx) = rec.cancel_tx.take() {
                    let _ = tx.send(());
                }
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_result(execution_id: &str) -> PluginHookResultV1 {
        PluginHookResultV1 {
            schema_version: 1,
            execution_id: execution_id.to_string(),
            text: None,
            logs: Vec::new(),
            notifications: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[tokio::test]
    async fn register_execution_atomically_rejects_busy_plugin_and_duplicate_id() {
        let registry = PluginExecutionRegistry::new();
        let (tx1, _rx1) = tokio::sync::oneshot::channel();
        registry
            .register_execution(
                "exec-1".to_string(),
                "plugin-a".to_string(),
                "on_custom_command".to_string(),
                tx1,
            )
            .await
            .unwrap();

        // Same plugin with a different execution_id must be rejected as busy.
        let (tx2, _rx2) = tokio::sync::oneshot::channel();
        assert_eq!(
            registry
                .register_execution(
                    "exec-2".to_string(),
                    "plugin-a".to_string(),
                    "on_custom_command".to_string(),
                    tx2,
                )
                .await,
            Err(RegisterExecutionError::PluginBusy)
        );

        // Different plugin with duplicate execution_id must be rejected without overwriting.
        let (tx3, _rx3) = tokio::sync::oneshot::channel();
        assert_eq!(
            registry
                .register_execution(
                    "exec-1".to_string(),
                    "plugin-b".to_string(),
                    "on_custom_command".to_string(),
                    tx3,
                )
                .await,
            Err(RegisterExecutionError::DuplicateExecutionId)
        );
        assert_eq!(
            registry.get_status("exec-1").await.unwrap().plugin_id,
            "plugin-a"
        );

        // Even after completion, reusing an existing retained execution_id is rejected.
        registry.finish_success("exec-1", ok_result("exec-1")).await;
        let (tx4, _rx4) = tokio::sync::oneshot::channel();
        assert_eq!(
            registry
                .register_execution(
                    "exec-1".to_string(),
                    "plugin-a".to_string(),
                    "on_custom_command".to_string(),
                    tx4,
                )
                .await,
            Err(RegisterExecutionError::DuplicateExecutionId)
        );
    }

    #[tokio::test]
    async fn terminal_execution_records_are_bounded_and_evicted_fifo() {
        let registry = PluginExecutionRegistry::with_max_terminal_records(4);
        for idx in 0..10 {
            let exec_id = format!("exec-{idx}");
            let (tx, _rx) = tokio::sync::oneshot::channel();
            registry
                .register_execution(
                    exec_id.clone(),
                    "plugin-a".to_string(),
                    "on_custom_command".to_string(),
                    tx,
                )
                .await
                .unwrap();
            registry.finish_success(&exec_id, ok_result(&exec_id)).await;
        }

        for idx in 0..6 {
            assert!(
                registry.get_status(&format!("exec-{idx}")).await.is_none(),
                "older terminal record exec-{idx} should be evicted"
            );
        }
        for idx in 6..10 {
            assert!(
                registry.get_status(&format!("exec-{idx}")).await.is_some(),
                "recent terminal record exec-{idx} should be retained"
            );
        }
    }
}
