//! ADR-091 §3.3 / ADR-092 L0: the streaming process backend.
//!
//! One dedicated thread per authorized child owns its `Process` (the
//! jail's bounded transport) and runs the blocking calls there — a slow
//! child never blocks the VM thread or any other fiber. Requests arrive
//! on the process's command channel, completions are published to the
//! shared queue the scheduler drains, and every blocking call is bounded
//! by its request's deadline (the jail's own lifetime/write bounds still
//! apply underneath).
//!
//! Authorization is decided at submission: `ProcessConfig::from_json`
//! runs on the calling thread, so an unauthorized executable or an
//! unparseable config is refused BEFORE a fiber parks. Nothing but pure
//! host data crosses to the process thread.
//!
//! `close_process` is the exact-once disposal: the slot leaves the table
//! immediately, the child's process group is signalled through the
//! shared cancel token (so a wedged read returns at once), and the
//! owning thread reaps. A late spawn whose request nobody waits for is
//! disposed the same way.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value as Json;
use zio_core::error::EvalError;
use zio_core::io::{AsyncProcHost, HostFailure, ProcOutcome, ProcRead, ProcRequest};
use zio_proc::{CancelToken, RawRead};

use super::backend;
use super::process::{Process, ProcessConfig, ProcessExit};
use crate::HostPolicy;

/// The backend's own ceilings. `max_processes` is the same process
/// ceiling the jail config names by default: a spawn beyond it is
/// refused at submission, never parked.
#[derive(Clone, Copy, Debug)]
pub struct ProcLimits {
    pub max_processes: usize,
    pub max_pending: usize,
}

impl Default for ProcLimits {
    fn default() -> Self {
        Self {
            max_processes: 64,
            max_pending: 1024,
        }
    }
}

struct Pending {
    deadline: Instant,
}

/// One command for a process's own thread.
enum Op {
    Read {
        owner: u64,
        request: u64,
        deadline: Instant,
        max: usize,
        stderr: bool,
    },
    Write {
        owner: u64,
        request: u64,
        bytes: Vec<u8>,
    },
    CloseInput {
        owner: u64,
        request: u64,
    },
    Wait {
        owner: u64,
        request: u64,
        deadline: Instant,
    },
    Kill {
        owner: u64,
        request: u64,
    },
    /// Internal: kill and reap, then end the thread.
    Close,
}

/// What the shared table keeps for one live process.
struct Slot {
    sender: Sender<Op>,
    /// Set by `close_process`; the thread kills instead of publishing a
    /// spawn that nobody can receive.
    closed: Arc<AtomicBool>,
    /// Armed as soon as the child exists; lets the close path terminate
    /// the group while the thread is blocked in a read.
    cancel: Arc<Mutex<Option<CancelToken>>>,
}

#[derive(Default)]
struct ProcInner {
    slots: HashMap<u64, Slot>,
    next_id: u64,
    pending: HashMap<(u64, u64), Pending>,
    /// Requests the caller abandoned; their late result is disposed.
    cancelled: HashSet<(u64, u64)>,
    done: Vec<(u64, u64, ProcOutcome)>,
    wake: Option<Arc<zio_core::io::IoWake>>,
}

/// The launcher's process backend: one thread per child, one shared
/// completion queue.
pub struct ProcNet {
    policy: Arc<HostPolicy>,
    limits: ProcLimits,
    inner: Arc<(Mutex<ProcInner>, Condvar)>,
}

