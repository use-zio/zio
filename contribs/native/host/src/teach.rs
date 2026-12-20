//! The teaching ring: the host's implementation of the teaching port.
//!
//! Opt-in is the launcher's decision, made the way every grant is made —
//! through an environment name. `LOOM_TEACH_MODULES` lists caller-module
//! name substrings the port may see (`LOOM_TEACH_MODULES=agent` watches
//! the agent loop). No grant, no observer, and nothing in the evaluator
//! changes when it is absent. The allowlist is the redaction boundary:
//! a loop's decisions are visible, the modules deeper in — where
//! credentials travel — are outside the port by construction.
//!
//! The ring keeps the most recent events under a fixed capacity so a
//! panel can poll a cursor without the host growing without bound. A
//! dropped event is counted, never silent: a trace that lost events
//! says so.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use serde_json::{Value as Json, json};

use zio_core::bootstrap::base_env;
use zio_core::context::{EvalContext, EvalRuntime};
use zio_core::error::EvalError;
use zio_core::im::HashMap as ImHashMap;
use zio_core::observer::{TeachingCall, TeachingObserver, TeachingReturn};
use zio_core::value::{NativeFn, Value};

use crate::HostPolicy;

/// Events kept. Sized for a UI history, not a record: a run that
/// outgrows the ring loses its oldest teaching events and reports how
/// many.
const RING_CAPACITY: usize = 2000;

/// The environment name the launcher must grant for the port to arm.
const TEACH_ENV: &str = "LOOM_TEACH_MODULES";

pub struct TeachingRing {
    events: Mutex<VecDeque<Json>>,
    dropped: AtomicU64,
    /// Caller-module name substrings the port admits.
    allow: Vec<String>,
}

impl TeachingRing {
    pub fn new(allow: Vec<String>) -> Self {
        TeachingRing {
            events: Mutex::new(VecDeque::new()),
            dropped: AtomicU64::new(0),
            allow,
        }
    }

    fn admits(&self, module: &str) -> bool {
        self.allow
            .iter()
            .any(|needle| module.contains(needle.as_str()))
    }

    fn push(&self, event: Json) {
        let mut ring = self.events.lock();
        if ring.len() >= RING_CAPACITY {
            ring.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        ring.push_back(event);
    }

    /// Events after a cursor, the ring's current cursor, and the drop
    /// count. Cursor semantics follow the same contract as grove's
    /// `/api/events`: sequences start at zero and the cursor is
    /// exclusive, so an OMITTED `:after` reads the whole ring while an
    /// explicit `0` skips the first event — the distinction a poller
    /// needs. The drop count is part of every answer so a lossy trace
    /// can never read as a complete one.
    pub fn snapshot(&self, after: Option<u64>) -> (Vec<Json>, u64, u64) {
        let ring = self.events.lock();
        let events: Vec<Json> = ring
            .iter()
            .filter(|event| {
                let seq = event.get("seq").and_then(Json::as_u64);
                match after {
                    None => true,
                    Some(after) => seq.is_some_and(|seq| seq > after),
                }
            })
            .cloned()
            .collect();
        let cursor = ring
            .back()
            .and_then(|event| event.get("seq"))
            .and_then(Json::as_u64)
            .unwrap_or(0);
        (events, cursor, self.dropped.load(Ordering::Relaxed))
    }
}

impl TeachingObserver for TeachingRing {
    fn on_teaching_call(&self, event: &TeachingCall) {
        if !self.admits(&event.module) {
            return;
        }
        self.push(json!({
            "seq": event.sequence,
            "kind": "call",
            "name": event.name,
            "module": event.module,
            "line": event.line,
            "col": event.col,
            "depth": event.depth,
            "tail": event.tail,
            "args": event.args,
            "truncated": event.truncated,
        }));
    }

    fn on_teaching_return(&self, event: &TeachingReturn) {
        if !self.admits(&event.module) {
            return;
        }
        self.push(json!({
            "seq": event.sequence,
            "kind": "return",
            "module": event.module,
            "line": event.line,
            "col": event.col,
            "depth": event.depth,
            "value": event.value_kind,
        }));
    }
}

fn json_to_value(json: &Json) -> Value {
    match json {
        Json::Null => Value::Nil,
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Integer(i),
            None => Value::Float(n.as_f64().unwrap_or(0.0)),
        },
        Json::String(s) => Value::String((s.clone()).into()),
        Json::Array(items) => Value::Vector(Arc::new(items.iter().map(json_to_value).collect())),
        Json::Object(map) => {
            let mut out = ImHashMap::new();
            for (key, item) in map {
                // Keyword keys: the events cross into Zio code, and the
                // zio-side shape for a record map is keyword-keyed.
                out.insert(Value::Keyword((key.clone()).into()), json_to_value(item));
            }
            Value::Map(std::sync::Arc::new(out))
        }
    }
}

fn bind(
    ctx: &EvalContext,
    name: &str,
    function: impl Fn(&[Value], &dyn zio_core::context::EvalEngine) -> Result<Value, EvalError>
    + 'static,
) {
    base_env(ctx).set_fn(
        name.into(),
        Value::NativeFunction(Arc::new(NativeFn::new(name, function))),
    );
}

pub fn install(ctx: &EvalContext, policy: &HostPolicy) {
    // The grant names the environment NAME; the value is read like any
    // granted name would be. The launcher decided the app may read it —
    // that decision is the opt-in.
    let allow: Vec<String> = if policy.environment.contains(TEACH_ENV) {
        std::env::var(TEACH_ENV)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    if allow.is_empty() {
        return;
    }
    let ring = Arc::new(TeachingRing::new(allow));
    ctx.observation()
        .attach_teaching(Arc::clone(&ring) as Arc<dyn TeachingObserver>);
    let read_ring = Arc::clone(&ring);
    bind(ctx, "host/trace-since", move |args, _| {
        let after = if args.is_empty() {
            None
        } else {
            let Value::Map(options) = &args[0] else {
                return Err(EvalError::type_error(
                    "trace options map",
                    args[0].value_type(),
                ));
            };
            match options.get(&Value::Keyword("after".into())) {
                None | Some(Value::Nil) => None,
                Some(Value::Integer(n)) if *n >= 0 => Some(*n as u64),
                Some(other) => {
                    return Err(EvalError::type_error(
                        ":after cursor (nonnegative integer)",
                        other.value_type(),
                    ));
                }
            }
        };
        let (events, cursor, dropped) = read_ring.snapshot(after);
        let mut out = ImHashMap::new();
        out.insert(
            Value::Keyword("events".into()),
            Value::Vector(Arc::new(events.iter().map(json_to_value).collect())),
        );
        out.insert(
            Value::Keyword("cursor".into()),
            Value::Integer(cursor as i64),
        );
        out.insert(
            Value::Keyword("dropped".into()),
            Value::Integer(dropped as i64),
        );
        Ok(Value::Map(std::sync::Arc::new(out)))
    });
}
