use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant as Deadline;
use tokio_util::sync::CancellationToken;

use super::{Delivery, SharedRunState, lock_state, types::*};
use crate::description::CODEMODE_TOOL_NAME;
use crate::plan::{Plan, Step, encode};

const MAX_RESULT_BYTES: usize = 1024 * 1024;
const MAX_ERROR_CHARS: usize = 4096;
const FINGERPRINT: &str = "thispi-native-codemode-plan-v1";

enum Dispatch<'a> {
    Local { tools: &'a [SandboxFunction], globals: &'a [SandboxFunction] },
    Durable { options: CodemodeRunOptions, state: SharedRunState, deliveries: UnboundedReceiver<Delivery> },
}

impl Drop for Dispatch<'_> {
    fn drop(&mut self) {
        if let Self::Durable { state, .. } = self {
            lock_state(state).finished = true;
        }
    }
}

impl Dispatch<'_> {
    fn validate_tools(&self, plan: &Plan) -> Result<(), CodemodeError> {
        for (index, step) in (1..).zip(&plan.steps) {
            let Step::Call { tool, .. } = step else { continue };
            if tool == CODEMODE_TOOL_NAME {
                return Err(script_error(index, "A codemode plan cannot call codemode recursively"));
            }
            let known = match self {
                Self::Local { tools, .. } => tools.iter().any(|entry| entry.name() == tool),
                Self::Durable { options, .. } => options.tools.iter().any(|entry| &entry.name == tool),
            };
            if !known {
                return Err(script_error(index, &format!("Unknown callable tool {tool:?}")));
            }
        }
        Ok(())
    }

    async fn call(&mut self, call: CodemodeHostCall, cancel: &CancellationToken) -> Result<Option<Value>, String> {
        let is_tool = call.target == CodemodeCallTarget::Tool;
        match self {
            Self::Local { tools, globals } => {
                let table = if is_tool { tools } else { globals };
                let function = table.iter().find(|f| f.name() == call.name).ok_or("Unknown codemode target")?;
                let token = cancel.child_token();
                let _cancel_on_drop = token.clone().drop_guard();
                (function.execute)(call.args, token).await
            }
            Self::Durable { options, state, deliveries } => {
                if !is_tool && !options.globals.iter().any(|global| global.name == call.name) {
                    return Err(format!("Unknown codemode target {:?}", call.name));
                }
                let id = call.id;
                lock_state(state).waiting.insert(id);
                (options.on_call)(call);
                if let Some(on_idle) = &options.on_idle {
                    on_idle(id - 1, id);
                }
                let Some(Delivery { id: delivered_id, seq, outcome, .. }) = deliveries.recv().await else {
                    return Err("Codemode delivery channel closed".into());
                };
                if seq != id || delivered_id != id {
                    return Err(format!("Expected result {id}, got result {seq} for call {delivered_id}"));
                }
                match outcome {
                    CodemodeOutcome::Ok(value) => Ok(value),
                    CodemodeOutcome::Err { message, .. } => Err(message),
                }
            }
        }
    }
}

#[derive(Default)]
struct Progress {
    calls: Vec<CodemodeCall>,
    output: Vec<CodemodeOutputItem>,
    output_bytes: usize,
    during: CodemodeDuring,
}

fn request(step: Step, index: u64, previous: &Value) -> Result<CodemodeHostCall, String> {
    let (target, name, args) = match step {
        Step::Call { tool, args, args_from, .. } => {
            let args = if let Some(pointer) = args_from {
                previous
                    .pointer(&pointer)
                    .filter(|value| value.is_object())
                    .cloned()
                    .ok_or("args_from did not select an object in the previous result")?
            } else {
                Value::Object(args.unwrap_or_default())
            };
            (CodemodeCallTarget::Tool, tool, args)
        }
        Step::Search { query, namespace, limit, .. } => {
            (CodemodeCallTarget::Global, "searchTools".into(), json!([query, {"namespace": namespace, "limit": limit}]))
        }
        Step::DescribeTool { tool, .. } => (CodemodeCallTarget::Global, "describeTool".into(), json!([tool])),
        Step::DescribeNamespace { namespace, .. } => {
            (CodemodeCallTarget::Global, "describeNamespace".into(), json!([namespace]))
        }
    };
    Ok(CodemodeHostCall { id: index, target, name, args: Some(args) })
}

fn script_error(step: u64, message: &str) -> CodemodeError {
    let preview = message.chars().take(MAX_ERROR_CHARS).collect::<String>();
    CodemodeError::new(CodemodeErrorKind::Script, format!("Plan step {step}: {preview}"))
}

fn timeout_error() -> CodemodeError {
    CodemodeError::new(CodemodeErrorKind::Timeout, "Plan deadline expired")
}

