use std::io::{self, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::calls::truncate_text;
use crate::source::CodemodeSourceError;

const MAX_STEPS: usize = 64;
const MAX_PLAN_BYTES: usize = 256 * 1024;
const MAX_TIMEOUT_MS: u64 = 300_000;
const MAX_SEARCH_LIMIT: usize = 20;
const MAX_OUTPUT_TOKENS: u64 = 10_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub steps: Vec<Step>,
    timeout_ms: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    Call {
        tool: String,
        args: Option<Map<String, Value>>,
        args_from: Option<String>,
        select: Option<String>,
        show: Option<bool>,
    },
    Search {
        query: String,
        namespace: Option<String>,
        limit: Option<usize>,
        select: Option<String>,
        show: Option<bool>,
    },
    DescribeTool {
        tool: String,
        select: Option<String>,
        show: Option<bool>,
    },
    DescribeNamespace {
        namespace: String,
        select: Option<String>,
        show: Option<bool>,
    },
}

impl Step {
    pub fn output(&self) -> (Option<&str>, bool) {
        let (select, show) = match self {
            Self::Call { select, show, .. }
            | Self::Search { select, show, .. }
            | Self::DescribeTool { select, show, .. }
            | Self::DescribeNamespace { select, show, .. } => (select, show),
        };
        (select.as_deref(), show.unwrap_or(true))
    }

    fn valid(&self, index: usize) -> bool {
        self.output().0.is_none_or(valid_pointer)
            && match self {
                Self::Call { tool, args, args_from, .. } => {
                    !tool.trim().is_empty()
                        && args_from
                            .as_deref()
                            .is_none_or(|pointer| index > 0 && args.is_none() && valid_pointer(pointer))
                }
                Self::Search { query, namespace, limit, .. } => {
                    !query.trim().is_empty()
                        && namespace.as_deref().is_none_or(|name| !name.trim().is_empty())
                        && limit.is_none_or(|limit| (1..=MAX_SEARCH_LIMIT).contains(&limit))
                }
                Self::DescribeTool { tool, .. } => !tool.trim().is_empty(),
                Self::DescribeNamespace { namespace, .. } => !namespace.trim().is_empty(),
            }
    }
}

fn valid_pointer(pointer: &str) -> bool {
    (pointer.is_empty() || pointer.starts_with('/'))
        && pointer.match_indices('~').all(|(index, _)| matches!(pointer.as_bytes().get(index + 1), Some(b'0' | b'1')))
}

impl Plan {
    pub fn parse(source: &str) -> Result<Self, CodemodeSourceError> {
        if source.len() > MAX_PLAN_BYTES {
            return Err(CodemodeSourceError("Codemode plan exceeds 256 KiB".into()));
        }
        let plan: Self = serde_json::from_str(source).map_err(|error| {
            let detail = truncate_text(&error.to_string(), 512);
            CodemodeSourceError(format!("Expected a JSON codemode plan: {detail}"))
        })?;
        if !(1..=MAX_STEPS).contains(&plan.steps.len()) {
            return Err(CodemodeSourceError(format!("Codemode requires 1–{MAX_STEPS} steps")));
        }
        if !(1..=MAX_TIMEOUT_MS).contains(&plan.timeout_ms()) {
            return Err(CodemodeSourceError(format!("timeout_ms must be 1–{MAX_TIMEOUT_MS}")));
        }
        if plan.max_output_tokens.is_some_and(|tokens| tokens > MAX_OUTPUT_TOKENS) {
            return Err(CodemodeSourceError(format!("max_output_tokens must be 0–{MAX_OUTPUT_TOKENS}")));
        }
        if let Some(index) = plan.steps.iter().enumerate().position(|(index, step)| !step.valid(index)) {
            return Err(CodemodeSourceError(format!("Invalid fields in codemode step {}", index + 1)));
        }
        Ok(plan)
    }

    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms.unwrap_or(MAX_TIMEOUT_MS)
    }
}

pub(crate) fn input_source(value: &Map<String, Value>) -> Result<String, CodemodeSourceError> {
    let bytes =
        encode(value, MAX_PLAN_BYTES).map_err(|_| CodemodeSourceError("Codemode plan exceeds 256 KiB".into()))?;
    String::from_utf8(bytes).map_err(|error| CodemodeSourceError(error.to_string()))
}

pub(crate) fn encode(value: &impl Serialize, limit: usize) -> serde_json::Result<Vec<u8>> {
    struct Bounded(Vec<u8>, usize);
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.1 - self.0.len() {
                return Err(io::Error::other("JSON byte limit exceeded"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut buffer = Bounded(Vec::new(), limit);
    serde_json::to_writer(&mut buffer, value)?;
    Ok(buffer.0)
}

pub(crate) fn schema() -> Value {
    let step = |op: &str, required: &[&str], mut fields: Map<String, Value>| {
        fields.insert("op".into(), json!({"const": op}));
        fields.insert("select".into(), json!({"type": "string"}));
        fields.insert("show".into(), json!({"type": "boolean"}));
        let required = ["op"].into_iter().chain(required.iter().copied()).collect::<Vec<_>>();
        json!({"type": "object", "required": required, "properties": fields, "additionalProperties": false})
    };
    json!({
        "type": "object",
        "required": ["steps"],
        "additionalProperties": false,
        "properties": {
            "timeout_ms": {"type": "integer", "minimum": 1, "maximum": MAX_TIMEOUT_MS},
            "max_output_tokens": {"type": "integer", "minimum": 0, "maximum": MAX_OUTPUT_TOKENS},
            "steps": {"type": "array", "minItems": 1, "maxItems": MAX_STEPS, "items": {"anyOf": [
                step("call", &["tool"], Map::from_iter([
                    ("tool".into(), json!({"type": "string"})),
                    ("args".into(), json!({"type": "object"})),
                    ("args_from".into(), json!({"type": "string"})),
                ])),
                step("search", &["query"], Map::from_iter([
                    ("query".into(), json!({"type": "string"})),
                    ("namespace".into(), json!({"type": "string"})),
                    ("limit".into(), json!({"type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT})),
                ])),
                step("describe_tool", &["tool"], Map::from_iter([("tool".into(), json!({"type": "string"}))])),
                step("describe_namespace", &["namespace"], Map::from_iter([("namespace".into(), json!({"type": "string"}))])),
            ]}},
        }
    })
}
