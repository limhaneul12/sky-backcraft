//! One storage-owner thread with bounded commands and explicit joined shutdown.
//!
//! Construct and shut down the owner at the synchronous application boundary.
//! After admission, dropping an async caller does not roll back an operation:
//! reconcile durable request IDs before retrying an unknown outcome.

use super::Store;
use backcraft_contracts::LabError;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use tokio::sync::oneshot;

const COMMAND_CAPACITY: usize = 32;
pub const PRIORITY_CAPACITY: usize = 16;
/// `ResourceLimit` message for a full normal command queue. The command was
/// rejected before admission, so the caller may retry it unchanged.
pub(crate) const COMMAND_QUEUE_FULL: &str = "storage command queue is full";

/// True when `error` is the pre-admission rejection of a full normal queue.
#[must_use]
pub fn is_command_queue_full(error: &LabError) -> bool {
    matches!(error, LabError::ResourceLimit(message) if message == COMMAND_QUEUE_FULL)
}
type Work = Box<dyn FnOnce(&mut Store) + Send + 'static>;
enum Command {
    Run(Work),
}

struct CommandQueues {
    priority: VecDeque<Command>,
    normal: VecDeque<Command>,
    closed: bool,
}

impl CommandQueues {
    fn new() -> Self {
        Self {
            priority: VecDeque::with_capacity(PRIORITY_CAPACITY),
            normal: VecDeque::with_capacity(COMMAND_CAPACITY),
            closed: false,
        }
    }
}

struct QueueSender {
    state: Arc<(Mutex<CommandQueues>, Condvar)>,
}

impl QueueSender {
    fn try_send(&self, command: Command, high_priority: bool) -> Result<(), LabError> {
        let (lock, condvar) = &*self.state;
        let mut queues = lock
            .lock()
            .map_err(|_| LabError::Internal("storage queue lock poisoned".into()))?;
        if queues.closed {
            return Err(LabError::Internal(
                "storage owner unavailable before admission".into(),
            ));
        }
        if high_priority {
            if queues.priority.len() >= PRIORITY_CAPACITY {
                return Err(LabError::ResourceLimit(
                    "storage priority command queue is full".into(),
                ));
            }
            queues.priority.push_back(command);
        } else {
            if queues.normal.len() >= COMMAND_CAPACITY {
                return Err(LabError::ResourceLimit(COMMAND_QUEUE_FULL.into()));
            }
            queues.normal.push_back(command);
        }
        drop(queues);
        condvar.notify_one();
        Ok(())
    }

    fn close(&self) {
        let (lock, condvar) = &*self.state;
        let mut queues = match lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        queues.closed = true;
        drop(queues);
        condvar.notify_one();
    }
}

#[derive(Clone)]
pub struct DatabaseHandle {
    // Admission and closure are serialized without ever holding a guard over await.
    sender: Arc<Mutex<Option<QueueSender>>>,
    default_priority: bool,
}

pub struct DatabaseOwner {
    handle: DatabaseHandle,
    thread: Option<JoinHandle<Result<(), LabError>>>,
    // Advisory OS ownership prevents a second application recovering live jobs.
    _root_lock: std::fs::File,
}

/// Name of the thread that owns the SQLite connection, as process listings and
/// panic messages show it. Fixed here rather than derived from the crate.
pub(crate) const OWNER_THREAD_NAME: &str = "backcraft-storage";

impl DatabaseOwner {
    /// Start the sole connection owner. Call outside an async executor.
    /// # Errors
    /// Reports filesystem/schema/SQLite/thread startup failures.
    pub fn open(root: PathBuf) -> Result<Self, LabError> {
        Self::start(root, None, false)
    }

    /// Start the sole connection owner with the runtime order switch configured.
    /// Startup always rotates the boot epoch and forces the send gate OFF.
    /// # Errors
    /// Reports filesystem/schema/SQLite/thread startup failures.
    pub fn open_with_live_order_control(
        root: PathBuf,
        live_order_control_available: bool,
    ) -> Result<Self, LabError> {
        Self::start(root, None, live_order_control_available)
    }

    /// Restore into a new data root while retaining the process ownership lock.
    /// # Errors
    /// Rejects a busy/nonempty root, corrupt backup or failed owner startup.
    pub fn restore(backup: PathBuf, root: PathBuf) -> Result<Self, LabError> {
        Self::start(root, Some(backup), false)
    }