impl ProcNet {
    pub fn new(policy: Arc<HostPolicy>, limits: ProcLimits) -> Arc<Self> {
        Arc::new(Self {
            policy,
            limits,
            inner: Arc::new((Mutex::new(ProcInner::default()), Condvar::new())),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ProcInner> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Authorize and start one process thread. Refusals happen HERE,
    /// before the caller parks.
    fn spawn(
        &self,
        owner: u64,
        request: u64,
        config: Json,
        deadline: Instant,
    ) -> Result<(), EvalError> {
        if !self.policy.process {
            return Err(EvalError::custom("capability-denied: process"));
        }
        let config = ProcessConfig::from_json(config, &self.policy)?;
        let (sender, receiver) = std::sync::mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(Mutex::new(None));
        let process = {
            let mut guard = self.lock();
            if guard.slots.len() >= self.limits.max_processes.max(1) {
                return Err(backend("the process limit is reached"));
            }
            if guard.pending.len() + guard.cancelled.len() >= self.limits.max_pending.max(1) {
                return Err(backend("the process request limit is reached"));
            }
            guard.next_id += 1;
            let process = guard.next_id;
            guard.slots.insert(
                process,
                Slot {
                    sender,
                    closed: Arc::clone(&closed),
                    cancel: Arc::clone(&cancel),
                },
            );
            guard.pending.insert((owner, request), Pending { deadline });
            process
        };
        let shared = Arc::clone(&self.inner);
        let policy = Arc::clone(&self.policy);
        let spawned = std::thread::Builder::new()
            .name(format!("zio-proc-{process}"))
            .spawn(move || {
                run_process(
                    receiver, shared, process, config, policy, cancel, closed, owner, request,
                )
            });
        if let Err(error) = spawned {
            self.lock().slots.remove(&process);
            self.forget(owner, request);
            return Err(backend(format!("cannot start a process thread: {error}")));
        }
        Ok(())
    }

    fn dispatch(
        &self,
        process: u64,
        owner: u64,
        request: u64,
        op: Op,
        deadline: Instant,
    ) -> Result<(), EvalError> {
        let sender = {
            let mut guard = self.lock();
            let Some(sender) = guard.slots.get(&process).map(|slot| slot.sender.clone()) else {
                return Err(EvalError::custom("stream-closed: process"));
            };
            if guard.pending.len() + guard.cancelled.len() >= self.limits.max_pending.max(1) {
                return Err(backend("the process request limit is reached"));
            }
            guard.pending.insert((owner, request), Pending { deadline });
            sender
        };
        if sender.send(op).is_err() {
            self.forget(owner, request);
            return Err(EvalError::custom("stream-closed: process"));
        }
        Ok(())
    }

    fn forget(&self, owner: u64, request: u64) {
        self.lock().pending.remove(&(owner, request));
    }
}

/// Kill the slot's child (group signal) and ask the thread to reap. The
/// slot has already left the table, so no later request can address it.
fn dispose_locked(inner: &mut ProcInner, process: u64) {
    if let Some(slot) = inner.slots.remove(&process) {
        slot.closed.store(true, Ordering::Release);
        if let Some(token) = slot
            .cancel
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            token.cancel();
        }
        let _ = slot.sender.send(Op::Close);
    }
}

/// A typed failure for the completion queue: the class survives, the
/// message loses the duplicate prefix.
fn failed(error: EvalError) -> ProcOutcome {
    let text = error.to_string();
    let class = [
        "capability-denied",
        "invalid-input",
        "artifact-unavailable",
        "stream-closed",
        "timeout",
        "protocol-violation",
        "backend-failed",
    ]
    .into_iter()
    .find(|class| text.starts_with(class))
    .unwrap_or("backend-failed");
    let prefix = format!("{class}: ");
    ProcOutcome::Failed(HostFailure {
        class,
        message: text.strip_prefix(&prefix).unwrap_or(&text).to_string(),
    })
}

fn exit_outcome(exit: ProcessExit, killed: bool) -> ProcOutcome {
    let (success, code, signal, stderr_tail) = (exit.success, exit.code, exit.signal, exit.stderr);
    if killed {
        ProcOutcome::Killed {
            success,
            code,
            signal,
            stderr_tail,
        }
    } else {
        ProcOutcome::Exited {
            success,
            code,
            signal,
            stderr_tail,
        }
    }
}
fn remaining(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Bytes the child's stderr produced beyond `seen`, bounded by `max`.
/// The monitor thread drains stderr even while nobody reads, so this
/// polls the capped tail; a process that exited and has nothing new is
/// EOF.
fn read_stderr(
    process: &mut Process,
    seen: &mut usize,
    max: usize,
    deadline: Instant,
) -> Result<ProcRead, EvalError> {
    loop {
        let tail = process.stderr_tail();
        if tail.len() > *seen {
            let end = (*seen + max).min(tail.len());
            let bytes = tail[*seen..end].to_vec();
            *seen = end;
            return Ok(ProcRead::Bytes(bytes));
        }
        if process.wait(Duration::ZERO)?.is_some() {
            return Ok(ProcRead::Eof);
        }
        let left = remaining(deadline);
        if left.is_zero() {
            return Ok(ProcRead::Timeout);
        }
        std::thread::sleep(left.min(Duration::from_millis(5)));
    }
}

/// The process's own thread: spawn (the jail bootstrap included) on the
/// thread, then one blocking command at a time.
#[allow(clippy::too_many_arguments)]
fn run_process(
    receiver: Receiver<Op>,
    shared: Arc<(Mutex<ProcInner>, Condvar)>,
    process_id: u64,
    config: ProcessConfig,
    policy: Arc<HostPolicy>,
    cancel: Arc<Mutex<Option<CancelToken>>>,
    closed: Arc<AtomicBool>,
    spawn_owner: u64,
    spawn_request: u64,
) {
    let mut process = match Process::start(&config, &policy) {
        Ok(process) => process,
        Err(error) => {
            shared
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .slots
                .remove(&process_id);
            finish(&shared, spawn_owner, spawn_request, failed(error));
            return;
        }
    };
    if closed.load(Ordering::Acquire) {
        let _ = process.kill();
        finish(
            &shared,
            spawn_owner,
            spawn_request,
            ProcOutcome::Failed(HostFailure {
                class: "cancelled",
                message: "the process was closed before it started".to_string(),
            }),
        );
        shared
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .slots
            .remove(&process_id);
        return;
    }
    *cancel.lock().unwrap_or_else(|error| error.into_inner()) = Some(process.cancel_token());
    finish(
        &shared,
        spawn_owner,
        spawn_request,
        ProcOutcome::Spawned {
            process: process_id,
            pid: process.pid(),
        },
    );
    let mut stderr_seen = 0usize;
    // A chunk read may return more than the caller's cap; the rest is
    // kept here for the next read so a small `max` never drops bytes.
    let mut stdout_leftover: Vec<u8> = Vec::new();
    while let Ok(op) = receiver.recv() {
        let (owner, request, outcome) = match op {
            Op::Read {
                owner,
                request,
                deadline,
                max,
                stderr,
            } => {
                let outcome = if stderr {
                    read_stderr(&mut process, &mut stderr_seen, max, deadline)
                        .map(ProcOutcome::Read)
                        .unwrap_or_else(failed)
                } else if !stdout_leftover.is_empty() {
                    let take = stdout_leftover.len().min(max);
                    let bytes: Vec<u8> = stdout_leftover.drain(..take).collect();
                    ProcOutcome::Read(ProcRead::Bytes(bytes))
                } else {
                    match process.read_streaming(remaining(deadline)) {
                        Ok(RawRead::Bytes(mut bytes)) => {
                            let take = bytes.len().min(max);
                            if take < bytes.len() {
                                stdout_leftover = bytes.split_off(take);
                            }
                            ProcOutcome::Read(ProcRead::Bytes(bytes))
                        }
                        Ok(RawRead::Timeout) => ProcOutcome::Read(ProcRead::Timeout),
                        Ok(RawRead::Eof) => ProcOutcome::Read(ProcRead::Eof),
                        Err(error) => failed(error),
                    }
                };
                (owner, request, outcome)
            }
            Op::Write {
                owner,
                request,
                bytes,
            } => {
                let outcome = match process.write_streaming(&bytes) {
                    Ok(()) => ProcOutcome::Written(bytes.len()),
                    Err(error) => failed(error),
                };
                (owner, request, outcome)
            }
            Op::CloseInput { owner, request } => {
                process.close_stdin();
                (owner, request, ProcOutcome::StdinClosed)
            }
            Op::Wait {
                owner,
                request,
                deadline,
            } => {
                // The request's booking carries the VM grace; the wait
                // itself lasts only the caller's timeout so its nil
                // completion wins the race with the expiry check.
                let outcome = match process
                    .wait(remaining(deadline).saturating_sub(zio_core::io::PROC_WAIT_GRACE))
                {
                    Ok(Some(exit)) => exit_outcome(exit, false),
                    Ok(None) => ProcOutcome::WaitTimedOut,
                    Err(error) => failed(error),
                };
                (owner, request, outcome)
            }
            Op::Kill { owner, request } => {
                let outcome = match process.kill() {
                    Ok(exit) => exit_outcome(exit, true),
                    Err(error) => failed(error),
                };
                (owner, request, outcome)
            }
            Op::Close => {
                let _ = process.kill();
                break;
            }
        };
        finish(&shared, owner, request, outcome);
    }
    let _ = process.kill();
    shared
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .slots
        .remove(&process_id);
}

/// Publish one completion. An abandoned request is disposed here — the
/// thread that spawned the child is the one that kills it — and the
/// scheduler's wake handle fires on every visible completion.
fn finish(
    shared: &Arc<(Mutex<ProcInner>, Condvar)>,
    owner: u64,
    request: u64,
    outcome: ProcOutcome,
) {
    let (lock, cv) = &**shared;
    let key = (owner, request);
    let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    if guard.cancelled.remove(&key) {
        if let ProcOutcome::Spawned { process, .. } = outcome {
            dispose_locked(&mut guard, process);
        }
        guard.pending.remove(&key);
        return;
    }
    guard.pending.remove(&key);
    guard.done.push((owner, request, outcome));
    let wake = guard.wake.clone();
    drop(guard);
    cv.notify_all();
    if let Some(wake) = wake {
        wake.notify();
    }
}

fn abandon(guard: &mut ProcInner, key: (u64, u64)) {
    guard.pending.remove(&key);
    guard.cancelled.insert(key);
}

impl AsyncProcHost for ProcNet {
    fn submit(
        &self,
        owner: u64,
        request: u64,
        operation: ProcRequest,
        deadline: Instant,
    ) -> Result<(), EvalError> {
        match operation {
            ProcRequest::Spawn { config_json } => {
                let config: Json = serde_json::from_str(&config_json).map_err(|error| {
                    EvalError::custom(format!("invalid-input: spawn config JSON: {error}"))
                })?;
                self.spawn(owner, request, config, deadline)
            }
            ProcRequest::ReadStdout { process, max } => self.dispatch(
                process,
                owner,
                request,
                Op::Read {
                    owner,
                    request,
                    deadline,
                    max,
                    stderr: false,
                },
                deadline,
            ),
            ProcRequest::ReadStderr { process, max } => self.dispatch(
                process,
                owner,
                request,
                Op::Read {
                    owner,
                    request,
                    deadline,
                    max,
                    stderr: true,
                },
                deadline,
            ),
            ProcRequest::WriteStdin { process, bytes } => self.dispatch(
                process,
                owner,
                request,
                Op::Write {
                    owner,
                    request,
                    bytes,
                },
                deadline,
            ),
            ProcRequest::CloseStdin { process } => self.dispatch(
                process,
                owner,
                request,
                Op::CloseInput { owner, request },
                deadline,
            ),
            ProcRequest::Wait { process } => self.dispatch(
                process,
                owner,
                request,
                Op::Wait {
                    owner,
                    request,
                    deadline,
                },
                deadline + zio_core::io::PROC_WAIT_GRACE,
            ),
            ProcRequest::Kill { process } => {
                // A kill must not queue behind a read parked in the
                // process's thread: signal the child's group NOW, so the
                // blocking call returns and the queued Kill reaps.
                let token = self.lock().slots.get(&process).and_then(|slot| {
                    slot.cancel
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                });
                if let Some(token) = token {
                    token.cancel();
                }
                self.dispatch(
                    process,
                    owner,
                    request,
                    Op::Kill { owner, request },
                    deadline,
                )
            }
        }
    }

    fn poll(&self, owner: u64) -> Vec<(u64, ProcOutcome)> {
        let mut guard = self.lock();
        let mut out = Vec::new();
        let mut index = 0;
        while index < guard.done.len() {
            if guard.done[index].0 == owner {
                let (_, request, outcome) = guard.done.remove(index);
                guard.pending.remove(&(owner, request));
                out.push((request, outcome));
            } else {
                index += 1;
            }
        }
        out
    }

    fn has_pending(&self, owner: u64) -> bool {
        self.lock()
            .pending
            .keys()
            .any(|(pending, _)| *pending == owner)
    }

    fn wait(&self, owner: u64, timeout: Duration) {
        let (lock, cv) = &*self.inner;
        let mut guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let deadline = Instant::now() + timeout;
        loop {
            if guard.done.iter().any(|(done, _, _)| *done == owner) {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let (next, _) = cv
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|error| error.into_inner());
            guard = next;
        }
    }

    fn poll_expired(&self, owner: u64) -> Vec<u64> {
        let mut guard = self.lock();
        let now = Instant::now();
        let expired: Vec<(u64, u64)> = guard
            .pending
            .iter()
            .filter(|((pending, request), booking)| {
                *pending == owner
                    && booking.deadline <= now
                    && !guard.done.iter().any(|(done_owner, done_request, _)| {
                        *done_owner == owner && done_request == request
                    })
            })
            .map(|(key, _)| *key)
            .collect();
        let mut out = Vec::new();
        for key in expired {
            abandon(&mut guard, key);
            out.push(key.1);
        }
        out
    }

    fn reconcile(&self, owner: u64, live: &[u64]) {
        let mut guard = self.lock();
        let mut index = 0;
        while index < guard.done.len() {
            let (completed_owner, request, _) = &guard.done[index];
            if *completed_owner == owner && !live.contains(request) {
                let (_, request, outcome) = guard.done.remove(index);
                guard.pending.remove(&(owner, request));
                if let ProcOutcome::Spawned { process, .. } = outcome {
                    dispose_locked(&mut guard, process);
                }
            } else {
                index += 1;
            }
        }
        let dropped: Vec<(u64, u64)> = guard
            .pending
            .keys()
            .filter(|(pending, request)| *pending == owner && !live.contains(request))
            .copied()
            .collect();
        for key in dropped {
            abandon(&mut guard, key);
        }
    }

    fn set_wake(&self, wake: Arc<zio_core::io::IoWake>) -> bool {
        self.lock().wake = Some(wake);
        true
    }

    fn close_process(&self, process: u64) {
        dispose_locked(&mut self.lock(), process);
    }
}