fn aborted() -> CodemodeError {
    CodemodeError::new(CodemodeErrorKind::Aborted, "Plan execution aborted")
}

impl Progress {
    async fn drive(
        &mut self,
        plan: Plan,
        dispatch: &mut Dispatch<'_>,
        cancel: &CancellationToken,
        closed: &CancellationToken,
        deadline: Deadline,
    ) -> Result<CodemodeSuccess, CodemodeError> {
        dispatch.validate_tools(&plan)?;
        let mut previous = Value::Null;
        for (index, step) in (1..).zip(plan.steps) {
            if cancel.is_cancelled() || closed.is_cancelled() {
                return Err(aborted());
            }
            if Deadline::now() >= deadline {
                return Err(timeout_error());
            }
            let (select, show) = step.output();
            let select = select.map(str::to_owned);
            let call = request(step, index, &previous).map_err(|error| script_error(index, &error))?;
            let row = if call.target == CodemodeCallTarget::Tool {
                self.calls.push(CodemodeCall {
                    name: call.name.clone(),
                    status: CodemodeCallStatus::Cancelled,
                    duration_ms: 0.0,
                });
                self.calls.last_mut()
            } else {
                None
            };
            let began = Instant::now();
            self.during.issued = index;
            let result = dispatch.call(call, cancel).await;
            if let Some(row) = row {
                row.duration_ms = began.elapsed().as_secs_f64() * 1000.0;
                row.status = if result.is_ok() { CodemodeCallStatus::Ok } else { CodemodeCallStatus::Error };
            }
            self.during.seq = index;
            let value = result.map_err(|error| script_error(index, &error))?.unwrap_or(Value::Null);
            let value = if let Some(select) = select {
                value.pointer(&select).ok_or_else(|| script_error(index, "select did not match the result"))?
            } else {
                &value
            };
            let encoded = encode(value, MAX_RESULT_BYTES)
                .map_err(|_| script_error(index, "Selected result exceeds 1 MiB; use select to narrow it"))?;
            if show {
                let text = match value {
                    Value::String(text) => text.clone(),
                    _ => String::from_utf8(encoded).map_err(|error| script_error(index, &error.to_string()))?,
                };
                self.output_bytes += text.len();
                if self.output_bytes > MAX_RESULT_BYTES {
                    return Err(script_error(index, "Plan text output exceeds 1 MiB; hide or narrow step results"));
                }
                self.output.push(CodemodeOutputItem::Text { text, console: false });
            }
            previous = value.clone();
        }
        Ok(CodemodeSuccess::default())
    }
}

async fn run(
    plan: Plan,
    mut dispatch: Dispatch<'_>,
    timeout: Timeout,
    cancel: Option<CancellationToken>,
    closed: &CancellationToken,
) -> CodemodeResult {
    let cancel = cancel.map_or_else(CancellationToken::new, |token| token.child_token());
    let _cancel_on_drop = cancel.clone().drop_guard();
    let timeout = match timeout {
        Timeout::Never => Duration::from_millis(plan.timeout_ms()),
        Timeout::After(duration) => duration.min(Duration::from_millis(plan.timeout_ms())),
    };
    let deadline = Deadline::now() + timeout;
    let mut progress = Progress::default();
    let outcome = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(aborted()),
        _ = closed.cancelled() => Err(aborted()),
        _ = tokio::time::sleep_until(deadline) => Err(timeout_error()),
        outcome = progress.drive(plan, &mut dispatch, &cancel, closed, deadline) => outcome,
    };
    let during = if matches!(dispatch, Dispatch::Durable { .. })
        && (outcome.is_ok() || outcome.as_ref().is_err_and(|error| error.kind == CodemodeErrorKind::Script))
    {
        Some(progress.during)
    } else {
        None
    };
    CodemodeResult { outcome, output: progress.output, calls: progress.calls, during }
}

pub(super) async fn execute(
    plan: Plan,
    tools: &[SandboxFunction],
    globals: &[SandboxFunction],
    timeout: Timeout,
    cancel: Option<CancellationToken>,
    closed: &CancellationToken,
) -> CodemodeResult {
    run(plan, Dispatch::Local { tools, globals }, timeout, cancel, closed).await
}

pub(super) async fn start(
    plan: Plan,
    options: CodemodeRunOptions,
    closed: CancellationToken,
    state: SharedRunState,
    deliveries: UnboundedReceiver<Delivery>,
) -> CodemodeResult {
    if let Some(on_started) = &options.on_started {
        on_started(FINGERPRINT);
    }
    let timeout = options.timeout;
    let cancel = options.cancel.clone();
    run(plan, Dispatch::Durable { options, state, deliveries }, timeout, cancel, &closed).await
}