    fn start(
        root: PathBuf,
        backup: Option<PathBuf>,
        live_order_control_available: bool,
    ) -> Result<Self, LabError> {
        let startup_time = backcraft_contracts::UtcTimestamp::now();
        let startup_at = startup_time.to_rfc3339();
        let boot_epoch = new_boot_epoch();
        let builtin_policies = backcraft_contracts::builtin_policy_definitions()?;
        let root_lock = acquire_root_lock(&root)?;
        let queue_state = Arc::new((Mutex::new(CommandQueues::new()), Condvar::new()));
        let owner_queues = Arc::clone(&queue_state);
        let sender = QueueSender {
            state: Arc::clone(&queue_state),
        };
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name(OWNER_THREAD_NAME.into())
            .spawn(move || {
                let opened = match backup {
                    Some(backup) => Store::restore_locked(backup, root),
                    None => Store::open(root),
                }
                .and_then(|mut store| {
                    store.initialize_live_order_control(
                        &boot_epoch,
                        live_order_control_available,
                        &startup_at,
                    )?;
                    store.seed_builtin_policies_once(&builtin_policies, startup_time)?;
                    Ok(store)
                });
                let mut store = match opened {
                    Ok(store) => store,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        return Err(error);
                    }
                };
                if ready_tx.send(Ok(())).is_err() {
                    return store.close();
                }
                tracing::info!(
                    target: crate::storage::log_target::OWNER,
                    event = "storage_started",
                    queue_capacity = COMMAND_CAPACITY,
                    priority_capacity = PRIORITY_CAPACITY,
                );
                run_owner_loop(&owner_queues, &mut store);
                let result = store.close();
                tracing::info!(
                    target: crate::storage::log_target::OWNER,
                    event = "storage_closed",
                    success = result.is_ok()
                );
                result
            })
            .map_err(|error| LabError::Internal(format!("start storage owner: {error}")))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                handle: DatabaseHandle {
                    sender: Arc::new(Mutex::new(Some(sender))),
                    default_priority: false,
                },
                thread: Some(thread),
                _root_lock: root_lock,
            }),
            other => {
                sender.close();
                drop(sender);
                let _joined = thread.join();
                Err(LabError::Internal(format!(
                    "storage startup failed: {other:?}"
                )))
            }
        }
    }

    #[must_use]
    pub fn handle(&self) -> DatabaseHandle {
        self.handle.clone()
    }

    /// Stop admission, drain accepted commands and join the owner outside Tokio.
    /// # Errors
    /// Reports owner panic, poisoned admission state or database close failure.
    pub fn shutdown(mut self) -> Result<(), LabError> {
        self.close_and_join()
    }

    fn close_and_join(&mut self) -> Result<(), LabError> {
        let (sender, poisoned) = match self.handle.sender.lock() {
            Ok(mut guard) => (guard.take(), false),
            Err(error) => (error.into_inner().take(), true),
        };
        if let Some(sender) = sender {
            sender.close();
        }
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| LabError::Internal("storage owner panicked".into()))??;
        }
        if poisoned {
            Err(LabError::Internal(
                "storage admission lock was poisoned; owner joined".into(),
            ))
        } else {
            Ok(())
        }
    }
}

fn acquire_root_lock(root: &std::path::Path) -> Result<std::fs::File, LabError> {
    std::fs::create_dir_all(root)
        .map_err(|error| LabError::Internal(format!("create data root: {error}")))?;
    if std::fs::symlink_metadata(root)
        .map_err(|error| LabError::Internal(format!("inspect data root: {error}")))?
        .file_type()
        .is_symlink()
    {
        return Err(LabError::InvalidConfig(
            "data root cannot be a symlink".into(),
        ));
    }
    let lock_path = root.join(".lab-owner.lock");
    match std::fs::symlink_metadata(&lock_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(LabError::InvalidConfig(
                "data-root lock cannot be a symlink".into(),
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(LabError::Internal(format!(
                "inspect data-root lock: {error}"
            )));
        }
    }
    let root_lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|error| LabError::Internal(format!("open data-root lock: {error}")))?;
    root_lock.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => {
            LabError::Conflict("another application owns this data root".into())
        }
        std::fs::TryLockError::Error(error) => {
            LabError::Internal(format!("lock data root: {error}"))
        }
    })?;
    Ok(root_lock)
}

