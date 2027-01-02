// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[derive(Debug, Clone)]
pub struct ApiInboundRequest {
    pub request_id: String,
    pub session_id: String,
    pub user_id: String,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub personality: Option<String>,
    pub prompt: String,
}

#[derive(Clone)]
struct ApiServerRuntime {
    mailbox: Arc<RwLock<ResponseMailbox>>,
    response_store: Arc<RwLock<ResponseStore>>,
    run_cancels: Arc<RwLock<RunCancelRegistry>>,
    run_store: Arc<RwLock<RunStore>>,
    cron_scheduler: Arc<CronScheduler>,
    inbound_tx: Arc<RwLock<Option<mpsc::Sender<ApiInboundRequest>>>>,
    auth_token: Option<String>,
}

// ---------------------------------------------------------------------------
// Pending response mailbox
// ---------------------------------------------------------------------------

/// Holds pending responses that will be sent back to HTTP callers.
#[derive(Default)]
struct ResponseMailbox {
    pending: HashMap<String, mpsc::Sender<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredApiResponse {
    response: serde_json::Value,
    conversation_history: Vec<ChatMessage>,
}

#[derive(Debug)]
struct ResponseStore {
    max_size: usize,
    entries: HashMap<String, StoredApiResponse>,
    lru: VecDeque<String>,
    conversation_to_response: HashMap<String, String>,
}

impl ResponseStore {
    fn new(max_size: usize) -> Self {
        Self {
            max_size,
            entries: HashMap::new(),
            lru: VecDeque::new(),
            conversation_to_response: HashMap::new(),
        }
    }

    fn put(&mut self, id: impl Into<String>, response: StoredApiResponse) {
        let id = id.into();
        self.entries.insert(id.clone(), response);
        self.touch(&id);
        self.evict_if_needed();
    }

    fn get(&mut self, id: &str) -> Option<StoredApiResponse> {
        if self.entries.contains_key(id) {
            self.touch(id);
        }
        self.entries.get(id).cloned()
    }

    fn delete(&mut self, id: &str) -> bool {
        let existed = self.entries.remove(id).is_some();
        if existed {
            self.lru.retain(|entry| entry != id);
            self.conversation_to_response
                .retain(|_, response_id| response_id != id);
        }
        existed
    }

    fn set_conversation(
        &mut self,
        conversation: impl Into<String>,
        response_id: impl Into<String>,
    ) {
        self.conversation_to_response
            .insert(conversation.into(), response_id.into());
    }

    fn get_conversation(&mut self, conversation: &str) -> Option<String> {
        let response_id = self.conversation_to_response.get(conversation)?.clone();
        if self.entries.contains_key(&response_id) {
            self.touch(&response_id);
            Some(response_id)
        } else {
            self.conversation_to_response.remove(conversation);
            None
        }
    }

    fn touch(&mut self, id: &str) {
        self.lru.retain(|entry| entry != id);
        self.lru.push_back(id.to_string());
    }

    fn evict_if_needed(&mut self) {
        while let Some(oldest) = (self.entries.len() > self.max_size)
            .then(|| self.lru.pop_front())
            .flatten()
        {
            self.entries.remove(&oldest);
            self.conversation_to_response
                .retain(|_, response_id| response_id != &oldest);
        }
    }
}

impl Default for ResponseStore {
    fn default() -> Self {
        Self::new(1024)
    }
}

#[derive(Default)]
struct RunCancelRegistry {
    pending: HashMap<String, Arc<Notify>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RunRecord {
    run_id: String,
    session_id: String,
    user_id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    personality: Option<String>,
    status: String,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    usage: UsageInfo,
    #[serde(default)]
    last_event: Option<String>,
    #[serde(default)]
    events: Vec<serde_json::Value>,
    #[serde(default)]
    next_seq: u64,
    created_at: i64,
    #[serde(default)]
    completed_at: Option<i64>,
}

impl RunRecord {
    fn new(
        run_id: String,
        session_id: String,
        user_id: String,
        model: Option<String>,
        provider: Option<String>,
        personality: Option<String>,
    ) -> Self {
        let mut record = Self {
            run_id,
            session_id,
            user_id,
            model,
            provider,
            personality,
            status: "queued".to_string(),
            output: None,
            usage: UsageInfo::default(),
            last_event: None,
            events: Vec::new(),
            next_seq: 0,
            created_at: jiff::Timestamp::now().as_second(),
            completed_at: None,
        };
        record.push_event("run.queued", None);
        record
    }

    fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running" | "stopping")
    }

    fn is_terminal(&self) -> bool {
        matches!(self.status.as_str(), "completed" | "cancelled" | "failed")
    }

    fn push_event(&mut self, event_type: &str, extra: Option<serde_json::Value>) {
        let max_event_seq = self
            .events
            .iter()
            .filter_map(|ev| ev["seq"].as_u64())
            .max()
            .unwrap_or(0);
        let seq = self
            .next_seq
            .max(self.events.len() as u64)
            .max(max_event_seq)
            .saturating_add(1);
        self.next_seq = seq;
        self.last_event = Some(event_type.to_string());
        let mut event = serde_json::json!({
            "seq": seq,
            "type": event_type,
            "run_id": self.run_id,
            "status": self.status,
            "created_at": jiff::Timestamp::now().as_second(),
        });
        if let Some(extra) = extra {
            if let (Some(target), Some(source)) = (event.as_object_mut(), extra.as_object()) {
                for (key, value) in source {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
        self.events.push(event);
    }
}

#[derive(Clone)]
struct RunStore {
    records: HashMap<String, RunRecord>,
    order: VecDeque<String>,
    notifiers: HashMap<String, Arc<Notify>>,
    max_runs: usize,
    storage_path: Option<std::path::PathBuf>,
}

impl Default for RunStore {
    fn default() -> Self {
        Self::with_limits(DEFAULT_MAX_PERSISTED_RUNS, None)
    }
}

impl RunStore {
    fn insert(&mut self, record: RunRecord) {
        let run_id = record.run_id.clone();
        self.notifiers
            .insert(run_id.clone(), Arc::new(Notify::new()));
        self.records.insert(run_id.clone(), record);
        self.order.retain(|existing| existing != &run_id);
        self.order.push_back(run_id);
        self.evict_if_needed();
        self.persist_if_configured();
    }

    fn get(&self, run_id: &str) -> Option<RunRecord> {
        self.records.get(run_id).cloned()
    }

    fn notifier(&self, run_id: &str) -> Option<Arc<Notify>> {
        self.notifiers.get(run_id).cloned()
    }

    fn update<F>(&mut self, run_id: &str, f: F) -> Option<RunRecord>
    where
        F: FnOnce(&mut RunRecord),
    {
        let record = self.records.get_mut(run_id)?;
        let before = (record.status.clone(), record.events.len(), record.completed_at);
        f(record);
        let changed = (record.status.as_str(), record.events.len(), record.completed_at)
            != (before.0.as_str(), before.1, before.2);
        let snapshot = record.clone();
        if let Some(notifier) = self.notifiers.get(run_id) {
            notifier.notify_waiters();
        }
        if changed {
            self.persist_if_configured();
        }
        Some(snapshot)
    }
}