fn run_owner_loop(owner_queues: &(Mutex<CommandQueues>, Condvar), store: &mut Store) {
    let (lock, condvar) = owner_queues;
    loop {
        let next_command = {
            let mut queues = match lock.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            loop {
                if let Some(command) = queues.priority.pop_front() {
                    break Some(command);
                }
                if let Some(command) = queues.normal.pop_front() {
                    break Some(command);
                }
                if queues.closed {
                    break None;
                }
                queues = match condvar.wait(queues) {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
            }
        };
        match next_command {
            Some(Command::Run(work)) => work(store),
            None => break,
        }
    }
}

fn new_boot_epoch() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let serial = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
    format!("boot-{:x}-{nanos:x}-{serial:x}", std::process::id())
}

impl Drop for DatabaseOwner {
    fn drop(&mut self) {
        // Normal paths call shutdown; this owner only lives outside Tokio in the CLI.
        if self.thread.is_some() && self.close_and_join().is_err() {
            tracing::error!(
                target: crate::storage::log_target::OWNER,
                event = "storage_shutdown_failed",
                error_class = "INTERNAL"
            );
        }
    }
}

impl DatabaseHandle {
    /// Return a handle sharing the same storage owner whose `call` invocations
    /// default to the high-priority control queue.
    #[must_use]
    pub fn with_priority_default(&self) -> Self {
        Self {
            sender: Arc::clone(&self.sender),
            default_priority: true,
        }
    }

    /// Execute a typed storage operation without blocking an async worker.
    /// # Errors
    /// Rejects before admission on full/closed queues; after admission loss is unknown.
    pub async fn call<T, F>(&self, operation: &'static str, work: F) -> Result<T, LabError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, LabError> + Send + 'static,
    {
        let receiver = self.enqueue(operation, work, self.default_priority)?;
        receiver.await.map_err(|_| {
            LabError::OutcomeUnknown(format!(
                "storage {operation} was admitted but reply was lost; read back durable request ID"
            ))
        })?
    }

    /// Execute a high-priority control/safety storage operation that preempts
    /// queued normal commands and uses its own bounded admission queue.
    /// # Errors
    /// Rejects before admission on full/closed priority queues; after admission loss is unknown.
    pub async fn call_priority<T, F>(&self, operation: &'static str, work: F) -> Result<T, LabError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, LabError> + Send + 'static,
    {
        let receiver = self.enqueue(operation, work, true)?;
        receiver.await.map_err(|_| {
            LabError::OutcomeUnknown(format!(
                "storage {operation} was admitted but reply was lost; read back durable request ID"
            ))
        })?
    }

    /// Blocking bridge for the single owned computation/export worker only.
    /// # Errors
    /// Has the same admission/read-back semantics as `call`.
    pub fn call_blocking<T, F>(&self, operation: &'static str, work: F) -> Result<T, LabError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, LabError> + Send + 'static,
    {
        self.enqueue(operation, work, self.default_priority)?
            .blocking_recv()
            .map_err(|_| {
                LabError::OutcomeUnknown(format!(
                    "storage {operation} was admitted but reply was lost; read back durable request ID"
                ))
            })?
    }

    fn enqueue<T, F>(
        &self,
        operation: &'static str,
        work: F,
        high_priority: bool,
    ) -> Result<oneshot::Receiver<Result<T, LabError>>, LabError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Store) -> Result<T, LabError> + Send + 'static,
    {
        let (reply, receiver) = oneshot::channel();
        let span = tracing::Span::current();
        let command = Command::Run(Box::new(move |store| {
            let _entered = span.enter();
            let result = work(store);
            tracing::debug!(
                target: crate::storage::log_target::OWNER,
                event = "storage_operation",
                operation,
                priority = high_priority,
                success = result.is_ok()
            );
            if reply.send(result).is_err() {
                tracing::warn!(
                    target: crate::storage::log_target::OWNER,
                    event = "storage_reply_dropped",
                    operation,
                    outcome = "READBACK_REQUIRED"
                );
            }
        }));
        let guard = self
            .sender
            .lock()
            .map_err(|_| LabError::Internal("storage admission lock poisoned".into()))?;
        let sender = guard
            .as_ref()
            .ok_or_else(|| LabError::ResourceLimit("storage owner is shutting down".into()))?;
        sender.try_send(command, high_priority)?;
        Ok(receiver)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod priority_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static PRIORITY_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct PriorityTempRoot(PathBuf);

    impl PriorityTempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "sky-backcraft-db-priority-{label}-{}-{}",
                std::process::id(),
                PRIORITY_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).expect("create database priority test root");
            Self(path)
        }
    }

    impl Drop for PriorityTempRoot {
        fn drop(&mut self) {
            let _ignored = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "single integration test proves normal queue saturation, overflow rejection, and priority preemption ordering"
    )]
    async fn priority_queue_preempts_saturated_normal_queue_and_drains_first() {
        let root = PriorityTempRoot::new("preempt");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let handle = owner.handle();

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let order = Arc::new(Mutex::new(Vec::<String>::new()));

        let blocker_handle = handle.clone();
        let blocker_order = Arc::clone(&order);
        let blocker = tokio::spawn(async move {
            blocker_handle
                .call("priority_test_blocker", move |_store| {
                    started_tx
                        .send(())
                        .map_err(|()| LabError::Internal("blocker signal".into()))?;
                    release_rx
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|error| LabError::Internal(error.to_string()))?;
                    blocker_order
                        .lock()
                        .expect("order lock")
                        .push("blocker".into());
                    Ok(())
                })
                .await
        });
        started_rx.await.expect("blocker started");

        // Fill every normal queue slot (COMMAND_CAPACITY = 32).
        let mut normal_tasks = Vec::with_capacity(COMMAND_CAPACITY);
        for index in 0..COMMAND_CAPACITY {
            let task_handle = handle.clone();
            let task_order = Arc::clone(&order);
            let rx = task_handle
                .enqueue(
                    "normal_queued",
                    move |_store| {
                        task_order
                            .lock()
                            .expect("order lock")
                            .push(format!("normal-{index}"));
                        Ok(())
                    },
                    false,
                )
                .expect("normal slot available");
            normal_tasks.push(rx);
        }

        // Next normal call must fail closed while the normal queue is full.
        assert!(matches!(
            handle.call("normal_overflow", |_store| Ok(())).await,
            Err(LabError::ResourceLimit(_))
        ));

        // Priority calls succeed despite saturated normal queue, including via with_priority_default.
        let priority_order_1 = Arc::clone(&order);
        let priority_handle = handle.clone();
        let priority_rx_1 = priority_handle
            .enqueue(
                "priority_1",
                move |_store| {
                    priority_order_1
                        .lock()
                        .expect("order lock")
                        .push("priority-1".into());
                    Ok(())
                },
                true,
            )
            .expect("priority slot 1 admitted");

        let priority_default = handle.with_priority_default();
        let priority_order_2 = Arc::clone(&order);
        let priority_task_2 = tokio::spawn(async move {
            priority_default
                .call("priority_default_2", move |_store| {
                    priority_order_2
                        .lock()
                        .expect("order lock")
                        .push("priority-2".into());
                    Ok(())
                })
                .await
        });

        let priority_order_3 = Arc::clone(&order);
        let priority_handle_3 = handle.clone();
        let priority_task_3 = tokio::spawn(async move {
            priority_handle_3
                .call_priority("priority_3", move |_store| {
                    priority_order_3
                        .lock()
                        .expect("order lock")
                        .push("priority-3".into());
                    Ok(())
                })
                .await
        });

        // Wait until both spawned priority calls are queued before releasing the blocker.
        let wait_deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let queued_priority = {
                let guard = handle.sender.lock().expect("sender lock");
                let sender = guard.as_ref().expect("sender open");
                sender.state.0.lock().expect("queues lock").priority.len()
            };
            if queued_priority == 3 {
                break;
            }
            assert!(
                std::time::Instant::now() < wait_deadline,
                "spawned priority calls did not enqueue"
            );
            tokio::task::yield_now().await;
        }

        release_tx.send(()).expect("release blocker");
        blocker.await.expect("blocker join").expect("blocker ok");
        priority_rx_1
            .await
            .expect("priority 1 recv")
            .expect("priority 1 ok");
        priority_task_2
            .await
            .expect("priority 2 join")
            .expect("priority 2 ok");
        priority_task_3
            .await
            .expect("priority 3 join")
            .expect("priority 3 ok");
        for rx in normal_tasks {
            rx.await.expect("normal recv").expect("normal ok");
        }

        let observed = order.lock().expect("order lock").clone();
        assert_eq!(observed.len(), 1 + 3 + COMMAND_CAPACITY);
        assert_eq!(observed[0], "blocker");
        assert!(
            observed[1..4]
                .iter()
                .all(|item| item.starts_with("priority-"))
        );
        assert_eq!(observed[4], "normal-0");
        assert_eq!(observed[observed.len() - 1], "normal-31");

        owner.shutdown().expect("shutdown owner");
    }
}
